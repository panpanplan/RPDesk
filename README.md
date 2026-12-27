# RPDesk

基于 Rust、Tauri 2 和 WebRTC 的桌面远程控制应用。被控端采集屏幕与系统音频，主控端接收画面和声音，并发送键鼠输入。项目包含桌面客户端、信令服务和连接部署配置。

[使用与配置指南](docs/USAGE.md) · [公网部署指南](deploy/DEPLOY.md) · [阶段 3 计划](docs/superpowers/plans/2026-12-25-phase3.md) · [阶段 4 账号与设备](docs/superpowers/plans/2026-12-26-phase4-accounts.md) · [MIT 许可证](LICENSE)

## 功能

- 通过设备识别码和验证码建立会话，支持本机启用固定密码与无人值守。
- 使用 WebRTC 传输 H.264 视频、Opus 音频和输入事件，支持 STUN/TURN 配置。
- 支持画质选择、多显示器选择和经被控端授权的会话内切屏。
- 支持手动收发文本剪贴板和主动开启的双向文本同步。文件可由主控端发送至被控端。
- 支持账号注册、登录、绑定设备和查看在线设备列表。公网账号功能需要 WSS。
- 提供本地访问记录、固定密码轮换和登录时启动设置。

剪贴板、文件接收、固定密码及远程切屏需要在对应客户端主动开启。部分功能仍需 Windows 和 macOS 真机验收，详见阶段 3 计划。

## 快速开始

### 准备环境

- Rust 稳定版工具链及 Cargo
- Node.js、pnpm
- Tauri 2 的平台构建依赖，以及 C/C++ 构建工具和 CMake。音频依赖可能需要系统的 Opus 开发库。
- macOS 需授予屏幕录制和辅助功能权限。Windows 需允许桌面捕获和输入相关操作。

### 启动本地信令服务

在仓库根目录执行

```sh
cargo run -p rd-server -- 127.0.0.1:8765 devices.db
```

### 启动桌面客户端

另开终端执行

```sh
cd app
pnpm install --frozen-lockfile
pnpm tauri dev
```

默认信令地址为 `ws://127.0.0.1:8765/ws`。两台设备测试时，将两端信令地址改为双方可访问的服务器地址，并在被控端授权所需权限。连接步骤和同机双开方法见 [使用与配置指南](docs/USAGE.md)。

## 项目结构

| 路径 | 用途 |
| --- | --- |
| `app/` | Tauri 桌面应用与 TypeScript 界面 |
| `crates/core/` | 屏幕捕获、编解码、音频和输入注入 |
| `crates/host/` | 被控会话、媒体发送和文件接收 |
| `crates/protocol/` | 信令、输入和扩展消息协议 |
| `crates/ice/` | ICE 传输与 STUN/TURN 支持 |
| `crates/server/` | 信令服务与设备数据库 |
| `deploy/` | 容器、代理和 TURN 部署示例 |
| `docs/` | 使用指南、设计文档和实施计划 |

## 开发与验证

```sh
cargo test --locked
cd app
pnpm exec tsc --noEmit
node --test tests/*.test.mjs
pnpm build
```

部分测试需要真实显示器、音频设备或外部网络。带 `ignored` 标记的测试需按测试文件说明单独运行。无显示器环境运行 Rust 测试时，可用 `cargo test --locked -- --skip capture_primary_returns_nonempty_image` 跳过实屏捕获测试。

本地构建桌面应用可在 `app` 目录运行 `pnpm tauri build`。Windows 优先使用 WGC 和 Media Foundation 硬件编码，失败时可回退至 xcap 和 OpenH264。实际性能取决于设备和网络。

## 安全

仅在获得设备所有者授权后使用远程控制。六位验证码的现有挑战响应协议存在离线枚举风险。公网部署前应升级认证协议并进行独立安全审查，使用 WSS、限制网络访问并妥善保护 TURN 凭证。固定密码和无人值守模式会增加长期访问风险，请定期轮换密码和检查访问记录。

## 许可证

本项目采用 [MIT License](LICENSE)。
