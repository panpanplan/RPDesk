# 阶段 5 Android / iOS 端开发计划

依据 [总体设计](../specs/2026-12-22-remote-desktop-design.md) 中「移动端后期评估」与「阶段 4 后续范围：移动端」。本阶段在 v0.1.3（阶段 3/4 已完成）基础上增量开发，目标是把移动端做成**可用的主控端（观看端）**，被控端仍限定在 Windows / macOS / Linux 桌面。

## 1. 范围与定位

**纳入**

- Android、iOS 上的主控端：设备码/固定密码认证、账号登录与设备列表、接收 H.264 画面与 Opus 声音、触摸/虚拟键盘控制、画质与静音、剪贴板文本、文件浏览与传输（能力允许时）。
- 复用现有 `rd-protocol` 信令协议、`rd-server` 信令服务与 `rd-ice`/coturn 中继，不新建移动端专用服务端。
- Tauri 2 Mobile 工程骨架、移动端 UI 适配、凭据与身份存储、生命周期处理、双平台打包与实机验收。

**不纳入本阶段（明确记录理由）**

- 移动被控端（已确认另立阶段 6，见第 7 节）：Android 需 `MediaProjection` 前台服务且每次采集要用户授权，输入注入需无障碍服务或 root；iOS 无通用屏幕采集与系统级输入注入 API。两者都破坏现有「开机自启 + 固定密码」的无人值守模型，需独立立项。
- 协议/认证体系重构（PAKE 升级）、IPv6-only 网络、移动端点对点直连以外的传输新方案。
- 桌面端功能回退或重写：桌面行为必须保持不变。

## 2. 现状盘点（改动的技术起点）

| 事实 | 位置 | 对移动端的影响 |
| --- | --- | --- |
| 观看端 WebRTC 是 WebView 内的 `RTCPeerConnection`，信令经 Tauri `invoke` 走 Rust WebSocket | `app/src/session.ts:727` 起；`app/src-tauri/src/lib.rs:68-88` | 前端可复用；只要 WebView 提供 WebRTC，协议层零改动 |
| 数据通道标签 `input` / `mouse`（无序零重传）/ `files`，媒体为 recvonly video+audio | `app/src/session.ts:729-748`；`crates/host/src/lib.rs:428-484` | 移动端必须按相同标签与顺序建通道，否则被控端不响应 |
| 输入消息为归一化坐标 `InputEvent`，键码用浏览器 `KeyboardEvent.code` | `crates/protocol/src/lib.rs:96-118`；`crates/core/src/keymap.rs:1` | 触摸手势可翻译成现有消息，无需改被控端；虚拟键盘须产出同样的 code |
| Rust 侧 `rtc.rs::Manager` 同时承担信令客户端与**被控会话**编排 | `app/src-tauri/src/rtc.rs:81`、`795-1015` | 移动端只需 viewer 部分；host 采集/编码线程必须能按 feature 裁掉 |
| `rd-core` 依赖 `xcap`/`windows-capture`/`enigo`/`cpal`/`arboard`/MediaFoundation/VideoToolbox | `crates/core/Cargo.toml` | 桌面专用，Android/iOS target 下无法编译，必须条件依赖或整体不引入 |
| `keyring` 仅对 macOS/windows/linux 配置，其他平台返回「不支持系统凭据库」 | `app/src-tauri/Cargo.toml`；`app/src-tauri/src/signaling.rs:43-80`；`fixed_access.rs` | 移动端设备密钥需要 Android Keystore / iOS Keychain，否则注册身份不可用 |
| 启动装配含自启插件、托盘、多窗口、关闭隐藏、`ExitRequested` 优雅退出 | `app/src-tauri/src/lib.rs:252-348` | 移动端单窗口，需按 `cfg(mobile)` 分流，桌面分支保持原样 |
| 会话是独立 WebViewWindow（`open_session_window` → `session.html`） | `app/src-tauri/src/lib.rs:98-127`；`app/src/session.html` | 移动端应改为单窗口内导航/路由，避免多窗口与窗口尺寸命令 |
| capabilities 使用 `desktop-schema.json`，`windows: ["main","session","host-bar"]` | `app/src-tauri/capabilities/default.json` | 需拆出移动 capability 与对应 schema |
| 默认信令 `ws://127.0.0.1:8765/ws`；账号/固定密码要求 WSS | `app/src-tauri/src/settings.rs:3`；README 安全说明 | 移动端默认必须指向用户配置的 WSS 地址，本机回环例外只保留给开发 |
| `[lib] crate-type` 已含 `staticlib`/`cdylib`/`rlib`；`icons/android`、`icons/ios` 已在树 | `app/src-tauri/Cargo.toml`；`app/src-tauri/icons/` | Tauri Mobile 的静态库与图标前提已具备，`tauri android/ios init` 主要生成 `gen/` 工程 |
| 设计文档已把「Tauri webview 中 RTCPeerConnection 可用性（尤其 macOS WKWebView 自定义协议下的安全上下文）」列为风险 | `../specs/2026-12-22-remote-desktop-design.md:178` | iOS 的 WKWebView 媒体路径必须先做 spike，不能假设可用 |

## 3. 关键技术决策

- **D1 技术栈：Tauri 2 Mobile + 复用现有 TS 前端（建议）**。收益是信令/协议/UI 逻辑复用、单语言为主；代价是要给 Rust 库加移动端 cfg 与 feature 门控。备选是原生 Kotlin/Swift 重写观看端，仅在 D2 失败且原生 WebRTC 仍需自建全部协议客户端时再评估。
- **D2 iOS 媒体路径（待 spike 决定，备选已获批准）**：先在 WKWebView（Tauri iOS 自定义协议下的安全上下文）验证 `RTCPeerConnection` 的 recvonly H.264/Opus、`createDataChannel` 与 trickle ICE。可用则与 Android 共用 `session.ts`；不可用则 iOS 走原生层 WebRTC（libwebrtc/Swift `RTCPeerConnection` 优先，`str0m` 作为无原生二进制依赖的备选）+ 原生视频渲染层，TS 只保留 UI 与信令桥。引入 libwebrtc 二进制依赖已获批准，需复核包体积与构建时长；此决策是 iOS 工作量的最大变量，M5.0 必须先出结论并记入 spike 结果文档。
- **D3 编译门控**：为 `app/src-tauri` 增加 `host`/`desktop` feature（默认桌面开启），把 `rd-core`、`rd-host` 及 `rtc.rs` 被控会话、`local_files`、`host_bar`、`autostart`、`permissions`、`instance` 中桌面专属实现置于 `cfg(feature = "host")` 或 `cfg(desktop)`；移动端仅编译 `rd-protocol`、viewer 信令、`rd-ice` 配置与移动端命令。`crates/*` 本身不动，避免影响 `cargo test -p rd-*` 与桌面构建。
- **D4 身份与凭据**：`signaling.rs` 的 `load_secret`/`save_secret` 增加 `#[cfg(target_os = "android")]`（Keystore/AndroidKeyStore 或 Tauri 插件）与 `#[cfg(target_os = "ios")]`（Keychain，`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`）。保持「`identity.json` 只存设备 ID、secret 只进系统凭据库」的现有安全模型；固定密码/凭据轮换属于被控端能力，移动端 UI 不暴露。
- **D5 单窗口导航**：新增移动端入口，把 `session.html` 的能力以同一 WebView 内的视图切换实现（复用 `session.ts`/`session.css` 的纯逻辑与 `display-view.ts`），`take_session_launch`/`close_session_window`/`session_set_fullscreen`/`session_adjust_size` 在移动端提供语义等价的轻量实现或前端内聚实现。核心是不改桌面多窗口路径。
- **D6 触摸输入映射（不改被控端）**：tap → `mouse_move` + `mouse_button(left, pressed=true/false)`；长按 → right；拖动 → `mouse_move`（走 `mouse` 无序通道，配合 rAF 合并）；双指/捏合 → `mouse_wheel`；虚拟键盘 → `Key { code, pressed }`（沿用 `browser_code_to_vk` 支持的 code 集合）。坐标按 `videoContentRect` 的内容矩形归一化（`app/src/display-view.ts`），复用 0~1 钳制与 `map_to_screen`。若后续需要真实多点触控，再向 `InputEvent` 加带 `#[serde(default)]` 的新变体，保证旧被控端兼容。
- **D7 生命周期与安全**：Android/iOS 进入后台时释放按下状态（`releaseInput`）、暂停声音与渲染并断开或保活会话；回到前台重新走信令注册，账号登录态是「仅绑定当前 WebSocket 连接」（阶段 4 设计），因此断线重连后必须重新登录，UI 需明确提示。公网强制 WSS；TURN/TCP-TLS 配置沿用 `RD_STUN`/`RD_TURN_*` 与 `ice_servers` 下发。
- **D8 分发形态**：`identifier` 沿用 `com.remotedesktop.dev`；先做开发/内测构建（`pnpm tauri android dev|build`、`pnpm tauri ios dev|build --open`）。iOS 不上 App Store，采用开发/ad-hoc 签名在注册设备上内测；Android 侧载 APK/AAB，Play 上架作为可选后续并预留 Play App Signing 路径。具体签名方案、最低版本与分发决定见第 6 节；隐私清单与权限文案在 M5.5 评审。

## 4. 里程碑

> 各里程碑当前的已闭环 / 未闭环状态与证据统一记在第 8 节「执行进度台账」。

### M5.0 技术验证（阻塞后续，先出结论）

- Spike A：Android WebView 的 `RTCPeerConnection` recvonly + 3 个 DataChannel + H.264 硬解，与现有 Windows 被控端互通（含 TURN 中继）。
- Spike B：iOS 16+ WKWebView 同项验证（WKWebView 的 WebRTC 自 iOS 14.3 起可用，自定义协议安全上下文仍需实测），区分「完全可用 / 部分可用 / 不可用」并给出 D2 结论与 libwebrtc 备选路径工作量。
- Spike C：Tauri 2 Mobile 的 `gen/android`、`gen/apple` 工程生成、静态库交叉编译、设备密钥存储与签名（`keystore.properties` / 开发签名）最小样例。
- 验收：结果写入 `docs/superpowers/spikes/`，含失败证据与决策；桌面 `cargo test --locked` 与 `pnpm build` 不回归。Spike C 见 [Android 工程与交叉编译结果](../spikes/2026-12-29-m5-android-scaffold-results.md)；Spike A 已通过 Android 真机与 Windows 被控端的真实会话，见 [Android WebView 互通结果](../spikes/2026-12-30-m5-android-webrtc-e2e.md)；Spike B 仍因缺 macOS/Xcode 受阻，D2 结论待定。

### M5.1 可编译、可运行骨架

- `tauri android init` / `tauri ios init`，处理 `gen/` 的忽略与必要文件入库策略；按第 6 节定稿设置 minSdk 24 / iOS 16.0、Android 本地上传密钥与 iOS 开发签名（`APPLE_DEVELOPMENT_TEAM` 由本机环境提供），并把 `keystore.properties`、`*.jks`/`*.keystore`、`*.p12`/`*.mobileprovision` 加入 `.gitignore`。
- 按 D3 加 feature/cfg 门控，按 D4 接凭据，按 D5 改单窗口导航与 capability/schema；`tauri.conf.json` 的 CSP 与窗口尺寸按移动端适配。
- 验收：Android 模拟器/真机、iOS 模拟器/真机能启动主界面，连上 WSS 信令并拿到设备 ID/在线状态；桌面端功能与测试零回归。

### M5.2 观看会话打通（核心）

- 复用 `session.ts` 的 `startViewer` 流程：offer/answer、trickle ICE、`input`/`mouse`/`files` 通道、画质与静音命令、断开与错误提示。
- 移动端网络状态与 ICE 失败提示；`ice_servers` 与 TURN/TCP-TLS 在蜂窝网络下验证。
- 验收：移动 → Windows 被控端稳定出画面/声音，P2P 与 TURN 中继各一次；断线、验证码错误、被控端拒绝有明确提示。

### M5.3 触摸与移动端 UI

- 实现 D6 手势与虚拟键盘层，工具栏改为触摸友好的常驻/可收起控件；`fitMode` 默认为 `contain`，去掉桌面专属全屏/窗口尺寸交互。
- 复用并补充 `display-view.ts` / `file-manager-core.ts` 等纯逻辑的 `node:test` 用例，覆盖归一化坐标与黑边。
- 验收：点击、右键、拖拽、滚动、组合键在远程 Windows 上位置准确；旋转屏幕、不同宽高比下坐标不偏移。Android 侧手势/键盘层与纯逻辑用例已落地，点击与按键经真机 + Windows 客户端 CDP 验证，见 [Android WebView 互通结果](../spikes/2026-12-30-m5-android-webrtc-e2e.md)；双指手势与组合键手感待人工补验。

### M5.4 能力对齐

- 账号登录/设备列表（`app/src/account.ts`）、剪贴板文本（8 KiB 限制）、文件管理器（受被控端 `Capabilities` 门控）、显示器/画质菜单的移动端布局。
- 移动端输入一次性验证码或固定密码连接被控端均可；明确不支持的是被控端侧能力（固定密码设置/轮换、自启、托盘连接条、权限开关），在设置页给出提示而非静默隐藏。
- 验收：跨桌面/移动的协议互通矩阵；文件与剪贴板开关关闭时被控端仍强制拒绝。

### M5.5 打包、实机验收与文档

- Android APK/AAB（侧载，Play 上架准备可选）与 iOS IPA（开发/ad-hoc 签名，仅注册设备安装；TestFlight 需 App Store Connect，列为可选后续）构建，图标、权限声明、隐私清单、后台行为说明；复核 libwebrtc 备选路径下的包体积与构建时长。
- 实机矩阵：不同 Android 版本/厂商 WebView、iOS 版本、Wi-Fi / 蜂窝 / UDP 受限网络、前后台切换、弱网降档。
- 更新 README（中英双语）架构图、平台徽标、环境要求与快速开始，新增 `docs/USAGE.md` 移动端章节，文档索引加入本计划。
- 验收：`cargo test --locked`、`cargo clippy`（若仓库已启用）、`tsc --noEmit`、前端生产构建、两平台 release 构建与实机清单全部通过。

## 5. 风险登记

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| iOS WKWebView 无 `RTCPeerConnection` 或自定义协议下非安全上下文 | iOS 观看端无法复用前端，工期显著增加 | M5.0 Spike B 前置；已批准 libwebrtc + 原生渲染的 D2 备选；iOS 下限 16.0 规避 15.x 已知 WebRTC 问题 |
| 引入 libwebrtc 二进制依赖 | IPA 体积、Xcode 构建时长与依赖升级成本上升 | 仅在 Spike B 失败时启用；优先 libwebrtc/Swift `RTCPeerConnection`，`str0m` 作为纯 Rust 备选；M5.5 复核体积与构建时长 |
| 桌面专用 crate 在移动 target 编译失败链过长 | M5.1 阻塞 | D3 从 app 层做 feature 门控，不动 `crates/*` 的现有依赖 |
| Android 厂商 WebView 的 H.264 硬解/自动播放差异 | 黑屏或需手势触发播放 | Spike A 覆盖主流厂商；`video.play()` 失败时给出显式「开始播放」入口 |
| 后台被系统回收导致会话状态不一致 | 观感像"卡住" | D7 前台重建信令、后台主动释放输入与断开，并在 UI 显示状态 |
| 设备密钥落地不当 | 身份被复制/劫持 | D4 系统凭据库，禁止把 secret 写回 `identity.json` |
| 多窗口 → 单窗口改造影响桌面 | 桌面回归 | D5 用 cfg 分流，桌面路径保留独立会话窗口 |
| `ws://` 默认地址在公网环境触发服务端拒绝账号/凭据 | 移动端无法登录 | 移动端首次启动引导填写 WSS 地址，`RD_SERVER` 开发环境例外 |

## 6. 已确认决策（原「待确认问题」，进入 M5.1 前已拍板）

| 议题 | 决定 | 依据与落地 |
| --- | --- | --- |
| 应用标识 | 沿用 `com.remotedesktop.dev` | `app/src-tauri/tauri.conf.json` 不改 `identifier`；桌面与移动端共用同一 id |
| 签名方案 | Android：dev 用 Gradle 自带 debug keystore；release/侧载用 `keytool` 本地生成上传密钥，配置在 `gen/android/keystore.properties`（不入库），后续上 Play 时启用 Play App Signing 复用该上传密钥。iOS：不上架，用开发/ad-hoc 自动签名 + 注册设备 UDID 内测 | 密钥、证书、描述文件一律不入库，M5.1 补 `.gitignore`；`APPLE_DEVELOPMENT_TEAM`（Team ID）来自本机 Apple ID，是必须由环境提供的值，不写入仓库 |
| 最低版本 | Android **minSdk 24**（Android 7.0，Tauri 2 生成工程下限）；iOS **deployment target 16.0** | Android System WebView 可独立更新，运行时做 WebRTC/H.264 能力探测，推荐 Android 10+ 与较新 WebView；iOS WKWebView 自 14.3 才开放 WebRTC，且 15.x 有已知音频/黑屏问题，内测分发不追求老设备覆盖。iOS 下限高于 Tauri 2 Xcode 工程默认 13.0 |
| libwebrtc | 接受作为 D2 备选的二进制依赖 | Spike B 失败时启用，优先 libwebrtc/Swift `RTCPeerConnection`，`str0m` 作为纯 Rust 备选；M5.5 复核体积与构建时长 |
| 分发目标 | iOS 先不上 App Store，仅内测包（TestFlight 可选后续）；Android 侧载 APK/AAB，Play 上架可考虑 | M5.5 产出 AAB 并预留 Play App Signing；商店隐私清单、权限文案与审核准备按目标平台分别评审 |
| 移动被控端 | 确认另立阶段 6，本阶段不做 | 见第 7 节，独立计划与 spike 后再排期 |

## 7. 后续阶段 6 预告：Android 协助模式（另立计划）

已确认需要做，但不在阶段 5 交付；本阶段只需在协议与能力位设计上不堵死该扩展。候选范围供后续立项：

- Android `MediaProjection` + 前台服务采集屏幕，每次会话需用户显式授权，属于「有人值守协助」而非无人值守。
- 输入注入走无障碍服务（或受系统限制的能力），需在权限引导、能力通告与会话门控上扩展 `DisplayMessage::Capabilities` 一类能力位。
- 复用现有 H.264/Opus、`input`/`mouse`/`files` 通道与信令协议，被控端需要 Android 侧的捕获/编码/注入实现（`rd-core` 现有模块为桌面专用）。
- iOS 无通用屏幕采集与系统级输入注入 API，阶段 6 只覆盖 Android；若要做，需先做可行性 spike 与合规评估（无障碍服务声明、商店权限文案）。

## 8. 执行进度台账（截至 2026-12-30，分支 `phase5-mobile`）

口径：**已闭环**＝代码/文档已入库且有对应验证证据；**部分闭环**＝核心路径已通但里程碑验收项未齐；**未闭环**＝未开始或受环境阻塞。所有结论以 `docs/superpowers/spikes/` 的结果文档与提交为准，不在本文档重复推理过程。

### 8.1 里程碑状态速览

| 里程碑 | 状态 | 说明 |
| --- | --- | --- |
| M5.0 技术验证 | 部分闭环 | Spike A、C 通过；Spike B 需 macOS + Xcode，D2 结论待定 |
| M5.1 可编译、可运行骨架 | 部分闭环 | Android 侧 cfg 门控、capability、单窗口与设备身份可用；iOS 工程/签名/模拟器未开始 |
| M5.2 观看会话打通 | 部分闭环 | Android → Windows 真机出画面/声音并可控；仅 `adb reverse` 回环，公网 WSS 与 TURN 中继未验 |
| M5.3 触摸与移动端 UI | 部分闭环 | D6 手势与虚拟键盘层、纯逻辑用例、真机点击/按键验证完成；双指与组合键手感待人工补验 |
| M5.4 能力对齐 | 未闭环 | 账号/设备列表、剪贴板、文件管理、能力矩阵未开始 |
| M5.5 打包、实机验收与文档 | 未闭环 | AAB/IPA、实机矩阵、README 与 `docs/USAGE.md` 移动端章节未开始 |

### 8.2 已闭环项

| 事项 | 对应 | 证据 |
| --- | --- | --- |
| 阶段 5 计划与第 6 节「已确认决策」（`com.remotedesktop.dev`、签名方案、Android minSdk 24 / iOS 16.0、libwebrtc 备选、分发目标、移动被控端另立阶段 6） | 全阶段 | `4777762`、`33c9b65`；README 中英文档索引已加入本计划 |
| Spike C：Tauri Android 工程生成、4 个 Rust Android target、静态库交叉编译 | M5.0 | `1a20254`；[Android 工程与交叉编译结果](../spikes/2026-12-29-m5-android-scaffold-results.md) |
| D3 桌面/移动端 cfg 门控：`rd-core`/`rd-host`/托盘/自启/多窗口隔离，移动端 viewer-only、误投 Offer 拒绝 | M5.1 | `1a20254`；Android 与桌面 target 的 `cargo check` 均通过 |
| 移动端 capability、签名材料 `.gitignore`、`tauri.android.conf.json` 单窗口入口 | M5.1 / D5 | `1a20254`、`27c9147` |
| Spike A：Android WebView（120.0.6099.193）的 `RTCPeerConnection`、3 个 DataChannel、H.264/Opus 解码、trickle ICE 与 Windows 被控端真实互通 | M5.0 / M5.2 | `27c9147`；[Android WebView 互通结果](../spikes/2026-12-30-m5-android-webrtc-e2e.md)，首帧 `c2.mtk.avc.decoder`、HUD 帧计数持续增长 |
| D4 临时设备身份：应用私有目录 `device-secret`（0600）+ `allowBackup=false` + 数据提取排除；真机注册出设备 ID `330926899` | M5.1 / D4（临时） | `27c9147`；`devices.db` 与「信令 online」界面 |
| D5 首个可用单窗口观看页：`mobile.html` / `mobile.ts` / `mobile.css`，复用 `display-view.ts` 归一化坐标 | M5.1 / M5.2 | `27c9147`；`pnpm build` 产出 `dist/mobile.html` |
| Android → Windows 端到端可控：触摸点击经 `input`/`mouse` 通道切换 Windows 客户端页面 | M5.2 / D6 | CDP 校验 `settings-view.hidden` 与 `nav-settings[aria-pressed]` 变化，见 Spike A 结果文档 |
| M5.3 手势与虚拟键盘层：`mobile-input-core.ts` 双指平移/捏合 → `mouse_wheel`、rAF 合并、修饰键与特殊键面板、后台释放按下状态、通道状态 HUD | M5.3 / D6 / D7（部分） | `3c81274`；`app/tests/mobile-input-core.test.mjs` 共 39 个前端用例全通过，真机 CDP 捕获 `Digit*` 与 `KeyZ` 注入 |
| 国内网络与工具链可复现性：rustup/Gradle 镜像、阿里云 Maven、NDK 工具链变量、`rustup` 符号链接与 `LNK1104` 排障记录 | M5.0 / 全局 | `27c9147`；Spike C 结果文档「环境坑与规避」 |
| 桌面零回归验证 | 全阶段 | `cargo test --locked --offline`（含 doctest）、`cargo check --target aarch64-linux-android`、`tsc --noEmit`、`pnpm build` 通过；桌面 `cargo check` 用独立 `CARGO_TARGET_DIR` 通过（`LNK1104` 由 IDE proc-macro 进程锁文件引起，非代码问题） |

### 8.3 未闭环项

| 事项 | 对应 | 缺口与前置条件 |
| --- | --- | --- |
| D4 正式凭据：Android Keystore 加密、iOS Keychain（`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`） | M5.1 / D4 / 风险「设备密钥落地不当」 | 当前是应用私有文件 + 沙盒 + 禁止备份的临时方案；公测/上架前必须升级，且 secret 不得写回 `identity.json` |
| 双指滚动/捏合、组合键在真机上的手感与位置准确性；旋转屏/不同宽高比实机复核 | M5.3 验收 / 风险「厂商 WebView 差异」 | `adb shell input` 只能注入单指 `motionevent`，需人工手势；目前只有纯逻辑用例与协议层验证 |
| 跨网段 WSS + TURN/TCP-TLS，P2P 与 TURN 中继各一次，断线/验证码错误/被控端拒绝提示 | M5.2 验收 / D7 | 本轮仅用 `adb reverse` 回环；需公网信令与受限网络场景 |
| Spike B 与 D2 结论（含 libwebrtc 备选路径工作量） | M5.0 / 风险「iOS WKWebView WebRTC」 | 受 macOS + Xcode 环境阻塞，iOS 下限 16.0 的决策尚待实测确认 |
| iOS 侧 M5.1：`tauri ios init`、deployment target 16.0、开发/ad-hoc 签名与 UDID 内测、CSP/窗口尺寸适配、模拟器启动验收 | M5.1 / D8 / 第 6 节 | 同上，需 Apple 构建机与 `APPLE_DEVELOPMENT_TEAM` |
| Android 正式签名：`keystore.properties` 上传密钥（不入库）、AAB 与 Play App Signing 预留 | M5.1 / M5.5 / 第 6 节 | 目前仅用临时开发密钥签 APK 侧载 |
| D7 完整生命周期：前台重建信令、后台暂停声音与渲染、断线重连后账号重登提示 | D7 / 风险「后台被回收」 | 当前只实现后台释放按下状态与状态提示 |
| 移动端首次启动引导填写 WSS 地址 | 风险「`ws://` 默认地址」 | 缓解措施尚未落地，公网环境会触发服务端拒绝账号/凭据 |
| M5.4 全部能力：账号登录/设备列表、剪贴板文本（8 KiB）、文件管理器（受 `Capabilities` 门控）、显示器/画质菜单布局、被控端侧能力不支持的明确提示、跨桌面/移动互通矩阵 | M5.4 | 未开始 |
| M5.5 全部交付：APK/AAB 与 IPA、图标/权限/隐私清单/后台行为说明、不同 Android 版本/厂商 WebView、Wi-Fi/蜂窝/UDP 受限网络、前后台切换、弱网降档实机矩阵、README 与 `docs/USAGE.md` 移动端章节 | M5.5 | 未开始；`cargo clippy`（若启用）与两平台 release 构建验收未跑 |
| 阶段 6：Android 协助模式（`MediaProjection` + 前台服务 + 无障碍输入注入） | 第 7 节 | 已确认另立计划，本阶段不做；需可行性 spike 与合规评估 |
