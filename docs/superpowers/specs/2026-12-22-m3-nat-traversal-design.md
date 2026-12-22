# M3 设计文档：公网 NAT 穿透（STUN/TURN + P2P + 中继 + 弱网自适应）

日期：2026-12-22
状态：设计已与用户确认，待书面评审
上游：`2026-12-22-remote-desktop-design.md`（总体）、M1/M2 已完成

## 1. 目标与已确认决策

把远程桌面连接从局域网扩展到公网：P2P 直连优先、TURN 中继兜底、弱网码率自适应。

| 决策点 | 结论 |
|---|---|
| 推进方式 | 我写全部代码+部署配置，本地验证可验证部分；用户部署到云服务器并用两台跨网段机器测试 |
| 穿透路线 | A 完整 ICE：STUN 反射候选（srflx）+ TURN 中继候选（relay）+ P2P 优先 |
| 开发约束 | 开发机为单台 Windows，无第二台跨 NAT 机器；无云服务器访问凭证 |
| 配套 crate | stun 0.17.4、turn 0.17.4（webrtc-rs 系，tokio async）；str0m 0.26（enable_bwe） |

**关键认知**：str0m 是 sans-IO，只做 ICE 状态机，不做 STUN/TURN 网络 IO。被控端必须自行收集候选并路由媒体包——这是 M3 的主要工作量。

## 2. 范围

**包含**：
- `rd-ice` 新 crate：STUN srflx 收集、TURN 客户端封装、传输多路复用（mux）。
- host run loop 迁移到 tokio async（同时驱动 str0m + TURN 客户端）。
- trickle ICE：候选逐个经信令交换（`SignalPayload::Candidate`）。
- 浏览器 `iceServers` 配置（STUN/TURN，由后端下发）。
- BWE 码率自适应（str0m `EgressBitrateEstimate` → openh264 码率）。
- `deploy/`：coturn + Caddy + rd-server 的 docker-compose、coturn 配置、`.env.example`、部署文档。

**不包含（M4）**：账号体系、Windows 服务模式（UAC）、音频、隐私屏、自动更新、移动端、macOS 真机验证。

## 3. 架构与组件

```
被控端 host（tokio async run loop）
├── 候选收集（会话建立时并行）
│   ├── host：lan_ips()（M2 已有）
│   ├── srflx：STUN binding → 公网反射地址（stun crate）
│   └── relay：TURN Allocate → 中继地址（turn crate）
├── trickle ICE：每发现一个候选 → add_local_candidate + Signal::Candidate 发主控
│   主控浏览器 onicecandidate → Candidate 回传 → add_remote_candidate
└── IceTransport（传输 mux）
    ├── str0m Output::Transmit{dest}：
    │   ├── dest 为直连候选 → 直接 UDP
    │   └── dest 为对端 relay → 经本端 TURN send_to（Send indication）
    └── 入站：直连 UDP + TURN Data indication → Input::Receive（source=对端候选地址）
```

**组件职责**：
- `rd-ice`（新）：
  - `gather_srflx(socket, stun_server) -> Result<SocketAddr>`：用 host 的 UDP socket 发 STUN binding，解析 XOR-MAPPED-ADDRESS。
  - `TurnClient`：封装 turn crate 的 Allocate/refresh/send_to/recv，暴露 relay 地址与收发接口。
  - `IceTransport`：str0m ↔ 网络的路由 mux；维护「对端 relay 候选集合」用于发送判定；聚合直连与 TURN 入站。
- `rd-host`：run loop 改 tokio；集成 IceTransport；`RtcConfig.enable_bwe(Some(初始码率))`；处理 `EgressBitrateEstimate`。
- `rd-protocol`：`SignalPayload::Candidate { candidate: String }`。
- `rd-server`：通用 relay 已支持 Candidate 转发，无需改。
- App：后端把 ICE 服务器配置（STUN/TURN URL+凭证）经事件下发前端；前端 `RTCPeerConnection({ iceServers })`；host 候选经 `viewer_signal`/事件交换。
- `deploy/`：docker-compose（coturn/Caddy/rd-server）、coturn.conf、Caddyfile、.env.example、DEPLOY.md。

## 4. 数据流

### 4.1 连接（M2 认证通过后）
1. host 建 str0m Rtc（enable_bwe），绑 UDP socket。
2. host 并行收集 host/srflx/relay 候选，逐个 add_local_candidate + Signal::Candidate 发主控（trickle）。
3. 主控浏览器 RTCPeerConnection(iceServers) createOffer → Offer 发 host；onicecandidate → Candidate 发 host。
4. host accept_offer → Answer 回主控；收主控候选 add_remote_candidate。
5. str0m ICE 配对连通性检查：直连优先，失败走 relay；DTLS-SRTP 建立 → 媒体。

### 4.2 传输路由判定
- str0m Transmit.destination 为对端候选地址。属于对端 relay 候选 → 经本端 TURN send_to；否则直接 UDP。
- 入站：直连 UDP 包 + 本端 TURN Data indication → Input::Receive，source 标对端候选地址供 str0m 匹配候选对。

### 4.3 BWE 码率自适应
- str0m EgressBitrateEstimate(bps) → 编码器目标码率钳制到 [档位下限, 档位上限]。
- openh264 动态码率：raw_api().set_option(ENCODER_OPTION_BITRATE)；跨档可重建编码器。
- 拥塞 → 估计降 → 码率降 → 保流畅；恢复回升。

### 4.4 断线/重连
- ICE Disconnected → UI 提示。
- TURN 分配过期 → refresh；失败重新 Allocate。

## 5. 错误处理

| 场景 | 处理 |
|---|---|
| STUN 超时 | 无 srflx，降级 host+relay，记日志 |
| TURN Allocate 失败 | 无 relay，仅 P2P，UI 提示「中继不可用」 |
| ICE 全失败 | 明确提示 + 候选诊断日志 |
| TURN 过期 | refresh；失败重 Allocate |
| BWE 异常 | 码率钳制档位上下限 |
| 跨网段不通 | 文档排查清单（安全组/coturn/对称 NAT） |

## 6. 测试（分层）

**本地可验证**：
- STUN srflx 获取（公共 STUN，需联网，`#[ignore]` 手动跑）。
- trickle ICE 信令回环（扩展 M2 集成测试）。
- IceTransport 路由判定单元测试（直连 vs relay）。
- BWE → 编码器码率联动测试。

**需用户部署+跨网段真机**：
- TURN 中继连通、P2P 打洞成功率、弱网自适应（clumsy/Network Link Conditioner）、跨网段双机互连。

## 7. 部署（用户云服务器）

前提：域名指向云服务器（TLS 必需）。

`deploy/docker-compose.yml`：coturn + Caddy（TLS）+ rd-server。
- coturn：long-term credential（静态 user/pass，host TURN 客户端与浏览器 iceServers 共用）；监听 3478（STUN UDP/TCP）、5349（TURN TLS）；relay 端口段 49152–49999。
- Caddy：wss → rd-server，turns → coturn。
- 安全组：443、3478 UDP/TCP、5349、relay UDP 段、8765（信令）。
- `.env.example`：DOMAIN / TURN_USER / TURN_PASS / RELAY_PORT_MIN/MAX。
- `DEPLOY.md`：步骤 + 排查清单。

## 8. 风险与缓解

| 风险 | 缓解 |
|---|---|
| str0m + TURN 客户端集成复杂（sans-IO 与 async TURN 桥接） | IceTransport 明确边界；mux 单元测试；host 转 tokio 统一驱动 |
| turn/stun crate API 与 str0m 时间模型差异 | M3 初期 spike 验证 TURN allocate+收发最小回路 |
| 无法本地跨网段验证 | 分层：本地验证 mux/信令/BWE；连通性由用户真机验证，提供排查清单 |
| 对称 NAT P2P 失败 | relay 兜底必通（经云）；文档说明 |
| openh264 动态码率 API 限制 | raw_api set_option；必要时重建编码器 |

## 9. 里程碑

- **M3.0 spike**：turn crate 最小 Allocate+send/recv 回路验证（本地 coturn 或公共 TURN）；stun srflx 获取验证。
- **M3.1 rd-ice**：gather_srflx + TurnClient + IceTransport（mux 单元测试）。
- **M3.2 host 集成**：run loop 转 tokio + trickle ICE + 浏览器 iceServers（本地回环验证信令）。
- **M3.3 BWE 自适应**：EgressBitrateEstimate → 码率联动（本地测试）。
- **M3.4 部署**：coturn/Caddy/docker-compose + 文档；用户部署跨网段验证。