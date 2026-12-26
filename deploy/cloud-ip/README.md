# 云服务器部署

当前实例使用 `43.173.111.52`。信令由 Docker 容器运行，经独立的 Nginx TLS 代理提供 `wss://43.173.111.52:18443/ws`。现有 Caddy 负责 IP 证书申请和续期，Nginx 通过 systemd 定时任务重新加载证书。原有 80/443 服务保持运行。

## 云防火墙入站规则

| 协议 | 端口 | 用途 |
| --- | --- | --- |
| TCP | 18443 | WSS 信令 |
| UDP、TCP | 3478 | STUN / TURN |
| UDP | 49152–49999 | TURN 中继 |
| TCP | 80 | 现有 Caddy 的 ACME HTTP 验证 |

服务器当前监听上述 RPDesk 端口。云平台安全组需要单独放行。未放行时，服务器本地验证可以通过，公网客户端仍无法连接。

## 客户端

本机的 `client.env.local` 包含 TURN 凭证，已由 Git 忽略。仅通过安全渠道将此文件传到获授权的客户端，并限制文件权限。启动开发版时，在同一终端执行

```sh
source deploy/cloud-ip/client.env.local
cd app
pnpm tauri dev
```

安装版需在启动进程前配置相同环境变量。信令地址也可在应用设置中填写。TURN 凭证由环境变量提供。

## 验证

放行后从服务器外部执行

```sh
source deploy/cloud-ip/client.env.local
cargo test --locked -p rd-ice --test turn_live -- --ignored --nocapture
cargo test --locked -p rd-ice --test turn_relay_live -- --ignored --nocapture
```

测试应返回 relay 地址并完成双向 UDP 传输。中继测试需要本机网络允许建立 UDP 映射。随后在两个不同网络上启动客户端，验证设备注册、连接授权、画面和断线重连。

## 运维

服务器项目目录为 `/opt/rpdesk`。容器名为 `rpdesk-signaling`、`rpdesk-turn` 和 `rpdesk-tls`，均设置自动重启。信令数据库存放在 Docker 卷 `rpdesk-data`。Caddy 配置片段位于 `/etc/caddy/rpdesk.caddy`，证书重载任务为 `rpdesk-tls-reload.timer`。

TURN 静态凭证应定期轮换，并限制服务访问范围。不要提交私有配置或服务器上的 TURN 配置。
