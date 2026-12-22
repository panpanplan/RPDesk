# M4-音频转发 设计文档

日期：2026-12-22
状态：设计已与用户确认，待书面评审
上游：`2026-12-22-remote-desktop-design.md`（M4 子项目之一）。M1-M3 已完成。

## 1. 目标与决策

为远程桌面补全声音：被控系统声音经 WebRTC 转发到主控播放。

| 决策点 | 结论 |
|---|---|
| M4 首个子项目 | 音频转发（自包含、本机可验证、补全体验） |
| 捕获源 | 仅系统声音环回（WASAPI loopback），不含麦克风 |
| 静音开关 | 主控侧本地播放静音（标准 UX，无需信令） |
| 编码 | opus（audiopus 0.2），48kHz 立体声，20ms 帧，~64kbps |
| 捕获 | cpal 0.18，对默认输出设备建 input stream（环回） |
| 传输 | str0m 音频轨（enable_opus），复用现有 WebRTC 管线 |

## 2. 范围

**包含**：rd-core::audio（环回捕获 + opus 编码）、rd-host 音频轨与音频线程、主控音频接收播放 + 静音按钮。
**不包含**：麦克风/双向语音、音频设备选择 UI、macOS 音频（M4 后续真机）、音量调节（仅静音）。

## 3. 架构与组件

```
被控：系统声音 → cpal 环回(f32 PCM) → 环形缓冲 → 20ms帧(960样本/声道)
      → audiopus 编码 → mpsc → run loop → str0m 音频轨(opus) → WebRTC
主控：浏览器 recvonly 音频轨 → 解码 → 并入 MediaStream → <video> 播放
      静音按钮 → video.muted 切换
```

- `rd-core::audio`：
  - `AudioCapture` trait + `CpalLoopbackCapture`：`default_output_device().build_input_stream`（WASAPI 环回），回调推 f32 PCM 入环形缓冲；`next_frame() -> Vec<f32>`（960 样本/声道，不足补零）。
  - `OpusEncoder`：audiopus Encoder（Application::Audio, Hz48000, Stereo, Bitrate::BitsPerSecond(64000)）；`encode(&[f32]) -> Vec<u8>`。
- `rd-host`：`RtcConfig.enable_opus(true,false)`；`add_media(Audio, SendOnly)` → audio_mid；音频线程捕获→编码→mpsc 送 opus 包；run loop select 收包 → `writer.write(audio_mid, opus_pt, wallclock, media_time_48k, packet)`。
- App：主控 `addTransceiver("audio",{direction:"recvonly"})`；ontrack 音频轨并入 MediaStream 设给 video；静音按钮切 video.muted。

## 4. 数据流

### 4.1 帧节奏与时钟
- 捕获回调持续填缓冲；音频线程凑满 960 样本/声道取帧，不足补零。
- media_time 用 48kHz 时钟每帧 +960；wallclock=Instant::now()。
- audio_mid payload_params 取 opus PT。

### 4.2 主控播放
- addTransceiver audio recvonly；ontrack 音频轨并入 MediaStream 设给 video（音视频同元素）。
- 连接点击手势满足 autoplay；video.play()。
- 静音按钮切 video.muted。

## 5. 错误处理

| 场景 | 处理 |
|---|---|
| 无音频设备/环回失败 | 跳过音频，视频会话照常，记日志 |
| opus 编码错误 | 跳过该帧 |
| 捕获流错误 | 停音频线程，视频不受影响 |
| 缓冲欠载 | 补零静音帧 |

## 6. 测试

- 单元：opus 正弦波编解码回环（解码非静音）；环形缓冲取帧/补零。
- live spike：被控播放系统声音，环回捕获验证非静音（`#[ignore]` 手动）。
- E2E：双实例连接，被控放声音→主控听到；静音按钮生效。

## 7. 风险与缓解

| 风险 | 缓解 |
|---|---|
| cpal 环回是否真捕获系统声音（WASAPI render loopback） | spike 验证；失败则改用 windows-rs WASAPI 显式 loopback |
| 音视频同步 | 浏览器按 RTP 时间戳自动同步；audio 48k/video 90k 时钟独立 |
| autoplay 策略 | 连接点击手势内 play() |
| audiopus API 细节 | spike 确认 encode 签名（MutSignals 包装） |

## 8. 里程碑

- M4a.1 rd-core::audio：环形缓冲 + opus 编码（单元测试）。
- M4a.2 cpal 环回捕获 + live spike。
- M4a.3 rd-host 音频轨 + 音频线程集成（回环测试含音频）。
- M4a.4 App 主控音频播放 + 静音按钮 + E2E。