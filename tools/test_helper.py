#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
# Copyright (C) 2026 MOSSLS
"""mos_径向模糊 / mos_radialblur v1.0.0 comprehensive protocol, math, speed & E2E tests.

Usage:
  python3 tools/test_helper.py [path/to/effectcraft-helper-mos-radialblur]
"""

import array
import json
import math
import os
import queue
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib

PROTO = 1
EFFECT = "mos.radialblur"
HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT_DIR = os.path.join(HERE, "tests", "out")
EC_CLI = "/run/media/koggua/43B58C294509EAD9/ruanjian/EffectCraft/effectcraft-cli"

MODE_ZOOM = 0
MODE_SPIN = 1
MODE_COMBINED = 2

ZDIR_CENTERED = 0
ZDIR_IN = 1
ZDIR_OUT = 2

SDIR_CENTERED = 0
SDIR_CW = 1
SDIR_CCW = 2

WRAP_TRANSPARENT = 0
WRAP_CLAMP = 1
WRAP_MIRROR = 2

IDX = {
    "mode": 0,
    "center_x": 1,
    "center_y": 2,
    "amount": 3,
    "zoom_direction": 4,
    "spin_angle": 5,
    "spin_direction": 6,
    "samples": 7,
    "jitter": 8,
    "center_protect": 9,
    "center_feather": 10,
    "wrap_mode": 11,
    "falloff": 12,
    "mix": 13,
    "expand_bounds": 14,
    "preserve_alpha": 15,
}


class Helper:
    def __init__(self, exe, env_extra=None):
        env = dict(os.environ)
        env.pop("MOS_LANG", None)
        env.pop("MOS_NAMES_LANG", None)
        env.pop("MOS_PARAMS_LANG", None)
        if env_extra:
            env.update(env_extra)
        self.proc = subprocess.Popen(
            [exe, "--effectcraft-helper"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            env=env,
        )
        self.q = queue.Queue()
        self.stderr_lines = []
        threading.Thread(target=self._read_stdout, daemon=True).start()
        threading.Thread(target=self._read_stderr, daemon=True).start()

    def _read_stdout(self):
        for raw in self.proc.stdout:
            line = raw.decode("utf-8", "replace").strip()
            if not line:
                continue
            if line.startswith("@ec-helper "):
                line = line[len("@ec-helper "):]
            try:
                self.q.put(json.loads(line))
            except ValueError:
                self.q.put({"op": "@@raw", "line": line})

    def _read_stderr(self):
        for raw in self.proc.stderr:
            self.stderr_lines.append(raw.decode("utf-8", "replace").rstrip())

    def send(self, obj):
        self.proc.stdin.write((json.dumps(obj) + "\n").encode("utf-8"))
        self.proc.stdin.flush()

    def recv(self, timeout=30.0):
        return self.q.get(timeout=timeout)

    def close(self):
        try:
            self.send({"op": "shutdown"})
        except OSError:
            pass
        try:
            self.proc.stdin.close()
        except OSError:
            pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()


def make_params(cx, cy, **overrides):
    p = [
        float(MODE_ZOOM),      # 0: mode
        float(cx),             # 1: center_x (buffer px)
        float(cy),             # 2: center_y (buffer px)
        25.0,                  # 3: amount
        float(ZDIR_CENTERED),  # 4: zoom_direction
        15.0,                  # 5: spin_angle
        float(SDIR_CENTERED),  # 6: spin_direction
        32.0,                  # 7: samples
        100.0,                 # 8: jitter
        0.0,                   # 9: center_protect
        50.0,                  # 10: center_feather
        float(WRAP_TRANSPARENT),  # 11: wrap_mode
        0.0,                   # 12: falloff
        100.0,                 # 13: mix
        1.0,                   # 14: expand_bounds
        0.0,                   # 15: preserve_alpha
    ]
    for k, v in overrides.items():
        p[IDX[k]] = float(v)
    return p


def write_frame(fh, offset, floats):
    arr = array.array("f", floats)
    if sys.byteorder != "little":
        arr.byteswap()
    fh.seek(offset)
    fh.write(arr.tobytes())
    fh.flush()


def read_frame(fh, offset, count):
    fh.seek(offset)
    raw = fh.read(count * 4)
    assert len(raw) == count * 4, f"short read: {len(raw)} vs {count * 4}"
    arr = array.array("f")
    arr.frombytes(raw)
    if sys.byteorder != "little":
        arr.byteswap()
    return arr


def save_png_rgba(path, pixels, w, h, unpremul=True):
    """Write premultiplied float RGBA to 8-bit straight RGBA PNG using stdlib."""
    os.makedirs(os.path.dirname(path), exist_ok=True)
    raw = bytearray()
    for y in range(h):
        raw.append(0)  # filter type None
        row = y * w * 4
        for x in range(w):
            i = row + x * 4
            r, g, b, a = pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]
            if unpremul and a > 1e-6:
                r /= a
                g /= a
                b /= a
            elif unpremul:
                r = g = b = 0.0
            for c in (r, g, b, a):
                if not math.isfinite(c):
                    c = 0.0
                raw.append(int(max(0.0, min(1.0, c)) * 255.0 + 0.5))

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def make_test_scene(w, h):
    """Synthetic premultiplied RGBA scene: bright starburst ring, colored quadrants & outer dots."""
    buf = array.array("f", [0.0]) * (w * h * 4)
    cx, cy = w * 0.5, h * 0.5
    min_dim = min(w, h)
    for y in range(h):
        for x in range(w):
            dx = (x + 0.5) - cx
            dy = (y + 0.5) - cy
            r = math.hypot(dx, dy)
            ang = math.atan2(dy, dx)
            # Crisp central ring + spokes + outer colored nodes
            ring = 1.0 if abs(r - min_dim * 0.14) < 3.0 else 0.0
            spoke_mod = 1.0 if (math.cos(ang * 8.0) > 0.85 and min_dim * 0.18 < r < min_dim * 0.36) else 0.0
            dot = 0.0
            cr, cg, cb = 0.0, 0.0, 0.0
            if ring > 0.0:
                cr, cg, cb, dot = 1.0, 0.95, 0.8, 1.0
            elif spoke_mod > 0.0:
                hue = (ang + math.pi) / (2.0 * math.pi)
                cr = 0.5 + 0.5 * math.cos(2.0 * math.pi * hue)
                cg = 0.5 + 0.5 * math.cos(2.0 * math.pi * (hue + 0.33))
                cb = 0.5 + 0.5 * math.cos(2.0 * math.pi * (hue + 0.67))
                dot = 1.0
            # Four crisp satellite dots
            for k in range(4):
                ka = k * math.pi * 0.5 + math.pi * 0.25
                px = cx + math.cos(ka) * min_dim * 0.30
                py = cy + math.sin(ka) * min_dim * 0.30
                if math.hypot(x + 0.5 - px, y + 0.5 - py) <= min_dim * 0.035:
                    colors = [(1.0, 0.35, 0.2), (0.2, 0.9, 1.0), (1.0, 0.85, 0.15), (0.7, 0.35, 1.0)]
                    cr, cg, cb = colors[k]
                    dot = 1.0
            i = (y * w + x) * 4
            buf[i] = cr * dot
            buf[i + 1] = cg * dot
            buf[i + 2] = cb * dot
            buf[i + 3] = dot
    return buf


def make_full_checker(w, h, tile=16):
    buf = array.array("f", [0.0]) * (w * h * 4)
    for y in range(h):
        for x in range(w):
            hi = ((x // tile) + (y // tile)) % 2 == 0
            i = (y * w + x) * 4
            if hi:
                buf[i], buf[i + 1], buf[i + 2], buf[i + 3] = 0.95, 0.72, 0.30, 1.0
            else:
                buf[i], buf[i + 1], buf[i + 2], buf[i + 3] = 0.10, 0.18, 0.34, 1.0
    return buf


def pad_image(src, w, h, pad):
    nw, nh = w + pad * 2, h + pad * 2
    out = array.array("f", [0.0]) * (nw * nh * 4)
    row_len = w * 4
    for y in range(h):
        si = y * row_len
        di = ((y + pad) * nw + pad) * 4
        out[di:di + row_len] = src[si:si + row_len]
    return out, nw, nh


def mean_abs_diff(a, b):
    assert len(a) == len(b)
    return sum(abs(x - y) for x, y in zip(a, b)) / len(a)


def all_finite(buf):
    return all(math.isfinite(v) for v in buf)


def validate_manifest(m, expected_lang):
    assert m["api"] == 2, f"expected api 2, got {m.get('api')}"
    assert m["id"] == EFFECT, f"bad id: {m.get('id')}"
    if expected_lang == "zh":
        assert m["name"] == "mos_径向模糊", m["name"]
        assert m["category"] == "MOS 模糊", m["category"]
    else:
        assert m["name"] == "mos_radialblur", m["name"]
        assert m["category"] == "MOS Blur", m["category"]
    assert m.get("description"), "missing description"
    params = m["params"]
    assert len(params) == 15, f"expected 15 params, got {len(params)}"
    seen = set()
    for p in params:
        pid = p["id"]
        assert pid not in seen, f"duplicate param {pid}"
        seen.add(pid)
        assert p.get("name"), f"missing name for {pid}"
        if p["type"] == "slider":
            assert p["min"] <= p["default"] <= p["max"], f"bad slider default {pid}"
            if "sliderMin" in p and "sliderMax" in p:
                assert p["sliderMin"] <= p["sliderMax"], f"bad slider range {pid}"
        elif p["type"] == "popup":
            opts = p["options"]
            assert isinstance(opts, list) and len(opts) >= 2
            assert isinstance(p["default"], int) and 0 <= p["default"] < len(opts)
    return {p["id"]: p for p in params}


def test_manifests(exe, frames_path):
    results = {}
    for lang, exp_name in [("zh", "mos_径向模糊"), ("en", "mos_radialblur")]:
        h = Helper(exe, {"MOS_LANG": lang})
        try:
            h.send({"op": "hello", "version": PROTO, "frames": frames_path})
            rep = h.recv()
            assert rep["op"] == "hello" and rep["version"] == PROTO, rep
            assert rep["name"] == exp_name, f"{lang}: {rep['name']} != {exp_name}"
            h.send({"op": "describe"})
            desc = h.recv()
            assert desc["op"] == "effects" and not desc["errors"], desc
            assert len(desc["effects"]) == 1
            entry = desc["effects"][0]
            assert entry["padding"] is True, "padding must be true"
            results[lang] = validate_manifest(entry["manifest"], lang)
        finally:
            h.close()

    # Verify popup option lengths and groups match between zh and en.
    for pid, pz in results["zh"].items():
        pe = results["en"][pid]
        assert pz["type"] == pe["type"]
        if pz["type"] == "popup":
            assert len(pz["options"]) == len(pe["options"]), f"popup len mismatch {pid}"
            assert pz["options"] != pe["options"], f"popup not localized {pid}"
        if "group" in pz or "group" in pe:
            assert pz.get("group") and pe.get("group")
            assert pz["group"] != pe["group"], f"group not localized {pid}"

    # Verify split MOS_NAMES_LANG / MOS_PARAMS_LANG.
    h = Helper(exe, {"MOS_NAMES_LANG": "en", "MOS_PARAMS_LANG": "zh"})
    try:
        h.send({"op": "hello", "version": PROTO, "frames": frames_path})
        assert h.recv()["name"] == "mos_radialblur"
        h.send({"op": "describe"})
        m = h.recv()["effects"][0]["manifest"]
        assert m["category"] == "MOS Blur" and m["name"] == "mos_radialblur"
        assert m["params"][0]["name"] == "模糊模式"
    finally:
        h.close()
    print("[PASS] manifests (zh, en, split names/params, schema, popup parity)")


def render_call(h, fh, buf, w, h_px, params, origin=(0.0, 0.0), layer_size=None, scale=1.0, offset=0):
    if layer_size is None:
        layer_size = [w / scale, h_px / scale]
    write_frame(fh, offset, buf)
    h.send({
        "op": "render",
        "effect": EFFECT,
        "instance": 1,
        "time": 0.0,
        "frame": {
            "offset": offset,
            "width": w,
            "height": h_px,
            "origin": list(origin),
            "scale": scale,
        },
        "layer_size": list(layer_size),
        "flat": params,
        "texts": [],
    })
    t0 = time.perf_counter()
    rep = h.recv(timeout=30.0)
    elapsed_ms = (time.perf_counter() - t0) * 1000.0
    assert rep["op"] == "done", f"render failed: {rep}"
    return read_frame(fh, offset, w * h_px * 4), elapsed_ms


def padding_call(h, params, layer_size, scale=1.0):
    h.send({
        "op": "padding",
        "effect": EFFECT,
        "instance": 1,
        "time": 0.0,
        "scale": scale,
        "layer_size": list(layer_size),
        "flat": params,
        "texts": [],
    })
    rep = h.recv()
    assert rep["op"] == "padding", rep
    return rep["pixels"]


def test_e2e_effectcraft(exe):
    if not os.path.isfile(EC_CLI):
        raise RuntimeError(f"effectcraft-cli not found: {EC_CLI}")
    os.makedirs(OUT_DIR, exist_ok=True)
    base_out = os.path.join(OUT_DIR, "ec_e2e")
    no_fx_out = os.path.join(OUT_DIR, "ec_e2e_baseline")
    for p in (base_out + "_00000.png", no_fx_out + "_00000.png"):
        if os.path.exists(p):
            os.remove(p)

    def run_cli(cmds, env):
        payload = "\n".join(json.dumps(c) for c in cmds) + "\n"
        res = subprocess.run(
            [EC_CLI, "run", "--commands", "-"],
            input=payload,
            text=True,
            capture_output=True,
            env=env,
            timeout=60,
        )
        if res.returncode != 0:
            raise RuntimeError(
                f"effectcraft-cli failed (rc={res.returncode})\nstdout:\n{res.stdout}\nstderr:\n{res.stderr}"
            )
        return res

    env = dict(os.environ)
    env["EFFECTCRAFT_HELPERS"] = "1"
    env["EFFECTCRAFT_HELPER_PATH"] = os.path.abspath(exe)
    env["MOS_LANG"] = "en"

    # Baseline render without effect
    base_cmds = [
        {"command": "comp.new", "params": {"name": "RadialBase", "width": 640, "height": 360, "frameRate": 25.0, "duration": 1.0, "background": [0.05, 0.06, 0.09]}},
        {"command": "layer.newShape", "params": {"kind": "star", "name": "Star", "size": 160, "fill": [1.0, 0.6, 0.2], "position": [320, 180]}},
        {"command": "renderQueue.add", "params": {"comp": "RadialBase", "format": "png", "output": no_fx_out + ".png", "timeSpan": "custom", "start": 0.0, "duration": 0.04, "channels": "rgba"}},
        {"command": "renderQueue.render", "params": {"wait": True}},
    ]
    run_cli(base_cmds, env)

    # Render with mos.radialblur applied
    fx_cmds = [
        {"command": "comp.new", "params": {"name": "RadialTest", "width": 640, "height": 360, "frameRate": 25.0, "duration": 1.0, "background": [0.05, 0.06, 0.09]}},
        {"command": "layer.newShape", "params": {"kind": "star", "name": "Star", "size": 160, "fill": [1.0, 0.6, 0.2], "position": [320, 180]}},
        {"command": "effect.apply", "params": {"effect": EFFECT}},
        {"command": "renderQueue.add", "params": {"comp": "RadialTest", "format": "png", "output": base_out + ".png", "timeSpan": "custom", "start": 0.0, "duration": 0.04, "channels": "rgba"}},
        {"command": "renderQueue.render", "params": {"wait": True}},
    ]
    run_cli(fx_cmds, env)

    out_png = base_out + "_00000.png"
    base_png = no_fx_out + "_00000.png"
    assert os.path.isfile(out_png) and os.path.getsize(out_png) > 500, f"missing/tiny output PNG: {out_png}"
    assert os.path.isfile(base_png) and os.path.getsize(base_png) > 500, f"missing baseline PNG: {base_png}"
    with open(out_png, "rb") as f:
        sig = f.read(8)
        fx_bytes = f.read()
    assert sig == b"\x89PNG\r\n\x1a\n", "invalid PNG signature"
    with open(base_png, "rb") as f:
        f.read(8)
        base_bytes = f.read()
    assert fx_bytes != base_bytes, "effectcraft-cli output identical to baseline — effect did not apply!"
    print(f"[PASS] effectcraft-cli E2E render ({os.path.getsize(out_png)} bytes vs baseline {os.path.getsize(base_png)} bytes)")


def main():
    exe = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "dist", "effectcraft-helper-mos-radialblur")
    if not os.path.isfile(exe):
        raise SystemExit(f"helper binary not found: {exe}")
    os.makedirs(OUT_DIR, exist_ok=True)

    with tempfile.NamedTemporaryFile(prefix="ec_rb_frames_", suffix=".raw", delete=False) as tmp:
        frames_path = tmp.name
        tmp.truncate(16)

    try:
        test_manifests(exe, frames_path)

        h = Helper(exe, {"MOS_LANG": "en"})
        fh = open(frames_path, "r+b")
        try:
            h.send({"op": "hello", "version": PROTO, "frames": frames_path})
            assert h.recv()["op"] == "hello"

            h.send({"op": "ping"})
            assert h.recv()["op"] == "pong"

            # Unknown effect check
            h.send({"op": "padding", "effect": "mos.nope", "instance": 0, "time": 0.0, "scale": 1.0, "layer_size": [100, 100], "flat": []})
            assert h.recv()["op"] == "error"

            # Padding checks
            ls = [1920.0, 1080.0]
            pad_z_cen = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=25, zoom_direction=ZDIR_CENTERED), ls, 1.0)
            pad_z_out = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=25, zoom_direction=ZDIR_OUT), ls, 1.0)
            pad_z_in = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=25, zoom_direction=ZDIR_IN), ls, 1.0)
            pad_z_half = padding_call(h, make_params(480, 270, mode=MODE_ZOOM, amount=25, zoom_direction=ZDIR_CENTERED), ls, 0.5)
            pad_clamp = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=50, wrap_mode=WRAP_CLAMP), ls, 1.0)
            pad_mirror = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=50, wrap_mode=WRAP_MIRROR), ls, 1.0)
            pad_no_exp = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=50, expand_bounds=0), ls, 1.0)
            pad_mix0 = padding_call(h, make_params(960, 540, mode=MODE_ZOOM, amount=50, mix=0), ls, 1.0)
            pad_spin = padding_call(h, make_params(960, 540, mode=MODE_SPIN, spin_angle=25), ls, 1.0)
            pad_comb = padding_call(h, make_params(960, 540, mode=MODE_COMBINED, amount=100, zoom_direction=ZDIR_OUT, spin_angle=180), ls, 1.0)
            assert 0 < pad_z_cen < pad_z_out
            assert pad_z_in == 0 and pad_clamp == 0 and pad_mirror == 0 and pad_no_exp == 0 and pad_mix0 == 0
            assert abs(pad_z_half - pad_z_cen * 0.5) <= 2.0
            assert pad_spin > 0
            assert 0 < pad_comb <= 512
            print(f"[PASS] padding (zoom_cen={pad_z_cen}, zoom_out={pad_z_out}, half={pad_z_half}, spin={pad_spin}, comb_cap={pad_comb})")

            # Scene renders & visual outputs
            w, h_px = 320, 240
            scene = make_test_scene(w, h_px)
            save_png_rgba(os.path.join(OUT_DIR, "input.png"), scene, w, h_px)

            # mix=0 bit-exact identity
            out_mix0, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_COMBINED, amount=60, spin_angle=45, mix=0))
            assert out_mix0.tobytes() == scene.tobytes(), "mix=0 must be bit-exact identity"

            # Zoom Centered / Out (padded) / In
            out_zc, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=40, zoom_direction=ZDIR_CENTERED, samples=32))
            assert all_finite(out_zc) and mean_abs_diff(out_zc, scene) > 0.01
            save_png_rgba(os.path.join(OUT_DIR, "zoom_centered.png"), out_zc, w, h_px)

            pad = padding_call(h, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=65, zoom_direction=ZDIR_OUT), [w, h_px], 1.0)
            p_scene, pw, ph = pad_image(scene, w, h_px, pad)
            out_zo, _ = render_call(
                h, fh, p_scene, pw, ph,
                make_params(pad + w * 0.5, pad + h_px * 0.5, mode=MODE_ZOOM, amount=65, zoom_direction=ZDIR_OUT, samples=48),
                origin=(pad, pad), layer_size=[w, h_px], scale=1.0,
            )
            assert all_finite(out_zo)
            # Confirm premultiplied alpha genuinely expanded into the padding ring.
            pad_alpha_sum = sum(out_zo[(y * pw + x) * 4 + 3] for y in range(ph) for x in range(pw) if x < pad or x >= pad + w or y < pad or y >= pad + h_px)
            assert pad_alpha_sum > 10.0, f"expected outward alpha trail in padding, got {pad_alpha_sum}"
            save_png_rgba(os.path.join(OUT_DIR, "zoom_out_padded.png"), out_zo, pw, ph)

            # mix=50 midpoint check
            out_m50, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=40, zoom_direction=ZDIR_CENTERED, samples=32, mix=50))
            max_mid_err = max(abs(out_m50[i] - 0.5 * (scene[i] + out_zc[i])) for i in range(len(scene)))
            assert max_mid_err < 1e-5, f"mix=50 midpoint error: {max_mid_err}"

            # Spin CW & Combined spiral
            out_spin, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_SPIN, spin_angle=35, spin_direction=SDIR_CW, samples=40))
            assert all_finite(out_spin) and mean_abs_diff(out_spin, scene) > 0.01
            save_png_rgba(os.path.join(OUT_DIR, "spin_cw.png"), out_spin, w, h_px)

            out_comb, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_COMBINED, amount=40, spin_angle=25, samples=48))
            assert all_finite(out_comb) and mean_abs_diff(out_comb, out_zc) > 0.005 and mean_abs_diff(out_comb, out_spin) > 0.005
            save_png_rgba(os.path.join(OUT_DIR, "combined_spiral.png"), out_comb, w, h_px)

            # Center protect at scale=0.5 (60 layer px -> 30 buffer px)
            out_prot, _ = render_call(
                h, fh, scene, w, h_px,
                make_params(w * 0.5, h_px * 0.5, mode=MODE_COMBINED, amount=45, spin_angle=30, center_protect=60.0, center_feather=50.0, samples=32),
                origin=(0.0, 0.0), layer_size=[w * 2, h_px * 2], scale=0.5,
            )
            inner_changed = 0
            for y in range(h_px):
                for x in range(w):
                    if math.hypot(x + 0.5 - w * 0.5, y + 0.5 - h_px * 0.5) <= 29.5:
                        i = (y * w + x) * 4
                        if out_prot[i:i + 4].tobytes() != scene[i:i + 4].tobytes():
                            inner_changed += 1
            assert inner_changed == 0, f"center_protect leaked into {inner_changed} inner px"
            assert mean_abs_diff(out_prot, scene) > 0.005
            save_png_rgba(os.path.join(OUT_DIR, "center_protect.png"), out_prot, w, h_px)

            # Wrap modes (Transparent vs Clamp vs Mirror) on full-bleed checker
            chk = make_full_checker(128, 128, 16)
            wt, _ = render_call(h, fh, chk, 128, 128, make_params(64, 64, mode=MODE_ZOOM, amount=60, zoom_direction=ZDIR_IN, wrap_mode=WRAP_TRANSPARENT))
            wc, _ = render_call(h, fh, chk, 128, 128, make_params(64, 64, mode=MODE_ZOOM, amount=60, zoom_direction=ZDIR_IN, wrap_mode=WRAP_CLAMP))
            wm, _ = render_call(h, fh, chk, 128, 128, make_params(64, 64, mode=MODE_ZOOM, amount=60, zoom_direction=ZDIR_IN, wrap_mode=WRAP_MIRROR))
            assert mean_abs_diff(wt, wc) > 0.02 and mean_abs_diff(wc, wm) > 0.005 and mean_abs_diff(wt, wm) > 0.02
            assert wt[3] < 0.9 and abs(wc[3] - 1.0) < 1e-4 and abs(wm[3] - 1.0) < 1e-4

            # Preserve alpha
            out_pa, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_SPIN, spin_angle=35, preserve_alpha=1))
            max_a_diff = max(abs(out_pa[i * 4 + 3] - scene[i * 4 + 3]) for i in range(w * h_px))
            assert max_a_diff == 0.0, f"preserve_alpha altered alpha by {max_a_diff}"

            # Falloff positive vs negative
            out_fp, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=50, zoom_direction=ZDIR_OUT, falloff=100))
            out_fn, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=50, zoom_direction=ZDIR_OUT, falloff=-100))
            assert mean_abs_diff(out_fp, out_fn) > 0.005

            # Jitter determinism & effect at low samples=8
            j0, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=40, samples=8, jitter=0))
            j1a, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=40, samples=8, jitter=100))
            j1b, _ = render_call(h, fh, scene, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_ZOOM, amount=40, samples=8, jitter=100))
            assert j1a.tobytes() == j1b.tobytes(), "IGN jitter must be deterministic"
            assert mean_abs_diff(j0, j1a) > 0.001, "jitter should alter low-sample pattern"

            # HDR preservation & NaN/Inf safety
            hdr = array.array("f", [2.5, 0.8, 3.2, 1.0]) * (64 * 64)
            out_hdr, _ = render_call(h, fh, hdr, 64, 64, make_params(32, 32, mode=MODE_COMBINED, amount=50, spin_angle=45, wrap_mode=WRAP_CLAMP))
            assert abs(out_hdr[0] - 2.5) < 1e-4 and abs(out_hdr[2] - 3.2) < 1e-4

            dirty = array.array("f", scene)
            dirty[0], dirty[1], dirty[2], dirty[3] = float("nan"), float("inf"), float("-inf"), float("nan")
            out_clean, _ = render_call(h, fh, dirty, w, h_px, make_params(w * 0.5, h_px * 0.5, mode=MODE_COMBINED, amount=30, spin_angle=20))
            assert all_finite(out_clean), "NaN/Inf leaked into output"
            print("[PASS] render assertions (modes, padding expansion, center_protect@0.5, wrap, preserve_alpha, falloff, jitter, mix, HDR, NaN/Inf)")

            # 1080p performance benchmark (samples=32)
            bw, bh = 1920, 1080
            big = make_full_checker(bw, bh, 32)
            _, ms_zoom = render_call(h, fh, big, bw, bh, make_params(960, 540, mode=MODE_ZOOM, amount=25, samples=32, wrap_mode=WRAP_CLAMP))
            _, ms_spin = render_call(h, fh, big, bw, bh, make_params(960, 540, mode=MODE_SPIN, spin_angle=15, samples=32, wrap_mode=WRAP_CLAMP))
            _, ms_comb = render_call(h, fh, big, bw, bh, make_params(960, 540, mode=MODE_COMBINED, amount=25, spin_angle=15, samples=32, wrap_mode=WRAP_MIRROR))
            print(f"[PASS] 1080p speed (samples=32, incl. shm I/O): zoom={ms_zoom:.1f}ms, spin={ms_spin:.1f}ms, combined={ms_comb:.1f}ms")
        finally:
            fh.close()
            h.close()

        test_e2e_effectcraft(exe)
    finally:
        if os.path.exists(frames_path):
            os.remove(frames_path)

    print("ALL TESTS PASSED")


if __name__ == "__main__":
    main()
