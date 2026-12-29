# M5.0 Spike C 结果：Android 工程与交叉编译

日期：2026-12-29 · 分支：`phase5-mobile` · 依据 [阶段 5 计划](../plans/2026-12-29-phase5-mobile.md)

## 结论

Spike C（Tauri Mobile 工程生成、静态库交叉编译）**通过**；Spike A（Android WebView WebRTC 互通）与 Spike B（iOS WKWebView WebRTC）**因缺设备/macOS 受阻**，D2 结论仍待定。

| 项 | 结果 |
| --- | --- |
| Rust Android targets | 已装 `aarch64-linux-android`、`armv7-linux-androideabi`、`i686-linux-android`、`x86_64-linux-android`。直连 `static.rust-lang.org` 超时，改用 `RUSTUP_DIST_SERVER=https://rsproxy.cn` 成功 |
| `pnpm tauri android init` | 成功生成 `app/src-tauri/gen/android`（40 个文件，含 Gradle 工程、`MainActivity.kt`、`AndroidManifest.xml`、图标），生成 `gen/schemas/android-schema.json` 与 `mobile-schema.json` |
| 与已确认决策的一致性 | `minSdk = 24`、`targetSdk/compileSdk = 37`、`applicationId = namespace = com.remotedesktop.dev`；`identifier` 未改 |
| 交叉编译检查 | 门控前失败（`arboard 3.7.0` 在 Android 上找不到 `platform::Clipboard`，由 `rd-core` 引入）；门控后桌面与 Android target 的 `cargo check` 均通过 |
| 回归检查 | `cargo test --locked`（含 doctest）全部通过；`tsc --noEmit`、`pnpm build` 通过 |
| Spike A | 阻塞：`adb devices` 无设备，且需可用模拟器/真机 + WSS 信令 + Windows 被控端 |
| Spike B | 阻塞：iOS target 需 macOS + Xcode + CocoaPods，本机为 Windows 11 |

## 环境坑与规避（复现必读）

本机 `C:\Users\Administrator\.cargo\bin\`、`rustc.exe`、`rustdoc.exe` 是**相对符号链接**（`SymbolicLink → rustup.exe`），Windows 下由其他进程启动会报 `os error 448 / 无法遍历该路径，因为它包含不受信任的装入点`，导致 Tauri CLI 的 `cargo metadata`、rustc 调用与 doctest 失败。规避方式：在系统临时目录放一份 `rustup.exe` 的实体副本，分别命名为 `cargo.exe`、`rustc.exe`、`rustdoc.exe`，并把该目录置于 `PATH` 最前；不修改用户 Rust 安装。这是环境限制，不是仓库代码问题。

Android 交叉编译还需要显式指定 NDK 工具链，否则 `aws-lc-sys` 等 C 构建脚本找不到 `clang.exe`：

```sh
NDK_BIN="E:/Android/SDK/ndk/27.0.12077973/toolchains/llvm/prebuilt/windows-x86_64/bin"
CC_aarch64_linux_android="$NDK_BIN/aarch64-linux-android24-clang.cmd"
CXX_aarch64_linux_android="$NDK_BIN/aarch64-linux-android24-clang++.cmd"
AR_aarch64_linux_android="$NDK_BIN/llvm-ar.exe"
CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$NDK_BIN/aarch64-linux-android24-clang.cmd"
cargo check --target aarch64-linux-android -p remote-desktop-app
```

`pnpm tauri android init` / `android build` 由 Tauri CLI 自动注入这些变量，无需手工设置。

## 门控证据

`app/src-tauri/Cargo.toml` 把 `rd-core`、`rd-host`、`tauri-plugin-autostart` 和 `tray-icon` feature 限定在桌面 target；`lib.rs`、`rtc.rs`、`settings.rs` 用 `tauri-build` 提供的 `cfg(desktop)`/`cfg(mobile)` 隔离桌面专属模块、命令与被控会话编排。移动端保留同一套信令状态机、`ice_servers` 配置（`rtc.rs` 内等价的轻量 `IceConfig`）与观看端命令，并新增 `#[cfg_attr(mobile, tauri::mobile_entry_point)]` 作为移动入口。误投的被控 Offer 在移动 target 上直接关闭会话。

## 后续

- 有 Android 设备/模拟器后补 Spike A；有 macOS 构建机后补 Spike B 并给出 D2 结论（libwebrtc 备选已批准）。
- M5.1 剩余：D4 设备密钥的 Android Keystore / iOS Keychain 落地（当前移动 target 走「不支持系统凭据库」回退，注册身份不可用）、D5 单窗口导航。
- M5.2 观看会话打通依赖 Spike A/B 结论。
