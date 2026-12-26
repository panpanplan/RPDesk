# M4-音频转发 spike 报告与验收（2026-12-23）

环境：Windows 11 单机双开（RD_DATA_DIR 区分身份），信令服务器 127.0.0.1:8765，vite 5173。
被控 A=348831806，主控 B=828563574。测试音：440Hz 立体声 48kHz WAV（System.Media.SoundPlayer 经默认输出设备播放）。

## 本地已验证

| 项 | 结果 | 证据 |
|---|---|---|
| FrameBuffer 环形缓冲 | 通过 | 单元测试：短帧补零、整帧排空、积压裁剪 |
| opus 编解码回环 | 通过 | 440Hz 正弦 encode→decode 能量 > 0.01（非静音） |
| WASAPI 环回 live spike | **通过** | `audio_live --ignored` 播放期间捕获能量 = **1527.79**（阈值 0.01，5s 窗口） |
| 音频媒体协商 | 通过 | 主控 offer 携带 audio recvonly，被控经 MediaAdded(Audio) 取 audio_mid，无 renegotiation |
| 音频端到端转发 | **通过** | 双实例连接，被控播放测试音 → 主控 inbound-rtp audio `audioLevel=0.068/0.082`，包速 ~50/s，`packetsLost=0` |
| 静音按钮 | **通过** | 点击 → `remoteAudio.muted=true`、按钮「取消静音」；再点 → `muted=false`、按钮「静音」、audioLevel 恢复 |
| 视频实时渲染 | **通过** | `videoWidth=1280 readyState=4`，framesDecoded=41 keyFramesDecoded=22，画面渲染被控屏幕 |
| 全量测试 | 通过 | **37 绿**（protocol 8 + core 15 + host 1 + ice 5 + server 8）+ 3 ignored live |
| 前端 | 通过 | tsc --noEmit + vite build |

## 修复的真实问题

- **pacer 饿死（M4 关键回归）**：str0m 漏桶 pacer 每发一个 RTP 包即置 `needs_timeout_before_next_poll` gate，须再喂 `Input::Timeout` 才发下一包。原 run loop 仅在 `sleep` 分支喂 Timeout；M4 加入常就绪的 `audio_rx` 分支后，select 频繁命中音频/收包分支而绕过 Timeout 投喂，pacer 几乎停摆——B 端 10s 仅收 4 视频包 / 67 音频包（`packetsLost=0`，排除传输丢包），主机 `writer.write` 计数远高于实际 Transmit。修复：drain 得到的 timeout 到期立即 `handle_input(Timeout)` 并 continue，pacer 正常排空（修复后 tx ~80/s、音频 ~50/s、视频正常渲染）。
- **静音首次点击无效**：原逻辑按 `video.muted` 取反，但 video 元素恒为 muted（autoplay 约束）、音频走独立 Audio 元素，导致首次点击不改变音频静音态。改为独立 `audioMuted` 状态驱动，ontrack 创建音频元素时同步该状态。
- **浏览器长时间无画面**：SPS/PPS 改用 `IncreasingId`（每个 IDR 携带新参数集）+ 周期 2s 关键帧兜底，避免首个 IDR 丢失后浏览器无法解码。
- **视频写错误吞没**：`writer.write` 错误改为日志而非 `?` 中断会话（音频丢帧/视频写失败可接受）。

## 实现要点

- 音频线程（被控 start_host）：cpal 对默认输出设备建 input stream（WASAPI 环回，用设备默认配置）→ FrameBuffer → 20ms 帧（960 样本/声道，不足补零）→ audiopus 64kbps → mpsc → run loop `send_audio`（48kHz 时钟每帧 +960）。
- 主控：`addTransceiver("audio",{direction:"recvonly"})`；音频轨用独立 `Audio` 元素播放，video 元素保持 muted；静音切 `audioMuted`。
- 无音频设备/环回失败：音频线程记日志退出，视频会话照常。

## 已知限制（留待后续里程碑）

- **视频帧率低**：被控 `capture+encode` 实测 ~1.2s/帧（约 1fps），静态屏幕靠周期关键帧维持画面。属 M3 既有的捕获/编码性能问题，非 M4 回归；需后续优化（捕获降分辨率/编码器线程/异步编码线程），不在 M4 音频范围。
- 环回强制设备默认配置：若设备默认非 48kHz 立体声，opus 帧长不匹配会丢帧（本机默认 48kHz 立体声匹配）；重采样留待后续。
- 听感为主观验收：本报告以 `audioLevel`/包速/静音态作客观证据，实际听感请用户双机确认。
- 公网穿透（TURN/跨网段）沿用 M3 门禁，待用户部署 coturn 后真机验证。

## 结论

M4 音频转发端到端打通：系统声音环回捕获 → opus → WebRTC 音频轨 → 主控播放，静音/取消静音可用；并修复了阻碍音视频发送的 pacer 饿死回归与视频解码可靠性问题。37 测试绿，前端构建通过。

## 后续音频格式适配

采集回调支持 F32、I16 和 U16，转换为 48 kHz 双声道。单声道复制到左右声道，多声道取前两路。线性插值状态跨回调保留。

macOS ARM64 工作区测试共 47 项通过，4 项依赖设备或网络的测试跳过。新增测试覆盖 44.1 kHz 单声道分块转换和 48 kHz 双声道直通。Windows 环回设备的实际格式及播放效果仍需实机验证。
