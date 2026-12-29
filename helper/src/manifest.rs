// SPDX-License-Identifier: Apache-2.0
// Copyright (C) 2026 MOSSLS

//! EffectCraft API 2 manifest and flat-parameter decoder for `mos.radialblur`.

use crate::engine::{self, BlurMode, Params, SpinDirection, WrapMode, ZoomDirection};
use serde_json::{json, Value};

pub const EFFECT_ID: &str = "mos.radialblur";

// Flat parameter indices (16 f64 values total across 15 parameters).
pub const I_MODE: usize = 0;
pub const I_CENTER_X: usize = 1;
pub const I_CENTER_Y: usize = 2;
pub const I_AMOUNT: usize = 3;
pub const I_ZOOM_DIRECTION: usize = 4;
pub const I_SPIN_ANGLE: usize = 5;
pub const I_SPIN_DIRECTION: usize = 6;
pub const I_SAMPLES: usize = 7;
pub const I_JITTER: usize = 8;
pub const I_CENTER_PROTECT: usize = 9;
pub const I_CENTER_FEATHER: usize = 10;
pub const I_WRAP_MODE: usize = 11;
pub const I_FALLOFF: usize = 12;
pub const I_EXPAND_BOUNDS: usize = 13;
pub const I_PRESERVE_ALPHA: usize = 14;
pub const I_MIX: usize = 15;
#[allow(dead_code)]
pub const FLAT_LEN: usize = 16;

pub fn manifest() -> Value {
    json!({
        "api": 2,
        "id": EFFECT_ID,
        "name": "mos_径向模糊",
        "category": "MOS 模糊",
        "version": "1.0.0",
        "author": "MOSSLS",
        "description": "高速径向模糊效果：支持缩放、旋转与螺旋混合三种模式，内置交错梯度噪声抖动消除低采样色带，支持中心保护半径、边缘环绕模式与自动画布扩展（预乘 RGBA / HDR 无损）。",
        "params": [
            {
                "id": "mode",
                "name": "模糊模式",
                "type": "popup",
                "options": ["缩放", "旋转", "混合"],
                "default": 0,
                "group": "基础"
            },
            {
                "id": "center",
                "name": "中心点",
                "type": "point",
                "default": [0.5, 0.5],
                "group": "基础"
            },
            {
                "id": "amount",
                "name": "缩放强度 %",
                "type": "slider",
                "default": 25.0,
                "min": -100.0,
                "max": 100.0,
                "sliderMin": -100.0,
                "sliderMax": 100.0,
                "decimals": 1,
                "group": "缩放"
            },
            {
                "id": "zoom_direction",
                "name": "缩放方向",
                "type": "popup",
                "options": ["居中双向", "向内收缩", "向外放射"],
                "default": 0,
                "group": "缩放"
            },
            {
                "id": "spin_angle",
                "name": "旋转角度 (°)",
                "type": "slider",
                "default": 15.0,
                "min": 0.0,
                "max": 180.0,
                "sliderMin": 0.0,
                "sliderMax": 90.0,
                "decimals": 1,
                "group": "旋转"
            },
            {
                "id": "spin_direction",
                "name": "旋转方向",
                "type": "popup",
                "options": ["居中双向", "顺时针", "逆时针"],
                "default": 0,
                "group": "旋转"
            },
            {
                "id": "samples",
                "name": "采样数",
                "type": "slider",
                "default": 32,
                "min": 8,
                "max": 128,
                "sliderMin": 8,
                "sliderMax": 64,
                "integer": true,
                "decimals": 0,
                "group": "质量与边缘"
            },
            {
                "id": "jitter",
                "name": "抖动去色带 %",
                "type": "slider",
                "default": 100.0,
                "min": 0.0,
                "max": 100.0,
                "sliderMin": 0.0,
                "sliderMax": 100.0,
                "decimals": 0,
                "group": "质量与边缘"
            },
            {
                "id": "center_protect",
                "name": "中心保护半径 px",
                "type": "slider",
                "default": 0.0,
                "min": 0.0,
                "max": 1000.0,
                "sliderMin": 0.0,
                "sliderMax": 300.0,
                "decimals": 1,
                "group": "质量与边缘"
            },
            {
                "id": "center_feather",
                "name": "保护过渡 %",
                "type": "slider",
                "default": 50.0,
                "min": 0.0,
                "max": 100.0,
                "sliderMin": 0.0,
                "sliderMax": 100.0,
                "decimals": 1,
                "group": "质量与边缘"
            },
            {
                "id": "wrap_mode",
                "name": "边缘模式",
                "type": "popup",
                "options": ["透明 (Transparent)", "边缘延展 (Clamp)", "镜像 (Mirror)"],
                "default": 0,
                "group": "质量与边缘"
            },
            {
                "id": "falloff",
                "name": "权重衰减 %",
                "type": "slider",
                "default": 0.0,
                "min": -100.0,
                "max": 100.0,
                "sliderMin": -100.0,
                "sliderMax": 100.0,
                "decimals": 1,
                "group": "质量与边缘"
            },
            {
                "id": "expand_bounds",
                "name": "扩展画布边界",
                "type": "checkbox",
                "default": true,
                "group": "输出"
            },
            {
                "id": "preserve_alpha",
                "name": "保留原始 Alpha",
                "type": "checkbox",
                "default": false,
                "group": "输出"
            },
            {
                "id": "mix",
                "name": "混合 %",
                "type": "slider",
                "default": 100.0,
                "min": 0.0,
                "max": 100.0,
                "sliderMin": 0.0,
                "sliderMax": 100.0,
                "decimals": 1,
                "group": "输出"
            }
        ]
    })
}

#[inline]
fn get_f(flat: &[f64], idx: usize, default: f64) -> f64 {
    match flat.get(idx).copied() {
        Some(v) if v.is_finite() => v,
        _ => default,
    }
}

#[inline]
fn parse_mode(v: f64) -> BlurMode {
    match v.round() as i32 {
        1 => BlurMode::Spin,
        2 => BlurMode::Combined,
        _ => BlurMode::Zoom,
    }
}

#[inline]
fn parse_zoom_dir(v: f64) -> ZoomDirection {
    match v.round() as i32 {
        1 => ZoomDirection::In,
        2 => ZoomDirection::Out,
        _ => ZoomDirection::Centered,
    }
}

#[inline]
fn parse_spin_dir(v: f64) -> SpinDirection {
    match v.round() as i32 {
        1 => SpinDirection::Cw,
        2 => SpinDirection::Ccw,
        _ => SpinDirection::Centered,
    }
}

#[inline]
fn parse_wrap(v: f64) -> WrapMode {
    match v.round() as i32 {
        1 => WrapMode::Clamp,
        2 => WrapMode::Mirror,
        _ => WrapMode::Transparent,
    }
}

pub fn parse_params(
    flat: &[f64],
    _texts: &[String],
    origin: [f64; 2],
    layer_size: [f64; 2],
    scale: f64,
) -> Params {
    let default_cx = origin[0] + layer_size[0] * 0.5 * scale;
    let default_cy = origin[1] + layer_size[1] * 0.5 * scale;

    Params {
        mode: parse_mode(get_f(flat, I_MODE, 0.0)),
        center: [
            get_f(flat, I_CENTER_X, default_cx) as f32,
            get_f(flat, I_CENTER_Y, default_cy) as f32,
        ],
        amount: get_f(flat, I_AMOUNT, 25.0).clamp(-100.0, 100.0) as f32,
        zoom_direction: parse_zoom_dir(get_f(flat, I_ZOOM_DIRECTION, 0.0)),
        spin_angle: get_f(flat, I_SPIN_ANGLE, 15.0).clamp(0.0, 180.0) as f32,
        spin_direction: parse_spin_dir(get_f(flat, I_SPIN_DIRECTION, 0.0)),
        samples: get_f(flat, I_SAMPLES, 32.0).round().clamp(8.0, 128.0) as usize,
        jitter: get_f(flat, I_JITTER, 100.0).clamp(0.0, 100.0) as f32,
        center_protect: get_f(flat, I_CENTER_PROTECT, 0.0).clamp(0.0, 1000.0) as f32,
        center_feather: get_f(flat, I_CENTER_FEATHER, 50.0).clamp(0.0, 100.0) as f32,
        wrap_mode: parse_wrap(get_f(flat, I_WRAP_MODE, 0.0)),
        falloff: get_f(flat, I_FALLOFF, 0.0).clamp(-100.0, 100.0) as f32,
        mix: get_f(flat, I_MIX, 100.0).clamp(0.0, 100.0) as f32,
        expand_bounds: get_f(flat, I_EXPAND_BOUNDS, 1.0) >= 0.5,
        preserve_alpha: get_f(flat, I_PRESERVE_ALPHA, 0.0) >= 0.5,
    }
}

pub fn padding_from_flat(flat: &[f64], layer_size: [f64; 2], scale: f64) -> u32 {
    let params = parse_params(flat, &[], [0.0, 0.0], layer_size, scale);
    engine::padding(&params, layer_size, scale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_flat_slots_match_constants() {
        let m = manifest();
        assert_eq!(m["api"], 2);
        assert_eq!(m["id"], EFFECT_ID);
        let params = m["params"].as_array().unwrap();
        assert_eq!(params.len(), 15);

        let mut slot = 0usize;
        let expected_slots = [
            ("mode", I_MODE, 1),
            ("center", I_CENTER_X, 2),
            ("amount", I_AMOUNT, 1),
            ("zoom_direction", I_ZOOM_DIRECTION, 1),
            ("spin_angle", I_SPIN_ANGLE, 1),
            ("spin_direction", I_SPIN_DIRECTION, 1),
            ("samples", I_SAMPLES, 1),
            ("jitter", I_JITTER, 1),
            ("center_protect", I_CENTER_PROTECT, 1),
            ("center_feather", I_CENTER_FEATHER, 1),
            ("wrap_mode", I_WRAP_MODE, 1),
            ("falloff", I_FALLOFF, 1),
            ("expand_bounds", I_EXPAND_BOUNDS, 1),
            ("preserve_alpha", I_PRESERVE_ALPHA, 1),
            ("mix", I_MIX, 1),
        ];
        for (p, (id, exp_idx, width)) in params.iter().zip(expected_slots.iter()) {
            assert_eq!(p["id"].as_str().unwrap(), *id);
            assert_eq!(slot, *exp_idx, "mismatch for {id}");
            if p["type"] == "slider" {
                let min = p["min"].as_f64().unwrap();
                let max = p["max"].as_f64().unwrap();
                let def = p["default"].as_f64().unwrap();
                assert!(min <= def && def <= max, "bad slider bounds for {id}");
                if let (Some(smin), Some(smax)) = (p.get("sliderMin"), p.get("sliderMax")) {
                    assert!(smin.as_f64().unwrap() <= smax.as_f64().unwrap());
                }
            }
            if p["type"] == "popup" {
                let opts = p["options"].as_array().unwrap();
                let def = p["default"].as_i64().unwrap();
                assert!(def >= 0 && (def as usize) < opts.len());
            }
            slot += width;
        }
        assert_eq!(slot, FLAT_LEN);
    }

    #[test]
    fn parse_params_defaults_and_clamping() {
        let p = parse_params(&[], &[], [10.0, 20.0], [200.0, 100.0], 0.5);
        assert_eq!(p.mode, BlurMode::Zoom);
        assert_eq!(p.center, [60.0, 45.0]);
        assert_eq!(p.samples, 32);
        assert!(p.expand_bounds);
        assert!(!p.preserve_alpha);
    }
}
