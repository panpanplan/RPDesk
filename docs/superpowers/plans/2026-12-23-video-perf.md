# 视频性能优化 实施计划（1080p30 MF 硬编 + DXGI + 异步视频线程）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 被控 1080p30 硬件 H.264（Intel QSV/MediaFoundation）+ DXGI 捕获，异步视频线程解除 str0m pacer 阻塞，openh264+nasm 兜底。

**Architecture:** 异步视频线程独占捕获器+编码器（!Send），MF 走异步 MFT 事件循环、软编走 fps 拉接口，编码帧经 mpsc `video_rx` 送 run loop 写 str0m 视频轨。DXGI（windows-capture，Rgba8）替代 GDI BitBlt；BGRA/RGBA→NV12 供 MF。

**Tech Stack:** windows crate 0.62（MediaFoundation/Com）、windows-capture 2.0（WGC/DXGI）、openh264 0.9（+nasm 兜底）、str0m 0.26、tokio。

**Spec:** `docs/superpowers/specs/2026-12-23-video-perf-design.md`。M1-M4 音频已完成（37 测试绿）。

**门禁：** Task 0 spike 验证 MF 异步硬编在本机（QSV）可行（1080p ≤33ms/帧 + 回环解码）。**不通则停止硬编路径，改方案 C**（openh264+nasm+DXGI+异步线程，Task 1/2/3 仍复用，跳过 Task 4，Task 5 仅软编）。

**已核实 API（2026-12-23，详见 spec §1）：** 硬件 MFT 一律异步；先 SetOutputType 再 SetInputType；输入 NV12/I420 不收 BGRA；输出 Annex-B；MFTEnumEx(HARDWARE) count=0 即无硬件。windows-capture `ColorFormat::Rgba8` 可得 RGBA 帧（与 Capture trait 的 RgbaImage 一致，免 BGRA 转换）。

**常量：** 目标 1920x1080@30fps，码率范围 (500_000, 4_000_000)，初始 2_000_000。NV12 缓冲 = w*h*3/2。

---

## 文件结构

```
crates/core/Cargo.toml          # 加 windows/windows-capture（cfg windows）、nasm 构建
crates/core/build.rs            # 新：探测 nasm（可选，openh264 SIMD）
crates/core/src/color.rs        # 新：rgba_to_nv12（纯函数 TDD）
crates/core/src/video.rs        # 新：软编 fps 视频线程 run_video_loop
crates/core/src/hwenc.rs        # 新（cfg windows）：MfEncoder 异步 MFT
crates/core/src/capture.rs      # 加 DxgiCapture + 最新帧缓冲
crates/core/src/encode.rs       # VideoEncoder 去 Send；openh264 兜底
crates/core/src/lib.rs          # 加 pub mod color/video/hwenc
crates/core/examples/mf_spike.rs    # 新：Task0 MF 异步硬编回环 spike
crates/core/examples/dxgi_bench.rs  # 新：Task0 DXGI 捕获帧率 bench
crates/core/tests/hw_live.rs        # 新：MF 硬编 live 回环（ignore）
crates/host/src/lib.rs          # run 以 video_rx 替换 capture+encoder
crates/host/tests/loopback.rs   # 适配 video_rx（起软编视频线程）
app/src-tauri/src/rtc.rs        # start_host 起视频线程（MF→软编回退）+ 共享码率/关键帧
```

---

### Task 0: Spike 门禁 — MF 异步硬编回环 + DXGI bench

**Files:**
- Modify: `crates/core/Cargo.toml`（加 windows 依赖）
- Create: `crates/core/examples/mf_spike.rs`、`crates/core/examples/dxgi_bench.rs`

- [ ] **Step 1: 加 windows 依赖**

`crates/core/Cargo.toml` `[dependencies]` 加（Windows 专用）：
```toml
[target.'cfg(windows)'.dependencies]
windows = { version = "0.62", features = [
  "Win32_Media_MediaFoundation",
  "Win32_System_Com",
  "Win32_Foundation",
  "Win32_Graphics_Direct3D11",
  "Win32_Graphics_Dxgi_Common",
] }
windows-capture = "2.0"
```
注：windows crate 版本/feature 名以编译为准（spike 调整）；`Win32_Media_KernelStreaming` 若 MF 常量缺失再补。

- [ ] **Step 2: 写 MF 异步硬编 spike**

`crates/core/examples/mf_spike.rs`（完整 best-effort，**spike 代码：API 签名以编译/运行调整**）：
```rust
// MF 异步硬件 H.264 编码 spike：枚举 QSV → 配置 → 事件循环编码测试帧 → openh264 解码验证。
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;

const W: u32 = 1920;
const H: u32 = 1080;

fn main() -> Result<()> {
    unsafe {
        CoInitializeEx(Some(std::ptr::null()), COINIT_MULTITHREADED)?;
        MFStartup(MF_VERSION, MFSTARTUP_FULL as u32)?;

        // 枚举硬件 H.264 编码器
        let output_type = MFCreateMediaType()?;
        output_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        output_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output_type),
            &mut activates,
            &mut count,
        )?;
        if count == 0 {
            println!("NO_HARDWARE_ENCODER");
            MFShutdown()?;
            return Ok(());
        }
        let activate = (*activates).clone().unwrap();
        let transform: IMFTransform = activate.ActivateObject()?;
        println!("hardware encoder activated, count={count}");

        // 解锁异步
        let attrs = transform.GetAttributes()?;
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let events: IMFMediaEventGenerator = transform.cast()?;

        // 输出类型（H264）先设
        let out = MFCreateMediaType()?;
        out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
        MFSetAttributeSize(&out, &MF_MT_FRAME_SIZE, W, H)?;
        MFSetAttributeRatio(&out, &MF_MT_FRAME_RATE, 30, 1)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, 4_000_000)?;
        out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
        transform.SetOutputType(0, &out, 0)?;

        // 输入类型（NV12）后设
        let inp = MFCreateMediaType()?;
        inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        MFSetAttributeSize(&inp, &MF_MT_FRAME_SIZE, W, H)?;
        MFSetAttributeRatio(&inp, &MF_MT_FRAME_RATE, 30, 1)?;
        inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        transform.SetInputType(0, &inp, 0)?;

        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

        // 生成 NV12 测试帧（渐变 Y + 中性 UV）
        let nv12 = make_nv12(W, H);
        let mut annexb: Vec<u8> = Vec::new();
        let mut fed = 0u32;
        let mut got = 0u32;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while got < 5 && std::time::Instant::now() < deadline {
            let ev = events.GetEvent(0)?;
            let ty = ev.GetType()?;
            if ty == METransformNeedInput.0 {
                let sample = MFCreateSample()?;
                let buf = MFCreateMemoryBuffer(nv12.len() as u32)?;
                let mut ptr = PSTR::null();
                let mut max = 0u32; let mut cur = 0u32;
                buf.Lock(&mut ptr, Some(&mut max), Some(&mut cur))?;
                std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr.0, nv12.len());
                buf.Unlock()?;
                buf.SetCurrentLength(nv12.len() as u32)?;
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime(0)?;
                transform.ProcessInput(0, &sample, 0)?;
                fed += 1;
            } else if ty == METransformHaveOutput.0 {
                let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
                let mut status = 0u32;
                let hr = transform.ProcessOutput(0, &mut [out_buf.clone()], &mut status);
                if hr.is_ok() {
                    if let Some(sample) = out_buf.pSample.as_ref() {
                        let buf = sample.ConvertToContiguousBuffer()?;
                        let mut ptr = PSTR::null(); let mut len = 0u32;
                        buf.Lock(&mut ptr, None, Some(&mut len))?;
                        annexb.extend_from_slice(std::slice::from_raw_parts(ptr.0, len as usize));
                        buf.Unlock()?;
                        got += 1;
                    }
                }
            }
        }
        println!("fed={fed} got={got} annexb_bytes={}", annexb.len());

        // openh264 解码验证
        let mut dec = openh264::decoder::Decoder::new().unwrap();
        let mut decoded = 0;
        for nal in openh264::nal_units(&annexb) {
            if let Ok(Some(_)) = dec.decode(nal) { decoded += 1; }
        }
        println!("decoded_frames={decoded}");
        assert!(decoded > 0, "MF output should decode");
        MFShutdown()?;
        Ok(())
    }
}

fn make_nv12(w: u32, h: u32) -> Vec<u8> {
    let mut v = vec![0u8; (w * h * 3 / 2) as usize];
    for y in 0..h { for x in 0..w { v[(y * w + x) as usize] = ((x + y) % 256) as u8; } }
    let uv_off = (w * h) as usize;
    for i in 0..(w * h / 2) as usize { v[uv_off + i] = 128; }
    v
}
```
Run: `cargo run --release -p rd-core --example mf_spike`
Expected: `hardware encoder activated` + `decoded_frames>0`。**若 count=0（NO_HARDWARE）或编译/运行失败 → 记录原因，门禁判定：硬编不可行则转方案 C。** API 签名（PSTR/Lock/ProcessOutput 参数、常量名）以 windows 0.62 实际为准迭代。

- [ ] **Step 3: DXGI 捕获 bench**

`crates/core/examples/dxgi_bench.rs`（spike，API 以 windows-capture 2.0 为准）：
```rust
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    frame::Frame,
    monitor::Monitor,
    settings::{ColorFormat, CursorCaptureSettings, DrawBorderSettings, Settings},
};
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Cap { frames: Arc<Mutex<u32>>, start: Instant }
impl GraphicsCaptureApiHandler for Cap {
    type Flags = Arc<Mutex<u32>>;
    type Error = Box<dyn std::error::Error + Send + Sync>;
    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { frames: ctx.flags, start: Instant::now() })
    }
    fn on_frame_arrived(&mut self, _frame: &mut Frame, _ctrl: windows_capture::capture::InternalCaptureControl) -> Result<(), Self::Error> {
        *self.frames.lock().unwrap() += 1;
        Ok(())
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames = Arc::new(Mutex::new(0u32));
    let mon = Monitor::primary()?;
    let settings = Settings::new(mon, CursorCaptureSettings::WithoutCursor, DrawBorderSettings::WithoutBorder, ColorFormat::Rgba8, frames.clone());
    let _ctrl = windows_capture::capture::Capture::start_free_threaded(settings)?;
    std::thread::sleep(std::time::Duration::from_secs(3));
    let n = *frames.lock().unwrap();
    println!("DXGI captured {n} frames in 3s => {:.1} fps", n as f64 / 3.0);
    Ok(())
}
```
Run: `cargo run --release -p rd-core --example dxgi_bench`
Expected: fps 显著高于 xcap 28fps（目标 ≥60）。`Settings::new` 参数顺序/枚举名以 2.0 实际为准迭代。

- [ ] **Step 4: 记录门禁结论 + Commit**

把 mf_spike（硬编可行/解码帧数/编码耗时）与 dxgi_bench fps 记入临时笔记。
```bash
git add crates/core/Cargo.toml crates/core/examples/mf_spike.rs crates/core/examples/dxgi_bench.rs Cargo.lock
git commit -m "spike(core): MF 异步硬编回环 + DXGI 捕获 bench（门禁验证）"
```
**门禁判定**：硬编回环解码成功且 1080p ≤33ms/帧 → 继续 Task 1-6 硬编路径；否则转方案 C（Task 1/2/3 复用，Task 4 跳过，Task 5 仅软编+nasm）。

---

### Task 1: 异步视频线程架构重构（软编跑通 video_rx 管线）

**Files:**
- Modify: `crates/core/src/encode.rs`（VideoEncoder 去 Send）
- Create: `crates/core/src/video.rs`
- Modify: `crates/core/src/lib.rs`（加 pub mod video;）
- Modify: `crates/host/src/lib.rs`（run 签名 + video_rx 分支）
- Modify: `crates/host/tests/loopback.rs`

- [ ] **Step 1: VideoEncoder trait 去 Send**

`crates/core/src/encode.rs`：
```rust
pub trait VideoEncoder {
    fn encode(&mut self, frame: &RgbaImage) -> Result<Vec<u8>, EncodeError>;
    fn force_keyframe(&mut self);
    fn set_bitrate(&mut self, bps: u32);
}
```
（删除 `: Send`。OpenH264Encoder 仍 Send，但 trait 不约束，供 !Send 的 MfEncoder 线程内独占。）

- [ ] **Step 2: 写软编视频线程 run_video_loop**

`crates/core/src/video.rs`：
```rust
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::capture::Capture;
use crate::encode::VideoEncoder;

/// 软编 fps 拉接口视频线程：按 fps 捕获→编码→送 video_tx。
/// bitrate/keyframe 由 run loop 经共享原子写入（BWE/关键帧请求）。
pub fn run_video_loop<C: Capture, E: VideoEncoder>(
    mut capture: C,
    mut encoder: E,
    stop: Arc<AtomicBool>,
    fps: u32,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::UnboundedSender<Vec<u8>>,
) {
    let interval = Duration::from_millis(1000 / fps.max(1) as u64);
    let mut last = Instant::now() - interval;
    let mut last_key = Instant::now();
    let mut cur_bitrate = bitrate.load(Ordering::Relaxed);
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now.duration_since(last) < interval {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        last = now;
        let target = bitrate.load(Ordering::Relaxed);
        if target != cur_bitrate { encoder.set_bitrate(target); cur_bitrate = target; }
        if keyframe.swap(false, Ordering::Relaxed) || last_key.elapsed() > Duration::from_secs(2) {
            encoder.force_keyframe();
            last_key = Instant::now();
        }
        let img = match capture.capture() { Ok(i) => i, Err(_) => continue };
        if let Ok(data) = encoder.encode(&img) {
            if !data.is_empty() && video_tx.send(data).is_err() { break; }
        }
    }
}
```
`crates/core/src/lib.rs` 加 `pub mod video;`。

- [ ] **Step 3: run 签名以 video_rx 替换 capture+encoder**

`crates/host/src/lib.rs` `run` 签名改为：
```rust
pub async fn run(
    mut self,
    injector: Arc<Mutex<dyn InputInjector>>,
    stop: Arc<AtomicBool>,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    bitrate_range: (u32, u32),
    mut candidate_rx: mpsc::UnboundedReceiver<String>,
    mut audio_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    mut video_rx: mpsc::UnboundedReceiver<Vec<u8>>,
) -> Result<(), HostError>
```
删除 `capture`/`encoder`/`fps` 参数与 inline 捕获/编码块、`last_frame`/`last_keyframe`/`frame_interval`。视频发送改为 select 分支（has_turn 与无 turn 两路都加）：
```rust
Some(data) = video_rx.recv() => {
    if let Some(mid) = self.video_mid {
        if let Some(writer) = self.rtc.writer(mid) {
            let pt = writer.payload_params().nth(0).map(|p| p.pt());
            if let Some(pt) = pt {
                let media_time = (Instant::now() - start).into();
                if let Err(e) = writer.write(pt, Instant::now(), media_time, data) {
                    eprintln!("video write error: {e}");
                }
            }
        }
    }
}
```
`EgressBitrateEstimate` 处理改为写共享原子（不再调 encoder）：
```rust
Event::EgressBitrateEstimate(kind) => {
    let bps = match kind {
        str0m::bwe::BweKind::Twcc { estimate, .. } => estimate.as_u64(),
        str0m::bwe::BweKind::Remb { estimate, .. } => estimate.as_u64(),
        _ => bitrate_range.1 as u64,
    } as u32;
    bitrate.store(bps.clamp(bitrate_range.0, bitrate_range.1), Ordering::Relaxed);
}
Event::KeyframeRequest(_) => { keyframe.store(true, Ordering::Relaxed); }
```
保留 `start`、audio_rx 分支、pacer Timeout 到期投喂逻辑、drain/feed。删除 `use rd_core::capture::Capture; use rd_core::encode::VideoEncoder;`（若不再用）。

- [ ] **Step 4: 回环测试适配 video_rx**

`crates/host/tests/loopback.rs` 第 107-117 行段改为：起软编视频线程喂 video_tx：
```rust
let stop = Arc::new(AtomicBool::new(false));
let stop2 = stop.clone();
let injector = Arc::new(Mutex::new(RecordingInjector::default()));
let inj2 = injector.clone();
let (_cand_tx, cand_rx) = tokio::sync::mpsc::unbounded_channel();
let (_audio_tx, audio_rx) = tokio::sync::mpsc::unbounded_channel();
let (video_tx, video_rx) = tokio::sync::mpsc::unbounded_channel();
let bitrate = Arc::new(std::sync::atomic::AtomicU32::new(1_000_000));
let keyframe = Arc::new(std::sync::atomic::AtomicBool::new(false));
let bit2 = bitrate.clone(); let key2 = keyframe.clone(); let stop3 = stop.clone();
std::thread::spawn(move || {
    let encoder = OpenH264Encoder::new(1_000_000, 30).unwrap();
    rd_core::video::run_video_loop(MockCapture { n: 0 }, encoder, stop3, 30, bit2, key2, video_tx);
});
let host_task = tokio::spawn(async move {
    host.run(inj2, stop2, bitrate, keyframe, (500_000, 4_000_000), cand_rx, audio_rx, video_rx).await
});
```
（MockCapture 是 Send，可在线程内创建；此处直接 move 进去亦可。）

- [ ] **Step 5: 运行回环测试**

Run: `cargo test -p rd-host --test loopback`
Expected: PASS（解码 ≥10 帧 + 输入记录）。若 borrow/签名报错按编译修正。

- [ ] **Step 6: Commit**

```bash
git add crates/core/src/encode.rs crates/core/src/video.rs crates/core/src/lib.rs crates/host/src/lib.rs crates/host/tests/loopback.rs
git commit -m "refactor(host): 异步视频线程 video_rx 管线，解除 run loop 捕获/编码阻塞"
```

---

### Task 2: RGBA→NV12 色彩转换（纯函数 TDD）

**Files:**
- Create: `crates/core/src/color.rs`
- Modify: `crates/core/src/lib.rs`（加 pub mod color;）

- [ ] **Step 1: 写失败测试**

`crates/core/src/color.rs`：
```rust
/// RGBA8 → NV12（Y 平面 w*h + 交错 UV w*h/2）。BT.601 limited range。
pub fn rgba_to_nv12(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let _ = (rgba, w, h);
    todo!()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_size_and_white() {
        // 2x2 纯白 RGBA
        let rgba = vec![255u8; 2 * 2 * 4];
        let nv12 = rgba_to_nv12(&rgba, 2, 2);
        assert_eq!(nv12.len(), (2 * 2 * 3 / 2) as usize); // 6
        // 白 Y≈235（limited），UV≈128
        assert!(nv12[0] >= 230 && nv12[0] <= 240, "Y={}", nv12[0]);
        assert_eq!(nv12[4], 128); // U
        assert_eq!(nv12[5], 128); // V
    }

    #[test]
    fn nv12_black() {
        let rgba = vec![0u8; 4 * 4 * 4];
        let nv12 = rgba_to_nv12(&rgba, 4, 4);
        assert_eq!(nv12.len(), (4 * 4 * 3 / 2) as usize);
        assert!(nv12[0] <= 20, "black Y={}", nv12[0]); // ≈16
        assert_eq!(nv12[16], 128);
        assert_eq!(nv12[17], 128);
    }
}
```
`crates/core/src/lib.rs` 加 `pub mod color;`。

- [ ] **Step 2: 运行验证失败**

Run: `cargo test -p rd-core color`
Expected: FAIL（todo! panic）。

- [ ] **Step 3: 实现转换**

替换 `rgba_to_nv12`：
```rust
pub fn rgba_to_nv12(rgba: &[u8], w: u32, h: u32) -> Vec<u8> {
    let w = w as usize; let h = h as usize;
    let mut out = vec![0u8; w * h * 3 / 2];
    let uv_off = w * h;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let r = rgba[i] as f32; let g = rgba[i + 1] as f32; let b = rgba[i + 2] as f32;
            // BT.601 limited range
            let yy = (0.257 * r + 0.504 * g + 0.098 * b + 16.0).round().clamp(0.0, 255.0);
            out[y * w + x] = yy as u8;
            if x % 2 == 0 && y % 2 == 0 {
                let u = (-0.148 * r - 0.291 * g + 0.439 * b + 128.0).round().clamp(0.0, 255.0);
                let v = (0.439 * r - 0.368 * g - 0.071 * b + 128.0).round().clamp(0.0, 255.0);
                let uv = uv_off + (y / 2) * w + x;
                out[uv] = u as u8;
                out[uv + 1] = v as u8;
            }
        }
    }
    out
}
```

- [ ] **Step 4: 运行验证通过**

Run: `cargo test -p rd-core color`
Expected: 2 PASS。

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/color.rs crates/core/src/lib.rs
git commit -m "feat(core): RGBA→NV12 色彩转换（BT.601，供 MF 硬编）"
```

---

### Task 3: DXGI 捕获后端（DxgiCapture + 最新帧缓冲）

**Files:**
- Modify: `crates/core/src/capture.rs`
- Create: `crates/core/tests/dxgi_live.rs`

- [ ] **Step 1: 加 DxgiCapture**

`crates/core/src/capture.rs` 追加（`#[cfg(windows)]`，API 以 windows-capture 2.0 为准 spike 调整）：
```rust
#[cfg(windows)]
pub use dxgi::DxgiCapture;

#[cfg(windows)]
mod dxgi {
    use super::*;
    use std::sync::{Arc, Mutex};
    use windows_capture::{
        capture::{Context, Capture, GraphicsCaptureApiHandler, InternalCaptureControl},
        frame::Frame,
        monitor::Monitor,
        settings::{ColorFormat, CursorCaptureSettings, DrawBorderSettings, Settings},
    };

    struct Shared { latest: Arc<Mutex<Option<RgbaImage>>> }

    struct Handler { latest: Arc<Mutex<Option<RgbaImage>>> }
    impl GraphicsCaptureApiHandler for Handler {
        type Flags = Arc<Mutex<Option<RgbaImage>>>;
        type Error = Box<dyn std::error::Error + Send + Sync>;
        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            Ok(Self { latest: ctx.flags })
        }
        fn on_frame_arrived(&mut self, frame: &mut Frame, _ctrl: InternalCaptureControl) -> Result<(), Self::Error> {
            let w = frame.width(); let h = frame.height();
            let buf = frame.as_nopadding_buffer().map_err(|e| CaptureError::Xcap(e.to_string()))?;
            // ColorFormat::Rgba8 → RGBA8
            if let Some(img) = RgbaImage::from_raw(w, h, buf.to_vec()) {
                *self.latest.lock().unwrap() = Some(img);
            }
            Ok(())
        }
    }

    /// DXGI/WGC 捕获：后台推帧入最新帧缓冲，capture() 取最新（无帧阻塞等首帧）。
    pub struct DxgiCapture {
        latest: Arc<Mutex<Option<RgbaImage>>>,
        size: (u32, u32),
        _ctrl: Capture<Handler>,
    }
    impl DxgiCapture {
        pub fn primary() -> Result<Self, CaptureError> {
            let mon = Monitor::primary().map_err(|e| CaptureError::Xcap(e.to_string()))?;
            let size = (mon.width().map_err(|e| CaptureError::Xcap(e.to_string()))?,
                        mon.height().map_err(|e| CaptureError::Xcap(e.to_string()))?);
            let latest = Arc::new(Mutex::new(None));
            let settings = Settings::new(mon, CursorCaptureSettings::WithoutCursor, DrawBorderSettings::WithoutBorder, ColorFormat::Rgba8, latest.clone());
            let ctrl = Capture::start_free_threaded(settings).map_err(|e| CaptureError::Xcap(e.to_string()))?;
            Ok(Self { latest, size, _ctrl: ctrl })
        }
    }
    impl Capture for DxgiCapture {
        fn size(&self) -> Result<(u32, u32), CaptureError> { Ok(self.size) }
        fn capture(&mut self) -> Result<RgbaImage, CaptureError> {
            loop {
                if let Some(img) = self.latest.lock().unwrap().clone() { return Ok(img); }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}
```
注：`Capture<Handler>` 返回类型/`start_free_threaded` 签名、`frame.width()/as_nopadding_buffer` 以 2.0 实际为准（Task 0 dxgi_bench 已验证）。`_ctrl` 持有以保活后台捕获。

- [ ] **Step 2: live 测试**

`crates/core/tests/dxgi_live.rs`：
```rust
#![cfg(windows)]
use rd_core::capture::{Capture, DxgiCapture};

#[test]
#[ignore = "needs display; run --ignored"]
fn dxgi_captures_nonempty() {
    let mut cap = DxgiCapture::primary().expect("dxgi start");
    let (w, h) = cap.size().unwrap();
    assert!(w > 0 && h > 0);
    let img = cap.capture().unwrap();
    assert_eq!((img.width(), img.height()), (w, h));
}
```
Run: `cargo test -p rd-core --test dxgi_live -- --ignored`
Expected: PASS。

- [ ] **Step 3: Commit**

```bash
git add crates/core/src/capture.rs crates/core/tests/dxgi_live.rs
git commit -m "feat(core): DXGI/WGC 捕获后端 + 最新帧缓冲（xcap 兜底保留）"
```

---

### Task 4: MF 异步硬件编码器（MfEncoder）

**Files:**
- Create: `crates/core/src/hwenc.rs`
- Modify: `crates/core/src/lib.rs`（加 `#[cfg(windows)] pub mod hwenc;`）
- Create: `crates/core/tests/hw_live.rs`

**前提：** Task 0 spike 已通过（硬编可行）。否则跳过本 Task（方案 C）。

- [ ] **Step 1: 写 MfEncoder（复用 spike 验证的流程）**

`crates/core/src/hwenc.rs`（`#[cfg(windows)]`，把 Task 0 spike 的初始化/事件流程封装为结构体；签名以 spike 验证为准）：
```rust
use windows::core::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::*;

#[derive(Debug, thiserror::Error)]
pub enum HwError {
    #[error("no hardware encoder")]
    NoHardware,
    #[error("mf: {0}")]
    Mf(String),
}

pub enum MfEvent { NeedInput, HaveOutput, Other }

/// 异步硬件 H.264 编码器（线程内独占，!Send）。事件驱动：next_event/process_input/process_output。
pub struct MfEncoder {
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    w: u32, h: u32,
}

impl MfEncoder {
    pub fn new(w: u32, h: u32, fps: u32, bitrate: u32) -> Result<Self, HwError> {
        unsafe {
            CoInitializeEx(Some(std::ptr::null()), COINIT_MULTITHREADED).map_err(|e| HwError::Mf(e.to_string()))?;
            MFStartup(MF_VERSION, MFSTARTUP_FULL as u32).map_err(|e| HwError::Mf(e.to_string()))?;
            let out_type = MFCreateMediaType().map_err(|e| HwError::Mf(e.to_string()))?;
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| HwError::Mf(e.to_string()))?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| HwError::Mf(e.to_string()))?;
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, None, Some(&out_type), &mut activates, &mut count)
                .map_err(|e| HwError::Mf(e.to_string()))?;
            if count == 0 { return Err(HwError::NoHardware); }
            let activate = (*activates).clone().unwrap();
            let transform: IMFTransform = activate.ActivateObject().map_err(|e| HwError::Mf(e.to_string()))?;
            let attrs = transform.GetAttributes().map_err(|e| HwError::Mf(e.to_string()))?;
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1).map_err(|e| HwError::Mf(e.to_string()))?;
            let events: IMFMediaEventGenerator = transform.cast().map_err(|e| HwError::Mf(e.to_string()))?;

            let out = MFCreateMediaType().map_err(|e| HwError::Mf(e.to_string()))?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| HwError::Mf(e.to_string()))?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264).map_err(|e| HwError::Mf(e.to_string()))?;
            MFSetAttributeSize(&out, &MF_MT_FRAME_SIZE, w, h).map_err(|e| HwError::Mf(e.to_string()))?;
            MFSetAttributeRatio(&out, &MF_MT_FRAME_RATE, fps, 1).map_err(|e| HwError::Mf(e.to_string()))?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate).map_err(|e| HwError::Mf(e.to_string()))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| HwError::Mf(e.to_string()))?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32).map_err(|e| HwError::Mf(e.to_string()))?;
            transform.SetOutputType(0, &out, 0).map_err(|e| HwError::Mf(e.to_string()))?;

            let inp = MFCreateMediaType().map_err(|e| HwError::Mf(e.to_string()))?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| HwError::Mf(e.to_string()))?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).map_err(|e| HwError::Mf(e.to_string()))?;
            MFSetAttributeSize(&inp, &MF_MT_FRAME_SIZE, w, h).map_err(|e| HwError::Mf(e.to_string()))?;
            MFSetAttributeRatio(&inp, &MF_MT_FRAME_RATE, fps, 1).map_err(|e| HwError::Mf(e.to_string()))?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).map_err(|e| HwError::Mf(e.to_string()))?;
            transform.SetInputType(0, &inp, 0).map_err(|e| HwError::Mf(e.to_string()))?;

            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).map_err(|e| HwError::Mf(e.to_string()))?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0).map_err(|e| HwError::Mf(e.to_string()))?;
            Ok(Self { transform, events, w, h })
        }
    }

    /// 阻塞取下一事件。
    pub fn next_event(&self) -> Result<MfEvent, HwError> {
        unsafe {
            let ev = self.events.GetEvent(0).map_err(|e| HwError::Mf(e.to_string()))?;
            let ty = ev.GetType().map_err(|e| HwError::Mf(e.to_string()))?;
            Ok(if ty == METransformNeedInput.0 { MfEvent::NeedInput }
               else if ty == METransformHaveOutput.0 { MfEvent::HaveOutput }
               else { MfEvent::Other })
        }
    }

    /// NeedInput 时喂 NV12 帧。
    pub fn process_input(&self, nv12: &[u8]) -> Result<(), HwError> {
        unsafe {
            let sample = MFCreateSample().map_err(|e| HwError::Mf(e.to_string()))?;
            let buf = MFCreateMemoryBuffer(nv12.len() as u32).map_err(|e| HwError::Mf(e.to_string()))?;
            let mut ptr = windows::core::PSTR::null(); let mut max = 0u32; let mut cur = 0u32;
            buf.Lock(&mut ptr, Some(&mut max), Some(&mut cur)).map_err(|e| HwError::Mf(e.to_string()))?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr.0, nv12.len());
            buf.Unlock().map_err(|e| HwError::Mf(e.to_string()))?;
            buf.SetCurrentLength(nv12.len() as u32).map_err(|e| HwError::Mf(e.to_string()))?;
            sample.AddBuffer(&buf).map_err(|e| HwError::Mf(e.to_string()))?;
            self.transform.ProcessInput(0, &sample, 0).map_err(|e| HwError::Mf(e.to_string()))?;
            Ok(())
        }
    }

    /// HaveOutput 时取 Annex-B 码流。
    pub fn process_output(&self) -> Result<Vec<u8>, HwError> {
        unsafe {
            let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
            let mut status = 0u32;
            self.transform.ProcessOutput(0, &mut [out_buf.clone()], &mut status).map_err(|e| HwError::Mf(e.to_string()))?;
            let sample = out_buf.pSample.as_ref().ok_or(HwError::Mf("no sample".into()))?;
            let buf = sample.ConvertToContiguousBuffer().map_err(|e| HwError::Mf(e.to_string()))?;
            let mut ptr = windows::core::PSTR::null(); let mut len = 0u32;
            buf.Lock(&mut ptr, None, Some(&mut len)).map_err(|e| HwError::Mf(e.to_string()))?;
            let data = std::slice::from_raw_parts(ptr.0, len as usize).to_vec();
            buf.Unlock().map_err(|e| HwError::Mf(e.to_string()))?;
            Ok(data)
        }
    }

    pub fn force_keyframe(&self) {
        unsafe { if let Ok(api) = self.transform.cast::<ICodecAPI>() {
            let _ = api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &windows::core::VARIANT::from(1u32));
        }}
    }
    pub fn set_bitrate(&self, bps: u32) {
        unsafe { if let Ok(api) = self.transform.cast::<ICodecAPI>() {
            let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &windows::core::VARIANT::from(bps));
        }}
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) { unsafe { let _ = MFShutdown(); } }
}
```
`crates/core/src/lib.rs` 加 `#[cfg(windows)] pub mod hwenc;`。
注：`ICodecAPI`/`VARIANT`/`ProcessOutput` 切片参数/`MFT_OUTPUT_DATA_BUFFER` 字段以 windows 0.62 实际为准（Task 0 spike 已验证核心流程）。

- [ ] **Step 2: live 回环测试**

`crates/core/tests/hw_live.rs`：
```rust
#![cfg(windows)]
use rd_core::color::rgba_to_nv12;
use rd_core::hwenc::{MfEncoder, MfEvent};

#[test]
#[ignore = "needs GPU hardware encoder; run --ignored"]
fn mf_encodes_and_decodes() {
    let (w, h) = (1920, 1080);
    let enc = MfEncoder::new(w, h, 30, 4_000_000).expect("hw encoder");
    let rgba = vec![128u8; (w * h * 4) as usize];
    let nv12 = rgba_to_nv12(&rgba, w, h);
    let mut annexb = Vec::new();
    let mut got = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while got < 5 && std::time::Instant::now() < deadline {
        match enc.next_event().unwrap() {
            MfEvent::NeedInput => enc.process_input(&nv12).unwrap(),
            MfEvent::HaveOutput => { annexb.extend(enc.process_output().unwrap()); got += 1; }
            MfEvent::Other => {}
        }
    }
    let mut dec = openh264::decoder::Decoder::new().unwrap();
    let mut decoded = 0;
    for nal in openh264::nal_units(&annexb) {
        if let Ok(Some(_)) = dec.decode(nal) { decoded += 1; }
    }
    assert!(decoded > 0, "MF output should decode, got {got} outputs");
}
```
Run: `cargo test -p rd-core --test hw_live -- --ignored`
Expected: PASS。

- [ ] **Step 3: Commit**

```bash
git add crates/core/src/hwenc.rs crates/core/src/lib.rs crates/core/tests/hw_live.rs
git commit -m "feat(core): MediaFoundation 异步硬件 H.264 编码器（事件驱动）"
```

---

### Task 5: 回退链 + MF 视频循环 + app 联调

**Files:**
- Modify: `crates/core/src/video.rs`（加 MF 事件循环 run_mf_video_loop）
- Modify: `app/src-tauri/src/rtc.rs`（start_host 视频线程 + 共享原子）

- [ ] **Step 1: MF 视频事件循环**

`crates/core/src/video.rs` 追加（`#[cfg(windows)]`）：
```rust
#[cfg(windows)]
pub fn run_mf_video_loop<C: Capture>(
    mut capture: C,
    enc: crate::hwenc::MfEncoder,
    stop: Arc<AtomicBool>,
    bitrate: Arc<AtomicU32>,
    keyframe: Arc<AtomicBool>,
    video_tx: mpsc::Sender<Vec<u8>>,
) {
    use crate::hwenc::MfEvent;
    let mut cur_bitrate = bitrate.load(Ordering::Relaxed);
    let mut last_key = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let target = bitrate.load(Ordering::Relaxed);
        if target != cur_bitrate { enc.set_bitrate(target); cur_bitrate = target; }
        if keyframe.swap(false, Ordering::Relaxed) || last_key.elapsed() > Duration::from_secs(2) {
            enc.force_keyframe(); last_key = Instant::now();
        }
        match enc.next_event() {
            Ok(MfEvent::NeedInput) => {
                let img = match capture.capture() { Ok(i) => i, Err(_) => continue };
                let nv12 = crate::color::rgba_to_nv12(img.as_raw(), img.width(), img.height());
                if enc.process_input(&nv12).is_err() { break; }
            }
            Ok(MfEvent::HaveOutput) => {
                if let Ok(data) = enc.process_output() {
                    if !data.is_empty() {
                        match video_tx.try_send(data) {
                            Ok(()) => {}
                            Err(mpsc::error::TrySendError::Full(_)) => {} // 丢帧保实时
                            Err(mpsc::error::TrySendError::Closed(_)) => break,
                        }
                    }
                }
            }
            Ok(MfEvent::Other) => {}
            Err(_) => break,
        }
    }
}
```

- [ ] **Step 2: start_host 视频线程（MF→软编回退 + DXGI→xcap 回退）**

先在 `crates/core/src/capture.rs` 加 trait 对象支持（供回退链类型擦除）：
```rust
impl Capture for Box<dyn Capture> {
    fn size(&self) -> Result<(u32, u32), CaptureError> { (**self).size() }
    fn capture(&mut self) -> Result<RgbaImage, CaptureError> { (**self).capture() }
}
```
`app/src-tauri/src/rtc.rs` 顶部确保 `use rd_core::capture::Capture;`。start_host 的 block_on 内，host.run 之前（替换原 capture/encoder 创建）：
```rust
let (video_tx, video_rx) = mpsc::channel(4); // bounded：满则丢帧保实时（Task 1 审查决策）
let bitrate = Arc::new(std::sync::atomic::AtomicU32::new(2_000_000));
let keyframe = Arc::new(std::sync::atomic::AtomicBool::new(false));
let v_stop = stop.clone(); let v_bit = bitrate.clone(); let v_key = keyframe.clone();
std::thread::spawn(move || {
    let target = (1920, 1080);
    // 捕获：DXGI 优先，xcap 兜底；Box<dyn Capture> 擦除类型，均缩放 1080p
    let capture: Box<dyn Capture> = {
        #[cfg(windows)]
        {
            match rd_core::capture::DxgiCapture::primary() {
                Ok(c) => Box::new(rd_core::capture::ScaledCapture::new(c, target)),
                Err(_) => match rd_core::capture::XcapCapture::primary() {
                    Ok(c) => Box::new(rd_core::capture::ScaledCapture::new(c, target)),
                    Err(_) => return,
                },
            }
        }
        #[cfg(not(windows))]
        {
            match rd_core::capture::XcapCapture::primary() {
                Ok(c) => Box::new(rd_core::capture::ScaledCapture::new(c, target)),
                Err(_) => return,
            }
        }
    };
    // 编码器：MF 硬编优先（事件循环），openh264 软编兜底（fps 拉接口）
    #[cfg(windows)]
    if let Ok(enc) = rd_core::hwenc::MfEncoder::new(target.0, target.1, 30, v_bit.load(Ordering::Relaxed)) {
        rd_core::video::run_mf_video_loop(capture, enc, v_stop, v_bit, v_key, video_tx);
        return;
    }
    let enc = match rd_core::encode::OpenH264Encoder::new(v_bit.load(Ordering::Relaxed), 30) {
        Ok(e) => e, Err(_) => return,
    };
    rd_core::video::run_video_loop(capture, enc, v_stop, 30, v_bit, v_key, video_tx);
});
```
host.run 调用改为：
```rust
if let Err(e) = host.run(injector, stop, bitrate, keyframe, (500_000, 4_000_000), cand_rx, audio_rx, video_rx).await {
    eprintln!("host run ended: {e}");
}
```
注：MF 分支 move `capture` 后 `return`（发散），故 fallthrough 软编分支仍可用 `capture`，编译通过。`Box<dyn Capture>` 无 Send 约束，线程内创建使用合法。

- [ ] **Step 3: 编译 + 回环测试**

Run: `cargo check -p remote-desktop-app && cargo test -p rd-host`
Expected: 编译通过 + 回环 PASS。

- [ ] **Step 4: Commit**

```bash
git add crates/core/src/video.rs app/src-tauri/src/rtc.rs
git commit -m "feat(app): 视频线程 MF硬编→软编回退 + DXGI→xcap回退 + BWE/关键帧共享"
```

---

### Task 6: 全量验收 + E2E + spike 报告

**Files:**
- Create: `docs/superpowers/spikes/2026-12-23-video-perf-results.md`

- [ ] **Step 1: nasm 兜底提速（方案 C 必做；硬编路径可选）**

安装 nasm（`winget install nasm` 或官网），确认 openh264 构建启用 SIMD。重跑 `cargo run --release -p rd-core --example encode_bench -- 1920 1080`，记录提速（目标 ~18ms/帧）。若未自动启用，检查 openh264 crate 的 nasm 探测。

- [ ] **Step 2: 全量测试**

Run: `cargo test`
Expected: 既有 37 + color 2 + 新增绿。

- [ ] **Step 3: E2E**

双实例连接（信令服务器 + vite + 两 app 实例，RD_DATA_DIR 区分）。被控 1080p 屏幕 → 主控渲染。用浏览器 getStats `framesDecoded` 增速实测 fps（目标 ≥25）；任务管理器看被控 CPU 占用（硬编应显著低于软编）；播放系统声音验证音频不回归 + 静音。

- [ ] **Step 4: 写报告 + Commit**

记录：spike 门禁结论、DXGI fps、MF/软编 1080p ms/帧、E2E fps/CPU、音频不回归。
```bash
git add docs
git commit -m "docs: 视频性能优化验收报告（1080p30 硬编/软编 + DXGI + 异步线程）"
```

---

## 自查记录

- **Spec 覆盖**：异步视频线程→Task1；DXGI→Task3；色彩转换→Task2；MF 硬编→Task4；回退链+BWE/关键帧→Task5；spike 门禁→Task0；验收→Task6。nasm 兜底→Task6 Step1。
- **类型一致性**：`run_video_loop<C,E>`/`run_mf_video_loop<C>` 跨 core/app；`MfEncoder::{new,next_event,process_input,process_output,force_keyframe,set_bitrate}`、`MfEvent::{NeedInput,HaveOutput,Other}`、`rgba_to_nv12`、`DxgiCapture::primary` 跨任务一致；run 签名 `(injector,stop,bitrate,keyframe,bitrate_range,cand_rx,audio_rx,video_rx)` 在 Task1/5/回环测试一致。
- **已知 API 风险**：windows 0.62 MF 签名（PSTR/Lock/ProcessOutput/ICodecAPI/VARIANT）、windows-capture 2.0 Settings/Frame API——Task 0 spike 验证，后续 Task 复用验证结果。
- **门禁回退**：Task 0 硬编不通 → 方案 C（Task1/2/3 复用，跳 Task4，Task5 仅软编+nasm）。
- **音频不回归**：run 保留 audio_rx 与 pacer Timeout 投喂；视频改 video_rx 并列分支。
- **类型擦除**：Task5 回退链用 `Box<dyn Capture>`（capture.rs 加 impl）统一 DXGI/xcap 类型；MF 分支 move 后 return 发散，软编 fallthrough 仍可用 capture。