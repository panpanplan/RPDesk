# 视频性能优化验收记录

## 实现范围

- 视频捕获与编码在独立线程运行，发送队列有界。
- Windows 优先使用 WGC 和 Media Foundation，初始化失败时回退 xcap 或 OpenH264。
- MF 运行失败时切换至 OpenH264，编码器接收关键帧请求与码率反馈。
- 保留 WebRTC 音频轨和超时驱动的 pacer。

## 验收状态

macOS ARM64 上，核心、主机、ICE、协议、服务端和 Tauri 后端共 45 项测试通过，3 项 live 测试跳过。Tauri 后端 `cargo check`、前端类型检查和 Vite 构建通过。测试使用本地构建的静态 Opus。

Windows GPU 硬编、捕获帧率和双实例端到端性能仍需在目标设备复测。目标为 1080p30，记录主控解码帧率、被控 CPU 占用和音频播放情况。当前没有新的 Windows 实测数据。

可使用以下命令采集数据。

```sh
cargo run --release -p rd-core --example dxgi_bench
cargo run --release -p rd-core --example mf_video_bench
cargo run --release -p rd-core --example encode_bench -- 1920 1080
cargo test -p rd-core --test hw_live -- --ignored
cargo test -p rd-host --test loopback
```

双实例使用不同的 `RD_DATA_DIR`。主控页面可通过 URL 查询参数 `debug` 开启诊断覆盖层。检查解码帧数增长、静音切换和断线重连。
