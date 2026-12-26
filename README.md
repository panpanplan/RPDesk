# RPDesk

基于 Rust、Tauri 和 WebRTC 的远程桌面应用。被控端采集屏幕与系统音频，主控端通过浏览器 WebRTC 播放媒体并发送输入事件。

## 本地开发

需要 Rust 工具链、Node.js、pnpm 和 Tauri 对应平台的构建依赖。macOS 需要授予屏幕录制和辅助功能权限。

在仓库根目录启动信令服务。

```sh
cargo run -p rd-server -- 127.0.0.1:8765 devices.db
```

另开终端启动应用。

```sh
cd app
pnpm install --frozen-lockfile
pnpm tauri dev
```

默认信令地址为 `ws://127.0.0.1:8765/ws`。使用 `RD_SERVER` 覆盖地址。双实例测试可用 `RD_DATA_DIR` 指定不同的身份目录。公网 STUN/TURN 和 TLS 配置见 [部署指南](deploy/DEPLOY.md)。

## 验证

```sh
cargo test --locked
cd app
pnpm exec tsc --noEmit
pnpm build
```

带 `ignored` 标记的测试需要真实显示器、音频设备、GPU 或网络环境。按测试文件中的说明单独运行。

## 视频路径

Windows 优先使用 WGC 捕获和 Media Foundation 硬件 H.264 编码，初始化失败时使用 xcap 和 OpenH264 兜底。硬编运行失败时切换软编。其他平台使用 xcap 和 OpenH264。实际帧率取决于设备与编码器，需通过双实例测试测量。

## 安全注意

远控端会执行已认证会话发送的输入。六位验证码的现有挑战响应协议仍存在离线枚举风险。公网部署前应完成认证协议升级和独立安全审查，并使用 WSS。
