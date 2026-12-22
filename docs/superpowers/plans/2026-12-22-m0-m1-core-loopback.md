# 远程桌面 M0+M1 实施计划（技术验证 + 核心引擎回环远控）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 验证四项关键技术（str0m H.264、Tauri webview WebRTC、xcap 帧率、openh264 性能），并交付本机回环远控：真实屏幕捕获→编码→WebRTC→webview 渲染，鼠标键盘经 DataChannel 注入系统。

**Architecture:** Cargo workspace（rd-protocol / rd-core / rd-host）+ Tauri 2 App。被控端 Rust 全链路（xcap→openh264→str0m），主控端浏览器 RTCPeerConnection 解码渲染。M1 用 Tauri invoke 做回环信令（无服务器），M2 起换成 WebSocket 信令服务器。

**Tech Stack:** Rust 1.100、str0m 0.26（H264 默认启用）、openh264 0.9.10（source feature 内置编译）、xcap 0.10、enigo 0.6.1、image 0.25、Tauri 2、Vite + TypeScript（vanilla）。

**Spec:** `docs/superpowers/specs/2026-12-22-remote-desktop-design.md`

**范围说明:** 本计划覆盖 spec 的 M0+M1。M2（信令服务器+设备码）、M3（P2P/TURN）、M4（产品化+macOS 验证）在 M0 spike 通过后另行写计划。开发机为 Windows；macOS 专属验证（权限、键码表实测）在 M4 的真机阶段执行，本计划代码已按跨平台编写。

**已核实的 API 事实（2026-12-22，docs.rs / 官方源码）：**
- str0m 0.26：`Rtc::builder().clear_codecs().enable_h264(true).build(Instant::now())`；`sdp_api().accept_offer(SdpOffer) -> SdpAnswer`；`SdpOffer/SdpAnswer::from_sdp_string()/to_sdp_string()`；`add_media(MediaKind::Video, Direction::RecvOnly, None, None, None)`；`add_channel(String) -> ChannelId`；`apply() -> Option<(SdpOffer, SdpPendingOffer)>`；`writer(mid).write(pt, Instant, MediaTime, data)`，MediaTime 可由 `Duration.into()` 得到；`Candidate::host(addr, "udp")`；单突变不变量：每次 mutation 后必须 drain `poll_output()` 到 `Output::Timeout`。
- openh264 0.9.10：`Encoder::with_api_config(OpenH264API::from_source(), config)`；宽高取自 YUVSource（支持动态分辨率）；`encode(&yuv) -> EncodedBitStream`，`.to_vec()` 得 Annex-B；`force_intra_frame()`；`RgbaSliceU8::new(&[u8], (w, h))` + `YUVBuffer::read_rgba8()`；`Decoder::new()` + `nal_units()` + `decode(nal) -> Option<DecodedYUV>`。1080p 软编约 24ms/帧，有 nasm 时约 8ms。
- xcap 0.10：`Monitor::all()`、`capture_image() -> RgbaImage`、`.width()/.height()`；Windows 默认 GDI BitBlt；macOS 需屏幕录制权限。
- enigo 0.6.1：`Enigo::new(&Settings::default())`；`Mouse::move_mouse(x, y, Coordinate::Abs)`、`button(Button, Direction)`、`scroll(i32, Axis)`；`Keyboard::key(Key::Other(u32), Direction)`，Windows 下 u32 是 VK 码，macOS 下是 KeyCode。
- Tauri 2：自定义 command 无需 capability 授权；事件 listen/emit 需要 `core:default`（含 core:event:default）。

---

## 文件结构

```
remote-desktop/
├── Cargo.toml                      # workspace：members + 共享依赖版本
├── .gitignore
├── crates/
│   ├── protocol/
│   │   ├── Cargo.toml
│   │   └── src/lib.rs              # InputEvent/MouseButton + 归一化坐标映射（纯逻辑）
│   ├── core/
│   │   ├── Cargo.toml
│   │   ├── src/
│   │   │   ├── lib.rs              # 模块导出 + 公共错误
│   │   │   ├── capture.rs          # Capture trait + XcapCapture
│   │   │   ├── encode.rs           # VideoEncoder trait + OpenH264Encoder
│   │   │   ├── input.rs            # InputInjector trait + EnigoInjector + RecordingInjector
│   │   │   └── keymap.rs           # browser code → VK / macOS KeyCode 双表
│   │   └── examples/
│   │       ├── capture_bench.rs    # spike C：捕获帧率实测
│   │       └── encode_bench.rs     # spike D：1080p 编码耗时实测
│   └── host/
│       ├── Cargo.toml
│       ├── src/lib.rs              # HostSession：accept() + run() 事件循环
│       └── tests/loopback.rs       # spike A：str0m 双端回环集成测试（媒体+输入）
├── app/
│   ├── package.json / vite.config.ts / tsconfig.json / index.html
│   ├── scripts/make-icon.mjs       # 生成 1024 PNG 图标源
│   ├── src/main.ts / style.css     # 回环会话页（video + 输入捕获）
│   └── src-tauri/
│       ├── Cargo.toml / build.rs / tauri.conf.json
│       ├── capabilities/default.json
│       └── src/main.rs / lib.rs    # loopback_connect / loopback_stop command
└── docs/superpowers/
    ├── specs/2026-12-22-remote-desktop-design.md   # 已存在
    ├── plans/2026-12-22-m0-m1-core-loopback.md     # 本文件
    └── spikes/2026-12-22-m0-results.md             # Task 8 产出
```

---

### Task 1: Workspace 脚手架

**Files:**
- Create: `Cargo.toml`
- Create: `.gitignore`
- Create: `crates/protocol/Cargo.toml`、`crates/protocol/src/lib.rs`（占位模块，Task 2 填充）
- Create: `crates/core/Cargo.toml`、`crates/core/src/lib.rs`
- Create: `crates/host/Cargo.toml`、`crates/host/src/lib.rs`

- [ ] **Step 1: 写根 Cargo.toml**

```toml
[workspace]
resolver = "2"
members = ["crates/protocol", "crates/core", "crates/host", "app/src-tauri"]

[workspace.package]
version = "0.1.0"
edition = "2021"

[workspace.dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
image = "0.25"
xcap = "0.10"
enigo = "0.6"
openh264 = "0.9"
str0m = "0.26"
rd-protocol = { path = "crates/protocol" }
rd-core = { path = "crates/core" }
rd-host = { path = "crates/host" }
```

注意：`app/src-tauri` 在 Task 7 才创建，本 Task 先把 members 写成 `["crates/protocol", "crates/core", "crates/host"]`，Task 7 再加回 app。

- [ ] **Step 2: 写 .gitignore**

```gitignore
/target
node_modules
dist
app/src-tauri/gen/schemas
*.local
```

- [ ] **Step 3: 写三个 crate 的 Cargo.toml 与空 lib.rs**

`crates/protocol/Cargo.toml`：
```toml
[package]
name = "rd-protocol"
version.workspace = true
edition.workspace = true

[dependencies]
serde = { workspace = true }
serde_json = { workspace = true }
```

`crates/core/Cargo.toml`：
```toml
[package]
name = "rd-core"
version.workspace = true
edition.workspace = true

[dependencies]
rd-protocol = { workspace = true }
image = { workspace = true }
xcap = { workspace = true }
enigo = { workspace = true }
openh264 = { workspace = true }
thiserror = { workspace = true }
serde_json = { workspace = true }
```

`crates/host/Cargo.toml`：
```toml
[package]
name = "rd-host"
version.workspace = true
edition.workspace = true

[dependencies]
rd-protocol = { workspace = true }
rd-core = { workspace = true }
str0m = { workspace = true }
thiserror = { workspace = true }
serde_json = { workspace = true }
image = { workspace = true }

[dev-dependencies]
openh264 = { workspace = true }
```

三个 `src/lib.rs` 先写 `// 见后续 Task`（Task 2/3/6 立即填充）。

- [ ] **Step 4: 验证编译**

Run: `cargo check`
Expected: 三个 crate 编译通过（首次会下载依赖，耗时几分钟）。

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml .gitignore crates
git commit -m "chore: cargo workspace 脚手架（protocol/core/host）"
```

---

### Task 2: rd-protocol — 输入事件与坐标映射（TDD）

**Files:**
- Create: `crates/protocol/src/lib.rs`（覆盖占位）
- Test: 同文件 `#[cfg(test)] mod tests`

- [ ] **Step 1: 写失败测试**

`crates/protocol/src/lib.rs`：
```rust
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// 主控端发来的输入事件。坐标为 0~1 归一化值（相对远程屏幕）。
/// Key.code 使用浏览器 KeyboardEvent.code（如 "KeyA"、"Enter"）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InputEvent {
    MouseMove { x: f64, y: f64 },
    MouseButton { button: MouseButton, pressed: bool },
    MouseWheel { dx: f64, dy: f64 },
    Key { code: String, pressed: bool },
}

/// 归一化坐标 → 屏幕像素。钳制到 [0,1]，映射到 [0, w-1]/[0, h-1]。
pub fn map_to_screen(x: f64, y: f64, w: u32, h: u32) -> (i32, i32) {
    let cx = x.clamp(0.0, 1.0);
    let cy = y.clamp(0.0, 1.0);
    (
        (cx * (w.saturating_sub(1)) as f64).round() as i32,
        (cy * (h.saturating_sub(1)) as f64).round() as i32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_event_json_roundtrip() {
        let events = vec![
            InputEvent::MouseMove { x: 0.5, y: 0.25 },
            InputEvent::MouseButton { button: MouseButton::Left, pressed: true },
            InputEvent::MouseWheel { dx: 0.0, dy: -120.0 },
            InputEvent::Key { code: "KeyA".into(), pressed: false },
        ];
        for ev in events {
            let json = serde_json::to_string(&ev).unwrap();
            let back: InputEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(ev, back);
        }
    }

    #[test]
    fn mouse_move_serializes_with_type_tag() {
        let json = serde_json::to_string(&InputEvent::MouseMove { x: 0.5, y: 0.25 }).unwrap();
        assert!(json.contains(r#""type":"mouse_move""#));
    }

    #[test]
    fn map_center_and_corners() {
        assert_eq!(map_to_screen(0.0, 0.0, 1920, 1080), (0, 0));
        assert_eq!(map_to_screen(1.0, 1.0, 1920, 1080), (1919, 1079));
        assert_eq!(map_to_screen(0.5, 0.5, 1920, 1080), (960, 540));
    }

    #[test]
    fn map_clamps_out_of_range() {
        assert_eq!(map_to_screen(-0.5, 2.0, 100, 100), (0, 99));
    }
}
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cargo test -p rd-protocol`
Expected: 编译失败或测试失败（若上面代码已完整则直接通过——本 Task 测试与实现同文件，先只写测试部分运行确认 `map_to_screen`/`InputEvent` 未定义报错，再补实现）。

实际操作：先只粘贴测试模块和 use 行运行 → FAIL（类型未定义）；再补全上面的类型与函数。

- [ ] **Step 3: 补全实现后运行测试**

Run: `cargo test -p rd-protocol`
Expected: 4 个测试 PASS。

- [ ] **Step 4: Commit**

```bash
git add crates/protocol
git commit -m "feat(protocol): 输入事件类型与归一化坐标映射"
```

---

### Task 3: rd-core — 屏幕捕获（Capture trait + XcapCapture + spike C）

**Files:**
- Create: `crates/core/src/lib.rs`（覆盖占位）、`crates/core/src/capture.rs`
- Create: `crates/core/examples/capture_bench.rs`

- [ ] **Step 1: 写 lib.rs 与 capture.rs**

`crates/core/src/lib.rs`：
```rust
pub mod capture;
pub mod encode;
pub mod input;
pub mod keymap;
```
（encode/input/keymap 在 Task 4/5 创建；本 Task 先只写 `pub mod capture;`，后续 Task 逐行追加，避免编译错误。）

`crates/core/src/capture.rs`：
```rust
use image::RgbaImage;
use xcap::Monitor;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no monitor found")]
    NoMonitor,
    #[error("xcap: {0}")]
    Xcap(String),
}

pub trait Capture: Send {
    fn size(&self) -> (u32, u32);
    fn capture(&mut self) -> Result<RgbaImage, CaptureError>;
}

pub struct XcapCapture {
    monitor: Monitor,
}

impl XcapCapture {
    pub fn primary() -> Result<Self, CaptureError> {
        let monitors = Monitor::all().map_err(|e| CaptureError::Xcap(e.to_string()))?;
        let monitor = monitors.into_iter().next().ok_or(CaptureError::NoMonitor)?;
        Ok(Self { monitor })
    }
}

impl Capture for XcapCapture {
    fn size(&self) -> (u32, u32) {
        (self.monitor.width(), self.monitor.height())
    }

    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        self.monitor
            .capture_image()
            .map_err(|e| CaptureError::Xcap(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_primary_returns_nonempty_image() {
        let mut cap = XcapCapture::primary().unwrap();
        let (w, h) = cap.size();
        assert!(w > 0 && h > 0);
        let img = cap.capture().unwrap();
        assert_eq!(img.width(), w);
        assert_eq!(img.height(), h);
    }
}
```

注意：`Monitor::width()/height()` 若返回 `u32` 直接可用；xcap 0.10 的签名以 docs.rs 为准，若为其他整数类型加 `as u32`。此测试在 Windows 开发机直接跑（捕获真实屏幕，无副作用）。

- [ ] **Step 2: 运行测试**

Run: `cargo test -p rd-core capture`
Expected: PASS（首次编译 openh264 内置源码较慢，属正常）。

- [ ] **Step 3: 写 spike C 帧率基准 example**

`crates/core/examples/capture_bench.rs`：
```rust
use rd_core::capture::{Capture, XcapCapture};
use std::time::Instant;

fn main() {
    let mut cap = XcapCapture::primary().expect("no monitor");
    let (w, h) = cap.size();
    println!("monitor: {w}x{h}");
    let n = 100;
    let start = Instant::now();
    for _ in 0..n {
        cap.capture().expect("capture failed");
    }
    let elapsed = start.elapsed();
    println!(
        "captured {n} frames in {:?} => {:.1} fps, {:.2} ms/frame",
        elapsed,
        n as f64 / elapsed.as_secs_f64(),
        elapsed.as_secs_f64() * 1000.0 / n as f64
    );
}
```

- [ ] **Step 4: 运行 spike C 并记录数字**

Run: `cargo run -p rd-core --example capture_bench --release`
Expected: 打印 fps。**判定标准：≥25 fps 通过；15~25 fps 可用但记录风险；<15 fps 则 M3 前必须换 DXGI 后端（scrap 或自写 Desktop Duplication）。** 把数字记下来，Task 8 写入 spike 报告。

- [ ] **Step 5: Commit**

```bash
git add crates/core
git commit -m "feat(core): xcap 屏幕捕获封装 + 帧率基准（spike C）"
```

---

### Task 4: rd-core — H.264 编码（VideoEncoder + OpenH264Encoder + spike D，TDD）

**Files:**
- Create: `crates/core/src/encode.rs`
- Modify: `crates/core/src/lib.rs`（追加 `pub mod encode;`）
- Create: `crates/core/examples/encode_bench.rs`

- [ ] **Step 1: 写失败测试（encode.rs 内 tests 模块先行）**

`crates/core/src/encode.rs` 先写测试：
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};
    use openh264::decoder::Decoder;
    use openh264::nal_units;

    fn test_frame(n: u32) -> RgbaImage {
        RgbaImage::from_fn(64, 64, |x, y| {
            Rgba([(x * 4) as u8, (y * 4) as u8, (n * 8) as u8, 255])
        })
    }

    #[test]
    fn first_frame_contains_sps_pps_idr_and_decodes() {
        let mut enc = OpenH264Encoder::new(1_000_000, 30).unwrap();
        let bitstream = enc.encode(&test_frame(0)).unwrap();
        let types: Vec<u8> = nal_units(&bitstream).map(|n| n[4] & 0x1F).collect();
        assert!(types.contains(&7), "missing SPS, got {types:?}");
        assert!(types.contains(&8), "missing PPS");
        assert!(types.contains(&5), "missing IDR");

        let mut dec = Decoder::new().unwrap();
        let mut decoded = None;
        for nal in nal_units(&bitstream) {
            if let Ok(Some(yuv)) = dec.decode(nal) {
                decoded = Some(yuv);
            }
        }
        let yuv = decoded.expect("first frame should decode");
        assert_eq!(yuv.dimensions(), (64, 64));
    }

    #[test]
    fn force_keyframe_produces_idr() {
        let mut enc = OpenH264Encoder::new(1_000_000, 30).unwrap();
        for i in 0..10 {
            enc.encode(&test_frame(i)).unwrap();
        }
        enc.force_keyframe();
        let bs = enc.encode(&test_frame(10)).unwrap();
        let types: Vec<u8> = nal_units(&bs).map(|n| n[4] & 0x1F).collect();
        assert!(types.contains(&5), "expected IDR after force_keyframe, got {types:?}");
    }

    #[test]
    fn odd_dimensions_are_cropped_to_even() {
        let mut enc = OpenH264Encoder::new(500_000, 30).unwrap();
        let odd = RgbaImage::from_fn(65, 65, |_, _| Rgba([10, 20, 30, 255]));
        let bs = enc.encode(&odd).unwrap();
        assert!(!bs.is_empty());
    }
}
```

注：`nal_units` 返回的 NAL 含 4 字节起始码（00 00 00 01），故 `n[4]` 是 NAL 头。若实际为 3 字节起始码则取 `n[3]`——以运行结果为准，断言失败时打印 types 调整。

Run: `cargo test -p rd-core encode`
Expected: FAIL（`OpenH264Encoder` 未定义）。

- [ ] **Step 2: 写实现**

在 `encode.rs` 测试模块之前写：
```rust
use image::RgbaImage;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use openh264::OpenH264API;

#[derive(Debug, thiserror::Error)]
pub enum EncodeError {
    #[error("openh264: {0}")]
    OpenH264(String),
}

pub trait VideoEncoder: Send {
    /// 输入 RGBA 帧，输出 Annex-B H.264（含起始码）。可能返回空 Vec（编码器跳帧）。
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError>;
    fn force_keyframe(&mut self);
}

pub struct OpenH264Encoder {
    encoder: Encoder,
    yuv: YUVBuffer,
    dims: (u32, u32),
}

impl OpenH264Encoder {
    pub fn new(bitrate_bps: u32, fps: u32) -> Result<Self, EncodeError> {
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .rate_control_mode(RateControlMode::Bitrate)
            .usage_type(UsageType::ScreenContentRealTime)
            .skip_frames(false);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| EncodeError::OpenH264(e.to_string()))?;
        Ok(Self {
            encoder,
            yuv: YUVBuffer::new(2, 2),
            dims: (0, 0),
        })
    }
}

impl VideoEncoder for OpenH264Encoder {
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError> {
        // openh264 要求偶数宽高
        let w = frame.width() & !1;
        let h = frame.height() & !1;
        let cropped = if w != frame.width() || h != frame.height() {
            image::imageops::crop_imm(frame, 0, 0, w, h).to_image()
        } else {
            frame.clone()
        };
        if self.dims != (w, h) {
            self.yuv = YUVBuffer::new(w as usize, h as usize);
            self.dims = (w, h);
        }
        self.yuv
            .read_rgba8(RgbaSliceU8::new(cropped.as_raw(), (w as usize, h as usize)));
        let bs = self
            .encoder
            .encode(&self.yuv)
            .map_err(|e| EncodeError::OpenH264(e.to_string()))?;
        Ok(bs.to_vec())
    }

    fn force_keyframe(&mut self) {
        self.encoder.force_intra_frame();
    }
}
```

`crates/core/src/lib.rs` 追加 `pub mod encode;`。

已知 API 风险点（编译/测试时验证，docs.rs 为准）：`RgbaSliceU8::new` 的参数顺序（字节切片, (w,h)）；`YUVBuffer::read_rgba8` 接受 `impl RGBA8Source`。若签名不符，查 https://docs.rs/openh264/0.9.10/openh264/formats/ 调整，不改设计。

- [ ] **Step 3: 运行测试**

Run: `cargo test -p rd-core encode`
Expected: 3 个测试 PASS。

- [ ] **Step 4: 写 spike D 编码基准 example**

`crates/core/examples/encode_bench.rs`：
```rust
use image::{Rgba, RgbaImage};
use rd_core::encode::{OpenH264Encoder, VideoEncoder};
use std::time::Instant;

fn main() {
    let mut enc = OpenH264Encoder::new(4_000_000, 30).unwrap();
    let n = 100;
    let start = Instant::now();
    let mut bytes = 0usize;
    for i in 0..n {
        let frame = RgbaImage::from_fn(1920, 1080, |x, y| {
            Rgba([(x % 256) as u8, (y % 256) as u8, ((i * 3) % 256) as u8, 255])
        });
        bytes += enc.encode(&frame).unwrap().len();
    }
    let elapsed = start.elapsed();
    println!(
        "encoded {n} 1080p frames in {:?} => {:.2} ms/frame, avg {} bytes/frame",
        elapsed,
        elapsed.as_secs_f64() * 1000.0 / n as f64,
        bytes / n
    );
}
```

- [ ] **Step 5: 运行 spike D 并记录**

Run: `cargo run -p rd-core --example encode_bench --release`
Expected: 打印 ms/frame。**判定：≤33 ms/frame 通过（1080p30 可行）；>33 ms 则默认档位降为 720p 并记录。** 可选优化：安装 nasm 放入 PATH 可提速约 3 倍（openh264 build.rs 自动检测）。

- [ ] **Step 6: Commit**

```bash
git add crates/core
git commit -m "feat(core): openh264 编码封装 + 编解码回环测试 + 编码基准（spike D）"
```

---

### Task 5: rd-core — 输入注入（keymap 双表 + InputInjector，TDD）

**Files:**
- Create: `crates/core/src/keymap.rs`、`crates/core/src/input.rs`
- Modify: `crates/core/src/lib.rs`（追加两行 mod）

- [ ] **Step 1: 写 keymap 失败测试**

`crates/core/src/keymap.rs` 先写测试：
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_digits_map_to_vk() {
        assert_eq!(browser_code_to_vk("KeyA"), Some(0x41));
        assert_eq!(browser_code_to_vk("KeyZ"), Some(0x5A));
        assert_eq!(browser_code_to_vk("Digit0"), Some(0x30));
        assert_eq!(browser_code_to_vk("Digit9"), Some(0x39));
    }

    #[test]
    fn special_keys_map_to_vk() {
        assert_eq!(browser_code_to_vk("Enter"), Some(0x0D));
        assert_eq!(browser_code_to_vk("Escape"), Some(0x1B));
        assert_eq!(browser_code_to_vk("ArrowLeft"), Some(0x25));
        assert_eq!(browser_code_to_vk("ShiftLeft"), Some(0xA0));
        assert_eq!(browser_code_to_vk("F1"), Some(0x70));
        assert_eq!(browser_code_to_vk("F12"), Some(0x7B));
    }

    #[test]
    fn unknown_code_returns_none() {
        assert_eq!(browser_code_to_vk("Nonexistent"), None);
        assert_eq!(browser_code_to_vk(""), None);
    }

    #[test]
    fn macos_table_covers_same_keys() {
        for code in ["KeyA", "Enter", "Escape", "Space", "ArrowUp", "MetaLeft", "F5"] {
            assert!(browser_code_to_vk(code).is_some(), "vk missing {code}");
            assert!(browser_code_to_macos_keycode(code).is_some(), "mac missing {code}");
        }
        assert_eq!(browser_code_to_macos_keycode("KeyA"), Some(0x00));
        assert_eq!(browser_code_to_macos_keycode("Enter"), Some(0x24));
    }
}
```

Run: `cargo test -p rd-core keymap`
Expected: FAIL（函数未定义）。

- [ ] **Step 2: 写 keymap 实现**

在测试模块之前写：
```rust
/// 浏览器 KeyboardEvent.code → Windows Virtual-Key 码。
pub fn browser_code_to_vk(code: &str) -> Option<u32> {
    if let Some(rest) = code.strip_prefix("Key") {
        let b = rest.as_bytes().first()?;
        if rest.len() == 1 && b.is_ascii_uppercase() {
            return Some(*b as u32); // 'A'..'Z' == VK 0x41..0x5A
        }
        return None;
    }
    if let Some(rest) = code.strip_prefix("Digit") {
        let b = rest.as_bytes().first()?;
        if rest.len() == 1 && b.is_ascii_digit() {
            return Some(*b as u32); // '0'..'9' == VK 0x30..0x39
        }
        return None;
    }
    if let Some(rest) = code.strip_prefix("F") {
        let n: u32 = rest.parse().ok()?;
        if (1..=12).contains(&n) {
            return Some(0x70 + n - 1);
        }
        return None;
    }
    Some(match code {
        "Enter" => 0x0D,
        "Escape" => 0x1B,
        "Backspace" => 0x08,
        "Tab" => 0x09,
        "Space" => 0x20,
        "CapsLock" => 0x14,
        "ArrowLeft" => 0x25,
        "ArrowUp" => 0x26,
        "ArrowRight" => 0x27,
        "ArrowDown" => 0x28,
        "ShiftLeft" => 0xA0,
        "ShiftRight" => 0xA1,
        "ControlLeft" => 0xA2,
        "ControlRight" => 0xA3,
        "AltLeft" => 0xA4,
        "AltRight" => 0xA5,
        "MetaLeft" => 0x5B,
        "MetaRight" => 0x5C,
        "Delete" => 0x2E,
        "Insert" => 0x2D,
        "Home" => 0x24,
        "End" => 0x23,
        "PageUp" => 0x21,
        "PageDown" => 0x22,
        "Minus" => 0xBD,
        "Equal" => 0xBB,
        "BracketLeft" => 0xDB,
        "BracketRight" => 0xDD,
        "Backslash" => 0xDC,
        "Semicolon" => 0xBA,
        "Quote" => 0xDE,
        "Comma" => 0xBC,
        "Period" => 0xBE,
        "Slash" => 0xBF,
        "Backquote" => 0xC0,
        _ => return None,
    })
}

/// 浏览器 KeyboardEvent.code → macOS 虚拟键码（Carbon Events.h kVK_*）。
pub fn browser_code_to_macos_keycode(code: &str) -> Option<u32> {
    if let Some(rest) = code.strip_prefix("Key") {
        if rest.len() != 1 {
            return None;
        }
        return Some(match rest {
            "A" => 0x00, "B" => 0x0B, "C" => 0x08, "D" => 0x02, "E" => 0x0E,
            "F" => 0x03, "G" => 0x05, "H" => 0x04, "I" => 0x22, "J" => 0x26,
            "K" => 0x28, "L" => 0x25, "M" => 0x2E, "N" => 0x2D, "O" => 0x1F,
            "P" => 0x23, "Q" => 0x0C, "R" => 0x0F, "S" => 0x01, "T" => 0x11,
            "U" => 0x20, "V" => 0x09, "W" => 0x0D, "X" => 0x07, "Y" => 0x10,
            "Z" => 0x06,
            _ => return None,
        });
    }
    if let Some(rest) = code.strip_prefix("Digit") {
        if rest.len() != 1 {
            return None;
        }
        return Some(match rest {
            "0" => 0x1D, "1" => 0x12, "2" => 0x13, "3" => 0x14, "4" => 0x15,
            "5" => 0x17, "6" => 0x16, "7" => 0x1A, "8" => 0x1C, "9" => 0x19,
            _ => return None,
        });
    }
    if let Some(rest) = code.strip_prefix("F") {
        let n: u32 = rest.parse().ok()?;
        return match n {
            1 => Some(0x7A), 2 => Some(0x78), 3 => Some(0x63), 4 => Some(0x76),
            5 => Some(0x60), 6 => Some(0x61), 7 => Some(0x62), 8 => Some(0x64),
            9 => Some(0x65), 10 => Some(0x6D), 11 => Some(0x67), 12 => Some(0x6F),
            _ => None,
        };
    }
    Some(match code {
        "Enter" => 0x24,
        "Escape" => 0x35,
        "Backspace" => 0x33,
        "Tab" => 0x30,
        "Space" => 0x31,
        "CapsLock" => 0x39,
        "ArrowLeft" => 0x7B,
        "ArrowUp" => 0x7E,
        "ArrowRight" => 0x7C,
        "ArrowDown" => 0x7D,
        "ShiftLeft" => 0x38,
        "ShiftRight" => 0x3C,
        "ControlLeft" => 0x3B,
        "ControlRight" => 0x3E,
        "AltLeft" => 0x3A,
        "AltRight" => 0x3D,
        "MetaLeft" => 0x37,
        "MetaRight" => 0x36,
        "Delete" => 0x75, // ForwardDelete
        "Home" => 0x73,
        "End" => 0x77,
        "PageUp" => 0x74,
        "PageDown" => 0x79,
        "Minus" => 0x1B,
        "Equal" => 0x18,
        "BracketLeft" => 0x21,
        "BracketRight" => 0x1E,
        "Backslash" => 0x2A,
        "Semicolon" => 0x29,
        "Quote" => 0x27,
        "Comma" => 0x2B,
        "Period" => 0x2F,
        "Slash" => 0x2C,
        "Backquote" => 0x32,
        _ => return None,
    })
}
```

- [ ] **Step 3: 运行 keymap 测试**

Run: `cargo test -p rd-core keymap`
Expected: 4 个测试 PASS。

- [ ] **Step 4: 写 input.rs（trait + Enigo + Recording）**

```rust
use enigo::{Axis, Button, Coordinate, Direction, Enigo, Key, Keyboard, Mouse, Settings};
use rd_protocol::{map_to_screen, InputEvent, MouseButton};

#[derive(Debug, thiserror::Error)]
pub enum InputError {
    #[error("enigo init: {0}")]
    Init(String),
    #[error("enigo inject: {0}")]
    Inject(String),
    #[error("unknown key code: {0}")]
    UnknownKey(String),
}

pub trait InputInjector: Send {
    fn apply(&mut self, event: &InputEvent) -> Result<(), InputError>;
}

fn to_button(b: MouseButton) -> Button {
    match b {
        MouseButton::Left => Button::Left,
        MouseButton::Middle => Button::Middle,
        MouseButton::Right => Button::Right,
    }
}

fn to_direction(pressed: bool) -> Direction {
    if pressed { Direction::Press } else { Direction::Release }
}

pub struct EnigoInjector {
    enigo: Enigo,
    screen: (u32, u32),
}

impl EnigoInjector {
    pub fn new(screen: (u32, u32)) -> Result<Self, InputError> {
        let enigo = Enigo::new(&Settings::default()).map_err(|e| InputError::Init(e.to_string()))?;
        Ok(Self { enigo, screen })
    }

    fn platform_keycode(&self, code: &str) -> Option<u32> {
        #[cfg(target_os = "macos")]
        { crate::keymap::browser_code_to_macos_keycode(code) }
        #[cfg(not(target_os = "macos"))]
        { crate::keymap::browser_code_to_vk(code) }
    }
}

impl InputInjector for EnigoInjector {
    fn apply(&mut self, event: &InputEvent) -> Result<(), InputError> {
        let inject = |r: enigo::InputResult<()>| r.map_err(|e| InputError::Inject(e.to_string()));
        match event {
            InputEvent::MouseMove { x, y } => {
                let (px, py) = map_to_screen(*x, *y, self.screen.0, self.screen.1);
                inject(self.enigo.move_mouse(px, py, Coordinate::Abs))
            }
            InputEvent::MouseButton { button, pressed } => {
                inject(self.enigo.button(to_button(*button), to_direction(*pressed)))
            }
            InputEvent::MouseWheel { dx, dy } => {
                // 浏览器 deltaY>0 = 向下滚；enigo/Windows 正值为向上，故取负。
                // macOS 方向在 M4 真机验证，若反了按平台取反。
                let vy = -(*dy / 100.0).round() as i32;
                let hx = (*dx / 100.0).round() as i32;
                if vy != 0 { inject(self.enigo.scroll(vy, Axis::Vertical))?; }
                if hx != 0 { inject(self.enigo.scroll(hx, Axis::Horizontal))?; }
                Ok(())
            }
            InputEvent::Key { code, pressed } => {
                let kc = self.platform_keycode(code).ok_or_else(|| InputError::UnknownKey(code.clone()))?;
                inject(self.enigo.key(Key::Other(kc), to_direction(*pressed)))
            }
        }
    }
}

/// 测试/调试用：只记录事件，不注入系统。
#[derive(Default)]
pub struct RecordingInjector {
    pub events: Vec<InputEvent>,
}

impl InputInjector for RecordingInjector {
    fn apply(&mut self, event: &InputEvent) -> Result<(), InputError> {
        self.events.push(event.clone());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_injector_records_events() {
        let mut inj = RecordingInjector::default();
        let ev = InputEvent::MouseMove { x: 0.5, y: 0.5 };
        inj.apply(&ev).unwrap();
        assert_eq!(inj.events, vec![ev]);
    }

    #[test]
    fn unknown_key_is_error_not_panic() {
        let mut inj = EnigoInjector::new((1920, 1080)).unwrap();
        let err = inj.apply(&InputEvent::Key { code: "Bogus".into(), pressed: true });
        assert!(matches!(err, Err(InputError::UnknownKey(_))));
    }
}
```

`crates/core/src/lib.rs` 追加 `pub mod input; pub mod keymap;`。

注意：`unknown_key_is_error_not_panic` 会创建真实 Enigo 实例但不注入任何事件（UnknownKey 在注入前返回），Windows 上安全。macOS 上若缺辅助功能权限 `Enigo::new` 会 Err——该测试在 macOS 标记 `#[cfg_attr(target_os = "macos", ignore)]`（M4 真机再验）。

- [ ] **Step 5: 运行全部 core 测试**

Run: `cargo test -p rd-core`
Expected: 全部 PASS。

- [ ] **Step 6: Commit**

```bash
git add crates/core
git commit -m "feat(core): 输入注入（Win/macOS 键码双表 + enigo 封装 + 记录器）"
```

---

### Task 6: rd-host — HostSession 与回环集成测试（spike A：str0m H.264 全链路）

**Files:**
- Create: `crates/host/src/lib.rs`（覆盖占位）
- Test: `crates/host/tests/loopback.rs`

这是核心任务：str0m 被控端会话 + 事件循环，进程内双 Rtc 回环验证「捕获→编码→RTP→解包→解码」与「DataChannel 输入」。

- [ ] **Step 1: 写 HostSession 实现**

`crates/host/src/lib.rs`：
```rust
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::capture::Capture;
use rd_core::encode::VideoEncoder;
use rd_core::input::InputInjector;
use rd_protocol::InputEvent;
use str0m::change::SdpOffer;
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("rtc: {0}")]
    Rtc(#[from] str0m::error::RtcError),
    #[error("sdp: {0}")]
    Sdp(#[from] str0m::error::SdpError),
    #[error("ice: {0}")]
    Ice(#[from] str0m::error::IceError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("capture: {0}")]
    Capture(String),
    #[error("encode: {0}")]
    Encode(String),
}

pub struct HostSession {
    rtc: Rtc,
    socket: UdpSocket,
    video_mid: Option<Mid>,
}

impl HostSession {
    /// 接受主控端 offer，返回 (会话, answer SDP)。
    /// 只启用 H264；绑定本机 UDP 端口并把 host candidate 写入 answer（非 trickle，M1 回环够用）。
    pub fn accept(offer_sdp: &str) -> Result<(Self, String), HostError> {
        let socket = UdpSocket::bind("0.0.0.0:0")?;
        socket.set_nonblocking(false)?;
        let mut rtc = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(socket.local_addr()?, "udp")?);
        let offer = SdpOffer::from_sdp_string(offer_sdp)?;
        let answer = rtc.sdp_api().accept_offer(offer)?;

        let mut session = Self { rtc, socket, video_mid: None };
        // accept_offer 是 mutation：drain 并把产生的包发出去（ICE 可能立即开始）
        let (_timeout, events) = session.drain()?;
        for ev in events {
            if let Event::MediaAdded(m) = ev {
                if m.kind == MediaKind::Video {
                    session.video_mid = Some(m.mid);
                }
            }
        }
        Ok((session, answer.to_sdp_string()))
    }

    /// drain poll_output 到 Timeout，发出所有 Transmit，收集事件交给调用方处理。
    fn drain(&mut self) -> Result<(Instant, Vec<Event>), HostError> {
        let mut events = Vec::new();
        loop {
            match self.rtc.poll_output()? {
                Output::Timeout(t) => return Ok((t, events)),
                Output::Transmit(t) => {
                    self.socket.send_to(&t.contents, t.destination)?;
                }
                Output::Event(e) => events.push(e),
            }
        }
    }

    /// 阻塞运行：捕获→编码→发送，处理输入/关键帧请求。stop 置位或连接断开时返回。
    pub fn run(
        mut self,
        mut capture: impl Capture,
        mut encoder: impl VideoEncoder,
        injector: Arc<Mutex<dyn InputInjector>>,
        stop: Arc<AtomicBool>,
        fps: u32,
    ) -> Result<(), HostError> {
        let frame_interval = Duration::from_millis(1000 / fps.max(1) as u64);
        let start = Instant::now();
        let mut last_frame = Instant::now() - frame_interval;
        let mut buf = vec![0u8; 2000];

        while !stop.load(Ordering::Relaxed) && self.rtc.is_alive() {
            let (timeout, events) = self.drain()?;
            for ev in events {
                match ev {
                    Event::MediaAdded(m) => {
                        if m.kind == MediaKind::Video {
                            self.video_mid = Some(m.mid);
                        }
                    }
                    Event::KeyframeRequest(_) => encoder.force_keyframe(),
                    Event::ChannelData(d) => {
                        if let Ok(ev) = serde_json::from_slice::<InputEvent>(&d.data) {
                            if let Err(e) = injector.lock().unwrap().apply(&ev) {
                                eprintln!("input inject error: {e}");
                            }
                        }
                    }
                    Event::IceConnectionStateChange(s) => eprintln!("ice state: {s:?}"),
                    _ => {}
                }
            }

            let now = Instant::now();
            let next_frame = last_frame + frame_interval;
            if now >= next_frame && self.rtc.is_connected() {
                if let Some(mid) = self.video_mid {
                    let img = capture.capture().map_err(|e| HostError::Capture(e.to_string()))?;
                    let data = encoder.encode(&img).map_err(|e| HostError::Encode(e.to_string()))?;
                    if !data.is_empty() {
                        if let Some(mut writer) = self.rtc.writer(mid) {
                            if let Some(params) = writer.payload_params().nth(0) {
                                let pt = params.pt();
                                let media_time = (Instant::now() - start).into();
                                writer.write(pt, Instant::now(), media_time, data)?;
                            }
                        }
                    }
                    last_frame = Instant::now();
                    continue; // writer.write 是 mutation，回去 drain
                }
            }

            let wait = timeout
                .min(next_frame)
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            self.socket.set_read_timeout(Some(wait))?;
            match self.socket.recv_from(&mut buf) {
                Ok((n, source)) => {
                    let receive = Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: self.socket.local_addr()?,
                        contents: (&buf[..n])
                            .try_into()
                            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "packet too large"))?,
                    };
                    self.rtc.handle_input(Input::Receive(Instant::now(), receive))?;
                }
                Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                    self.rtc.handle_input(Input::Timeout(Instant::now()))?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}
```

编译风险点（以编译器/str0m 文档为准修正，不改设计）：
- `writer.payload_params().nth(0)` 返回 `Option<&PayloadParams>` 还是 owned：按编译器提示调整（可能不需要 mut writer）。
- `MediaAdded` 字段名 `kind`/`mid`：docs.rs `str0m::media::MediaAdded` 确认。

- [ ] **Step 2: cargo check 通过**

Run: `cargo check -p rd-host`
Expected: 编译通过（按上面风险点修正借用/签名）。

- [ ] **Step 3: 写回环集成测试**

`crates/host/tests/loopback.rs`：
```rust
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use openh264::decoder::Decoder;
use openh264::nal_units;
use rd_core::capture::{Capture, CaptureError};
use rd_core::encode::OpenH264Encoder;
use rd_core::input::RecordingInjector;
use rd_host::HostSession;
use rd_protocol::{InputEvent, MouseButton};
use str0m::change::SdpAnswer;
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};

/// 合成捕获源：640x360 渐变 + 移动白条，保证帧间有差异。
struct MockCapture {
    n: u32,
}

impl Capture for MockCapture {
    fn size(&self) -> (u32, u32) {
        (640, 360)
    }
    fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
        self.n += 1;
        let shift = (self.n * 7) % 640;
        Ok(RgbaImage::from_fn(640, 360, |x, y| {
            let bar = if x >= shift && x < shift + 40 { 255 } else { 0 };
            Rgba([(x % 256) as u8, (y % 256) as u8, bar, 255])
        }))
    }
}

/// 驱动一个 Rtc：drain 输出，收包或超时喂输入。返回收集到的事件。
fn drive(rtc: &mut Rtc, socket: &UdpSocket, buf: &mut [u8]) -> Vec<Event> {
    let mut events = Vec::new();
    let timeout = loop {
        match rtc.poll_output().unwrap() {
            Output::Timeout(t) => break t,
            Output::Transmit(t) => {
                socket.send_to(&t.contents, t.destination).unwrap();
            }
            Output::Event(e) => events.push(e),
        }
    };
    let wait = timeout
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1))
        .min(Duration::from_millis(10));
    socket.set_read_timeout(Some(wait)).unwrap();
    match socket.recv_from(buf) {
        Ok((n, source)) => {
            rtc.handle_input(Input::Receive(
                Instant::now(),
                Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: socket.local_addr().unwrap(),
                    contents: (&buf[..n]).try_into().unwrap(),
                },
            ))
            .unwrap();
        }
        Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
            rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
        }
        Err(e) => panic!("recv: {e}"),
    }
    events
}

#[test]
fn loopback_media_and_input() {
    // 1. 主控端（mock viewer）：recvonly 视频 + input 数据通道
    let viewer_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut viewer = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .build(Instant::now());
    viewer
        .add_local_candidate(Candidate::host(viewer_socket.local_addr().unwrap(), "udp").unwrap());
    let mut changes = viewer.sdp_api();
    let _video_mid = changes.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let input_cid = changes.add_channel("input".to_string());
    let (offer, pending) = changes.apply().unwrap();

    // 2. 被控端接受 offer
    let (host, answer_sdp) = HostSession::accept(&offer.to_sdp_string()).unwrap();
    viewer
        .sdp_api()
        .accept_answer(pending, SdpAnswer::from_sdp_string(&answer_sdp).unwrap())
        .unwrap();

    // 3. 被控端线程跑真实管线（合成捕获 + 真编码器 + 记录注入器）
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    let injector = Arc::new(Mutex::new(RecordingInjector::default()));
    let inj2 = injector.clone();
    let host_thread = std::thread::spawn(move || {
        let encoder = OpenH264Encoder::new(1_000_000, 30).unwrap();
        host.run(MockCapture { n: 0 }, encoder, inj2, stop2, 30)
    });

    // 4. 主控端循环：收媒体解码、发输入事件
    let mut buf = vec![0u8; 2000];
    let mut decoder = Decoder::new().unwrap();
    let mut decoded_frames = 0u32;
    let mut input_sent = false;
    let deadline = Instant::now() + Duration::from_secs(20);

    while Instant::now() < deadline && decoded_frames < 10 {
        let events = drive(&mut viewer, &viewer_socket, &mut buf);
        for ev in events {
            match ev {
                Event::ChannelOpen(cid, label) if cid == input_cid && !input_sent => {
                    assert_eq!(label, "input");
                    let evs = [
                        InputEvent::MouseMove { x: 0.5, y: 0.5 },
                        InputEvent::MouseButton { button: MouseButton::Left, pressed: true },
                        InputEvent::Key { code: "KeyA".into(), pressed: true },
                    ];
                    for e in &evs {
                        let bytes = serde_json::to_vec(e).unwrap();
                        let _ = viewer.channel(cid).unwrap().write(false, &bytes);
                    }
                    input_sent = true;
                }
                Event::MediaData(m) if m.contiguous => {
                    for nal in nal_units(&m.data) {
                        if let Ok(Some(yuv)) = decoder.decode(nal) {
                            assert_eq!(yuv.dimensions(), (640, 360));
                            decoded_frames += 1;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    let host_result = host_thread.join().unwrap();
    assert!(decoded_frames >= 10, "decoded only {decoded_frames} frames");
    assert!(input_sent, "input channel never opened");
    host_result.unwrap();

    let recorded = injector.lock().unwrap();
    assert!(recorded.events.iter().any(|e| matches!(e, InputEvent::MouseMove { .. })));
    assert!(recorded.events.iter().any(|e| matches!(e, InputEvent::Key { code, .. } if code == "KeyA")));
}
```

已知风险点（运行失败时按序排查，不改测试意图）：
- `m.contiguous` 字段名以 docs.rs `str0m::media::MediaData` 为准。
- 解码器对首帧可能返回 None（需要 SPS/PPS+IDR 齐备），str0m 的 H264 解包输出 Annex-B，`nal_units` 可切分。
- 若 20s 内未连通：打印双方 `IceConnectionStateChange` 事件排查 candidate 是否进入 SDP。

- [ ] **Step 4: 运行回环测试（spike A 判定）**

Run: `cargo test -p rd-host --test loopback -- --nocapture`
Expected: PASS，20s 内解码 ≥10 帧且输入事件被记录。**这是 str0m H.264 通路 + 全管线的通过判定。** 若 H264 协商失败（SDP 无共同 codec），记录失败原因，启用备选：改用 VP8（`enable_vp8(true)` + libvpx 编码），并更新 spec 风险表。

- [ ] **Step 5: Commit**

```bash
git add crates/host
git commit -m "feat(host): str0m 被控端会话与事件循环，回环集成测试通过（spike A）"
```

---

### Task 7: Tauri App 回环会话（spike B：webview WebRTC + 真实屏幕/输入）

**Files:**
- Create: `app/package.json`、`app/vite.config.ts`、`app/tsconfig.json`、`app/index.html`、`app/src/main.ts`、`app/src/style.css`
- Create: `app/scripts/make-icon.mjs`
- Create: `app/src-tauri/Cargo.toml`、`build.rs`、`tauri.conf.json`、`capabilities/default.json`、`src/main.rs`、`src/lib.rs`
- Modify: 根 `Cargo.toml`（members 加 `app/src-tauri`）

- [ ] **Step 1: 前端脚手架文件**

`app/package.json`：
```json
{
  "name": "remote-desktop-app",
  "private": true,
  "version": "0.1.0",
  "type": "module",
  "scripts": {
    "dev": "vite",
    "build": "vite build",
    "tauri": "tauri"
  },
  "dependencies": {
    "@tauri-apps/api": "^2.0.0"
  },
  "devDependencies": {
    "@tauri-apps/cli": "^2.0.0",
    "typescript": "^5.6.0",
    "vite": "^7.0.0"
  }
}
```

`app/vite.config.ts`：
```ts
import { defineConfig } from "vite";

export default defineConfig({
  server: {
    port: 5173,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
});
```

`app/tsconfig.json`：
```json
{
  "compilerOptions": {
    "target": "ES2022",
    "module": "ESNext",
    "moduleResolution": "bundler",
    "strict": true,
    "skipLibCheck": true,
    "noEmit": true
  },
  "include": ["src"]
}
```

`app/index.html`：
```html
<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Remote Desktop M1 回环</title>
    <link rel="stylesheet" href="/src/style.css" />
  </head>
  <body>
    <main>
      <h1>M1 回环远控</h1>
      <p>点击连接后，下方视频显示本机屏幕（镜像属正常）。在视频上移动/点击鼠标、敲键盘，会真实作用于本机。</p>
      <button id="connect">连接回环</button>
      <button id="disconnect" disabled>断开</button>
      <span id="status">未连接</span>
      <video id="screen" autoplay playsinline muted></video>
    </main>
    <script type="module" src="/src/main.ts"></script>
  </body>
</html>
```

`app/src/style.css`：
```css
body { font-family: "Microsoft YaHei UI", sans-serif; margin: 0; background: #1e1f24; color: #eee; }
main { padding: 16px; display: flex; flex-direction: column; gap: 12px; }
button { padding: 8px 16px; font-size: 14px; cursor: pointer; }
#status { margin-left: 8px; color: #8f8; }
video { width: 100%; background: #000; border: 1px solid #444; cursor: crosshair; }
```

- [ ] **Step 2: 写 main.ts（WebRTC + 输入捕获）**

`app/src/main.ts`：
```ts
import { invoke } from "@tauri-apps/api/core";

const video = document.getElementById("screen") as HTMLVideoElement;
const connectBtn = document.getElementById("connect") as HTMLButtonElement;
const disconnectBtn = document.getElementById("disconnect") as HTMLButtonElement;
const statusEl = document.getElementById("status") as HTMLSpanElement;

let pc: RTCPeerConnection | null = null;
let dc: RTCDataChannel | null = null;

function send(ev: unknown) {
  if (dc?.readyState === "open") dc.send(JSON.stringify(ev));
}

function waitIceComplete(pc: RTCPeerConnection): Promise<void> {
  if (pc.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((resolve) => {
    const check = () => {
      if (pc.iceGatheringState === "complete") {
        pc.removeEventListener("icegatheringstatechange", check);
        resolve();
      }
    };
    pc.addEventListener("icegatheringstatechange", check);
    setTimeout(resolve, 3000); // 兜底：3s 后带着已有候选继续
  });
}

async function connect() {
  statusEl.textContent = "连接中…";
  pc = new RTCPeerConnection({ iceServers: [] });
  pc.addTransceiver("video", { direction: "recvonly" });
  dc = pc.createDataChannel("input");
  dc.onopen = () => (statusEl.textContent = "已连接（输入通道就绪）");
  pc.ontrack = (e) => {
    video.srcObject = e.streams[0];
    video.play().catch(() => {});
  };
  pc.oniceconnectionstatechange = () => {
    if (pc?.iceConnectionState === "failed" || pc?.iceConnectionState === "disconnected") {
      statusEl.textContent = "连接断开";
    }
  };

  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await waitIceComplete(pc);
  const answer = await invoke<string>("loopback_connect", { sdp: pc.localDescription!.sdp });
  await pc.setRemoteDescription({ type: "answer", sdp: answer });

  connectBtn.disabled = true;
  disconnectBtn.disabled = false;
}

function disconnect() {
  invoke("loopback_stop").catch(() => {});
  pc?.close();
  pc = null;
  dc = null;
  video.srcObject = null;
  connectBtn.disabled = false;
  disconnectBtn.disabled = true;
  statusEl.textContent = "未连接";
}

connectBtn.addEventListener("click", () => connect().catch((e) => (statusEl.textContent = `失败: ${e}`)));
disconnectBtn.addEventListener("click", disconnect);

// 输入捕获：仅在会话激活时发送
video.addEventListener("mousemove", (e) => {
  const r = video.getBoundingClientRect();
  send({ type: "mouse_move", x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height });
});
video.addEventListener("mousedown", (e) => {
  e.preventDefault();
  send({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: true });
});
video.addEventListener("mouseup", (e) => {
  send({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: false });
});
video.addEventListener("wheel", (e) => {
  e.preventDefault();
  send({ type: "mouse_wheel", dx: e.deltaX, dy: e.deltaY });
}, { passive: false });
video.addEventListener("contextmenu", (e) => e.preventDefault());

window.addEventListener("keydown", (e) => {
  if (!dc || dc.readyState !== "open") return;
  e.preventDefault();
  send({ type: "key", code: e.code, pressed: true });
});
window.addEventListener("keyup", (e) => {
  if (!dc || dc.readyState !== "open") return;
  e.preventDefault();
  send({ type: "key", code: e.code, pressed: false });
});
```

- [ ] **Step 3: Tauri 后端文件**

`app/src-tauri/Cargo.toml`：
```toml
[package]
name = "remote-desktop-app"
version.workspace = true
edition.workspace = true

[lib]
name = "app_lib"
crate-type = ["staticlib", "cdylib", "rlib"]

[build-dependencies]
tauri-build = { version = "2", features = [] }

[dependencies]
tauri = { version = "2", features = [] }
serde = { workspace = true }
serde_json = { workspace = true }
rd-protocol = { workspace = true }
rd-core = { workspace = true }
rd-host = { workspace = true }
```

`app/src-tauri/build.rs`：
```rust
fn main() {
    tauri_build::build()
}
```

`app/src-tauri/tauri.conf.json`：
```json
{
  "$schema": "https://schema.tauri.app/config/2",
  "productName": "remote-desktop",
  "version": "0.1.0",
  "identifier": "com.remotedesktop.dev",
  "build": {
    "beforeDevCommand": "pnpm dev",
    "devUrl": "http://localhost:5173",
    "beforeBuildCommand": "pnpm build",
    "frontendDist": "../dist"
  },
  "app": {
    "windows": [
      { "label": "main", "title": "Remote Desktop M1", "width": 1000, "height": 720 }
    ],
    "security": { "csp": null }
  },
  "bundle": {
    "active": false,
    "targets": "all",
    "icon": ["icons/icon.ico", "icons/icon.png"]
  }
}
```

`app/src-tauri/capabilities/default.json`：
```json
{
  "$schema": "../gen/schemas/desktop-schema.json",
  "identifier": "default",
  "windows": ["main"],
  "permissions": ["core:default"]
}
```

`app/src-tauri/src/main.rs`：
```rust
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    app_lib::run()
}
```

`app/src-tauri/src/lib.rs`：
```rust
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rd_core::capture::{Capture, XcapCapture};
use rd_core::encode::OpenH264Encoder;
use rd_core::input::EnigoInjector;
use rd_host::HostSession;
use tauri::State;

#[derive(Default)]
struct SessionState(Mutex<Option<Arc<AtomicBool>>>);

#[tauri::command]
fn loopback_connect(sdp: String, state: State<SessionState>) -> Result<String, String> {
    let mut guard = state.0.lock().unwrap();
    if guard.is_some() {
        return Err("已有会话在运行".into());
    }
    let capture = XcapCapture::primary().map_err(|e| e.to_string())?;
    let screen = capture.size();
    let injector = Arc::new(Mutex::new(
        EnigoInjector::new(screen).map_err(|e| e.to_string())?,
    ));
    let (session, answer) = HostSession::accept(&sdp).map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        let encoder = match OpenH264Encoder::new(2_000_000, 30) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("encoder init failed: {e}");
                return;
            }
        };
        if let Err(e) = session.run(capture, encoder, injector, stop2, 30) {
            eprintln!("host session ended: {e}");
        }
    });
    *guard = Some(stop);
    Ok(answer)
}

#[tauri::command]
fn loopback_stop(state: State<SessionState>) {
    if let Some(stop) = state.0.lock().unwrap().take() {
        stop.store(true, Ordering::Relaxed);
    }
}

pub fn run() {
    tauri::Builder::default()
        .manage(SessionState::default())
        .invoke_handler(tauri::generate_handler![loopback_connect, loopback_stop])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
```

根 `Cargo.toml` members 改为 `["crates/protocol", "crates/core", "crates/host", "app/src-tauri"]`。

- [ ] **Step 4: 生成图标（Windows 构建需要 icon.ico）**

`app/scripts/make-icon.mjs`（纯 Node，生成 1024x1024 纯色 PNG）：
```js
import { deflateSync } from "node:zlib";
import { writeFileSync } from "node:fs";

const W = 1024, H = 1024;
const raw = Buffer.alloc((W * 4 + 1) * H);
for (let y = 0; y < H; y++) {
  const row = y * (W * 4 + 1);
  raw[row] = 0;
  for (let x = 0; x < W; x++) {
    const i = row + 1 + x * 4;
    raw[i] = 30; raw[i + 1] = 120; raw[i + 2] = 220; raw[i + 3] = 255;
  }
}
function chunk(type, data) {
  const len = Buffer.alloc(4); len.writeUInt32BE(data.length);
  const body = Buffer.concat([Buffer.from(type), data]);
  const crcTable = [];
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    crcTable[n] = c >>> 0;
  }
  let crc = 0xffffffff;
  for (const b of body) crc = crcTable[(crc ^ b) & 0xff] ^ (crc >>> 8);
  crc = (crc ^ 0xffffffff) >>> 0;
  const crcBuf = Buffer.alloc(4); crcBuf.writeUInt32BE(crc);
  return Buffer.concat([len, body, crcBuf]);
}
const ihdr = Buffer.alloc(13);
ihdr.writeUInt32BE(W, 0); ihdr.writeUInt32BE(H, 4);
ihdr[8] = 8; ihdr[9] = 6; // 8bit RGBA
const png = Buffer.concat([
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
  chunk("IHDR", ihdr),
  chunk("IDAT", deflateSync(raw)),
  chunk("IEND", Buffer.alloc(0)),
]);
writeFileSync(new URL("../app-icon.png", import.meta.url), png);
console.log("app-icon.png written");
```

Run:
```bash
cd app && node scripts/make-icon.mjs && pnpm install && pnpm tauri icon app-icon.png
```
Expected: `src-tauri/icons/` 生成 icon.ico/icon.png 等。

- [ ] **Step 5: 编译验证**

Run: `cargo check -p remote-desktop-app`
Expected: 编译通过。

- [ ] **Step 6: 手动验证（spike B 判定 + M1 验收）**

Run: `cd app && pnpm tauri dev`（首次编译较久）
操作与预期：
1. 窗口打开，点「连接回环」→ 状态变「已连接」，video 出现本机屏幕画面（镜像无限递归属正常现象）。**→ webview WebRTC 解码渲染通过（spike B）。**
2. 在 video 上移动鼠标 → 真实光标跟随移动；点击 → 真实点击生效。**→ 输入链路通过。**
3. 打开记事本置于前台，在 video 区域敲键盘 → 字符进入记事本。**→ 键盘链路通过。**
4. 滚轮滚动 → 方向正确（若反了，按 Task 5 注释调整符号）。
5. 光标落点与视频内位置一致（DPI 检查：若偏移，说明 enigo Abs 坐标是逻辑像素而 xcap 是物理像素，需在 EnigoInjector 里除以 scale_factor——记录并修复）。
6. 点「断开」→ 画面停止，状态复位；再点连接可重建。

若 webview 中 `RTCPeerConnection` 不可用（spike B 失败）：记录错误，启用 spec 备选（主控端 Rust 解码 + 原生渲染），更新 spec 风险表后再继续 M2 计划。

- [ ] **Step 7: Commit**

```bash
git add app Cargo.toml
git commit -m "feat(app): Tauri 回环会话页，webview WebRTC 渲染 + 真实输入注入（spike B）"
```

---

### Task 8: M0 spike 报告 + M1 收尾

**Files:**
- Create: `docs/superpowers/spikes/2026-12-22-m0-results.md`

- [ ] **Step 1: 写 spike 报告（填入实测数字）**

```markdown
# M0 技术验证结果（2026-12-22）

| Spike | 结论 | 实测数据 | 备注 |
|---|---|---|---|
| A: str0m H.264 通路 | 通过/失败 | loopback 测试解码帧数、耗时 | 失败则启用 VP8 备选 |
| B: Tauri webview WebRTC | 通过/失败 | 渲染帧率主观评估、DPI 落点检查 | 失败则 Rust 解码备选 |
| C: xcap 捕获帧率 | 通过/风险 | ___ fps（___ ms/frame），分辨率 ___ | <15fps 需换 DXGI |
| D: openh264 1080p 编码 | 通过/风险 | ___ ms/frame，平均 ___ bytes/frame | nasm 是否可用：是/否 |

## 对后续计划的影响
- （按实测填写：默认画质档位、是否需 DXGI、macOS 待验证项）

## M1 验收清单
- [ ] cargo test 全部通过（protocol 4 + core 若干 + host loopback）
- [ ] 回环会话：画面渲染、鼠标移动/点击、键盘输入、滚轮、断开重建
- [ ] DPI 落点一致
```

- [ ] **Step 2: 全量测试**

Run: `cargo test`
Expected: 全部 PASS。

- [ ] **Step 3: Commit**

```bash
git add docs/superpowers/spikes
git commit -m "docs: M0 spike 实测报告与 M1 验收记录"
```

---

## 自查记录（写计划后已执行）

- **Spec 覆盖（M0+M1 范围）**：spike A→Task 6；spike B→Task 7；spike C→Task 3；spike D→Task 4；捕获/编码/输入三 trait→Task 3/4/5；媒体管线+输入回环→Task 6/7。M2-M4 明确不在本计划。
- **类型一致性**：`InputEvent`/`MouseButton`（protocol）在 core::input、host、tests、main.ts 中字段名一致（type/x/y/button/pressed/code/dx/dy）；`Capture::size/capture`、`VideoEncoder::encode/force_keyframe`、`InputInjector::apply` 签名跨 Task 一致；`HostSession::accept/run` 在 Task 6 定义、Task 7 调用一致。
- **已知 API 风险点**均在各 Task 内标注排查方法，无 TBD/占位代码。