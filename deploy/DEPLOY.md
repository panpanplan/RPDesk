# M3 公网部署指南

把信令服务器 + TURN 中继部署到你的云服务器，使远控可跨网段/公网连接。

## 前提
- 一台有公网 IP 的云服务器（Linux，装好 Docker + Docker Compose）。
- 一个域名解析到该服务器（TLS 必需，如 `rd.example.com`）。
- 客户端两台机器（用于跨网段验证）。

## 安全组 / 防火墙放行
| 端口 | 协议 | 用途 |
|---|---|---|
| 80, 443 | TCP | Caddy（wss 信令 + 自动 TLS） |
| 3478 | UDP+TCP | STUN / TURN |
| 5349 | TCP | TURN over TLS |
| 49152–49999 | UDP | TURN relay 端口段（与 .env 一致） |
| 8765 | TCP | 信令（若不经 Caddy 直连） |

## 步骤
```bash
cd deploy
cp .env.example .env
# 编辑 .env：DOMAIN / TURN_USER / TURN_PASS（强密码）/ TURN_REALM / relay 端口段

# 准备 coturn TLS 证书（cert.pem / key.pem）放入 deploy/certs/
# 可用 Caddy 签发的证书，或 acme.sh 单独签发；自签仅测试用。
mkdir -p certs
# cp /path/fullchain.pem certs/cert.pem ; cp /path/privkey.pem certs/key.pem

bash coturn/gen-config.sh        # 由 .env 生成 coturn/turnserver.conf
docker compose up -d --build
docker compose logs -f coturn    # 确认监听 3478/5349
```

## 验证 TURN
```bash
# 服务器本机或另一台机器（装 coturn 工具包）
turnutils_uclient -u rd -w <TURN_PASS> -p 3478 <服务器IP>
```
客户端侧跑 rd-ice 的 TURN live spike：
```bash
RD_TURN_SERVER=<域名或IP>:3478 RD_TURN_USER=rd RD_TURN_PASS=<密码> RD_TURN_REALM=rd \
  cargo test -p rd-ice --test turn_live -- --ignored --nocapture
```
应打印 relay 地址。

## 客户端配置
App 通过环境变量配置 ICE 服务器（host 端）：
```bash
RD_STUN=<服务器>:3478
RD_TURN_SERVER=<服务器>:3478
RD_TURN_USER=rd
RD_TURN_PASS=<密码>
RD_TURN_REALM=rd
RD_SERVER=wss://<域名>/ws
```
浏览器 iceServers 由后端 `ice_servers` 命令下发（STUN/TURN URL + 凭证）。

## 跨网段验证清单
- [ ] 两台不同 NAT 后的机器，输入识别码+验证码连接成功。
- [ ] 观察连通路径：P2P 直连（host/srflx 候选）优先；失败走 TURN relay。
- [ ] 弱网模拟（Windows clumsy / macOS Network Link Conditioner）：丢包/限带时码率下降、画面保流畅。
- [ ] 断开重连正常。

## 排查
- **连不上**：先确认信令 wss 通（浏览器控制台 / 日志）；再确认安全组端口放行。
- **TURN allocate 失败**：核对 user/pass/realm 与 turnserver.conf 一致；coturn 日志看鉴权错误。
- **P2P 不通但 relay 通**：对称 NAT 属正常，relay 兜底；非对称 NAT 检查 srflx 是否获取（STUN 3478 UDP）。
- **画面卡**：检查 relay 端口段是否放行、服务器带宽；BWE 应自动降码率。
- **证书错误**：coturn cert/key 路径与权限；域名解析正确。