// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 MOSSLS

//! Pure-Rust radial blur rendering engine for `mos_径向模糊` (`mos.radialblur`).
//!
//! Strictly decoupled from JSON/IO/protocol/localization layers for easy future
//! migration to `storytold/craft-extensions` or WebAssembly targets.
//!
//! Features:
//! - Three modes: Zoom, Spin, and Combined (logarithmic spiral blur).
//! - Zoom directions (Centered / In / Out) with negative amount reversal.
//! - Spin directions (Centered / CW / CCW).
//! - Logarithmic zoom parameterization (`exp(s)`) so inward/outward zooms are
//!   exact reciprocals and stay well-behaved up to 100%.
//! - Fast complex-multiply recurrence in the inner loop (zero per-sample trig/exp).
//! - Deterministic Interleaved Gradient Noise (IGN) per-pixel dithering anchored
//!   in layer space to eliminate banding even at low sample counts.
//! - Smooth center protection radius (bit-exact crisp inside `center_protect * scale`).
//! - Edge wrap modes: Transparent (smooth AA fade), Clamp, Mirror (half-pixel symmetric).
//! - Optional falloff weighting along the blur arc (strictly energy-conserving).
//! - Premultiplied RGBA `f32`, HDR-preserving, `NaN`/`Inf`-sanitized, multi-threaded.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Maximum logarithmic zoom scale factor at `|amount| == 100%`.
/// `exp(0.80) ≈ 2.226`, `exp(-0.80) ≈ 0.449`.
const MAX_ZOOM_LOG: f32 = 0.80;

/// Protocol maximum padding per side in buffer pixels (EffectCraft limit).
const MAX_PROTOCOL_PADDING: u32 = 4096;

/// Soft cap on padding in layer pixels (scaled by `frame.scale`) to keep 1080p/4K
/// memory and render time practical at extreme 100% outward zoom settings.
const MAX_PADDING_LAYER_PX: f64 = 512.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlurMode {
    Zoom,
    Spin,
    Combined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomDirection {
    Centered,
    In,
    Out,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpinDirection {
    Centered,
    Cw,
    Ccw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WrapMode {
    Transparent,
    Clamp,
    Mirror,
}

/// Typed render parameters for `mos.radialblur`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    pub mode: BlurMode,
    /// Blur center in **buffer pixels** (layer `(0, 0)` sits at `frame.origin`).
    pub center: [f32; 2],
    /// Zoom strength percentage in `[-100.0, 100.0]`.
    pub amount: f32,
    pub zoom_direction: ZoomDirection,
    /// Spin angle in degrees in `[0.0, 180.0]`.
    pub spin_angle: f32,
    pub spin_direction: SpinDirection,
    /// Number of taps per pixel (`8..=128` normally).
    pub samples: usize,
    /// Deterministic IGN dithering strength in `[0.0, 100.0]`.
    pub jitter: f32,
    /// Crisp center protection radius in **layer pixels** (`>= 0.0`).
    pub center_protect: f32,
    /// Smooth feather width beyond protection radius as `%` of radius `[0.0, 100.0]`.
    pub center_feather: f32,
    pub wrap_mode: WrapMode,
    /// Weight falloff along the blur arc in `[-100.0, 100.0]`.
    /// `0` = uniform average, `>0` = favor anchor pixel, `<0` = emphasize trailing streak.
    pub falloff: f32,
    /// Wet/dry blend percentage in `[0.0, 100.0]`. `0.0` is bit-exact identity.
    pub mix: f32,
    /// Whether to expand canvas bounds via `padding()` when wrap mode is Transparent.
    pub expand_bounds: bool,
    /// Keep original pixel alpha while blurring straight RGB weighted by source alpha.
    pub preserve_alpha: bool,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            mode: BlurMode::Zoom,
            center: [0.0, 0.0],
            amount: 25.0,
            zoom_direction: ZoomDirection::Centered,
            spin_angle: 15.0,
            spin_direction: SpinDirection::Centered,
            samples: 32,
            jitter: 100.0,
            center_protect: 0.0,
            center_feather: 50.0,
            wrap_mode: WrapMode::Transparent,
            falloff: 0.0,
            mix: 100.0,
            expand_bounds: true,
            preserve_alpha: false,
        }
    }
}

#[inline]
fn sanitize(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

#[inline]
fn sanitize_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

/// Deterministic Jimenez (2014) Interleaved Gradient Noise in `[0.0, 1.0)`.
#[inline]
fn ign(x: i32, y: i32) -> f32 {
    let fx = x.rem_euclid(4096) as f32;
    let fy = y.rem_euclid(4096) as f32;
    let inner = (0.067_110_56_f32 * fx + 0.005_837_15_f32 * fy).fract();
    let v = (52.982_918_9_f32 * inner).fract();
    if v < 0.0 {
        v + 1.0
    } else {
        v
    }
}

/// Returns `(s_min, s_max, t_anchor)` for logarithmic zoom scale `exp(s)`.
#[inline]
fn compute_zoom_range(amount: f32, dir: ZoomDirection, factor: f32) -> (f32, f32, f32) {
    let a = sanitize(amount).clamp(-100.0, 100.0);
    let k = (a * 0.01) * MAX_ZOOM_LOG * factor;
    if k.abs() <= 1e-6 {
        return (0.0, 0.0, 0.5);
    }
    match dir {
        ZoomDirection::Centered => {
            let half = 0.5 * k.abs();
            (-half, half, 0.5)
        }
        ZoomDirection::Out => {
            if k >= 0.0 {
                (-k, 0.0, 1.0)
            } else {
                (0.0, -k, 0.0)
            }
        }
        ZoomDirection::In => {
            if k >= 0.0 {
                (0.0, k, 0.0)
            } else {
                (k, 0.0, 1.0)
            }
        }
    }
}

/// Returns `(a_min, a_max, t_anchor)` in radians for spin rotation.
/// In screen coordinates (+Y down), positive angles rotate clockwise.
#[inline]
fn compute_spin_range(spin_angle: f32, dir: SpinDirection, factor: f32) -> (f32, f32, f32) {
    let theta = sanitize(spin_angle).clamp(0.0, 180.0).to_radians() * factor;
    if theta <= 1e-6 {
        return (0.0, 0.0, 0.5);
    }
    match dir {
        SpinDirection::Centered => (-0.5 * theta, 0.5 * theta, 0.5),
        SpinDirection::Cw => (-theta, 0.0, 1.0),
        SpinDirection::Ccw => (0.0, theta, 0.0),
    }
}

/// Exact effective `(s_min, s_max, a_min, a_max, t_anchor)` for the given mode.
#[inline]
fn compute_ranges(params: &Params, factor: f32) -> (f32, f32, f32, f32, f32) {
    let (zs0, zs1, zt) = if matches!(params.mode, BlurMode::Zoom | BlurMode::Combined) {
        compute_zoom_range(params.amount, params.zoom_direction, factor)
    } else {
        (0.0, 0.0, 0.5)
    };
    let (as0, as1, at) = if matches!(params.mode, BlurMode::Spin | BlurMode::Combined) {
        compute_spin_range(params.spin_angle, params.spin_direction, factor)
    } else {
        (0.0, 0.0, 0.5)
    };
    let t_anchor = match params.mode {
        BlurMode::Zoom => zt,
        BlurMode::Spin => at,
        BlurMode::Combined => {
            let has_z = (zs1 - zs0).abs() > 1e-6;
            let has_a = (as1 - as0).abs() > 1e-6;
            match (has_z, has_a) {
                (true, true) => 0.5 * (zt + at),
                (true, false) => zt,
                (false, true) => at,
                (false, false) => 0.5,
            }
        }
    };
    (zs0, zs1, as0, as1, t_anchor)
}

/// Compute required transparent canvas padding (buffer pixels per side).
///
/// Uses the exact inverse gather transform `exp(-s) * R(-ang)` applied to the
/// centered layer corners `(±hw, ±hh)` so outward zoom/spin trails never clip
/// at small or medium strengths while remaining bounded for extreme inputs.
pub fn padding(params: &Params, layer_size: [f64; 2], scale: f64) -> u32 {
    if !params.expand_bounds
        || params.wrap_mode != WrapMode::Transparent
        || !params.mix.is_finite()
        || params.mix <= 0.0
    {
        return 0;
    }
    let scale = sanitize_f64(scale, 0.0);
    if scale <= 0.0 {
        return 0;
    }
    let lw = sanitize_f64(layer_size[0], 0.0);
    let lh = sanitize_f64(layer_size[1], 0.0);
    if lw <= 0.0 || lh <= 0.0 {
        return 0;
    }

    let (zs0, zs1, as0, as1, _) = compute_ranges(params, 1.0);
    let z_span = zs1 - zs0;
    let a_span = as1 - as0;
    if z_span.abs() <= 1e-6 && a_span.abs() <= 1e-6 {
        return 0;
    }

    let hw = lw * 0.5 * scale;
    let hh = lh * 0.5 * scale;
    let corners = [(-hw, -hh), (hw, -hh), (hw, hh), (-hw, hh)];

    let steps = 64usize;
    let mut max_excess = 0.0_f64;
    for i in 0..=steps {
        let t = (i as f32) / (steps as f32);
        let s = (zs0 + z_span * t) as f64;
        let ang = (as0 + a_span * t) as f64;
        // Gather reads src at center + exp(s) * R(ang) * (out - center),
        // so source corner p maps to output position exp(-s) * R(-ang) * p.
        let inv_z = (-s).exp();
        let (sin_a, cos_a) = (-ang).sin_cos();
        for &(cx, cy) in &corners {
            let ox = (cx * cos_a - cy * sin_a) * inv_z;
            let oy = (cx * sin_a + cy * cos_a) * inv_z;
            let ex = ox.abs() - hw;
            let ey = oy.abs() - hh;
            if ex > max_excess {
                max_excess = ex;
            }
            if ey > max_excess {
                max_excess = ey;
            }
        }
    }

    if max_excess <= 0.0 || !max_excess.is_finite() {
        return 0;
    }
    let cap = (MAX_PADDING_LAYER_PX * scale)
        .ceil()
        .min(MAX_PROTOCOL_PADDING as f64);
    max_excess.ceil().min(cap).max(0.0) as u32
}

#[inline]
fn mirror_index(i: i32, n: i32) -> usize {
    if n <= 1 {
        return 0;
    }
    let period = 2 * n;
    let mut m = i.rem_euclid(period);
    if m >= n {
        m = period - 1 - m;
    }
    m as usize
}

/// Bilinear sample with zero-padded Transparent edges and smooth AA fade.
#[inline]
fn sample_transparent(src: &[f32], w: usize, h: usize, sx: f32, sy: f32) -> [f32; 4] {
    let u = sx - 0.5;
    let v = sy - 0.5;
    let wf = w as f32;
    let hf = h as f32;
    // Reject NaN/Inf and fully outside coordinates in one check.
    if !(u > -1.0 && u < wf && v > -1.0 && v < hf) {
        return [0.0; 4];
    }

    let x0f = u.floor();
    let y0f = v.floor();
    let fx = u - x0f;
    let fy = v - y0f;
    let x0 = x0f as isize;
    let y0 = y0f as isize;
    let wi = w as isize;
    let hi = h as isize;

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    // Fast path for interior 2x2 neighborhood.
    if x0 >= 0 && x0 + 1 < wi && y0 >= 0 && y0 + 1 < hi {
        let row0 = (y0 as usize) * w;
        let row1 = row0 + w;
        let c0 = x0 as usize;
        let i00 = (row0 + c0) * 4;
        let i10 = i00 + 4;
        let i01 = (row1 + c0) * 4;
        let i11 = i01 + 4;
        return [
            src[i00] * w00 + src[i10] * w10 + src[i01] * w01 + src[i11] * w11,
            src[i00 + 1] * w00 + src[i10 + 1] * w10 + src[i01 + 1] * w01 + src[i11 + 1] * w11,
            src[i00 + 2] * w00 + src[i10 + 2] * w10 + src[i01 + 2] * w01 + src[i11 + 2] * w11,
            src[i00 + 3] * w00 + src[i10 + 3] * w10 + src[i01 + 3] * w01 + src[i11 + 3] * w11,
        ];
    }

    let mut acc = [0.0_f32; 4];
    let x_ok0 = x0 >= 0 && x0 < wi;
    let x_ok1 = x0 + 1 >= 0 && x0 + 1 < wi;
    if y0 >= 0 && y0 < hi {
        let row = (y0 as usize) * w;
        if x_ok0 {
            let idx = (row + x0 as usize) * 4;
            acc[0] += src[idx] * w00;
            acc[1] += src[idx + 1] * w00;
            acc[2] += src[idx + 2] * w00;
            acc[3] += src[idx + 3] * w00;
        }
        if x_ok1 {
            let idx = (row + (x0 + 1) as usize) * 4;
            acc[0] += src[idx] * w10;
            acc[1] += src[idx + 1] * w10;
            acc[2] += src[idx + 2] * w10;
            acc[3] += src[idx + 3] * w10;
        }
    }
    if y0 + 1 >= 0 && y0 + 1 < hi {
        let row = ((y0 + 1) as usize) * w;
        if x_ok0 {
            let idx = (row + x0 as usize) * 4;
            acc[0] += src[idx] * w01;
            acc[1] += src[idx + 1] * w01;
            acc[2] += src[idx + 2] * w01;
            acc[3] += src[idx + 3] * w01;
        }
        if x_ok1 {
            let idx = (row + (x0 + 1) as usize) * 4;
            acc[0] += src[idx] * w11;
            acc[1] += src[idx + 1] * w11;
            acc[2] += src[idx + 2] * w11;
            acc[3] += src[idx + 3] * w11;
        }
    }
    acc
}

/// Bilinear sample clamping coordinates to buffer edges.
#[inline]
fn sample_clamp(src: &[f32], w: usize, h: usize, sx: f32, sy: f32) -> [f32; 4] {
    let max_x = (w - 1) as f32;
    let max_y = (h - 1) as f32;
    let u = if sx.is_finite() {
        (sx - 0.5).clamp(0.0, max_x)
    } else {
        0.0
    };
    let v = if sy.is_finite() {
        (sy - 0.5).clamp(0.0, max_y)
    } else {
        0.0
    };

    let x0 = u.floor() as usize;
    let y0 = v.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = u - x0 as f32;
    let fy = v - y0 as f32;

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let row0 = y0 * w;
    let row1 = y1 * w;
    let i00 = (row0 + x0) * 4;
    let i10 = (row0 + x1) * 4;
    let i01 = (row1 + x0) * 4;
    let i11 = (row1 + x1) * 4;

    [
        src[i00] * w00 + src[i10] * w10 + src[i01] * w01 + src[i11] * w11,
        src[i00 + 1] * w00 + src[i10 + 1] * w10 + src[i01 + 1] * w01 + src[i11 + 1] * w11,
        src[i00 + 2] * w00 + src[i10 + 2] * w10 + src[i01 + 2] * w01 + src[i11 + 2] * w11,
        src[i00 + 3] * w00 + src[i10 + 3] * w10 + src[i01 + 3] * w01 + src[i11 + 3] * w11,
    ]
}

/// Bilinear sample with seamless half-pixel symmetric mirroring.
#[inline]
fn sample_mirror(src: &[f32], w: usize, h: usize, sx: f32, sy: f32) -> [f32; 4] {
    let wi = w as i32;
    let hi = h as i32;
    let period_x = (2 * w) as f32;
    let period_y = (2 * h) as f32;
    let u = if sx.is_finite() {
        (sx - 0.5).rem_euclid(period_x)
    } else {
        0.0
    };
    let v = if sy.is_finite() {
        (sy - 0.5).rem_euclid(period_y)
    } else {
        0.0
    };

    let x0f = u.floor();
    let y0f = v.floor();
    let fx = u - x0f;
    let fy = v - y0f;
    let x0i = x0f as i32;
    let y0i = y0f as i32;

    let x0 = mirror_index(x0i, wi);
    let x1 = mirror_index(x0i + 1, wi);
    let y0 = mirror_index(y0i, hi);
    let y1 = mirror_index(y0i + 1, hi);

    let w00 = (1.0 - fx) * (1.0 - fy);
    let w10 = fx * (1.0 - fy);
    let w01 = (1.0 - fx) * fy;
    let w11 = fx * fy;

    let row0 = y0 * w;
    let row1 = y1 * w;
    let i00 = (row0 + x0) * 4;
    let i10 = (row0 + x1) * 4;
    let i01 = (row1 + x0) * 4;
    let i11 = (row1 + x1) * 4;

    [
        src[i00] * w00 + src[i10] * w10 + src[i01] * w01 + src[i11] * w11,
        src[i00 + 1] * w00 + src[i10 + 1] * w10 + src[i01 + 1] * w01 + src[i11 + 1] * w11,
        src[i00 + 2] * w00 + src[i10 + 2] * w10 + src[i01 + 2] * w01 + src[i11 + 2] * w11,
        src[i00 + 3] * w00 + src[i10 + 3] * w10 + src[i01 + 3] * w01 + src[i11 + 3] * w11,
    ]
}

const WRAP_TRANSPARENT: u8 = 0;
const WRAP_CLAMP: u8 = 1;
const WRAP_MIRROR: u8 = 2;

const MODE_ZOOM: u8 = 0;
const MODE_SPIN: u8 = 1;
const MODE_COMBINED: u8 = 2;

#[inline(always)]
fn sample_wrapped<const WRAP: u8>(src: &[f32], w: usize, h: usize, sx: f32, sy: f32) -> [f32; 4] {
    match WRAP {
        WRAP_TRANSPARENT => sample_transparent(src, w, h, sx, sy),
        WRAP_CLAMP => sample_clamp(src, w, h, sx, sy),
        _ => sample_mirror(src, w, h, sx, sy),
    }
}

#[inline]
fn falloff_weight(t: f32, t_anchor: f32, inv_denom: f32, falloff_norm: f32) -> f32 {
    if falloff_norm == 0.0 {
        return 1.0;
    }
    let d = ((t - t_anchor).abs() * inv_denom).clamp(0.0, 1.0);
    if falloff_norm > 0.0 {
        // Smooth quadratic falloff peaked at the anchor tap; never hits zero abruptly.
        (1.0 - falloff_norm * d * d * 0.90).max(0.05)
    } else {
        // Emphasize trailing streak ends when negative.
        let f = -falloff_norm;
        (1.0 - f * 0.85) + f * 0.85 * d
    }
}

#[allow(clippy::too_many_arguments)]
fn render_band<const WRAP: u8, const MODE: u8>(
    src: &[f32],
    dst: &mut [f32],
    w: usize,
    h: usize,
    y_start: usize,
    cx: f32,
    cy: f32,
    origin_x: i32,
    origin_y: i32,
    params: &Params,
    samples: usize,
    jitter_frac: f32,
    r_prot: f32,
    inv_feather: f32,
    falloff_norm: f32,
    mix: f32,
) {
    let inv_n = 1.0 / samples as f32;
    let inv_mix = 1.0 - mix;
    let use_falloff = falloff_norm.abs() > 1e-5;
    let preserve_alpha = params.preserve_alpha;
    let rows = dst.len() / (w * 4);
    let r_prot_sq = r_prot * r_prot;
    let has_protect = r_prot > 0.0;

    for ry in 0..rows {
        let y = y_start + ry;
        let py = y as f32 + 0.5;
        let dy = py - cy;
        let dy_sq = dy * dy;
        let ly = y as i32 - origin_y;
        let row_out = &mut dst[ry * w * 4..(ry + 1) * w * 4];
        let row_base = y * w * 4;

        for x in 0..w {
            let px = x as f32 + 0.5;
            let dx = px - cx;
            let oi = x * 4;
            let si = row_base + oi;
            let orig = [src[si], src[si + 1], src[si + 2], src[si + 3]];

            // Center protection check (bit-exact crisp inside r_prot).
            let factor = if has_protect {
                let d_sq = dx * dx + dy_sq;
                if d_sq <= r_prot_sq {
                    row_out[oi..oi + 4].copy_from_slice(&orig);
                    continue;
                }
                let d = d_sq.sqrt();
                let u = ((d - r_prot) * inv_feather).clamp(0.0, 1.0);
                u * u * (3.0 - 2.0 * u)
            } else {
                1.0
            };

            let (zs0, zs1, as0, as1, t_anchor) = compute_ranges(params, factor);
            let z_span = zs1 - zs0;
            let a_span = as1 - as0;

            if (dx * dx + dy_sq) < 1e-6 || (z_span.abs() <= 1e-6 && a_span.abs() <= 1e-6) {
                row_out[oi..oi + 4].copy_from_slice(&orig);
                continue;
            }

            let lx = x as i32 - origin_x;
            let j = if jitter_frac > 0.0 {
                (ign(lx, ly) - 0.5) * jitter_frac
            } else {
                0.0
            };
            let t0 = (0.5 + j) * inv_n;

            let mut acc_r = 0.0_f32;
            let mut acc_g = 0.0_f32;
            let mut acc_b = 0.0_f32;
            let mut acc_a = 0.0_f32;
            let mut acc_w = 0.0_f32;

            let inv_denom = 1.0 / t_anchor.max(1.0 - t_anchor).max(1e-6);

            match MODE {
                MODE_ZOOM => {
                    let s0 = zs0 + z_span * t0;
                    let ds = z_span * inv_n;
                    let z0 = s0.exp();
                    let step_z = ds.exp();
                    let mut vx = dx * z0;
                    let mut vy = dy * z0;

                    if use_falloff {
                        let mut t = t0;
                        for _ in 0..samples {
                            let s = sample_wrapped::<WRAP>(src, w, h, cx + vx, cy + vy);
                            let wt = falloff_weight(t, t_anchor, inv_denom, falloff_norm);
                            acc_r += s[0] * wt;
                            acc_g += s[1] * wt;
                            acc_b += s[2] * wt;
                            acc_a += s[3] * wt;
                            acc_w += wt;
                            vx *= step_z;
                            vy *= step_z;
                            t += inv_n;
                        }
                    } else {
                        for _ in 0..samples {
                            let s = sample_wrapped::<WRAP>(src, w, h, cx + vx, cy + vy);
                            acc_r += s[0];
                            acc_g += s[1];
                            acc_b += s[2];
                            acc_a += s[3];
                            vx *= step_z;
                            vy *= step_z;
                        }
                        acc_w = samples as f32;
                    }
                }
                MODE_SPIN => {
                    let a0 = as0 + a_span * t0;
                    let da = a_span * inv_n;
                    let (sin0, cos0) = a0.sin_cos();
                    let (sin_d, cos_d) = da.sin_cos();
                    let mut vx = dx * cos0 - dy * sin0;
                    let mut vy = dx * sin0 + dy * cos0;

                    if use_falloff {
                        let mut t = t0;
                        for _ in 0..samples {
                            let s = sample_wrapped::<WRAP>(src, w, h, cx + vx, cy + vy);
                            let wt = falloff_weight(t, t_anchor, inv_denom, falloff_norm);
                            acc_r += s[0] * wt;
                            acc_g += s[1] * wt;
                            acc_b += s[2] * wt;
                            acc_a += s[3] * wt;
                            acc_w += wt;
                            let nvx = vx * cos_d - vy * sin_d;
                            let nvy = vx * sin_d + vy * cos_d;
                            vx = nvx;
                            vy = nvy;
                            t += inv_n;
                        }
                    } else {
                        for _ in 0..samples {
                            let s = sample_wrapped::<WRAP>(src, w, h, cx + vx, cy + vy);
                            acc_r += s[0];
                            acc_g += s[1];
                            acc_b += s[2];
                            acc_a += s[3];
                            let nvx = vx * cos_d - vy * sin_d;
                            let nvy = vx * sin_d + vy * cos_d;
                            vx = nvx;
                            vy = nvy;
                        }
                        acc_w = samples as f32;
                    }
                }
                _ => {
                    let s0 = zs0 + z_span * t0;
                    let ds = z_span * inv_n;
                    let a0 = as0 + a_span * t0;
                    let da = a_span * inv_n;
                    let z0 = s0.exp();
                    let (sin0, cos0) = a0.sin_cos();
                    let step_z = ds.exp();
                    let (sin_d, cos_d) = da.sin_cos();
                    let step_re = step_z * cos_d;
                    let step_im = step_z * sin_d;
                    let mut vx = (dx * cos0 - dy * sin0) * z0;
                    let mut vy = (dx * sin0 + dy * cos0) * z0;

                    if use_falloff {
                        let mut t = t0;
                        for _ in 0..samples {
                            let s = sample_wrapped::<WRAP>(src, w, h, cx + vx, cy + vy);
                            let wt = falloff_weight(t, t_anchor, inv_denom, falloff_norm);
                            acc_r += s[0] * wt;
                            acc_g += s[1] * wt;
                            acc_b += s[2] * wt;
                            acc_a += s[3] * wt;
                            acc_w += wt;
                            let nvx = vx * step_re - vy * step_im;
                            let nvy = vx * step_im + vy * step_re;
                            vx = nvx;
                            vy = nvy;
                            t += inv_n;
                        }
                    } else {
                        for _ in 0..samples {
                            let s = sample_wrapped::<WRAP>(src, w, h, cx + vx, cy + vy);
                            acc_r += s[0];
                            acc_g += s[1];
                            acc_b += s[2];
                            acc_a += s[3];
                            let nvx = vx * step_re - vy * step_im;
                            let nvy = vx * step_im + vy * step_re;
                            vx = nvx;
                            vy = nvy;
                        }
                        acc_w = samples as f32;
                    }
                }
            }

            let inv_w = if acc_w > 1e-6 { 1.0 / acc_w } else { 0.0 };
            let (br, bg, bb, ba) = if preserve_alpha {
                let oa = orig[3];
                if oa <= 1e-6 {
                    (0.0, 0.0, 0.0, 0.0)
                } else if acc_a > 1e-6 {
                    let scale_a = oa / acc_a;
                    (acc_r * scale_a, acc_g * scale_a, acc_b * scale_a, oa)
                } else {
                    (orig[0], orig[1], orig[2], oa)
                }
            } else {
                (acc_r * inv_w, acc_g * inv_w, acc_b * inv_w, acc_a * inv_w)
            };

            let (orr, og, ob, oa) = if mix >= 1.0 - 1e-6 {
                (br, bg, bb, ba)
            } else {
                (
                    orig[0] * inv_mix + br * mix,
                    orig[1] * inv_mix + bg * mix,
                    orig[2] * inv_mix + bb * mix,
                    orig[3] * inv_mix + ba * mix,
                )
            };

            row_out[oi] = sanitize(orr);
            row_out[oi + 1] = sanitize(og);
            row_out[oi + 2] = sanitize(ob);
            row_out[oi + 3] = sanitize(oa);
        }
    }
}

/// Dispatch const-specialized band renderer across multiple threads.
#[allow(clippy::too_many_arguments)]
fn dispatch_bands<const WRAP: u8, const MODE: u8>(
    src: &[f32],
    pixels: &mut [f32],
    w: usize,
    h: usize,
    cx: f32,
    cy: f32,
    origin_x: i32,
    origin_y: i32,
    params: &Params,
    samples: usize,
    jitter_frac: f32,
    r_prot: f32,
    inv_feather: f32,
    falloff_norm: f32,
    mix: f32,
) {
    let total_px = w * h;
    let n_threads = if total_px < 32_768 {
        1
    } else {
        thread::available_parallelism()
            .map(|n| n.get().clamp(1, 16))
            .unwrap_or(1)
            .min(h)
    };

    if n_threads <= 1 {
        render_band::<WRAP, MODE>(
            src,
            pixels,
            w,
            h,
            0,
            cx,
            cy,
            origin_x,
            origin_y,
            params,
            samples,
            jitter_frac,
            r_prot,
            inv_feather,
            falloff_norm,
            mix,
        );
        return;
    }

    let rows_per_chunk = ((h + n_threads * 4 - 1) / (n_threads * 4)).max(4);
    let stride = w * 4;
    let chunk_slices: Vec<(usize, std::sync::Mutex<Option<&mut [f32]>>)> = pixels
        .chunks_mut(rows_per_chunk * stride)
        .enumerate()
        .map(|(idx, slice)| (idx * rows_per_chunk, std::sync::Mutex::new(Some(slice))))
        .collect();
    let num_chunks = chunk_slices.len();
    let cursor = AtomicUsize::new(0);

    thread::scope(|scope| {
        for _ in 0..n_threads {
            scope.spawn(|| loop {
                let ci = cursor.fetch_add(1, Ordering::Relaxed);
                if ci >= num_chunks {
                    break;
                }
                let y_start = chunk_slices[ci].0;
                let maybe_slice = chunk_slices[ci].1.lock().ok().and_then(|mut g| g.take());
                if let Some(dst) = maybe_slice {
                    render_band::<WRAP, MODE>(
                        src,
                        dst,
                        w,
                        h,
                        y_start,
                        cx,
                        cy,
                        origin_x,
                        origin_y,
                        params,
                        samples,
                        jitter_frac,
                        r_prot,
                        inv_feather,
                        falloff_norm,
                        mix,
                    );
                }
            });
        }
    });
}

/// Render `mos.radialblur` in place on premultiplied RGBA `f32` pixels.
pub fn render(
    pixels: &mut [f32],
    width: usize,
    height: usize,
    origin: [f64; 2],
    _layer_size: [f64; 2],
    scale: f64,
    params: &Params,
) -> Result<(), String> {
    let expected = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "frame dimensions overflow".to_string())?;
    if pixels.len() < expected {
        return Err(format!(
            "pixel buffer too small: got {}, need {expected}",
            pixels.len()
        ));
    }
    if width == 0 || height == 0 {
        return Ok(());
    }

    let mix = (sanitize(params.mix) * 0.01).clamp(0.0, 1.0);
    if mix <= 0.0 {
        // Bit-exact identity when mix == 0.
        return Ok(());
    }

    let (zs0, zs1, as0, as1, _) = compute_ranges(params, 1.0);
    let active = (zs1 - zs0).abs() > 1e-6 || (as1 - as0).abs() > 1e-6;
    if !active {
        // Zero blur strength: sanitize any NaN/Inf and preserve finite pixels bit-for-bit.
        for v in &mut pixels[..expected] {
            if !v.is_finite() {
                *v = 0.0;
            }
        }
        return Ok(());
    }

    let safe_scale = {
        let s = sanitize_f64(scale, 1.0);
        if s > 0.0 {
            s
        } else {
            1.0
        }
    };

    let cx = if params.center[0].is_finite() {
        params.center[0]
    } else {
        width as f32 * 0.5
    };
    let cy = if params.center[1].is_finite() {
        params.center[1]
    } else {
        height as f32 * 0.5
    };
    let origin_x = sanitize_f64(origin[0], 0.0).round() as i32;
    let origin_y = sanitize_f64(origin[1], 0.0).round() as i32;

    let samples = params.samples.clamp(1, 256);
    let jitter_frac = (sanitize(params.jitter) * 0.01).clamp(0.0, 1.0);
    let r_prot = (sanitize(params.center_protect).max(0.0) as f64 * safe_scale) as f32;
    let feather_pct = (sanitize(params.center_feather) * 0.01).clamp(0.0, 1.0);
    let feather_px = (r_prot * feather_pct).max(1.0);
    let inv_feather = 1.0 / feather_px;
    let falloff_norm = (sanitize(params.falloff) * 0.01).clamp(-1.0, 1.0);

    // Snapshot and sanitize source buffer once so NaN/Inf can never spread through taps.
    let mut src = Vec::with_capacity(expected);
    src.extend(pixels[..expected].iter().map(|&v| sanitize(v)));

    let dst = &mut pixels[..expected];

    match (params.wrap_mode, params.mode) {
        (WrapMode::Transparent, BlurMode::Zoom) => dispatch_bands::<WRAP_TRANSPARENT, MODE_ZOOM>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Transparent, BlurMode::Spin) => dispatch_bands::<WRAP_TRANSPARENT, MODE_SPIN>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Transparent, BlurMode::Combined) => {
            dispatch_bands::<WRAP_TRANSPARENT, MODE_COMBINED>(
                &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples,
                jitter_frac, r_prot, inv_feather, falloff_norm, mix,
            )
        }
        (WrapMode::Clamp, BlurMode::Zoom) => dispatch_bands::<WRAP_CLAMP, MODE_ZOOM>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Clamp, BlurMode::Spin) => dispatch_bands::<WRAP_CLAMP, MODE_SPIN>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Clamp, BlurMode::Combined) => dispatch_bands::<WRAP_CLAMP, MODE_COMBINED>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Mirror, BlurMode::Zoom) => dispatch_bands::<WRAP_MIRROR, MODE_ZOOM>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Mirror, BlurMode::Spin) => dispatch_bands::<WRAP_MIRROR, MODE_SPIN>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
        (WrapMode::Mirror, BlurMode::Combined) => dispatch_bands::<WRAP_MIRROR, MODE_COMBINED>(
            &src, dst, width, height, cx, cy, origin_x, origin_y, params, samples, jitter_frac,
            r_prot, inv_feather, falloff_norm, mix,
        ),
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_spot(w: usize, h: usize, cx: f32, cy: f32, r: f32, color: [f32; 4]) -> Vec<f32> {
        let mut buf = vec![0.0_f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                if dx * dx + dy * dy <= r * r {
                    let i = (y * w + x) * 4;
                    buf[i] = color[0] * color[3];
                    buf[i + 1] = color[1] * color[3];
                    buf[i + 2] = color[2] * color[3];
                    buf[i + 3] = color[3];
                }
            }
        }
        buf
    }

    fn make_checker(w: usize, h: usize, tile: usize) -> Vec<f32> {
        let mut buf = vec![0.0_f32; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let bright = ((x / tile) + (y / tile)) % 2 == 0;
                let v = if bright { 0.9 } else { 0.1 };
                let i = (y * w + x) * 4;
                buf[i] = v;
                buf[i + 1] = v * 0.8;
                buf[i + 2] = v * 0.5;
                buf[i + 3] = 1.0;
            }
        }
        buf
    }

    fn diff_sum(a: &[f32], b: &[f32]) -> f64 {
        a.iter()
            .zip(b.iter())
            .map(|(x, y)| (*x as f64 - *y as f64).abs())
            .sum()
    }

    #[test]
    fn mix_zero_is_bit_exact_identity() {
        let w = 64;
        let h = 64;
        let orig = make_checker(w, h, 8);
        let mut buf = orig.clone();
        let params = Params {
            mode: BlurMode::Combined,
            center: [32.0, 32.0],
            amount: 60.0,
            spin_angle: 45.0,
            mix: 0.0,
            ..Params::default()
        };
        render(&mut buf, w, h, [0.0, 0.0], [64.0, 64.0], 1.0, &params).unwrap();
        for (a, b) in buf.iter().zip(orig.iter()) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
    }

    #[test]
    fn zero_strength_is_identity_and_sanitizes() {
        let w = 32;
        let h = 32;
        let mut buf = make_checker(w, h, 4);
        buf[0] = f32::NAN;
        buf[1] = f32::INFINITY;
        let params = Params {
            mode: BlurMode::Zoom,
            center: [16.0, 16.0],
            amount: 0.0,
            ..Params::default()
        };
        render(&mut buf, w, h, [0.0, 0.0], [32.0, 32.0], 1.0, &params).unwrap();
        assert_eq!(buf[0], 0.0);
        assert_eq!(buf[1], 0.0);
        assert!(buf.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn solid_hdr_color_is_constant_under_clamp_and_mirror() {
        let w = 64;
        let h = 48;
        let hdr = [2.5_f32, 0.75, 1.8, 0.8];
        let mut orig = vec![0.0_f32; w * h * 4];
        for px in orig.chunks_exact_mut(4) {
            px[0] = hdr[0] * hdr[3];
            px[1] = hdr[1] * hdr[3];
            px[2] = hdr[2] * hdr[3];
            px[3] = hdr[3];
        }
        for wrap in [WrapMode::Clamp, WrapMode::Mirror] {
            for mode in [BlurMode::Zoom, BlurMode::Spin, BlurMode::Combined] {
                let mut buf = orig.clone();
                let params = Params {
                    mode,
                    center: [32.0, 24.0],
                    amount: 55.0,
                    spin_angle: 60.0,
                    samples: 24,
                    wrap_mode: wrap,
                    falloff: 40.0,
                    ..Params::default()
                };
                render(&mut buf, w, h, [0.0, 0.0], [64.0, 48.0], 1.0, &params).unwrap();
                for (a, b) in buf.iter().zip(orig.iter()) {
                    assert!(
                        (a - b).abs() < 1e-4,
                        "wrap={wrap:?} mode={mode:?}: {a} vs {b}"
                    );
                }
            }
        }
    }

    #[test]
    fn zoom_out_radiates_outward_and_in_pulls_inward() {
        let w = 128;
        let h = 128;
        let orig = make_spot(w, h, 96.0, 64.0, 8.0, [1.0, 0.8, 0.4, 1.0]);

        let mut out_buf = orig.clone();
        let out_params = Params {
            mode: BlurMode::Zoom,
            center: [64.0, 64.0],
            amount: 50.0,
            zoom_direction: ZoomDirection::Out,
            samples: 48,
            ..Params::default()
        };
        render(&mut out_buf, w, h, [0.0, 0.0], [128.0, 128.0], 1.0, &out_params).unwrap();
        // Pixel outward from spot (x=110, y=64) should light up with alpha > 0.
        let far_out_alpha = out_buf[(64 * w + 110) * 4 + 3];
        let inward_alpha_out = out_buf[(64 * w + 82) * 4 + 3];
        assert!(far_out_alpha > 0.05, "expected outward streak, got {far_out_alpha}");
        assert!(inward_alpha_out < 1e-4, "expected no inward leak for Out, got {inward_alpha_out}");

        let mut in_buf = orig.clone();
        let in_params = Params {
            zoom_direction: ZoomDirection::In,
            ..out_params
        };
        render(&mut in_buf, w, h, [0.0, 0.0], [128.0, 128.0], 1.0, &in_params).unwrap();
        let far_out_alpha_in = in_buf[(64 * w + 110) * 4 + 3];
        let inward_alpha_in = in_buf[(64 * w + 82) * 4 + 3];
        assert!(inward_alpha_in > 0.05, "expected inward streak, got {inward_alpha_in}");
        assert!(far_out_alpha_in < 1e-4, "expected no outward leak for In, got {far_out_alpha_in}");

        // Negative amount flips Out <-> In.
        let mut neg_out = orig.clone();
        let neg_params = Params {
            amount: -50.0,
            zoom_direction: ZoomDirection::Out,
            ..out_params
        };
        render(&mut neg_out, w, h, [0.0, 0.0], [128.0, 128.0], 1.0, &neg_params).unwrap();
        assert!(diff_sum(&neg_out, &in_buf) < 1e-3);
    }

    #[test]
    fn spin_directions_trail_opposite_sides() {
        let w = 128;
        let h = 128;
        // Spot on the right (+X) at (100, 64).
        let orig = make_spot(w, h, 100.0, 64.0, 6.0, [0.4, 0.9, 1.0, 1.0]);

        let mut cw = orig.clone();
        let p_cw = Params {
            mode: BlurMode::Spin,
            center: [64.0, 64.0],
            spin_angle: 45.0,
            spin_direction: SpinDirection::Cw,
            samples: 48,
            ..Params::default()
        };
        render(&mut cw, w, h, [0.0, 0.0], [128.0, 128.0], 1.0, &p_cw).unwrap();

        let mut ccw = orig.clone();
        let p_ccw = Params {
            spin_direction: SpinDirection::Ccw,
            ..p_cw
        };
        render(&mut ccw, w, h, [0.0, 0.0], [128.0, 128.0], 1.0, &p_ccw).unwrap();

        // Gathering from negative angle (above +X -> y < 64) puts CW trail below (y > 64)
        // and CCW trail above (y < 64).
        let cw_below = cw[(78 * w + 96) * 4 + 3];
        let cw_above = cw[(50 * w + 96) * 4 + 3];
        let ccw_below = ccw[(78 * w + 96) * 4 + 3];
        let ccw_above = ccw[(50 * w + 96) * 4 + 3];
        assert!(cw_below > 0.05 && cw_above < 1e-4, "CW: below={cw_below}, above={cw_above}");
        assert!(ccw_above > 0.05 && ccw_below < 1e-4, "CCW: below={ccw_below}, above={ccw_above}");
    }

    #[test]
    fn center_protect_keeps_inner_circle_bit_exact_and_scales() {
        let w = 128;
        let h = 128;
        let orig = make_checker(w, h, 4);
        let mut buf = orig.clone();
        let params = Params {
            mode: BlurMode::Combined,
            center: [64.0, 64.0],
            amount: 50.0,
            spin_angle: 35.0,
            center_protect: 40.0, // at scale 0.5 -> 20 buffer px
            center_feather: 50.0,
            samples: 24,
            ..Params::default()
        };
        render(&mut buf, w, h, [0.0, 0.0], [256.0, 256.0], 0.5, &params).unwrap();

        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 + 0.5 - 64.0;
                let dy = y as f32 + 0.5 - 64.0;
                let d = (dx * dx + dy * dy).sqrt();
                let i = (y * w + x) * 4;
                if d <= 20.0 {
                    assert_eq!(&buf[i..i + 4], &orig[i..i + 4], "inner pixel changed at ({x},{y})");
                }
            }
        }
        // Far outer region must be clearly blurred.
        let mut outer_diff = 0.0_f64;
        for y in 0..16 {
            for x in 0..16 {
                let i = (y * w + x) * 4;
                outer_diff += (buf[i] - orig[i]).abs() as f64;
            }
        }
        assert!(outer_diff > 10.0, "expected strong outer blur, diff={outer_diff}");
    }

    #[test]
    fn wrap_modes_produce_distinct_border_results() {
        let w = 64;
        let h = 64;
        let orig = make_checker(w, h, 8);
        let render_with = |wrap_mode| {
            let mut b = orig.clone();
            let p = Params {
                mode: BlurMode::Zoom,
                center: [32.0, 32.0],
                amount: 60.0,
                zoom_direction: ZoomDirection::In,
                wrap_mode,
                samples: 32,
                ..Params::default()
            };
            render(&mut b, w, h, [0.0, 0.0], [64.0, 64.0], 1.0, &p).unwrap();
            b
        };
        let t = render_with(WrapMode::Transparent);
        let c = render_with(WrapMode::Clamp);
        let m = render_with(WrapMode::Mirror);
        assert!(diff_sum(&t, &c) > 50.0);
        assert!(diff_sum(&c, &m) > 10.0);
        assert!(diff_sum(&t, &m) > 50.0);
        // Transparent pulls outside alpha=0 inward at border; Clamp/Mirror keep alpha=1.
        assert!(t[3] < 0.9);
        assert!((c[3] - 1.0).abs() < 1e-4);
        assert!((m[3] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn preserve_alpha_keeps_exact_original_silhouette() {
        let w = 96;
        let h = 96;
        let mut orig = vec![0.0_f32; w * h * 4];
        for y in 20..76 {
            for x in 20..76 {
                let i = (y * w + x) * 4;
                let v = if x < 48 { 1.0 } else { 0.2 };
                orig[i] = v;
                orig[i + 1] = 0.5;
                orig[i + 2] = 1.0 - v;
                orig[i + 3] = 0.8;
            }
        }
        let mut buf = orig.clone();
        let params = Params {
            mode: BlurMode::Spin,
            center: [48.0, 48.0],
            spin_angle: 40.0,
            samples: 32,
            preserve_alpha: true,
            ..Params::default()
        };
        render(&mut buf, w, h, [0.0, 0.0], [96.0, 96.0], 1.0, &params).unwrap();
        for p in 0..w * h {
            assert_eq!(buf[p * 4 + 3], orig[p * 4 + 3]);
        }
        assert!(diff_sum(&buf, &orig) > 10.0);
    }

    #[test]
    fn jitter_is_deterministic_and_nan_inf_safe() {
        let w = 96;
        let h = 96;
        let mut dirty = make_checker(w, h, 8);
        dirty[10 * 4] = f32::NAN;
        dirty[11 * 4 + 1] = f32::INFINITY;
        dirty[12 * 4 + 2] = f32::NEG_INFINITY;
        dirty[13 * 4 + 3] = f32::NAN;

        let p = Params {
            mode: BlurMode::Combined,
            center: [48.0, 48.0],
            amount: 35.0,
            spin_angle: 25.0,
            samples: 12,
            jitter: 100.0,
            ..Params::default()
        };
        let mut a = dirty.clone();
        let mut b = dirty.clone();
        render(&mut a, w, h, [8.0, 8.0], [80.0, 80.0], 1.0, &p).unwrap();
        render(&mut b, w, h, [8.0, 8.0], [80.0, 80.0], 1.0, &p).unwrap();
        assert!(a.iter().all(|v| v.is_finite()));
        assert_eq!(a, b);
    }

    #[test]
    fn padding_geometry_and_caps() {
        let ls = [1920.0, 1080.0];
        let p_zoom_centered = Params {
            mode: BlurMode::Zoom,
            amount: 25.0,
            zoom_direction: ZoomDirection::Centered,
            ..Params::default()
        };
        let pad_full = padding(&p_zoom_centered, ls, 1.0);
        let pad_half = padding(&p_zoom_centered, ls, 0.5);
        assert!(pad_full > 80 && pad_full < 140, "unexpected pad_full={pad_full}");
        assert!(
            ((pad_half as f64) - (pad_full as f64 * 0.5)).abs() <= 2.0,
            "pad_half={pad_half} vs pad_full={pad_full}"
        );

        let p_in = Params {
            zoom_direction: ZoomDirection::In,
            ..p_zoom_centered
        };
        assert_eq!(padding(&p_in, ls, 1.0), 0);

        let p_clamp = Params {
            wrap_mode: WrapMode::Clamp,
            ..p_zoom_centered
        };
        assert_eq!(padding(&p_clamp, ls, 1.0), 0);

        let p_disabled = Params {
            expand_bounds: false,
            ..p_zoom_centered
        };
        assert_eq!(padding(&p_disabled, ls, 1.0), 0);

        let p_extreme = Params {
            mode: BlurMode::Combined,
            amount: 100.0,
            zoom_direction: ZoomDirection::Out,
            spin_angle: 180.0,
            ..Params::default()
        };
        let pad_ext = padding(&p_extreme, ls, 1.0);
        assert!(pad_ext > 0 && pad_ext <= 512, "pad_ext={pad_ext}");
        assert!(padding(&p_extreme, [8000.0, 8000.0], 10.0) <= MAX_PROTOCOL_PADDING);
    }

    #[test]
    fn mirror_index_is_symmetric() {
        assert_eq!(mirror_index(-1, 4), 0);
        assert_eq!(mirror_index(-2, 4), 1);
        assert_eq!(mirror_index(-4, 4), 3);
        assert_eq!(mirror_index(0, 4), 0);
        assert_eq!(mirror_index(3, 4), 3);
        assert_eq!(mirror_index(4, 4), 3);
        assert_eq!(mirror_index(5, 4), 2);
        assert_eq!(mirror_index(7, 4), 0);
        assert_eq!(mirror_index(8, 4), 0);
    }
}
