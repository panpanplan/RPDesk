# M3 实施计划：公网 NAT 穿透（STUN/TURN + P2P + 中继 + BWE 自适应）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 把远控连接从局域网扩展到公网：被控端收集 host/srflx/relay 候选，trickle ICE 交换，P2P 直连优先、TURN 中继兜底，BWE 驱动码率自适应；提供 coturn/Caddy 部署配置。

**Architecture:** 新增 `rd-ice`（手写 STUN binding 取 srflx + turn crate 取 relay + IceTransport 传输 mux）。host run loop 迁移 tokio async 以同时驱动 str0m 与 TURN 连接。trickle ICE 经 M2 信令交换候选。浏览器 RTCPeerConnection 配 iceServers。

**Tech Stack:** str0m 0.26（enable_bwe）、turn 0.17.4、webrtc-util 0.17.4（Conn trait）、tokio 1、手写 STUN（RFC5389/8489）。部署 coturn + Caddy + docker-compose。

**Spec:** `docs/superpowers/specs/2026-12-22-m3-nat-traversal-design.md`。M1/M2 已完成（28 测试绿）。

**已核实 API（2026-12-22）：**
- `turn::client::Client::new(ClientConfig).await`；`client.listen().await`（须 spawn 常驻）；`client.allocate().await -> impl Conn`；`client.send_binding_request().await -> SocketAddr`；`client.close().await`。
- `ClientConfig { stun_serv_addr, turn_serv_addr, username, password, realm, software, rto_in_ms: u16, conn: Arc<dyn Conn+Send+Sync>, vnet: Option<Arc<Net>> }`（无 Default，须全字段构造；conn 用 `Arc::new(tokio::net::UdpSocket)`，vnet=None）。
- `webrtc_util::conn::Conn`：`local_addr() -> Result<SocketAddr>`、`remote_addr() -> Option<SocketAddr>`、`send_to(buf, target).await -> Result<usize>`、`recv_from(buf).await -> Result<(usize, SocketAddr)>`、`close().await`（async_trait，调用加 `.await`）。tokio UdpSocket 实现 Conn。
- str0m：`Candidate::server_reflexive(addr, base, "udp")`、`Candidate::relayed(addr, local, "udp")`；`RtcConfig::enable_bwe(Some(Bitrate::from_bps(n)))`；`Event::EgressBitrateEstimate(BweKind)`，`BweKind::Twcc{estimate: Bitrate, can_probe}` / `Remb{estimate, mid}`；`Bitrate::as_bps()`（以 docs.rs 为准，可能为 `as_f64`/`bps()`）。
- openh264 动态码率：`encoder.raw_api()`（unsafe）`set_option(ENCODER_OPTION_BITRATE, &mut BitRate)`；或重建编码器。

**验证分层（重要）：** 本地可验证——STUN srflx（公共 STUN，`#[ignore]` 手动）、mux 路由单元测试、trickle 信令回环、BWE 联动。需用户部署+跨网段真机——TURN 中继连通、P2P 打洞、弱网实测。**M3.0 spike 是 TURN 集成的门禁，未通过不进 M3.2 集成。**

---

## 文件结构

```
crates/ice/                      # 新 crate rd-ice
├── Cargo.toml
├── src/{lib.rs,stun.rs,turn.rs,mux.rs}
└── tests/{stun_live.rs,mux.rs}
crates/host/src/lib.rs           # run loop 转 tokio + 候选收集 + BWE + mux
crates/host/Cargo.toml           # 加 rd-ice/tokio/turn
crates/protocol/src/signaling.rs # SignalPayload::Candidate
app/src-tauri/src/rtc.rs         # host 启动改 async + ICE 配置下发 + 候选交换
app/src-tauri/src/lib.rs         # ice_servers 命令
app/src/main.ts                  # 浏览器 iceServers + onicecandidate
deploy/
├── docker-compose.yml
├── coturn/turnserver.conf
├── Caddyfile
├── .env.example
└── DEPLOY.md
```

---

### Task 1: rd-ice 脚手架 + 手写 STUN srflx（TDD +  live spike）

**Files:**
- Create: `crates/ice/Cargo.toml`、`src/lib.rs`、`src/stun.rs`
- Test: `crates/ice/tests/stun_live.rs`
- Modify: 根 `Cargo.toml`（members + workspace.dependencies 加 rd-ice/turn/webrtc-util）

- [ ] **Step 1: 根 Cargo.toml**

members 加 `"crates/ice"`。`[workspace.dependencies]` 加：
```toml
turn = "0.17"
webrtc-util = "0.17"
rd-ice = { path = "crates/ice" }
```

- [ ] **Step 2: crate Cargo.toml + lib.rs**

`crates/ice/Cargo.toml`：
```toml
[package]
name = "rd-ice"
version.workspace = true
edition.workspace = true

[dependencies]
tokio = { version = "1", features = ["net", "time", "sync", "macros", "rt"] }
turn = { workspace = true }
webrtc-util = { workspace = true }
thiserror = { workspace = true }
rand = { workspace = true }
str0m = { workspace = true }

[dev-dependencies]
tokio = { version = "1", features = ["full"] }
```
`src/lib.rs`：
```rust
pub mod stun;
pub mod turn;
pub mod mux;
```
（turn/mux 在 Task 2/3 创建；本 Task 先只写 `pub mod stun;`，后续追加。）

- [ ] **Step 3: stun.rs（手写 RFC5389 binding，在媒体 socket 上取 srflx）**

```rust
use std::net::SocketAddr;
use std::time::Duration;
use rand::Rng;
use tokio::net::UdpSocket;

#[derive(Debug, thiserror::Error)]
pub enum StunError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("stun timeout")]
    Timeout,
    #[error("bad stun response")]
    BadResponse,
}

const MAGIC: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_XOR_MAPPED: u16 = 0x0020;
const ATTR_MAPPED: u16 = 0x0001;

/// 在给定 socket 上向 STUN 服务器发 binding request，返回公网反射地址（srflx）。
pub async fn srflx(socket: &UdpSocket, stun_server: SocketAddr) -> Result<SocketAddr, StunError> {
    let mut tid = [0u8; 12];
    rand::rng().fill(&mut tid);
    let mut req = Vec::with_capacity(20);
    req.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    req.extend_from_slice(&0u16.to_be_bytes()); // length=0
    req.extend_from_slice(&MAGIC.to_be_bytes());
    req.extend_from_slice(&tid);
    socket.send_to(&req, stun_server).await?;

    let mut buf = [0u8; 512];
    let (n, _) = tokio::time::timeout(Duration::from_secs(3), socket.recv_from(&mut buf))
        .await
        .map_err(|_| StunError::Timeout)??;
    parse_mapped(&buf[..n], &tid)
}

fn parse_mapped(buf: &[u8], tid: &[u8; 12]) -> Result<SocketAddr, StunError> {
    if buf.len() < 20 { return Err(StunError::BadResponse); }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    if msg_type != BINDING_SUCCESS { return Err(StunError::BadResponse); }
    if &buf[8..20] != tid { return Err(StunError::BadResponse); }
    let mut pos = 20;
    let end = 20 + msg_len.min(buf.len() - 20);
    while pos + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let attr_len = u16::from_be_bytes([buf[pos + 2], buf[pos + 3]]) as usize;
        let val = &buf[pos + 4..(pos + 4 + attr_len).min(end)];
        if attr_type == ATTR_XOR_MAPPED && val.len() >= 8 {
            let port = u16::from_be_bytes([val[2], val[3]]) ^ (MAGIC >> 16) as u16;
            let ip = [
                val[4] ^ (MAGIC >> 24) as u8,
                val[5] ^ (MAGIC >> 16) as u8,
                val[6] ^ (MAGIC >> 8) as u8,
                val[7] ^ MAGIC as u8,
            ];
            return Ok(SocketAddr::from((ip, port)));
        }
        if attr_type == ATTR_MAPPED && val.len() >= 8 {
            let port = u16::from_be_bytes([val[2], val[3]]);
            let ip = [val[4], val[5], val[6], val[7]];
            return Ok(SocketAddr::from((ip, port)));
        }
        pos += 4 + ((attr_len + 3) & !3); // 4 字节对齐
    }
    Err(StunError::BadResponse)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success_response(tid: &[u8; 12], xor_ip: [u8; 4], xor_port: u16) -> Vec<u8> {
        let mut val = vec![0u8, 1]; // family IPv4
        val.extend_from_slice(&(xor_port ^ (MAGIC >> 16) as u16).to_be_bytes());
        for i in 0..4 { val.push(xor_ip[i] ^ ((MAGIC >> (24 - 8 * i)) as u8)); }
        let mut body = Vec::new();
        body.extend_from_slice(&ATTR_XOR_MAPPED.to_be_bytes());
        body.extend_from_slice(&(val.len() as u16).to_be_bytes());
        body.extend_from_slice(&val);
        let mut msg = Vec::new();
        msg.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
        msg.extend_from_slice(&(body.len() as u16).to_be_bytes());
        msg.extend_from_slice(&MAGIC.to_be_bytes());
        msg.extend_from_slice(tid);
        msg.extend_from_slice(&body);
        msg
    }

    #[test]
    fn parses_xor_mapped_address() {
        let tid = [7u8; 12];
        let ip = [203, 0, 113, 5];
        let port = 12345;
        let msg = success_response(&tid, ip, port);
        let addr = parse_mapped(&msg, &tid).unwrap();
        assert_eq!(addr, SocketAddr::from((ip, port)));
    }

    #[test]
    fn rejects_wrong_tid() {
        let msg = success_response(&[7u8; 12], [1, 2, 3, 4], 100);
        assert!(parse_mapped(&msg, &[9u8; 12]).is_err());
    }

    #[test]
    fn rejects_non_success() {
        let mut msg = success_response(&[7u8; 12], [1, 2, 3, 4], 100);
        msg[0] = 0x01; msg[1] = 0x11; // error response
        assert!(parse_mapped(&msg, &[7u8; 12]).is_err());
    }
}
```

- [ ] **Step 4: 单元测试**

Run: `cargo test -p rd-ice`
Expected: 3 PASS。

- [ ] **Step 5: live spike（需联网，手动）**

`crates/ice/tests/stun_live.rs`：
```rust
use std::net::SocketAddr;
use tokio::net::UdpSocket;

#[tokio::test]
#[ignore = "needs internet; run with --ignored"]
async fn srflx_from_public_stun() {
    let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let server: SocketAddr = "stun.l.google.com:19302".to_socket_addrs().unwrap().next().unwrap();
    let addr = rd_ice::stun::srflx(&socket, server).await.unwrap();
    println!("srflx = {addr}");
    assert!(!addr.ip().is_loopback());
}
```
（`to_socket_addrs` 需 `use std::net::ToSocketAddrs;`。）
Run: `cargo test -p rd-ice --test stun_live -- --ignored --nocapture`
Expected: 打印公网 srflx 地址（非回环）。**记录结果到 spike 报告。** 若无网络则跳过，注明。

- [ ] **Step 6: Commit**

```bash
git add crates/ice Cargo.toml Cargo.lock
git commit -m "feat(ice): 手写 STUN binding 取 srflx（单元测试+live spike）"
```

---

### Task 2: rd-ice::turn — TURN 客户端封装（spike 门禁）

**Files:**
- Create: `crates/ice/src/turn.rs`
- Modify: `crates/ice/src/lib.rs`（加 `pub mod turn;`）

- [ ] **Step 1: turn.rs**

```rust
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::UdpSocket;
use turn::client::{Client, ClientConfig};
use webrtc_util::conn::Conn;

#[derive(Debug, thiserror::Error)]
pub enum TurnError {
    #[error("turn: {0}")]
    Turn(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone)]
pub struct TurnConfig {
    pub turn_server: String,   // "host:3478"
    pub stun_server: String,   // "host:3478"
    pub username: String,
    pub password: String,
    pub realm: String,
}

pub struct TurnClient {
    client: Client,
    relay: Arc<dyn Conn + Send + Sync>,
    relay_addr: SocketAddr,
}

impl TurnClient {
    pub async fn connect(cfg: TurnConfig) -> Result<Self, TurnError> {
        let sock = UdpSocket::bind("0.0.0.0:0").await?;
        let conn: Arc<dyn Conn + Send + Sync> = Arc::new(sock);
        let config = ClientConfig {
            stun_serv_addr: cfg.stun_server,
            turn_serv_addr: cfg.turn_server,
            username: cfg.username,
            password: cfg.password,
            realm: cfg.realm,
            software: "rd-ice".to_string(),
            rto_in_ms: 200,
            conn,
            vnet: None,
        };
        let client = Client::new(config).await.map_err(|e| TurnError::Turn(e.to_string()))?;
        // listen 必须常驻驱动
        let c2 = client.clone();
        tokio::spawn(async move { let _ = c2.listen().await; });
        let relay_conn = client.allocate().await.map_err(|e| TurnError::Turn(e.to_string()))?;
        let relay: Arc<dyn Conn + Send + Sync> = Arc::new(relay_conn);
        let relay_addr = relay.local_addr().map_err(|e| TurnError::Turn(e.to_string()))?;
        Ok(Self { client, relay, relay_addr })
    }

    pub fn relay_addr(&self) -> SocketAddr { self.relay_addr }

    pub async fn send_to(&self, data: &[u8], target: SocketAddr) -> Result<usize, TurnError> {
        self.relay.send_to(data, target).await.map_err(|e| TurnError::Turn(e.to_string()))
    }

    pub async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr), TurnError> {
        self.relay.recv_from(buf).await.map_err(|e| TurnError::Turn(e.to_string()))
    }

    pub async fn close(&self) { let _ = self.client.close().await; }
}
```
注意：`allocate()` 返回 `impl Conn`，`Arc::new(relay_conn)` 需 `Arc<dyn Conn+Send+Sync>` 强制转换——若编译器要求，写 `let relay: Arc<dyn Conn + Send + Sync> = Arc::new(relay_conn);`（已写）。`Client: Clone`（已确认）。

- [ ] **Step 2: 编译检查**

Run: `cargo check -p rd-ice`
Expected: 编译通过（按编译器提示修正 Conn 转换/字段）。

- [ ] **Step 3: TURN live spike（需 TURN 服务器，门禁）**

`crates/ice/tests/turn_live.rs`：
```rust
use rd_ice::turn::{TurnClient, TurnConfig};

#[tokio::test]
#[ignore = "needs a TURN server; set RD_TURN_* env, run --ignored"]
async fn turn_allocate() {
    let cfg = TurnConfig {
        turn_server: std::env::var("RD_TURN_SERVER").unwrap_or_else(|_| "127.0.0.1:3478".into()),
        stun_server: std::env::var("RD_TURN_SERVER").unwrap_or_else(|_| "127.0.0.1:3478".into()),
        username: std::env::var("RD_TURN_USER").unwrap_or_else(|_| "rd".into()),
        password: std::env::var("RD_TURN_PASS").unwrap_or_else(|_| "rdpass".into()),
        realm: std::env::var("RD_TURN_REALM").unwrap_or_else(|_| "rd".into()),
    };
    let client = TurnClient::connect(cfg).await.expect("allocate failed");
    println!("relay addr = {}", client.relay_addr());
    assert!(!client.relay_addr().ip().is_loopback() || client.relay_addr().port() != 0);
    client.close().await;
}
```
Run（需先有 TURN 服务器，可用 Task 6 的 coturn 或公共 TURN）：
`RD_TURN_SERVER=<host:3478> RD_TURN_USER=rd RD_TURN_PASS=rdpass RD_TURN_REALM=rd cargo test -p rd-ice --test turn_live -- --ignored --nocapture`
Expected: 打印 relay 地址。**这是 TURN 集成门禁：通过才进 Task 4 host 集成。** 若本阶段无 TURN 服务器，先做 Task 6 部署本地 coturn 再回跑。

- [ ] **Step 4: Commit**

```bash
git add crates/ice
git commit -m "feat(ice): TURN 客户端封装（allocate/relay 收发）+ live spike 门禁"
```

---

### Task 3: rd-ice::mux — 传输多路复用（TDD）

**Files:**
- Create: `crates/ice/src/mux.rs`
- Modify: `crates/ice/src/lib.rs`（加 `pub mod mux;`）
- Test: `crates/ice/tests/mux.rs`

- [ ] **Step 1: 写失败测试（路由判定）**

`crates/ice/src/mux.rs` 先写测试：
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    fn addr(s: &str) -> SocketAddr { s.parse().unwrap() }

    #[test]
    fn relay_dest_detected() {
        let mut t = IceTransport::new_without_turn_for_test();
        t.add_peer_relay(addr("1.2.3.4:5000"));
        assert!(t.is_relay_dest(addr("1.2.3.4:5000")));
        assert!(!t.is_relay_dest(addr("5.6.7.8:6000")));
    }

    #[test]
    fn no_turn_means_never_relay() {
        let t = IceTransport::new_without_turn_for_test();
        assert!(!t.is_relay_dest(addr("1.2.3.4:5000")));
    }
}
```
Run: `cargo test -p rd-ice mux` → FAIL（类型未定义）。

- [ ] **Step 2: 实现 mux**

在测试前写：
```rust
use std::collections::HashSet;
use std::net::SocketAddr;
use tokio::net::UdpSocket;
use crate::turn::TurnClient;

/// 收到的包：数据 + 源地址 + 本端目的地址（喂 str0m Input::Receive）。
pub struct Incoming {
    pub n: usize,
    pub source: SocketAddr,
    pub dest: SocketAddr,
}

pub struct IceTransport {
    media: UdpSocket,
    media_addr: SocketAddr,
    turn: Option<TurnClient>,
    peer_relays: HashSet<SocketAddr>,
}

impl IceTransport {
    pub fn new(media: UdpSocket, turn: Option<TurnClient>) -> std::io::Result<Self> {
        let media_addr = media.local_addr()?;
        Ok(Self { media, media_addr, turn, peer_relays: HashSet::new() })
    }

    pub fn media_addr(&self) -> SocketAddr { self.media_addr }
    pub fn has_turn(&self) -> bool { self.turn.is_some() }

    pub fn add_peer_relay(&mut self, addr: SocketAddr) { self.peer_relays.insert(addr); }

    pub fn is_relay_dest(&self, dest: SocketAddr) -> bool {
        self.turn.is_some() && self.peer_relays.contains(&dest)
    }

    /// 发送 str0m Transmit：对端 relay → 经 TURN；否则直连。
    pub async fn send(&self, data: &[u8], dest: SocketAddr) -> std::io::Result<()> {
        if self.is_relay_dest(dest) {
            if let Some(t) = &self.turn {
                let _ = t.send_to(data, dest).await;
                return Ok(());
            }
        }
        self.media.send_to(data, dest).await?;
        Ok(())
    }

    /// 收直连媒体包。
    pub async fn recv_media(&self, buf: &mut [u8]) -> std::io::Result<Incoming> {
        let (n, source) = self.media.recv_from(buf).await?;
        Ok(Incoming { n, source, dest: self.media_addr })
    }

    /// 收 TURN 中继包；无 TURN 时返回 None。host loop 用独立 buf 以 select 驱动两路。
    pub async fn recv_turn(&self, buf: &mut [u8]) -> Option<std::io::Result<Incoming>> {
        let t = self.turn.as_ref()?;
        let r = t.recv_from(buf).await;
        Some(match r {
            Ok((n, source)) => Ok(Incoming { n, source, dest: t.relay_addr() }),
            Err(e) => Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())),
        })
    }

    #[cfg(test)]
    pub fn new_without_turn_for_test() -> Self {
        let std_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_sock.set_nonblocking(true).unwrap();
        let media = UdpSocket::from_std(std_sock).unwrap();
        Self::new(media, None).unwrap()
    }
}
```
设计说明：recv 拆为 recv_media/recv_turn 两方法（而非单一合并 recv），因为 `tokio::select!` 两分支不能同时可变借同一个 buf；host loop 各持独立 buf 分别驱动。测试只测路由判定（is_relay_dest）。

- [ ] **Step 3: 测试**

Run: `cargo test -p rd-ice`
Expected: stun 3 + mux 2 = 5 PASS。

- [ ] **Step 4: Commit**

```bash
git add crates/ice
git commit -m "feat(ice): 传输 mux（直连/中继路由判定 + 双路收包）"
```

---

### Task 4: rd-host — tokio 化 + 候选收集 + BWE + mux 集成

**Files:**
- Modify: `crates/host/Cargo.toml`（加 rd-ice/tokio/turn）
- Modify: `crates/host/src/lib.rs`（重写 run loop 为 async）
- Modify: `crates/host/tests/loopback.rs`（适配 async）

这是 M3 核心集成。host run loop 改 async，收集候选，驱动 mux，处理 BWE。

- [ ] **Step 1: Cargo.toml 加依赖**

`[dependencies]` 加：
```toml
rd-ice = { workspace = true }
tokio = { version = "1", features = ["full"] }
```

- [ ] **Step 2: 重写 lib.rs**

新增 ICE 配置与候选收集，run 改 async。关键结构：
```rust
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::capture::Capture;
use rd_core::encode::VideoEncoder;
use rd_core::input::InputInjector;
use rd_ice::mux::IceTransport;
use rd_ice::stun;
use rd_ice::turn::{TurnClient, TurnConfig};
use rd_protocol::InputEvent;
use str0m::bwe::Bitrate;
use str0m::change::SdpOffer;
use str0m::media::{MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;

#[derive(Clone, Default)]
pub struct IceConfig {
    pub stun_server: Option<String>,   // "host:3478"
    pub turn: Option<TurnConfig>,
}

pub struct HostSession {
    rtc: Rtc,
    transport: IceTransport,
    video_mid: Option<Mid>,
    local_candidates: Vec<Candidate>,
}
```
`accept` 改 async，收集候选：
```rust
impl HostSession {
    pub async fn accept(
        offer_sdp: &str,
        advertise_ips: &[IpAddr],
        ice_cfg: &IceConfig,
        on_candidate: impl Fn(String),
    ) -> Result<(Self, String), HostError> {
        let socket = UdpSocket::bind("0.0.0.0:0").await?;
        let port = socket.local_addr()?.port();
        let mut rtc = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_bwe(Some(Bitrate::from_bps(2_000_000)))
            .build(Instant::now());

        let mut local_candidates = Vec::new();
        // host 候选
        for ip in advertise_ips {
            let c = Candidate::host(SocketAddr::new(*ip, port), "udp")?;
            rtc.add_local_candidate(c.clone());
            on_candidate(c.to_sdp_string());
            local_candidates.push(c);
        }
        // srflx（在媒体 socket 上）
        if let Some(server) = &ice_cfg.stun_server {
            if let Ok(sa) = resolve(server).await {
                if let Ok(mapped) = stun::srflx(&socket, sa).await {
                    if let Ok(c) = Candidate::server_reflexive(mapped, SocketAddr::new(advertise_ips[0], port), "udp") {
                        rtc.add_local_candidate(c.clone());
                        on_candidate(c.to_sdp_string());
                        local_candidates.push(c);
                    }
                }
            }
        }
        // relay（TURN）
        let turn = if let Some(cfg) = &ice_cfg.turn {
            match TurnClient::connect(cfg.clone()).await {
                Ok(t) => {
                    let relay_addr = t.relay_addr();
                    if let Ok(c) = Candidate::relayed(relay_addr, socket.local_addr()?, "udp") {
                        rtc.add_local_candidate(c.clone());
                        on_candidate(c.to_sdp_string());
                        local_candidates.push(c);
                    }
                    Some(t)
                }
                Err(_) => None,
            }
        } else { None };

        let transport = IceTransport::new(socket, turn)?;
        let offer = SdpOffer::from_sdp_string(offer_sdp)?;
        let answer = rtc.sdp_api().accept_offer(offer)?;
        let mut session = Self { rtc, transport, video_mid: None, local_candidates };
        let (_t, events) = session.drain().await?;
        for ev in events {
            if let Event::MediaAdded(m) = ev {
                if m.kind == MediaKind::Video { session.video_mid = Some(m.mid); }
            }
        }
        Ok((session, answer.to_sdp_string()))
    }

    pub fn add_remote_candidate(&mut self, sdp: &str) -> Result<(), HostError> {
        let c = Candidate::from_sdp_string(sdp)?;
        if c.kind() == str0m::CandidateKind::Relayed {
            self.transport.add_peer_relay(c.addr());
        }
        self.rtc.add_remote_candidate(c);
        Ok(())
    }
    // ……drain 改 async（send 经 transport.send().await）
}
```
`drain` 改 async：`Output::Transmit(t) => self.transport.send(&t.contents, t.destination).await?`。
`run` 改 async，用 `tokio::select!` 驱动 media/turn 收包 + 超时 + 帧定时：
```rust
pub async fn run(
    mut self,
    mut capture: impl Capture,
    mut encoder: impl VideoEncoder,
    injector: Arc<Mutex<dyn InputInjector>>,
    stop: Arc<AtomicBool>,
    fps: u32,
    bitrate_range: (u32, u32),
) -> Result<(), HostError> {
    let frame_interval = Duration::from_millis(1000 / fps.max(1) as u64);
    let start = Instant::now();
    let mut last_frame = Instant::now() - frame_interval;
    let mut media_buf = vec![0u8; 2000];
    let mut turn_buf = vec![0u8; 2000];
    loop {
        if stop.load(Ordering::Relaxed) || !self.rtc.is_alive() { break; }
        let (timeout, events) = self.drain().await?;
        for ev in events {
            match ev {
                Event::MediaAdded(m) => { if m.kind == MediaKind::Video { self.video_mid = Some(m.mid); } }
                Event::KeyframeRequest(_) => encoder.force_keyframe(),
                Event::ChannelData(d) => {
                    if let Ok(ev) = serde_json::from_slice::<InputEvent>(&d.data) {
                        let _ = injector.lock().unwrap().apply(&ev);
                    }
                }
                Event::EgressBitrateEstimate(kind) => {
                    let bps = match kind {
                        str0m::bwe::BweKind::Twcc { estimate, .. } => estimate.as_bps(),
                        str0m::bwe::BweKind::Remb { estimate, .. } => estimate.as_bps(),
                        _ => bitrate_range.1,
                    } as u32;
                    let clamped = bps.clamp(bitrate_range.0, bitrate_range.1);
                    set_encoder_bitrate(&mut encoder, clamped);
                }
                _ => {}
            }
        }
        let now = Instant::now();
        let next_frame = last_frame + frame_interval;
        if now >= next_frame && self.rtc.is_connected() {
            if let Some(mid) = self.video_mid {
                let img = capture.capture().map_err(|e| HostError::Capture(e.to_string()))?;
                let data = encoder.encode(&img).map_err(|e| HostError::Encode(e.to_string()))?;
                if !data.is_empty() {
                    if let Some(writer) = self.rtc.writer(mid) {
                        if let Some(p) = writer.payload_params().nth(0) {
                            let pt = p.pt();
                            let mt = (Instant::now() - start).into();
                            writer.write(pt, Instant::now(), mt, data)?;
                        }
                    }
                }
                last_frame = Instant::now();
                continue;
            }
        }
        let wait = timeout.min(next_frame).saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        // 收包：media 与 turn 两路 + 超时
        let sleep = tokio::time::sleep(wait);
        tokio::pin!(sleep);
        if self.transport.has_turn() {
            tokio::select! {
                r = self.transport.recv_media(&mut media_buf) => { self.feed(r?, &media_buf).await?; }
                Some(r) = self.transport.recv_turn(&mut turn_buf) => { self.feed(r?, &turn_buf).await?; }
                _ = &mut sleep => { self.rtc.handle_input(Input::Timeout(Instant::now()))?; }
            }
        } else {
            tokio::select! {
                r = self.transport.recv_media(&mut media_buf) => { self.feed(r?, &media_buf).await?; }
                _ = &mut sleep => { self.rtc.handle_input(Input::Timeout(Instant::now()))?; }
            }
        }
    }
    Ok(())
}

async fn feed(&mut self, inc: rd_ice::mux::Incoming, buf: &[u8]) -> Result<(), HostError> {
    let receive = Receive {
        proto: Protocol::Udp,
        source: inc.source,
        destination: inc.dest,
        contents: (&buf[..inc.n]).try_into().map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "pkt"))?,
    };
    self.rtc.handle_input(Input::Receive(Instant::now(), receive))?;
    Ok(())
}
```
辅助函数：
```rust
async fn resolve(server: &str) -> Result<SocketAddr, HostError> {
    use tokio::net::lookup_host;
    lookup_host(server).await?.next().ok_or_else(|| HostError::Capture("resolve failed".into()))
}

fn set_encoder_bitrate(encoder: &mut impl VideoEncoder, bps: u32) {
    encoder.set_bitrate(bps);
}
```
`VideoEncoder` trait 需加 `fn set_bitrate(&mut self, bps: u32)`（Task 5 在 rd-core 实现）。`HostError` 加 `#[error("ice: {0}")] Ice(#[from] rd_ice::...)` 等按需。`resolve` 错误用 HostError::Io。

注意：`Candidate::clone()` 需 Candidate: Clone（已确认 M1）。`CandidateKind::Relayed` 路径以 docs.rs 为准（`str0m::CandidateKind`）。`Bitrate::as_bps()` 若不存在改 `as_f64() as u32` 或 `.bps()`——spike 确认。

- [ ] **Step 3: 适配 loopback 测试为 async**

`crates/host/tests/loopback.rs` 改 `#[tokio::test]`，`HostSession::accept(...).await`，`host.run(...).await`（在 tokio task 内）。viewer 驱动也改 async（tokio UdpSocket）。保留断言（解码≥10帧+输入）。IceConfig::default()（无 STUN/TURN，纯 host 候选回环）。

- [ ] **Step 4: 编译 + 回环测试**

Run: `cargo test -p rd-host`
Expected: loopback PASS（async 化后 ICE 仍 Completed）。

- [ ] **Step 5: Commit**

```bash
git add crates/host
git commit -m "feat(host): tokio 化 + 候选收集(host/srflx/relay) + mux + BWE 自适应"
```

---

### Task 5: rd-core — 编码器动态码率

**Files:**
- Modify: `crates/core/src/encode.rs`（VideoEncoder 加 set_bitrate）

- [ ] **Step 1: trait 加方法 + 实现**

`VideoEncoder` trait 加：
```rust
fn set_bitrate(&mut self, bps: u32);
```
`OpenH264Encoder` 实现（用 raw_api set_option；若 unsafe API 不便，重建编码器）：
```rust
fn set_bitrate(&mut self, bps: u32) {
    // 重建编码器以应用新码率（openh264 安全 API 无动态 set_bitrate）
    if let Ok(enc) = OpenH264Encoder::new(bps, 30) {
        self.encoder = enc.encoder;
        // 保留 yuv/dims
    }
}
```
注意：重建后首帧为 IDR（可接受，码率变化时刷新）。`OpenH264Encoder` 字段 encoder/yuv/dims 已存在。若 raw_api 可用优先用 `unsafe { self.encoder.raw_api().set_option(...) }`（需 openh264_sys2 ENCODER_OPTION_BITRATE + BitRate 类型），spike 确认；否则用重建法（已写，安全）。

- [ ] **Step 2: 测试**

加测试：`set_bitrate` 后 encode 仍产出有效帧。
Run: `cargo test -p rd-core`
Expected: 全绿。

- [ ] **Step 3: Commit**

```bash
git add crates/core
git commit -m "feat(core): 编码器动态码率（BWE 自适应用）"
```

---

### Task 6: 部署配置（coturn + Caddy + docker-compose）

**Files:**
- Create: `deploy/docker-compose.yml`、`deploy/coturn/turnserver.conf`、`deploy/Caddyfile`、`deploy/.env.example`、`deploy/DEPLOY.md`

- [ ] **Step 1: .env.example**

```env
DOMAIN=rd.example.com
TURN_USER=rd
TURN_PASS=change_me_strong
TURN_REALM=rd
RELAY_PORT_MIN=49152
RELAY_PORT_MAX=49999
SIGNALING_PORT=8765
```

- [ ] **Step 2: coturn/turnserver.conf**

```conf
listening-port=3478
tls-listening-port=5349
realm=${TURN_REALM}
user=${TURN_USER}:${TURN_PASS}
lt-cred-mech
min-port=${RELAY_PORT_MIN}
max-port=${RELAY_PORT_MAX}
fingerprint
no-multicast-peers
no-cli
cert=/etc/coturn/cert.pem
pkey=/etc/coturn/key.pem
```
（coturn 不直接展开 env；DEPLOY.md 说明用 envsubst 生成或手动替换。提供 `turnserver.conf.template` + 生成脚本。）

- [ ] **Step 3: Caddyfile**

```caddyfile
{$DOMAIN} {
    reverse_proxy /ws rd-server:8765
    reverse_proxy rd-server:8765
}
```
（turns 由 coturn 自带 TLS 5349，Caddy 主要终结 wss。证书挂载到 coturn。）

- [ ] **Step 4: docker-compose.yml**

```yaml
services:
  rd-server:
    build: { context: .., dockerfile: deploy/Dockerfile.server }
    environment: [RD_DB=/data/devices.db]
    volumes: [rd-data:/data]
    ports: ["8765:8765"]
    restart: unless-stopped
  coturn:
    image: coturn/coturn:latest
    network_mode: host
    volumes:
      - ./coturn/turnserver.conf:/etc/coturn/turnserver.conf:ro
      - ./certs:/etc/coturn:ro
    restart: unless-stopped
  caddy:
    image: caddy:latest
    ports: ["443:443", "80:80"]
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
      - caddy-data:/data
    environment: [DOMAIN=${DOMAIN}]
    restart: unless-stopped
volumes: { rd-data: {}, caddy-data: {} }
```
`deploy/Dockerfile.server`：
```dockerfile
FROM rust:1.100 AS build
WORKDIR /src
COPY . .
RUN cargo build --release -p rd-server
FROM debian:bookworm-slim
COPY --from=build /src/target/release/rd-server /usr/local/bin/rd-server
EXPOSE 8765
CMD ["rd-server", "0.0.0.0:8765", "/data/devices.db"]
```

- [ ] **Step 5: DEPLOY.md**

写部署步骤：域名解析、安全组放行（443/80/3478 UDP+TCP/5349/relay UDP 段/8765）、证书准备（Caddy 自动 TLS；coturn 用同一证书或自签）、envsubst 生成 turnserver.conf、`docker compose up -d`、验证（`turnutils_uclient`）、排查清单（对称 NAT、端口、凭证）。

- [ ] **Step 6: Commit**

```bash
git add deploy
git commit -m "feat(deploy): coturn+Caddy+docker-compose 部署配置与文档"
```

---

### Task 7: App 集成（ICE 配置下发 + 浏览器 iceServers + 候选交换）

**Files:**
- Modify: `crates/protocol/src/signaling.rs`（SignalPayload::Candidate）
- Modify: `app/src-tauri/src/rtc.rs`（host async 启动 + 候选交换 + ICE 配置）
- Modify: `app/src-tauri/src/lib.rs`（ice_servers 命令）
- Modify: `app/src/main.ts`（iceServers + onicecandidate）

- [ ] **Step 1: 协议加 Candidate**

`SignalPayload` 加：
```rust
Candidate { candidate: String },
```

- [ ] **Step 2: rtc.rs host 启动改 async + 候选交换**

`start_host` 改为在 `tauri::async_runtime::spawn` 内：
```rust
fn start_host(&self, session: String, sdp: String, app: &AppHandle) {
    if sdp.is_empty() { return; }
    let app2 = app.clone();
    let mgr_out = self.out_tx.clone();
    let ice_cfg = self.ice_cfg.clone();   // Inner 加 ice_cfg: IceConfig
    tauri::async_runtime::spawn(async move {
        let screen = match primary_size() { Ok(s) => s, Err(_) => return };
        let injector = match EnigoInjector::new(screen) { Ok(i) => Arc::new(Mutex::new(i)), Err(_) => return };
        let ips = lan_ips();
        let sess = session.clone();
        let on_cand = move |c: String| {
            let _ = mgr_out.send(ClientMessage::Signal { session: sess.clone(), payload: SignalPayload::Candidate { candidate: c } });
        };
        let (host, answer) = match HostSession::accept(&sdp, &ips, &ice_cfg, on_cand).await { Ok(x) => x, Err(_) => return };
        let stop = Arc::new(AtomicBool::new(false));
        // 存 stop 到 host_active（需 Manager 内部可变访问——用 Arc<Mutex> 共享或回传）
        let _ = mgr_out.send(ClientMessage::Signal { session: session.clone(), payload: SignalPayload::Answer { sdp: answer } });
        let _ = app2.emit("host://active", serde_json::json!({"session": session}));
        let capture = match XcapCapture::primary() { Ok(c) => ScaledCapture::new(c, (1280, 720)), Err(_) => return };
        let encoder = match OpenH264Encoder::new(2_000_000, 30) { Ok(e) => e, Err(_) => return };
        let _ = host.run(capture, encoder, injector, stop, 30, (500_000, 4_000_000)).await;
    });
}
```
候选入站：`on_message` 的 `SignalPayload::Candidate` 分支 → 调 `host.add_remote_candidate`。但 host 在 spawn 内移动了——需共享 host 句柄。设计：用 `Arc<tokio::sync::Mutex<Option<HostSession>>>` 存活跃 host，候选到达时 lock 调 add_remote_candidate；run loop 也持该 Arc。**重构**：HostSession 的 run 需要 &mut self，候选注入也需 &mut self——用 channel 把候选送进 run loop 更干净。run loop 增加一个 `candidate_rx: mpsc::UnboundedReceiver<String>`，select 里收到候选调 add_remote_candidate。Manager 持 `host_cand_tx: HashMap<session, Sender<String>>`。Candidate 到达 → 查 tx 发送。

（实现时按 channel 方案：start_host 创建 candidate channel，tx 存 Manager，rx 传入 run；run select 加候选分支。HostSession::run 签名加 candidate_rx 参数。）

ICE 配置：Inner 加 `ice_cfg: IceConfig`，从 env（RD_STUN/RD_TURN_*）或命令设置。`ice_servers` 命令返回前端用的 iceServers JSON（STUN/TURN URL+凭证）。

- [ ] **Step 3: lib.rs 加 ice_servers 命令**

```rust
#[tauri::command]
fn ice_servers(manager: State<Arc<Manager>>) -> serde_json::Value {
    manager.ice_servers_json()
}
```
Manager::ice_servers_json 构造 `[{urls:"stun:<server>"},{urls:"turn:<server>",username,credential}]`。

- [ ] **Step 4: main.ts 浏览器 iceServers + 候选**

```ts
const iceServers = await invoke<any[]>("ice_servers");
pc = new RTCPeerConnection({ iceServers });
pc.onicecandidate = (e) => {
  if (e.candidate && currentSession) invoke("viewer_candidate", { session: currentSession, candidate: e.candidate.candidate });
};
```
加 `viewer_candidate` 命令 → Manager 发 Signal::Candidate。host 候选经 `sig://signal` kind="candidate" → `pc.addIceCandidate({candidate})`。
（M2 用非 trickle；M3 改 trickle：offer 不必等 gathering complete，候选逐个交换。调整 startViewer：createOffer 后立即 viewer_signal，候选经 onicecandidate 流式发送。）

- [ ] **Step 5: 前端构建 + 后端编译**

Run: `cd app && pnpm exec tsc --noEmit && pnpm build` + `cargo check -p remote-desktop-app`
Expected: 通过。

- [ ] **Step 6: 本地回环验证（trickle 信令）**

双实例 + 服务器（无 STUN/TURN，纯 host 候选）→ 连接渲染（验证 trickle 信令链路不回归）。

- [ ] **Step 7: Commit**

```bash
git add crates/protocol app
git commit -m "feat(app): trickle ICE + 浏览器 iceServers + 候选交换 + ICE 配置下发"
```

---

### Task 8: 端到端验收 + spike 报告

**Files:**
- Create: `docs/superpowers/spikes/2026-12-22-m3-results.md`

- [ ] **Step 1: 全量测试**

Run: `cargo test`
Expected: M2 28 + rd-ice 5 + 新增 = 全绿。

- [ ] **Step 2: 本地可验证项**

STUN srflx live（`--ignored`）、mux 单元测试、trickle 回环、BWE 联动（构造 EgressBitrateEstimate 验证 set_bitrate 调用）。

- [ ] **Step 3: 用户部署+跨网段验证清单（写入报告，由用户执行）**

- 部署 coturn（Task 6），跑 turn_live spike 确认 relay 分配。
- 两台跨网段机器：P2P 直连成功率、TURN 中继兜底、弱网（clumsy）码率自适应。
- 记录候选类型与连通路径。

- [ ] **Step 4: 写报告 + Commit**

```bash
git add docs
git commit -m "docs: M3 spike 报告与跨网段验收清单"
```

---

## 自查记录

- **Spec 覆盖**：rd-ice（stun/turn/mux）→Task 1/2/3；host tokio+候选+BWE→Task 4；动态码率→Task 5；部署→Task 6；trickle+iceServers+候选交换→Task 7；验收→Task 8。
- **门禁**：Task 2 TURN live spike 通过才进 Task 4 集成；无 TURN 服务器先做 Task 6 本地 coturn。
- **类型一致性**：IceConfig/TurnConfig/IceTransport/Incoming 跨 ice/host/app 一致；SignalPayload::Candidate 协议/后端/前端一致；VideoEncoder::set_bitrate trait/实现/host 调用一致。
- **已知 API 风险点**（Bitrate::as_bps、CandidateKind 路径、Conn 转换、openh264 动态码率）均标注 spike/编译器确认方法，无 TBD。
- **async 借用**：mux recv 拆为 recv_media/recv_turn 避免 select 共用 buf；host 候选注入用 channel 避免 &mut 冲突。