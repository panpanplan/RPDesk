# M5.0 Spike A 结果：Android WebView 与 Windows 被控端互通

日期：2026-12-30 · 分支：`phase5-mobile` · 依据 [阶段 5 计划](../plans/2026-12-29-phase5-mobile.md)

## 结论

Spike A **通过**：Android System WebView 在 Tauri 自定义协议下可完整承载观看端 WebRTC，并与现有 Windows 被控端建立真实会话（H.264 画面、Opus 音频能力、3 个 DataChannel、trickle ICE、触摸输入）。D1（Tauri 2 Mobile + 复用 TS 前端）在 Android 侧成立，不需要 D2 的原生 WebRTC 备选。

## 环境与拓扑

| 项 | 值 |
| --- | --- |
| 真机 | Lenovo TB350FU，Android 14（API 34），arm64-v8a |
| WebView | 120.0.6099.193（`com.google.android.webview`） |
| Tauri 页面 origin | `http://tauri.localhost`，`window.isSecureContext = true` |
| 信令 | Windows 本机 `rd-server.exe 127.0.0.1:8765 devices.db`，`adb reverse tcp:8765 tcp:8765` 把真机回环映射到 PC 回环 |
| 被控端 | Windows `target/release/remote-desktop-app.exe`，全新 `RD_DATA_DIR`，经 Vite 开发服务器加载前端 |
| 设备 ID | Android 主控 `330926899`；Windows 被控 `492128717` |

`adb reverse` 让默认 `ws://127.0.0.1:8765/ws` 在真机上直接可用，且服务端判定为回环安全连接，因此无需为联调单独部署 WSS。

## 能力自检（应用内「WebView 能力自检」）

```
RTCPeerConnection: true
createDataChannel: true
H.264 解码: true
Opus 解码: true
安全上下文: true
origin: http://tauri.localhost
UA: ... Android 14; TB350FU ... Chrome/120.0.6099.193 ...
```

## 端到端证据

1. `pnpm tauri android build --apk --target aarch64 --ci` 产出 `app-universal-release-unsigned.apk`，本地开发密钥签名后 `adb install` 成功。
2. 应用启动后完成信令注册：设备密钥落到应用私有目录，`devices.db` 出现新设备 ID `330926899`，界面显示「信令 online」。
3. 输入被控端识别码与一次性验证码 `RK7NMNE7` 后走完 `Request → Challenge/Auth → AuthResult → Offer/Answer → ICE` 流程，观看页显示远程桌面。
4. 真机日志出现 `c2.mtk.avc.decoder` 首个渲染帧，配置 `1920×1080 / 30fps`；HUD 帧计数持续增长（105 → 323 帧）。
5. Windows 端显示「正在被远程控制 · 来自 330 926 899」与连接提示条「远程控制中」。
6. 在 Android 画面上单点，Windows 端由「远程桌面」页切到「客户端设置」页（CDP 校验 `settings-view.hidden = false`、`nav-settings[aria-pressed] = true`），证明归一化坐标 + `input`/`mouse` 通道的触摸映射可用。

## 本轮落地内容

- `app/mobile.html`、`app/src/mobile.ts`、`app/src/mobile.css`：移动端单窗口观看页（D5 首个可用实现），复用 `display-view.ts` 的 `videoContentRect`/`normalizePoint` 做坐标归一化，按 `input` / `mouse` / `files` 相同标签与顺序建 DataChannel。
- `app/src-tauri/tauri.android.conf.json`：仅 Android 把主窗口 URL 覆盖为 `mobile.html`；桌面配置不变。
- `app/src-tauri/src/signaling.rs`：Android 临时设备密钥方案（应用私有目录 0600 + 关闭备份），使注册真正可用；**Android Keystore 加密仍是 D4 的待办**，见风险。
- `app/src-tauri/gen/android/`：Gradle 分发改华为云镜像，工程/buildSrc 仓库加阿里云镜像优先，`allowBackup=false` 与 `data_extraction_rules.xml`，均为国内网络可复现性所需。

## M5.3 触摸层补充验证

在 Spike A 基础上补做了 D6 手势与虚拟键盘，并重新构建、签名、安装 APK 复核：

- 新增 `app/src/mobile-input-core.ts` 纯逻辑：双指平移/捏合 → `mouse_wheel`、`mouse_move` 与滚轮事件按 rAF 合并、字符 → 被控端 keymap 支持的 `KeyboardEvent.code`；`app/tests/mobile-input-core.test.mjs` 覆盖方向、累积阈值、键码集合和旋转/宽高比下的归一化坐标（39 个前端用例全通过）。
- 移动端增加常驻可收起工具栏、Ctrl/Shift/Alt/Win 常驻修饰键、Esc/Tab/Enter/方向键等特殊键面板，后台切换时释放所有按下状态。
- 真机复核：HUD 显示 `input:open mouse:open · ice:connected`；单点触摸使 Windows 客户端从「客户端设置」切回「远程桌面」（CDP 校验 `settings-view.hidden = true`、`nav-settings[aria-pressed] = false`），CDP 按键监听捕获到 `Digit*` 与 `KeyZ` 的注入事件。光标坐标与 `videoContentRect` 的 `contain` 黑边换算一致，无位置偏移。
- 双指滚轮/捏合的大屏效果仍需人工手势复核：`adb shell input` 只能注入单指 `motionevent`，无法自动化多点触控；其映射逻辑已由纯逻辑用例覆盖。

## 闭环状态

已闭环项（本文件对应的 Spike A、D4 临时身份、D5 单窗口观看页、M5.3 手势/键盘层与真机证据）统一登记在 [阶段 5 计划第 8 节「执行进度台账」](../plans/2026-12-29-phase5-mobile.md)；下列为仍未闭环项，与台账 8.3 同步。

## 未闭环项

- 设备密钥当前是应用私有文件而非 Keystore 加密，依赖 Android 沙盒与禁止备份；D4 要求升级到 Android Keystore 后再进入公测/上架。
- 双指滚动/捏合、组合键在不同厂商 WebView 与旋转屏下的手感仍需实机清单补验；M5.3 的验收项「滚动、组合键位置准确」目前只做到协议层与坐标层验证。
- 本轮联调用 `adb reverse` 走回环，未验证蜂窝/Wi-Fi 跨网段的 WSS + TURN/TCP-TLS；M5.2 验收仍需补公网/中继场景。
- iOS（Spike B）仍需 macOS + Xcode，D2 结论待定。
