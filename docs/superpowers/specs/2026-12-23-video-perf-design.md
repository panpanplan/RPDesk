# 视频性能优化 设计文档（M4 子项目 · 1080p30 硬编）

日期：2026-12-23
状态：设计已与用户确认
上游：`2026-12-22-remote-desktop-design.md`（M4 产品化子项目）。M1-M4 音频已完成（37 测试绿）。

## 1. 目标与决策

被控端 1080p30 硬件 H.264 编码 → 主控浏览器实时渲染，CPU 占用显著低于软编。

| 决策点 | 结论 |
|---|---|
| 性能目标 | 1080p30（当前 release 约 14fps@720p） |
| 编码 | Windows MediaFoundation 硬件 H.264（Intel QSV），openh264+nasm 软编兜底 |
| 捕获 | windows-capture（WGC/DXGI Desktop Duplication）替代 xcap GDI BitBlt |
| 架构 | 异步视频线程独占捕获+编码，mpsc 送 run loop；解除对 str0m pacer 的阻塞 |
| 平台 | Windows 先行；macOS VideoToolbox 后续按 trait 扩展 |
| 风险门禁 | Task 0 spike 验证异步 MF 硬编可行；不通则回退方案 C（软编+nasm+DXGI） |

### 实测基线（release，本机 1920x1080 / Intel UHD 630）
- xcap GDI BitBlt 捕获：35.6ms/帧（28fps 上限）。
- openh264 无 nasm：720p 24.4ms（41fps）、1080p 53.6ms（18fps）。
- 当前 app 串行「捕获1080p→缩放720p→编码」≈70ms/帧 ≈14fps，且 inline 阻塞 run loop。
- debug 构建编码 ~1.2s/帧 是调试假象，非真实性能。

### 关键 API 事实（2026-12-23 核实）
- **硬件 MFT 一律异步**：Intel QSV 硬编须走异步 MFT 事件模型；同步 `CLSID_CMSH264EncoderMFT` 是微软软编，非硬件。
- windows crate（0.62+）features：`Win32_Media_MediaFoundation`、`Win32_System_Com`、`Win32_Foundation`；硬件路径加 `Win32_Graphics_Direct3D11`、`Win32_Graphics_Dxgi_Common`。
- 硬件枚举：`MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE|MFT_ENUM_FLAG_SORTANDFILTER, NULL, &{MFMediaType_Video, MFVideoFormat_H264}, &ppActivate, &count)` → `IMFActivate::ActivateObject` → `IMFTransform`。count=0 表示无硬件。
- 类型设置：**先 SetOutputType 再 SetInputType**（否则 `MF_E_TRANSFORM_TYPE_NOT_SET`）。输出 `MFVideoFormat_H264`；输入 NV12（硬件首选）或 I420，**不收 BGRA**。`MFSetAttributeSize(MF_MT_FRAME_SIZE,w,h)`、`MFSetAttributeRatio(MF_MT_FRAME_RATE,30,1)`、`MF_MT_AVG_BITRATE`、`MF_MT_INTERLACE_MODE=Progressive`、`MF_MT_MPEG2_PROFILE`。
- 异步流程：`GetAttributes→SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK,1)`；QI `IMFMediaEventGenerator`；`ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM)`；`GetEvent` 循环：`METransformNeedInput`→`ProcessInput`、`METransformHaveOutput`→`ProcessOutput`（其余时机 ProcessOutput 返 `E_UNEXPECTED`）。
- 输出 = Annex-B（0x000001 起始码，SPS/PPS 在 IDR 前及 `MF_MT_MPEG_SEQUENCE_HEADER`）。
- 强制关键帧 `ICodecAPI::SetValue(CODECAPI_AVEncVideoForceKeyFrame, VT_UI4=1)`；动态码率 `SetValue(CODECAPI_AVEncCommonMeanBitRate)`（Win8+）。
- 初始化 `CoInitializeEx` + `MFStartup(MF_VERSION,0)`，清理 `MFShutdown`。
- windows-capture 2.0.1：`Settings::new(item, CursorCaptureSettings, DrawBorderSettings, SecondaryWindowSettings, MinimumUpdateIntervalSettings, DirtyRegionSettings, ColorFormat::Bgra8, flags)`；`impl GraphicsCaptureApiHandler{type Flags;type Error;fn new(Context<Flags>);fn on_frame_arrived(&mut Frame, InternalCaptureControl);fn on_closed}`；`Capture::start_free_threaded(settings)` 后台；`Monitor::primary()`；`frame.buffer()?→&[u8]`（BGRA8）、`frame.width()/height()`、`as_nopadding_buffer` 去 stride。宣称 240FPS+。
- 参考：FFmpeg `mfenc.c`（同步+异步硬编）、MS H.264 Video Encoder / Asynchronous MFTs / Hardware MFTs 文档。

## 2. 范围

**包含**：异步视频线程架构重构、DXGI 捕获后端、MediaFoundation 异步硬件 H.264 编码、BGRA→NV12 转换、openh264+nasm 兜底、BWE 码率联动与关键帧、回环测试适配、E2E 验收。
**不包含**：macOS VideoToolbox（后续）、H.265/AV1、多显示器选择 UI、硬编解码（主控浏览器自带）、隐私屏。

## 3. 架构与组件

```
被控：WGC/DXGI 回调 → 最新帧缓冲(Mutex<Option<BGRA帧>>)
      异步视频线程：GetEvent 循环
        METransformNeedInput → 取最新帧 → BGRA→NV12 → ProcessInput
        METransformHaveOutput → ProcessOutput(Annex-B) → mpsc video_tx
      run loop：video_rx select 分支 → str0m writer.write(video_mid, pt, wallclock, 90kHz, annexb)
主控：浏览器 recvonly H.264 解码渲染（不变）
```

- `crates/core/src/hwenc.rs`（新，`#[cfg(windows)]`）：`MfEncoder`。
  - `MfEncoder::new(w,h,fps,bitrate) -> Result<Self>`：CoInitializeEx/MFStartup（线程内）、MFTEnumEx 枚举硬件、ActivateObject、解锁异步、SetOutputType(H264)/SetInputType(NV12)、配置帧尺寸/帧率/码率/profile、START_OF_STREAM。无硬件返 `Error::NoHardware`。
  - **事件驱动原生接口**（异步 MFT 有帧延迟，输出可能滞后输入，不做假同步封装以免死锁）：`next_event() -> MfEvent`（阻塞 GetEvent）、`process_input(nv12: &[u8])`（NeedInput 时喂帧）、`process_output() -> Result<Vec<u8>>`（HaveOutput 时取 Annex-B）。视频线程跑事件循环：NeedInput→取最新帧喂入，HaveOutput→取码流送 channel。
  - `force_keyframe()`/`set_bitrate(bps)`：ICodecAPI SetValue。
  - Drop：MFShutdown。COM 指针 !Send → 编码器线程内独占。`MfEncoder` 不实现 `VideoEncoder` trait（该 trait 仅供软编兜底的 fps 拉接口）。
- `crates/core/src/capture.rs`：
  - `DxgiCapture`：windows-capture `start_free_threaded` 推帧入 `Arc<Mutex<Option<Frame>>>`（最新帧，丢旧）；`Capture::capture()` 取最新帧（无帧时阻塞等待或返回上一帧）。`Capture::size()` 返回显示器尺寸。
  - 保留 `XcapCapture`（GDI 兜底）、`ScaledCapture`（>1080p 时缩放）。
- `crates/core/src/encode.rs`：`VideoEncoder` trait 去掉 `: Send`（线程内独占，无需跨线程）；`OpenH264Encoder` 兜底（启用 nasm SIMD）。
- `crates/core/src/color.rs`（新）：BGRA→NV12 转换（优先 libyuv crate；不可用则手写标量）。spike 确认 QSV 是否接受 I420，若接受可复用 openh264 `YUVBuffer` RGBA→I420。
- `crates/host/src/lib.rs`：`run` 签名以 `video_rx: mpsc::UnboundedReceiver<Vec<u8>>` 替换 `capture+encoder`；select 加视频分支（has_turn/无 turn 两路），写 video_mid（90kHz media_time，复用现有逻辑）；移除 inline 捕获/编码与周期关键帧（移入视频线程）。
- `app/src-tauri/src/rtc.rs`：`start_host` 起视频线程——创建 DxgiCapture（失败回退 XcapCapture）+ 编码器（MfEncoder 失败回退 OpenH264Encoder）。两种驱动模式：MF 走事件循环（NeedInput 喂最新帧/HaveOutput 送码流）；软编走 fps 定时拉接口（取帧→转换→encode→send）。均经 `video_tx.send` 送 run loop，传 `video_rx` 给 run。视频线程内处理周期关键帧与 BWE 码率（经共享 AtomicU32 目标码率 + 关键帧标志）。

## 4. 数据流

### 4.1 帧节奏
- WGC 回调持续填最新帧缓冲（仅留最新，丢旧帧保实时）。
- 异步 MFT 的 NeedInput 事件驱动编码节奏（硬件按 fps 索取帧）；视频线程取最新帧喂入。
- media_time 用 90kHz 视频时钟（run loop 按写入时刻换算，沿用 M1 逻辑）；wallclock=Instant::now()。

### 4.2 码率与关键帧
- run loop 收 `EgressBitrateEstimate` → 钳制 (500k,4M) → 写共享 `AtomicU32` 目标码率；视频线程编码前读取并 `set_bitrate`（MF 动态/软编重建）。
- `KeyframeRequest` 事件 + 周期 2s → 共享原子标志 → 视频线程 `force_keyframe`。

### 4.3 色彩转换
- 捕获 BGRA8 → NV12（Y 平面 + 交错 UV）。libyuv `ARGBToNV12` 优先；手写标量兜底。
- 若 spike 证实 QSV 接受 I420，改用 RGBA→I420（复用 YUVBuffer）省转换。

## 5. 错误处理

| 场景 | 处理 |
|---|---|
| 无硬件 MFT（MFTEnumEx count=0） | 回退 openh264 软编（nasm），记日志 |
| MF 初始化/编码错误 | 回退软编；运行中编码错误跳帧 |
| DXGI 捕获失败 | 回退 xcap GDI |
| 无显示器 | 报错，会话不启动 |
| 缓冲无新帧 | 复用上一帧（首帧前阻塞等待），不阻塞 pacer |
| 视频写错误 | 日志，不中断会话 |

## 6. 测试与验收

- **Task 0 spike 门禁**：
  - MF 异步硬编回环：编码 1080p 测试帧 → openh264 解码验证 SPS/PPS/IDR + 非空。`#[ignore]` live（需 GPU）。
  - DXGI 捕获帧率 bench + MF 1080p 编码 ms/frame bench。
  - 门禁标准：硬编 1080p ≤ 33ms/帧 且回环解码成功；否则回退方案 C。
- 单元：BGRA→NV12 转换正确性、编码回环、force_keyframe 产 IDR、set_bitrate 有效。
- 回环集成测试适配 `video_rx`（测试侧起视频线程或直喂编码帧 channel）。
- E2E：双实例 1080p30 渲染，实测 fps（getStats framesDecoded 增速）+ CPU 占用 + 音频不回归 + 静音。
- 全量 cargo test 绿 + tsc/build。

## 7. 分阶段任务

- **Task 0**：spike 门禁（MF 异步硬编回环 + DXGI/编码 bench）。不通 → 方案 C。
- **Task 1**：异步视频线程架构重构（先用 openh264 软编跑通 video_rx 管线 + 回环测试适配）。
- **Task 2**：DXGI 捕获后端（DxgiCapture + 最新帧缓冲 + xcap 兜底）。
- **Task 3**：MF 异步硬编（MfEncoder + BGRA→NV12 + 事件循环封装）。
- **Task 4**：回退链 + BWE 码率/关键帧共享 + 联调。
- **Task 5**：全量验收 + E2E + spike 报告。

## 8. 自查记录

- **目标覆盖**：1080p30→MF 硬编+DXGI；CPU 降低→硬编；不阻塞 pacer→异步视频线程。
- **类型一致性**：VideoEncoder trait（去 Send）跨 MfEncoder/OpenH264Encoder；Capture trait 跨 DxgiCapture/XcapCapture；video_rx 跨 host/app。
- **已知 API 风险**：异步 MFT 事件时序、QSV 输入格式（NV12/I420）、BGRA→NV12 转换、windows-capture 推帧适配——均 Task 0 spike 验证。
- **回退保证**：硬编不可用→软编+nasm（方案 C 路径），捕获 DXGI→xcap，确保任何机器可用。
- **音频不回归**：run loop 仅新增 video_rx 分支，audio_rx 与 pacer Timeout 投喂逻辑保留。