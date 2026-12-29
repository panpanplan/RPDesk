# 阶段 5 Android / iOS 端开发计划

依据 [总体设计](../specs/2026-12-22-remote-desktop-design.md) 中「移动端后期评估」与「阶段 4 后续范围：移动端」。本阶段在 v0.1.3（阶段 3/4 已完成）基础上增量开发，目标是把移动端做成**可用的主控端（观看端）**，被控端仍限定在 Windows / macOS / Linux 桌面。

## 1. 范围与定位

**纳入**

- Android、iOS 上的主控端：设备码/固定密码认证、账号登录与设备列表、接收 H.264 画面与 Opus 声音、触摸/虚拟键盘控制、画质与静音、剪贴板文本、文件浏览与传输（能力允许时）。
- 复用现有 `rd-protocol` 信令协议、`rd-server` 信令服务与 `rd-ice`/coturn 中继，不新建移动端专用服务端。
- Tauri 2 Mobile 工程骨架、移动端 UI 适配、凭据与身份存储、生命周期处理、双平台打包与实机验收。

**不纳入本阶段（明确记录理由）**

- 移动被控端（无人值守）：Android 需 `MediaProjection` 前台服务且每次采集要用户授权，输入注入需无障碍服务或 root；iOS 无通用屏幕采集与系统级输入注入 API。两者都破坏现有「开机自启 + 固定密码」的无人值守模型，需独立立项。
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
- **D2 iOS 媒体路径（待 spike 决定）**：先在 WKWebView（Tauri iOS 自定义协议下的安全上下文）验证 `RTCPeerConnection` 的 recvonly H.264/Opus、`createDataChannel` 与 trickle ICE。可用则与 Android 共用 `session.ts`；不可用则 iOS 走原生层 WebRTC（`str0m` 已在依赖树，或 libwebrtc/Swift `RTCPeerConnection`）+ 原生视频渲染层，TS 只保留 UI 与信令桥。此决策是 iOS 工作量的最大变量，M5.0 必须先出结论并记入 spike 结果文档。
- **D3 编译门控**：为 `app/src-tauri` 增加 `host`/`desktop` feature（默认桌面开启），把 `rd-core`、`rd-host` 及 `rtc.rs` 被控会话、`local_files`、`host_bar`、`autostart`、`permissions`、`instance` 中桌面专属实现置于 `cfg(feature = "host")` 或 `cfg(desktop)`；移动端仅编译 `rd-protocol`、viewer 信令、`rd-ice` 配置与移动端命令。`crates/*` 本身不动，避免影响 `cargo test -p rd-*` 与桌面构建。
- **D4 身份与凭据**：`signaling.rs` 的 `load_secret`/`save_secret` 增加 `#[cfg(target_os = "android")]`（Keystore/AndroidKeyStore 或 Tauri 插件）与 `#[cfg(target_os = "ios")]`（Keychain，`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`）。保持「`identity.json` 只存设备 ID、secret 只进系统凭据库」的现有安全模型；固定密码/凭据轮换属于被控端能力，移动端 UI 不暴露。
- **D5 单窗口导航**：新增移动端入口，把 `session.html` 的能力以同一 WebView 内的视图切换实现（复用 `session.ts`/`session.css` 的纯逻辑与 `display-view.ts`），`take_session_launch`/`close_session_window`/`session_set_fullscreen`/`session_adjust_size` 在移动端提供语义等价的轻量实现或前端内聚实现。核心是不改桌面多窗口路径。
- **D6 触摸输入映射（不改被控端）**：tap → `mouse_move` + `mouse_button(left, pressed=true/false)`；长按 → right；拖动 → `mouse_move`（走 `mouse` 无序通道，配合 rAF 合并）；双指/捏合 → `mouse_wheel`；虚拟键盘 → `Key { code, pressed }`（沿用 `browser_code_to_vk` 支持的 code 集合）。坐标按 `videoContentRect` 的内容矩形归一化（`app/src/display-view.ts`），复用 0~1 钳制与 `map_to_screen`。若后续需要真实多点触控，再向 `InputEvent` 加带 `#[serde(default)]` 的新变体，保证旧被控端兼容。
- **D7 生命周期与安全**：Android/iOS 进入后台时释放按下状态（`releaseInput`）、暂停声音与渲染并断开或保活会话；回到前台重新走信令注册，账号登录态是「仅绑定当前 WebSocket 连接」（阶段 4 设计），因此断线重连后必须重新登录，UI 需明确提示。公网强制 WSS；TURN/TCP-TLS 配置沿用 `RD_STUN`/`RD_TURN_*` 与 `ice_servers` 下发。
- **D8 分发形态**：先做开发/内测构建（`pnpm tauri android dev|build`、`pnpm tauri ios dev|build --open`），`identifier` 由 `com.remotedesktop.dev` 调整为可上架的正式 id 需要单独确认（见待确认问题）。Play 商店 / App Store 上架、隐私清单与权限说明在 M5.5 之前单独评审。

## 4. 里程碑

### M5.0 技术验证（阻塞后续，先出结论）

- Spike A：Android WebView 的 `RTCPeerConnection` recvonly + 3 个 DataChannel + H.264 硬解，与现有 Windows 被控端互通（含 TURN 中继）。
- Spike B：iOS WKWebView 同项验证，区分「完全可用 / 部分可用 / 不可用」并给出 D2 结论与替代路径工作量。
- Spike C：Tauri 2 Mobile 的 `gen/android`、`gen/apple` 工程生成、静态库交叉编译、设备密钥存储 API 最小样例。
- 验收：三项结果写入 `docs/superpowers/spikes/2026-12-30-m5-mobile-*.md`，含失败证据与决策；桌面 `cargo test --locked` 与 `pnpm build` 不回归。

### M5.1 可编译、可运行骨架

- `tauri android init` / `tauri ios init`，处理 `gen/` 的忽略与必要文件入库策略；配置最小 SDK / iOS 版本、签名与开发团队。
- 按 D3 加 feature/cfg 门控，按 D4 接凭据，按 D5 改单窗口导航与 capability/schema；`tauri.conf.json` 的 CSP 与窗口尺寸按移动端适配。
- 验收：Android 模拟器/真机、iOS 模拟器/真机能启动主界面，连上 WSS 信令并拿到设备 ID/在线状态；桌面端功能与测试零回归。

### M5.2 观看会话打通（核心）

- 复用 `session.ts` 的 `startViewer` 流程：offer/answer、trickle ICE、`input`/`mouse`/`files` 通道、画质与静音命令、断开与错误提示。
- 移动端网络状态与 ICE 失败提示；`ice_servers` 与 TURN/TCP-TLS 在蜂窝网络下验证。
- 验收：移动 → Windows 被控端稳定出画面/声音，P2P 与 TURN 中继各一次；断线、验证码错误、被控端拒绝有明确提示。

### M5.3 触摸与移动端 UI

- 实现 D6 手势与虚拟键盘层，工具栏改为触摸友好的常驻/可收起控件；`fitMode` 默认为 `contain`，去掉桌面专属全屏/窗口尺寸交互。
- 复用并补充 `display-view.ts` / `file-manager-core.ts` 等纯逻辑的 `node:test` 用例，覆盖归一化坐标与黑边。
- 验收：点击、右键、拖拽、滚动、组合键在远程 Windows 上位置准确；旋转屏幕、不同宽高比下坐标不偏移。

### M5.4 能力对齐

- 账号登录/设备列表（`app/src/account.ts`）、剪贴板文本（8 KiB 限制）、文件管理器（受被控端 `Capabilities` 门控）、显示器/画质菜单的移动端布局。
- 明确不支持项：固定密码、自启、托盘连接条、被控端权限设置，在设置页给出提示而非静默隐藏。
- 验收：跨桌面/移动的协议互通矩阵；文件与剪贴板开关关闭时被控端仍强制拒绝。

### M5.5 打包、实机验收与文档

- Android APK/AAB 与 iOS IPA（开发签名/TestFlight）构建，图标、权限声明、隐私清单、后台行为说明。
- 实机矩阵：不同 Android 版本/厂商 WebView、iOS 版本、Wi-Fi / 蜂窝 / UDP 受限网络、前后台切换、弱网降档。
- 更新 README（中英双语）架构图、平台徽标、环境要求与快速开始，新增 `docs/USAGE.md` 移动端章节，文档索引加入本计划。
- 验收：`cargo test --locked`、`cargo clippy`（若仓库已启用）、`tsc --noEmit`、前端生产构建、两平台 release 构建与实机清单全部通过。

## 5. 风险登记

| 风险 | 影响 | 缓解 |
| --- | --- | --- |
| iOS WKWebView 无 `RTCPeerConnection` 或自定义协议下非安全上下文 | iOS 观看端无法复用前端，工期显著增加 | M5.0 Spike B 前置；准备原生 WebRTC + 原生渲染的 D2 备选 |
| 桌面专用 crate 在移动 target 编译失败链过长 | M5.1 阻塞 | D3 从 app 层做 feature 门控，不动 `crates/*` 的现有依赖 |
| Android 厂商 WebView 的 H.264 硬解/自动播放差异 | 黑屏或需手势触发播放 | Spike A 覆盖主流厂商；`video.play()` 失败时给出显式「开始播放」入口 |
| 后台被系统回收导致会话状态不一致 | 观感像"卡住" | D7 前台重建信令、后台主动释放输入与断开，并在 UI 显示状态 |
| 设备密钥落地不当 | 身份被复制/劫持 | D4 系统凭据库，禁止把 secret 写回 `identity.json` |
| 多窗口 → 单窗口改造影响桌面 | 桌面回归 | D5 用 cfg 分流，桌面路径保留独立会话窗口 |
| `ws://` 默认地址在公网环境触发服务端拒绝账号/凭据 | 移动端无法登录 | 移动端首次启动引导填写 WSS 地址，`RD_SERVER` 开发环境例外 |

## 6. 待确认问题（进入 M5.1 前需拍板）

1. 应用标识与签名：`com.remotedesktop.dev` 是否沿用，iOS Development Team / Android 签名配置由谁提供。
2. 最低版本：Android minSdk 与 iOS deployment target（直接决定可用 WebRTC/凭据 API）。
3. D2 结论若需原生 WebRTC，iOS 是否接受引入 libwebrtc 二进制依赖（体积、App Store 审核与构建复杂度）。
4. 分发目标：仅自托管内测包，还是上架 Play / App Store（决定隐私清单、权限文案与审核准备）。
5. 是否需要移动端点对点被控（如 Android 协助模式）另立阶段，本计划默认不做。
