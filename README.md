<a id="top"></a>

<div align="center">

<img src="app/assets/rpdesk-icon.svg" alt="RPDesk Logo" width="128" />

# RPDesk

**基于 Rust、Tauri 2 与 WebRTC 的开源自托管远程桌面**

An open-source, self-hostable remote desktop built with Rust, Tauri 2 and WebRTC — screen, sound, keyboard, mouse and files, with your own signaling and relay server.

[![License: MIT](https://img.shields.io/badge/License-MIT-2ea44f?style=flat-square)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-stable-f74c00?style=flat-square&logo=rust&logoColor=white)](https://www.rust-lang.org/)
[![Tauri](https://img.shields.io/badge/Tauri-2.0-24C8DB?style=flat-square&logo=tauri&logoColor=white)](https://tauri.app/)
[![TypeScript](https://img.shields.io/badge/TypeScript-5-3178C6?style=flat-square&logo=typescript&logoColor=white)](https://www.typescriptlang.org/)
![Platform: Windows](https://img.shields.io/badge/Platform-Windows-0078D4?style=flat-square&logo=windows&logoColor=white)
![macOS: experimental](https://img.shields.io/badge/macOS-experimental-999999?style=flat-square&logo=apple&logoColor=white)
[![PRs Welcome](https://img.shields.io/badge/PRs-welcome-brightgreen?style=flat-square)](https://github.com/panpanplan/RPDesk/pulls)

[简体中文](#简体中文) · [English](#english)

[使用指南](docs/USAGE.md) · [公网部署](deploy/DEPLOY.md) · [总体设计](docs/superpowers/specs/2026-12-22-remote-desktop-design.md) · [问题反馈](https://github.com/panpanplan/RPDesk/issues)

</div>

---

<a id="简体中文"></a>

# 简体中文

## 这是什么

RPDesk 是一套类似 RustDesk / TeamViewer 的远程控制方案，全部核心组件均在本仓库内：

- **被控端**用 Rust 实现（`rd-core` 捕获/编解码/音频/输入，`rd-host` 会话与文件服务）；
- **主控端**是 Tauri 2 桌面应用，界面为原生 TypeScript + Vite（无前端框架），通过 `str0m` WebRTC 接收画面与声音、发送控制消息；
- **信令服务器** `rd-server` 基于 axum + SQLite，另有 `deploy/` 下的 Caddy（WSS 自动证书）+ coturn（STUN/TURN）Docker Compose 部署方案。

## 功能特性

- **高清屏幕共享**：Windows WGC 采集 + DXGI 取帧，Media Foundation H.264 硬件编码优先、OpenH264 软编兜底；`fast_image_resize` SIMD 缩放。三档画质一键切换：流畅 720p/15fps、均衡 1080p/30fps、高清 原生分辨率/30fps，码率随网络动态调整。
- **系统声音传输**：WASAPI 环回采集系统音频，Opus 编码后随 WebRTC 下发。
- **键鼠远程控制**：enigo 键鼠注入与键位映射，会话工具栏可随时释放输入；支持多显示器枚举、显示器/分辨率切换，以及经被控端显式授权的会话内远程切屏。
- **双栏文件管理器**：支持远程目录浏览、上传、下载与新建目录；32 KiB 分块流式传输，协议层单文件上限 16 GiB，SHA-256 校验；远程访问被限制在授权目录监狱内，文件功能由被控端总开关在 Rust 侧强制门控（默认关闭），而非仅隐藏界面按钮。
- **剪贴板互通**：手动获取/发送不超过 8 KiB 的文本，可按需开启双向自动文本同步。
- **被控端连接提示**：会话建立后弹出独立的置顶提示条，显示来源设备与已连接时长，可一键显示主窗口或结束会话；数秒后自动收起为屏幕顶部小胶囊，悬停可重新展开，托盘提示同步状态。
- **账号与设备**：账号注册/登录（SQLite 持久化）、绑定本机、在线设备列表、重命名与解绑；支持 8 位一次性验证码，以及存入操作系统凭据库的固定密码用于无人值守访问。
- **NAT 穿透与中继**：标准 ICE/STUN/TURN 建链，P2P 直连优先，对称 NAT 自动走 coturn 中继；支持 UDP 被封网络下的 TCP/TLS TURN 兜底。
- **自托管部署**：信令服务为单个 Rust 二进制 + 一个 SQLite 文件；`deploy/` 提供 docker compose 一键启动信令、Caddy 与 coturn，并附防火墙端口表与中继验证脚本说明。
- **安全与审计**：验证码采用挑战-响应协议（`HMAC-SHA256(secret, nonce || session || role)`），信令服务器不见明文验证码，响应绑定会话与角色防重放；信令服务在非安全连接上拒绝账号密码与设备凭据传输；剪贴板、文件管理、远程切屏、固定密码均为显式开关且默认关闭；本地保存授权审计记录，固定密码可随时轮换。WebRTC 媒体与数据通道默认由 DTLS-SRTP 加密。

## 架构与项目结构

```text
┌────────────────────────────┐  WebRTC / DTLS-SRTP   ┌────────────────────────────┐
│ 主控端 Controller         │ ◄───────────────────► │ 被控端 Host                │
│ Tauri 2 + TypeScript/Vite │  H.264 · Opus · Data  │ rd-host + rd-core (Rust)   │
│ app/                      │                       │ 捕获/编码/音频/输入/文件    │
└─────────────┬──────────────┘                       └──────────────┬─────────────┘
              │        信令 WebSocket  /ws  (JSON)                  │
              └──────────────────────────┬───────────────────────────┘
                                         ▼
                              ┌────────────────────┐
                              │ rd-server          │
                              │ axum + tokio       │
                              │ SQLite 账号/设备    │
                              └─────────┬──────────┘
                                        │ ICE / STUN / TURN
                                        ▼
                                 coturn 或公共 STUN
```

| 路径 | 用途 |
| --- | --- |
| [`app/`](app/) | Tauri 2 桌面应用与原生 TypeScript/Vite 界面（主控端 + 被控端同一程序） |
| [`crates/core/`](crates/core/) | 屏幕捕获、缩放、H.264/Opus 编解码、音频环回、键鼠注入与键位映射、显示器控制 |
| [`crates/host/`](crates/host/) | 被控会话状态机、WebRTC 媒体/数据通道、文件传输服务与目录监狱 |
| [`crates/protocol/`](crates/protocol/) | 信令、输入、显示、剪贴板与文件传输消息协议 |
| [`crates/ice/`](crates/ice/) | ICE 传输复用与 STUN/TURN 客户端 |
| [`crates/server/`](crates/server/) | axum 信令服务器、账号体系与 SQLite 设备库 |
| [`deploy/`](deploy/) | Dockerfile、docker compose、Caddyfile 与 coturn 配置模板 |
| [`docs/`](docs/) | 使用指南、部署指南、设计文档与阶段计划 |

## 快速开始

### 环境要求

- Rust 稳定版工具链（edition 2021）与 Cargo；
- Node.js ≥ 20.19（或 ≥ 22.12）与 pnpm 9+（仓库附带 `pnpm-lock.yaml`）；
- **Windows**：WebView2 Runtime（Windows 11 已内置）、MSVC C++ Build Tools、Windows SDK，以及部分原生依赖所需的 C/C++ 工具链与 CMake；
- **macOS**：Xcode Command Line Tools，并在系统设置中授予「屏幕录制」与「辅助功能」权限。

### 1. 启动本地信令服务器

在仓库根目录执行：

```sh
cargo run -p rd-server -- 127.0.0.1:8765 devices.db
```

两个参数均可选：默认监听 `0.0.0.0:8765`，数据库默认为启动目录下的 `devices.db`。

### 2. 启动桌面客户端

另开终端：

```sh
cd app
pnpm install --frozen-lockfile
pnpm tauri dev
```

客户端默认连接 `ws://127.0.0.1:8765/ws`。在**被控端**主界面查看设备识别码与一次性验证码，通过可信渠道告知**主控端**，输入识别码与验证码即可发起会话。连接后的权限开关、画质与显示器菜单见 [使用指南](docs/USAGE.md)。

### 3. 同机双开自测（可选）

每个 `RD_DATA_DIR` 对应一套独立的设备身份与数据目录。Windows 上每个 WebView2 实例还必须使用独立的 `WEBVIEW2_USER_DATA_FOLDER`，否则会因目录争用启动失败。PowerShell 示例：

```powershell
# 终端 A（被控）
$env:RD_DATA_DIR = "work/clients/a"
$env:WEBVIEW2_USER_DATA_FOLDER = "work/clients/a/wv-gui"
cargo run -p remote-desktop-app

# 终端 B（主控）
$env:RD_DATA_DIR = "work/clients/b"
$env:WEBVIEW2_USER_DATA_FOLDER = "work/clients/b/wv-gui"
cargo run -p remote-desktop-app
```

也可以只在 `app/` 下运行一个 `pnpm dev` 前端开发服务器（Vite 默认 `http://localhost:5173`，仅绑定本机），供两个客户端共用。

## 构建发布版本

```sh
cd app
pnpm install --frozen-lockfile
pnpm tauri build
```

Tauri 会先执行 `pnpm build` 打包前端，再编译 Rust release 并生成平台安装包与可执行文件（产物位于 Cargo target 目录）。

> **注意**：不要直接用 `cargo build --release -p remote-desktop-app` 当作发布构建。未启用 Tauri 的 `custom-protocol` feature 时，二进制会以开发模式运行并尝试连接 `http://localhost:5173`。请使用 `pnpm tauri build`；或在 `app/src-tauri` 目录执行 `cargo build --release --features tauri/custom-protocol`。

## 配置

除在客户端设置界面中修改信令地址与各权限开关外，也可通过环境变量配置（环境变量优先级高于界面保存值）：

| 环境变量 | 用途 |
| --- | --- |
| `RD_SERVER` | 信令 WebSocket 地址，支持 `ws://` 与 `wss://` |
| `RD_DATA_DIR` | 覆盖客户端数据目录（设备身份、访问记录、`received-files` 等） |
| `RD_STUN` | STUN 服务器 `主机:端口` |
| `RD_TURN_SERVER` | TURN 服务器 `主机:端口` |
| `RD_TURN_USER` / `RD_TURN_PASS` / `RD_TURN_REALM` | TURN 认证信息与 realm |
| `RD_TURN_TRANSPORT` | 被控端 TURN 传输协议：`udp`（默认）或 `tcp` |
| `RD_TURN_TLS_SERVER` | 下发给主控 WebView 的 `turns:` over TLS 地址 |

完整的权限项说明（剪贴板、文件、无人值守、访问记录、开机自启）见 [docs/USAGE.md](docs/USAGE.md)。

## 公网部署

```sh
cd deploy
cp .env.example .env      # 编辑域名、TURN 账号/强密码、realm 与中继端口段
mkdir -p certs            # 放入 coturn 使用的 cert.pem / key.pem
bash coturn/gen-config.sh # 由 .env 生成 turnserver.conf
docker compose up -d --build
```

Compose 会启动：

- **rd-server**：信令服务，容器内监听 8765，SQLite 持久化到 Docker volume；
- **Caddy**：80/443 自动申请并续期 TLS 证书，对外提供 `wss://<域名>/ws`；
- **coturn**：3478（UDP/TCP）、5349（TURNS）与 `49152–49999/UDP` 中继端口段（host 网络模式）。

安全组放行清单、TURN 连通性验证（含 `turnutils_uclient` 与 `rd-ice` live 测试）和企业网 TCP 443 兜底方案见 [deploy/DEPLOY.md](deploy/DEPLOY.md)。

## 测试与验证

```sh
# Rust 工作区单元测试与集成测试
cargo test --locked

# 前端类型检查、Node 测试与打包
cd app
pnpm install --frozen-lockfile
pnpm exec tsc --noEmit
node --test tests/*.test.mjs
pnpm build
```

- 部分 Rust 测试标记了 `#[ignore]`，需要真实显示器、音频设备或公网/中继环境，请按各测试文件内的说明单独运行。
- 无显示器环境可跳过实屏捕获用例：`cargo test --locked -- --skip capture_primary_returns_nonempty_image`。
- 捕获、缩放与编码基准可运行 `crates/core/examples/` 下的示例，例如：

```sh
cargo run --release -p rd-core --example mf_video_bench
```

## 安全说明

- 请仅在**设备所有者明确授权**后使用本软件进行远程控制。
- 远程文件管理、剪贴板读取/写入/自动同步、远程切屏与固定密码均为**默认关闭的显式授权项**；其中文件总开关在被控端 Rust 会话入口强制拦截，不依赖前端按钮状态。
- 认证协议当前为过渡方案：8 位随机验证码 + `HMAC-SHA256(secret, nonce || session || role)` 挑战-响应，已绑定会话与角色并显著抬高离线枚举成本，但弱固定密码在恶意信令服务器面前仍可被离线穷举；彻底修复需迁移到 PAKE（SPAKE2/OPAQUE）。公网部署前应完成该升级并进行独立安全审查；公网务必使用 **WSS**（非安全连接上信令服务会拒绝账号密码与设备凭据传输）、限制 8765 端口的直接暴露，并妥善保管 TURN 凭证。
- 固定密码与无人值守模式会带来长期访问风险：密码保存在操作系统凭据库中，应定期轮换，并检查本地授权记录。
- 设备身份与固定密码均保存在操作系统凭据库（Windows 凭据管理器 / macOS Keychain / Linux Secret Service）；`identity.json` 只保存设备 ID，旧版明文身份文件在首次启动时自动迁移并覆盖清除 secret。Tauri 前端已启用 CSP。
- WebRTC 媒体与数据通道默认经 DTLS-SRTP 加密；但 `ws://` 信令链路本身不加密，跨网络使用时请部署 WSS。

## 常见问题

| 现象 | 排查方向 |
| --- | --- |
| 客户端一直显示离线 | 确认 `rd-server` 已启动、信令地址与端口可达；公网检查 WSS 证书与反向代理的 WebSocket 转发。 |
| 识别码无法连接 | 两端必须连接同一信令服务器，被控端在线，且验证码/固定密码有效。 |
| 已连接但无画面 | 检查屏幕录制权限、所选显示器是否存在，以及被控端捕获/编码日志；注意 debug 构建性能显著低于 release。 |
| 键鼠无响应 | 检查系统辅助功能权限，并确认会话工具栏未释放输入。 |
| 跨网段连接失败 | 检查 UDP 出站、防火墙、STUN/TURN 凭证与中继端口段；严格网络可尝试 TCP/TLS TURN。 |
| 剪贴板或文件功能不可用 | 确认被控端对应开关已开启并**重新建立会话**（权限在会话建立时读取），文件访问路径需在授权目录范围内。 |

更多排查步骤见 [使用指南 · 常见问题](docs/USAGE.md#常见问题)。

## 文档索引

| 文档 | 内容 |
| --- | --- |
| [docs/USAGE.md](docs/USAGE.md) | 连接流程、账号设备、权限项、环境变量、同机多开与 FAQ |
| [deploy/DEPLOY.md](deploy/DEPLOY.md) | 公网部署、防火墙端口、Caddy/coturn 配置与中继验证 |
| [总体设计](docs/superpowers/specs/2026-12-22-remote-desktop-design.md) | 架构、协议与里程碑设计 |
| [视频性能设计](docs/superpowers/specs/2026-12-23-video-perf-design.md) | 捕获/缩放/硬编管线与性能优化记录 |
| [阶段 3 计划](docs/superpowers/plans/2026-12-25-phase3.md) · [阶段 4 计划](docs/superpowers/plans/2026-12-26-phase4-accounts.md) | 会话能力与账号体系的实施计划/验收范围 |
| [阶段 5 计划](docs/superpowers/plans/2026-12-29-phase5-mobile.md) | Android / iOS 主控端开发计划 |

## 参与贡献

欢迎提交 Issue 与 Pull Request。提交信息建议遵循 [Conventional Commits](https://www.conventionalcommits.org/)（如 `feat(session): ...`、`fix(security): ...`、`docs: ...`、`test: ...`）。提交前请确保上文的 Rust 测试、`tsc --noEmit` 与 Node 测试全部通过；涉及权限门控的改动，请同时验证开关关闭时被控端的兜底拒绝行为。

## 许可证

本项目基于 [MIT License](LICENSE) 开源，Copyright © 2026 RPDesk contributors。

<p align="right"><a href="#top">返回顶部 ↑</a></p>

---

<a id="english"></a>

# English

## Introduction

RPDesk is an open-source remote desktop solution in the spirit of RustDesk / TeamViewer, with every component living in this repository:

- The **host/agent** is written in Rust (`rd-core` for capture, encoding, audio and input; `rd-host` for sessions and file services).
- The **controller** is a Tauri 2 desktop app with a vanilla TypeScript + Vite UI (no frontend framework). It receives video/audio and sends control messages over a `str0m`-based WebRTC stack.
- The **signaling server** `rd-server` is built on axum + SQLite. Production self-hosting is covered by a `deploy/` Docker Compose stack with Caddy (automatic WSS certificates) and coturn (STUN/TURN).

The current release is **0.1.0**. Windows is the primary, end-to-end verified platform. macOS capture, VideoToolbox hardware encoding and permission scaffolding are in tree but still require real-device validation.

## Features

- **High-quality screen sharing** — Windows WGC capture with DXGI frame acquisition, Media Foundation H.264 hardware encoding with OpenH264 software fallback, and SIMD-accelerated scaling via `fast_image_resize`. Three quality presets: Smooth 720p/15fps, Balanced 1080p/30fps, HD native-resolution/30fps, with dynamic bitrate adaptation.
- **System audio** — WASAPI loopback capture encoded with Opus and delivered over WebRTC.
- **Keyboard & mouse control** — enigo-based input injection with key mapping; input can be released from the session toolbar at any time. Multi-monitor enumeration, display/resolution switching, and in-session remote display switching (explicitly authorized on the host).
- **Dual-pane file manager** — browse remote directories, upload, download and create folders. Streaming 32 KiB chunks, up to 16 GiB per file at the protocol layer, SHA-256 verification. Remote paths are confined to a directory jail, and the file feature is hard-gated by a host-side master switch that defaults to **off** — not merely hidden in the UI.
- **Clipboard** — manually fetch/send text up to 8 KiB, with optional bidirectional automatic text synchronization.
- **Host-side connection indicator** — once a session is established, a standalone always-on-top bar shows the connecting device and elapsed time, with shortcuts to reveal the main window or end the session; it collapses to a small pill after a few seconds and expands on hover, while the tray tooltip reflects the state.
- **Accounts & devices** — sign up / log in (persisted in SQLite), bind this machine, view the online device list, rename or unbind. Connect with an 8-character unambiguous one-time code, or use a fixed password stored in the OS credential manager for unattended access.
- **NAT traversal & relay** — standard ICE/STUN/TURN establishment with P2P direct connection preferred; symmetric NAT falls back to a coturn relay, including TCP/TLS TURN for networks that block UDP.
- **Self-hosted deployment** — the signaling server is a single Rust binary plus one SQLite file. `deploy/` provides docker compose for signaling + Caddy + coturn, along with firewall tables and relay verification notes.
- **Security & audit** — the one-time code uses a challenge-response scheme (`HMAC-SHA256(secret, nonce || session || role)`) bound to the session and role, so the signaling server never sees the plaintext code. Clipboard, file management, remote display switching and fixed passwords are explicit, off-by-default switches. Authorization decisions are recorded in a local audit log and fixed passwords can be rotated at any time. WebRTC media and data channels are encrypted with DTLS-SRTP by default.

## Architecture

```text
┌────────────────────────────┐  WebRTC / DTLS-SRTP   ┌────────────────────────────┐
│ Controller                 │ ◄───────────────────► │ Host / Agent               │
│ Tauri 2 + TS/Vite (app/)   │  H.264 · Opus · Data  │ rd-host + rd-core (Rust)   │
└─────────────┬──────────────┘                       └──────────────┬─────────────┘
              │        Signaling WebSocket  /ws  (JSON)            │
              └──────────────────────────┬───────────────────────────┘
                                         ▼
                              ┌────────────────────┐
                              │ rd-server          │
                              │ axum + tokio       │
                              │ SQLite accounts    │
                              └─────────┬──────────┘
                                        │ ICE / STUN / TURN
                                        ▼
                                      coturn
```

| Path | Purpose |
| --- | --- |
| [`app/`](app/) | Tauri 2 desktop app and vanilla TypeScript/Vite UI (same binary acts as controller and host) |
| [`crates/core/`](crates/core/) | Capture, scaling, H.264/Opus codecs, audio loopback, input injection, key mapping, display control |
| [`crates/host/`](crates/host/) | Host session state machine, WebRTC media/data channels, file service and directory jail |
| [`crates/protocol/`](crates/protocol/) | Signaling, input, display, clipboard and file-transfer message protocols |
| [`crates/ice/`](crates/ice/) | ICE transport muxing and STUN/TURN client |
| [`crates/server/`](crates/server/) | axum signaling server, accounts and SQLite device store |
| [`deploy/`](deploy/) | Dockerfile, docker compose, Caddyfile and coturn templates |
| [`docs/`](docs/) | Usage guide, deployment guide, design specs and milestone plans |

## Quick Start

### Prerequisites

- Rust stable toolchain (edition 2021) and Cargo;
- Node.js ≥ 20.19 (or ≥ 22.12) with pnpm 9+ (`pnpm-lock.yaml` is included);
- **Windows**: WebView2 Runtime (built into Windows 11), MSVC C++ Build Tools, Windows SDK, plus the C/C++ toolchain and CMake required by some native dependencies;
- **macOS**: Xcode Command Line Tools, with **Screen Recording** and **Accessibility** permissions granted in System Settings.

### 1. Run the local signaling server

From the repository root:

```sh
cargo run -p rd-server -- 127.0.0.1:8765 devices.db
```

Both arguments are optional. It binds `0.0.0.0:8765` by default and uses `devices.db` in the current working directory.

### 2. Run the desktop client

In another terminal:

```sh
cd app
pnpm install --frozen-lockfile
pnpm tauri dev
```

The client connects to `ws://127.0.0.1:8765/ws` by default. On the **host** machine, read the device ID and one-time code from the main window, share them over a trusted channel, and enter both on the **controller** to start a session. Permission switches, quality presets and the display menu are documented in [docs/USAGE.md](docs/USAGE.md).

### 3. Running two instances on one machine (optional)

Each `RD_DATA_DIR` is an independent device identity and data directory. On Windows, every WebView2 instance also needs its own `WEBVIEW2_USER_DATA_FOLDER`, otherwise startup fails due to locked profile directories. PowerShell example:

```powershell
# Terminal A (host)
$env:RD_DATA_DIR = "work/clients/a"
$env:WEBVIEW2_USER_DATA_FOLDER = "work/clients/a/wv-gui"
cargo run -p remote-desktop-app

# Terminal B (controller)
$env:RD_DATA_DIR = "work/clients/b"
$env:WEBVIEW2_USER_DATA_FOLDER = "work/clients/b/wv-gui"
cargo run -p remote-desktop-app
```

Alternatively, run a single shared frontend dev server with `pnpm dev` inside `app/` (Vite at `http://localhost:5173`, localhost-only) and point both clients at it.

## Building for Release

```sh
cd app
pnpm install --frozen-lockfile
pnpm tauri build
```

Tauri runs `pnpm build` for the frontend, compiles the Rust release binary, and produces platform bundles and the executable under the Cargo target directory.

> **Note:** do not use `cargo build --release -p remote-desktop-app` as a release build. Without Tauri's `custom-protocol` feature the binary runs in development mode and tries to connect to `http://localhost:5173`. Use `pnpm tauri build`, or run `cargo build --release --features tauri/custom-protocol` inside `app/src-tauri`.

## Configuration

In addition to the signaling URL and permission switches in the settings UI, the following environment variables are supported (environment variables take precedence over saved UI values):

| Variable | Purpose |
| --- | --- |
| `RD_SERVER` | Signaling WebSocket URL (`ws://` or `wss://`) |
| `RD_DATA_DIR` | Override the client data directory (identity, audit log, `received-files`, etc.) |
| `RD_STUN` | STUN server as `host:port` |
| `RD_TURN_SERVER` | TURN server as `host:port` |
| `RD_TURN_USER` / `RD_TURN_PASS` / `RD_TURN_REALM` | TURN credentials and realm |
| `RD_TURN_TRANSPORT` | Host-side TURN transport: `udp` (default) or `tcp` |
| `RD_TURN_TLS_SERVER` | `turns:` over TLS URL offered to the controller WebView |

See [docs/USAGE.md](docs/USAGE.md) for the full permission reference (clipboard, files, unattended access, audit log, autostart).

## Public Deployment

```sh
cd deploy
cp .env.example .env      # domain, strong TURN credentials, realm, relay port range
mkdir -p certs            # place coturn cert.pem / key.pem here
bash coturn/gen-config.sh # render turnserver.conf from .env
docker compose up -d --build
```

The stack starts:

- **rd-server** — signaling on port 8765 with SQLite persisted in a Docker volume;
- **Caddy** — automatic TLS on 80/443, exposing `wss://<your-domain>/ws`;
- **coturn** — 3478 (UDP/TCP), 5349 (TURNS) and the `49152–49999/UDP` relay range (host networking).

For the firewall checklist, TURN verification (`turnutils_uclient` and the `rd-ice` live tests) and the TCP/443 fallback for restrictive enterprise networks, see [deploy/DEPLOY.md](deploy/DEPLOY.md).

## Testing

```sh
# Rust workspace unit and integration tests
cargo test --locked

# Frontend type checking, Node tests and production bundle
cd app
pnpm install --frozen-lockfile
pnpm exec tsc --noEmit
node --test tests/*.test.mjs
pnpm build
```

- Some Rust tests are marked `#[ignore]` because they require a real display, audio device or public network/relay. Run them individually as described in each test file.
- On a headless machine, skip the real-screen capture case with `cargo test --locked -- --skip capture_primary_returns_nonempty_image`.
- Capture, scaling and encoding benchmarks live under `crates/core/examples/`, e.g.:

```sh
cargo run --release -p rd-core --example mf_video_bench
```

## Security Notes

- Use this software for remote control **only with the explicit authorization of the device owner**.
- Remote file management, clipboard read/write/automatic sync, remote display switching and fixed passwords are explicit, **off-by-default** grants. The file master switch is enforced at the host Rust session entry point and does not rely on frontend button state.
- Authentication is still a transitional scheme: an 8-character random one-time code with `HMAC-SHA256(secret, nonce || session || role)` challenge-response bound to the session and role, which significantly raises offline enumeration cost. A weak fixed password can still be brute-forced offline by a malicious signaling server; a full fix requires migrating to PAKE (SPAKE2/OPAQUE). Complete that upgrade and commission an independent security review before exposing the signaling server to the public Internet. Always use **WSS** (on an insecure connection the signaling service refuses account passwords and device credentials), avoid exposing port 8765 directly, and protect TURN credentials.
- Fixed passwords and unattended access carry long-term risk. Passwords are stored in the OS credential manager, should be rotated regularly, and authorization decisions should be reviewed in the local audit log.
- WebRTC media and data channels are encrypted with DTLS-SRTP by default, but the `ws://` signaling channel itself is not. Use WSS across networks.

## Troubleshooting

| Symptom | What to check |
| --- | --- |
| Client stays offline | Make sure `rd-server` is running and the signaling URL/port are reachable; for public deployments verify the WSS certificate and WebSocket forwarding on the reverse proxy. |
| Device ID cannot connect | Both peers must use the same signaling server, the host must be online, and the code/fixed password must be valid. |
| Connected but no video | Check screen-recording permission, whether the selected display exists, and host capture/encoder logs. Debug builds are dramatically slower than release. |
| Keyboard/mouse not working | Check system accessibility permissions and make sure input has not been released from the session toolbar. |
| Cross-network connection fails | Check outbound UDP, firewalls, STUN/TURN credentials and the relay port range; try TCP/TLS TURN on restrictive networks. |
| Clipboard or files unavailable | Confirm the corresponding host switch is enabled and **reconnect the session** (permissions are read when a session starts); file paths must stay inside the authorized directories. |

See the full [Usage Guide FAQ](docs/USAGE.md#常见问题) for more.

## Documentation

| Document | Contents |
| --- | --- |
| [docs/USAGE.md](docs/USAGE.md) | Connecting, accounts/devices, permissions, environment variables, running two instances, FAQ |
| [deploy/DEPLOY.md](deploy/DEPLOY.md) | Public deployment, firewall ports, Caddy/coturn configuration and relay verification |
| [Overall Design](docs/superpowers/specs/2026-12-22-remote-desktop-design.md) | Architecture, protocols and milestone design |
| [Video Pipeline Design](docs/superpowers/specs/2026-12-23-video-perf-design.md) | Capture/scaling/hardware-encoder pipeline and performance notes |
| [Phase 3 Plan](docs/superpowers/plans/2026-12-25-phase3.md) · [Phase 4 Plan](docs/superpowers/plans/2026-12-26-phase4-accounts.md) | Session features and accounts implementation plans / acceptance scope |
| [Phase 5 Plan](docs/superpowers/plans/2026-12-29-phase5-mobile.md) | Android / iOS controller development plan |

## Contributing

Issues and pull requests are welcome. Please follow [Conventional Commits](https://www.conventionalcommits.org/) for commit messages (e.g. `feat(session): ...`, `fix(security): ...`, `docs: ...`, `test: ...`). Before opening a PR, make sure the Rust tests, `tsc --noEmit` and Node tests above pass. Changes touching permission gates should additionally verify that the host denies operations when the corresponding switch is disabled.

## License

Released under the [MIT License](LICENSE). Copyright © 2026 RPDesk contributors.

<p align="right"><a href="#top">Back to top ↑</a></p>
