# mos_径向模糊 / mos_radialblur

EffectCraft 外部效果辅助程序（`mos.radialblur`，分类 `MOS 模糊 / MOS Blur`）。

- 对应 AE 原插件：BCC+径向模糊 (`BCC_RADIALBLUR`)
- 状态：**v1.0.0 已完成实现与测试验证**
- 许可：Apache-2.0（见 `LICENSE`）

## 功能特性

- **三种模糊模式**：缩放（Zoom）、旋转（Spin）、螺旋混合（Combined）。
- **对数缩放参数化**：`exp(s)` 缩放步进，向内 / 向外互为精确倒数；负值自动反转方向；内循环使用复数乘法递推（零逐采样三角/指数函数）。
- **交错梯度噪声抖动（IGN）**：基于图层空间的确定性蓝噪声分布抖动，低采样数（如 8–16）下亦无明显色带。
- **中心保护半径**：`center_protect * scale` 内逐像素无损保持锐利原图，外缘采用 smoothstep 平滑过渡。
- **边缘环绕模式**：透明（Transparent，带抗锯齿平滑衰减与可选自动画布扩展）、边缘延展（Clamp）、镜像（Mirror，半像素对称无缝反射）。
- **权重衰减与 Alpha 保留**：支持正/负权重衰减分布（严格能量守恒），可选保留原始 Alpha 通道。
- **预乘 RGBA / HDR 安全**：全程 `f32` 预乘 RGBA 运算，保留 HDR `> 1.0` 亮度，自动清洗 `NaN`/`Inf`，`mix = 0` 时逐比特恒等返回。
- **多线程加速**：基于 `std::thread::scope` 按行分块并行渲染。

## 参数概览（15 个参数 / 16 个 flat 槽位）

| 参数 ID | 中文 / 英文 | 类型 | 默认值 | 说明 |
| --- | --- | --- | --- | --- |
| `mode` | 模糊模式 / Blur Mode | popup | 0 (缩放) | 缩放 / 旋转 / 混合 |
| `center` | 中心点 / Center | point | `[0.5, 0.5]` | 模糊中心（渲染期为缓冲像素坐标） |
| `amount` | 缩放强度 % / Zoom Amount % | slider | `25.0` | `-100..100` |
| `zoom_direction` | 缩放方向 / Zoom Direction | popup | 0 (居中双向) | 居中双向 / 向内收缩 / 向外放射 |
| `spin_angle` | 旋转角度 (°) / Spin Angle (°) | slider | `15.0` | `0..180°` |
| `spin_direction` | 旋转方向 / Spin Direction | popup | 0 (居中双向) | 居中双向 / 顺时针 / 逆时针 |
| `samples` | 采样数 / Samples | slider (int) | `32` | `8..128` |
| `jitter` | 抖动去色带 % / Dither Jitter % | slider | `100.0` | `0..100` |
| `center_protect` | 中心保护半径 px / Center Protect px | slider | `0.0` | `0..1000`（按 `scale` 缩放） |
| `center_feather` | 保护过渡 % / Protect Feather % | slider | `50.0` | `0..100` |
| `wrap_mode` | 边缘模式 / Wrap Mode | popup | 0 (Transparent) | Transparent / Clamp / Mirror |
| `falloff` | 权重衰减 % / Falloff % | slider | `0.0` | `-100..100` |
| `mix` | 混合 % / Mix % | slider | `100.0` | `0..100`（0 时比特级恒等） |
| `expand_bounds` | 扩展画布边界 / Expand Bounds | checkbox | `true` | Transparent 模式下自动扩展画布 |
| `preserve_alpha` | 保留原始 Alpha / Preserve Alpha | checkbox | `false` | 保持原 Alpha，仅模糊内部 RGB |

## 目录结构

```text
mos_径向模糊/
  helper/
    Cargo.toml        独立 Rust crate（仅 pinned serde/serde_json/itoa/memchr/zmij）
    Cargo.lock        离线构建锁文件
    src/
      engine.rs       纯 Rust 核心渲染引擎（零 serde_json/std::io/lang 依赖）+ 单元测试
      manifest.rs     API 2 manifest、flat 索引常量与参数解码
      lang.rs         mos-suite.json 与环境变量双语切换
      i18n.json       zh/en 词条
      main.rs         EffectCraft Helper Protocol v1 协议壳
  tools/
    test_helper.py    协议、本地化、算法断言、1080p 测速与 effectcraft-cli 端到端测试
  tests/              测试输出目录（tests/out/ 不入库）
```

## 构建与测试

```bash
cargo test --manifest-path helper/Cargo.toml --offline
cargo build --release --manifest-path helper/Cargo.toml --offline
mkdir -p dist && cp helper/target/release/effectcraft-helper-mos-radialblur dist/effectcraft-helper-mos-radialblur
chmod +x dist/effectcraft-helper-mos-radialblur
python3 tools/test_helper.py dist/effectcraft-helper-mos-radialblur
```

## 许可

Apache-2.0，见 [LICENSE](LICENSE)。
