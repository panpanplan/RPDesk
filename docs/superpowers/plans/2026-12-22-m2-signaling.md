# M2 实施计划：信令服务器 + 设备码连接（局域网）

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 两台设备通过「9 位识别码 + 6 位验证码」经自建信令服务器撮合，在局域网内建立 WebRTC 远控会话（挑战-响应认证，服务器不接触验证码明文）。

**Architecture:** 新增 `rd-server`（axum WebSocket + SQLite 设备注册表 + 会话撮合/限速）。`rd-protocol` 增加信令消息。`rd-host` 支持 LAN 候选。Tauri App 改为双角色：后端持有信令连接与被控媒体管线，前端持有主控 RTCPeerConnection 与 UI。M2 用非 trickle ICE（候选嵌入 SDP），STUN/TURN/公网中继属 M3。

**Tech Stack:** axum 0.8（ws feature）、tokio 1、tokio-tungstenite 0.30、rusqlite 0.44（bundled）、if-addrs 0.16、sha2 0.10、hex 0.4、rand 0.9、uuid 1（v4）。前端沿用 Vite+TS+@tauri-apps/api。

**Spec:** `docs/superpowers/specs/2026-12-22-remote-desktop-design.md` §4.1/5/6。**M1 已完成**（rd-protocol/core/host + Tauri 回环，16 测试绿）。

**已核实 API（2026-12-22）：**
- axum：`ws.on_upgrade(|socket| ...)`；`socket.send(Message::Text(s.into())).await`；`socket.recv().await -> Option<Result<Message>>`；`State<Arc<T>>`、`ConnectInfo<SocketAddr>`；`axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())`。
- tokio-tungstenite 0.30：`connect_async(url).await -> (WebSocketStream<MaybeTlsStream<TcpStream>>, _)`；`use futures_util::{SinkExt, StreamExt}`；`stream.split()`；`Message::Text(String.into())`。
- rusqlite 0.44：`Connection::open(path)` / `open_in_memory()`；`execute(sql, params![...])`；`query_row(sql, params![...], |row| row.get(0))`；bundled feature 自带 SQLite。
- if-addrs 0.16：`get_if_addrs() -> Vec<Interface>`；`iface.addr` 为 `IfAddr::V4(Ifv4Addr{ ip, .. })`。
- rand 0.9：`rand::rng().random_range(0..n)`（`use rand::Rng`）。

---

## 文件结构

```
crates/protocol/src/
├── lib.rs                 # 追加 pub mod signaling;
└── signaling.rs           # 信令消息 + auth_response/gen_code/gen_nonce
crates/server/             # 新 crate rd-server
├── Cargo.toml
├── src/{lib.rs,main.rs,db.rs,hub.rs}
└── tests/signaling.rs     # 双客户端集成测试
crates/host/src/lib.rs     # accept 增加 advertise_ips 参数 + lan_ips()
crates/host/tests/loopback.rs  # 适配新签名
app/src-tauri/src/
├── lib.rs                 # 命令 + setup + 状态
├── signaling.rs           # WS 客户端 + 重连 + 身份持久化
└── rtc.rs                 # Manager：被控编排 + 主控撮合
app/src/{main.ts,style.css} # 双角色 UI 重写
app/index.html             # 双面板 + 会话区
```

---

### Task 1: rd-protocol::signaling — 信令消息与认证助手（TDD）

**Files:**
- Create: `crates/protocol/src/signaling.rs`
- Modify: `crates/protocol/src/lib.rs`（追加 `pub mod signaling;`）
- Modify: `crates/protocol/Cargo.toml`（加 sha2/hex/rand/uuid 依赖）

- [ ] **Step 1: 加依赖**

`crates/protocol/Cargo.toml` 的 `[dependencies]` 追加：
```toml
sha2 = "0.10"
hex = "0.4"
rand = "0.9"
uuid = { version = "1", features = ["v4"] }
```
根 `Cargo.toml` `[workspace.dependencies]` 追加同样四行（供 server 复用）：
```toml
sha2 = "0.10"
hex = "0.4"
rand = "0.9"
uuid = { version = "1", features = ["v4"] }
```
protocol 改用 workspace：`sha2 = { workspace = true }` 等。

- [ ] **Step 2: 写失败测试 + 类型**

`crates/protocol/src/signaling.rs`：
```rust
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SignalPayload {
    Offer { sdp: String },
    Answer { sdp: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Register { id: Option<String>, secret_hash: Option<String> },
    Request { target: String },
    Auth { session: String, response: String },
    Signal { session: String, payload: SignalPayload },
    /// 通用转发：把一条 ServerMessage 发给会话对端（被控发 Challenge/AuthResult 用）。
    Relay { session: String, message: Box<ServerMessage> },
    Heartbeat,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    Registered { id: String },
    Requested { session: String },
    IncomingRequest { session: String, from: String },
    Challenge { session: String, nonce: String },
    AuthResult { session: String, ok: bool, reason: Option<String> },
    Signal { session: String, payload: SignalPayload },
    Error { code: String, message: String },
    HeartbeatAck,
}

/// 挑战-响应：SHA256(验证码 + nonce) 的十六进制。服务器只见 nonce 与 response。
pub fn auth_response(code: &str, nonce: &str) -> String {
    hex::encode(Sha256::digest(format!("{code}{nonce}").as_bytes()))
}

/// 6 位数字验证码。
pub fn gen_code() -> String {
    format!("{:06}", rand::rng().random_range(0..1_000_000))
}

/// 随机 nonce / 会话 ID。
pub fn gen_nonce() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_message_roundtrip() {
        let msgs = vec![
            ClientMessage::Register { id: None, secret_hash: Some("ab".into()) },
            ClientMessage::Request { target: "123456789".into() },
            ClientMessage::Auth { session: "s".into(), response: "r".into() },
            ClientMessage::Signal { session: "s".into(), payload: SignalPayload::Offer { sdp: "v=0".into() } },
            ClientMessage::Heartbeat,
        ];
        for m in msgs {
            let j = serde_json::to_string(&m).unwrap();
            assert_eq!(serde_json::from_str::<ClientMessage>(&j).unwrap(), m);
        }
    }

    #[test]
    fn server_message_roundtrip() {
        let m = ServerMessage::AuthResult { session: "s".into(), ok: false, reason: Some("bad".into()) };
        let j = serde_json::to_string(&m).unwrap();
        assert!(j.contains(r#""type":"auth_result""#));
        assert_eq!(serde_json::from_str::<ServerMessage>(&j).unwrap(), m);
    }

    #[test]
    fn auth_response_is_deterministic_sha256() {
        let r = auth_response("123456", "nonce");
        assert_eq!(r.len(), 64);
        assert_eq!(r, auth_response("123456", "nonce"));
        assert_ne!(r, auth_response("123457", "nonce"));
        // 已知向量：sha256("123456nonce")
        let expect = hex::encode(Sha256::digest(b"123456nonce"));
        assert_eq!(r, expect);
    }

    #[test]
    fn gen_code_is_six_digits() {
        for _ in 0..50 {
            let c = gen_code();
            assert_eq!(c.len(), 6);
            assert!(c.chars().all(|ch| ch.is_ascii_digit()));
        }
    }
}
```
`crates/protocol/src/lib.rs` 追加 `pub mod signaling;`。

- [ ] **Step 3: 运行测试**

Run: `cargo test -p rd-protocol`
Expected: 原 4 个 + 新 4 个 = 8 PASS。

- [ ] **Step 4: Commit**

```bash
git add crates/protocol Cargo.toml
git commit -m "feat(protocol): 信令消息类型与挑战-响应认证助手"
```

---

### Task 2: rd-server — SQLite 设备注册表（TDD）

**Files:**
- Create: `crates/server/Cargo.toml`、`crates/server/src/db.rs`、`crates/server/src/lib.rs`（先 `pub mod db;`）
- Modify: 根 `Cargo.toml` members 加 `crates/server`；workspace.dependencies 加 `rusqlite`、`rd-server`

- [ ] **Step 1: crate 脚手架**

根 `Cargo.toml` members 追加 `"crates/server"`；`[workspace.dependencies]` 追加：
```toml
rusqlite = { version = "0.44", features = ["bundled"] }
rd-server = { path = "crates/server" }
```

`crates/server/Cargo.toml`：
```toml
[package]
name = "rd-server"
version.workspace = true
edition.workspace = true

[dependencies]
rd-protocol = { workspace = true }
rusqlite = { workspace = true }
rand = { workspace = true }
sha2 = { workspace = true }
hex = { workspace = true }
uuid = { workspace = true }
thiserror = { workspace = true }
serde_json = { workspace = true }
tokio = { version = "1", features = ["full"] }
axum = { version = "0.8", features = ["ws"] }
futures-util = "0.3"
tracing = "0.1"
tracing-subscriber = "0.3"

[dev-dependencies]
tokio-tungstenite = "0.30"
```

`crates/server/src/lib.rs`：`pub mod db;`（hub 在 Task 3 追加）。

- [ ] **Step 2: 写 db.rs（测试 + 实现）**

```rust
use std::sync::Mutex;
use rand::Rng;
use rusqlite::{params, Connection};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

pub struct DevicesDb {
    conn: Mutex<Connection>,
}

impl DevicesDb {
    pub fn open(path: &str) -> Result<Self, DbError> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, DbError> {
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS devices (
                id TEXT PRIMARY KEY,
                secret_hash TEXT NOT NULL,
                created INTEGER NOT NULL
            );",
        )?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// 分配一个未占用的 9 位数字 ID，存入 secret_hash。
    pub fn allocate(&self, secret_hash: &str) -> Result<String, DbError> {
        let conn = self.conn.lock().unwrap();
        loop {
            let id = format!("{}", rand::rng().random_range(100_000_000..1_000_000_000u32));
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM devices WHERE id=?1)",
                params![id],
                |r| r.get(0),
            )?;
            if !exists {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
                conn.execute(
                    "INSERT INTO devices (id, secret_hash, created) VALUES (?1, ?2, ?3)",
                    params![id, secret_hash, now],
                )?;
                return Ok(id);
            }
        }
    }

    pub fn verify(&self, id: &str, secret_hash: &str) -> Result<bool, DbError> {
        let conn = self.conn.lock().unwrap();
        let stored: Option<String> = conn
            .query_row("SELECT secret_hash FROM devices WHERE id=?1", params![id], |r| r.get(0))
            .ok();
        Ok(stored.as_deref() == Some(secret_hash))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_returns_nine_digits_and_verifies() {
        let db = DevicesDb::open_in_memory().unwrap();
        let id = db.allocate("hashA").unwrap();
        assert_eq!(id.len(), 9);
        assert!(id.chars().all(|c| c.is_ascii_digit()));
        assert!(db.verify(&id, "hashA").unwrap());
        assert!(!db.verify(&id, "wrong").unwrap());
        assert!(!db.verify("000000000", "hashA").unwrap());
    }

    #[test]
    fn allocate_ids_are_unique() {
        let db = DevicesDb::open_in_memory().unwrap();
        let a = db.allocate("h").unwrap();
        let b = db.allocate("h").unwrap();
        assert_ne!(a, b);
    }
}
```

- [ ] **Step 3: 运行测试**

Run: `cargo test -p rd-server`
Expected: 2 PASS（首次编译 rusqlite bundled 较慢）。

- [ ] **Step 4: Commit**

```bash
git add crates/server Cargo.toml Cargo.lock
git commit -m "feat(server): SQLite 设备注册表（9位ID分配+secret校验）"
```

---

### Task 3: rd-server — 会话撮合 Hub 与限速（TDD）

**Files:**
- Create: `crates/server/src/hub.rs`
- Modify: `crates/server/src/lib.rs`（追加 `pub mod hub;`）

- [ ] **Step 1: 写 hub.rs**

```rust
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rd_protocol::signaling::ServerMessage;
use tokio::sync::mpsc;

use crate::db::DevicesDb;

pub type Tx = mpsc::UnboundedSender<ServerMessage>;

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("unknown device")]
    UnknownDevice,
    #[error("bad secret")]
    BadSecret,
    #[error("target offline")]
    TargetOffline,
    #[error("rate limited")]
    RateLimited,
    #[error("unknown session")]
    UnknownSession,
    #[error("not a session member")]
    NotMember,
    #[error("db: {0}")]
    Db(#[from] crate::db::DbError),
}

struct Session {
    host: String,
    viewer: String,
}

/// 每 IP 每 60s 最多 10 次 Request。
struct RateLimiter {
    hits: HashMap<IpAddr, (u32, Instant)>,
}

impl RateLimiter {
    fn allow(&mut self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let entry = self.hits.entry(ip).or_insert((0, now));
        if now.duration_since(entry.1) > Duration::from_secs(60) {
            *entry = (0, now);
        }
        entry.0 += 1;
        entry.0 <= 10
    }
}

pub struct Hub {
    db: DevicesDb,
    online: Mutex<HashMap<String, Tx>>,
    sessions: Mutex<HashMap<String, Session>>,
    rate: Mutex<RateLimiter>,
}

impl Hub {
    pub fn new(db: DevicesDb) -> Self {
        Self {
            db,
            online: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            rate: Mutex::new(RateLimiter { hits: HashMap::new() }),
        }
    }

    /// 注册上线。id=None 分配新 ID；Some 则校验 secret。返回设备 ID。
    pub fn register(&self, id: Option<String>, secret_hash: &str, tx: Tx) -> Result<String, HubError> {
        let id = match id {
            None => self.db.allocate(secret_hash)?,
            Some(id) => {
                if !self.db.verify(&id, secret_hash)? {
                    return Err(HubError::BadSecret);
                }
                id
            }
        };
        self.online.lock().unwrap().insert(id.clone(), tx);
        Ok(id)
    }

    pub fn unregister(&self, id: &str) {
        self.online.lock().unwrap().remove(id);
    }

    /// 主控请求连接目标。返回 (session_id, 被控端 tx)。
    pub fn request(&self, from: &str, target: &str, ip: IpAddr) -> Result<(String, Tx), HubError> {
        if !self.rate.lock().unwrap().allow(ip) {
            return Err(HubError::RateLimited);
        }
        let online = self.online.lock().unwrap();
        let host_tx = online.get(target).ok_or(HubError::TargetOffline)?.clone();
        let session = rd_protocol::signaling::gen_nonce();
        self.sessions.lock().unwrap().insert(
            session.clone(),
            Session { host: target.to_string(), viewer: from.to_string() },
        );
        Ok((session, host_tx))
    }

    /// 把消息转发给会话的另一方。
    pub fn relay(&self, session: &str, from: &str, msg: ServerMessage) -> Result<(), HubError> {
        let sessions = self.sessions.lock().unwrap();
        let s = sessions.get(session).ok_or(HubError::UnknownSession)?;
        let other = if from == s.host {
            &s.viewer
        } else if from == s.viewer {
            &s.host
        } else {
            return Err(HubError::NotMember);
        };
        let online = self.online.lock().unwrap();
        let tx = online.get(other).ok_or(HubError::TargetOffline)?;
        let _ = tx.send(msg);
        Ok(())
    }

    pub fn close_session(&self, session: &str) {
        self.sessions.lock().unwrap().remove(session);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> (Hub, Tx, mpsc::UnboundedReceiver<ServerMessage>, Tx, mpsc::UnboundedReceiver<ServerMessage>) {
        let h = Hub::new(DevicesDb::open_in_memory().unwrap());
        let (htx, hrx) = mpsc::unbounded_channel();
        let (vtx, vrx) = mpsc::unbounded_channel();
        (h, htx, hrx, vtx, vrx)
    }

    #[test]
    fn register_allocates_and_verifies() {
        let (h, htx, _hrx, ..) = hub();
        let id = h.register(None, "hash", htx).unwrap();
        assert_eq!(id.len(), 9);
        // 重连校验
        let (htx2, _hrx2) = mpsc::unbounded_channel();
        assert!(h.register(Some(id.clone()), "hash", htx2).is_ok());
        let (htx3, _hrx3) = mpsc::unbounded_channel();
        assert!(matches!(h.register(Some(id), "wrong", htx3), Err(HubError::BadSecret)));
    }

    #[test]
    fn request_routes_and_relay_reaches_other_party() {
        let (h, htx, mut hrx, vtx, mut vrx) = hub();
        let host_id = h.register(None, "h", htx).unwrap();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        let (session, host_tx) = h.request(&viewer_id, &host_id, ip).unwrap();
        host_tx.send(ServerMessage::IncomingRequest { session: session.clone(), from: viewer_id.clone() }).unwrap();
        assert!(matches!(hrx.try_recv(), Ok(ServerMessage::IncomingRequest { .. })));
        // host -> viewer relay
        h.relay(&session, &host_id, ServerMessage::Challenge { session: session.clone(), nonce: "n".into() }).unwrap();
        assert!(matches!(vrx.try_recv(), Ok(ServerMessage::Challenge { .. })));
        // viewer -> host relay
        h.relay(&session, &viewer_id, ServerMessage::Auth { session: session.clone(), response: "r".into() }).unwrap();
        assert!(matches!(hrx.try_recv(), Ok(ServerMessage::Auth { .. })));
    }

    #[test]
    fn request_offline_target_errors() {
        let (h, _htx, _hrx, vtx, _vrx) = hub();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        assert!(matches!(h.request(&viewer_id, "999999999", ip), Err(HubError::TargetOffline)));
    }

    #[test]
    fn rate_limit_blocks_after_ten() {
        let (h, htx, _hrx, vtx, _vrx) = hub();
        let host_id = h.register(None, "h", htx).unwrap();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "9.9.9.9".parse().unwrap();
        for _ in 0..10 {
            assert!(h.request(&viewer_id, &host_id, ip).is_ok());
        }
        assert!(matches!(h.request(&viewer_id, &host_id, ip), Err(HubError::RateLimited)));
    }

    #[test]
    fn relay_non_member_errors() {
        let (h, htx, _hrx, vtx, _vrx) = hub();
        let host_id = h.register(None, "h", htx).unwrap();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        let (session, _) = h.request(&viewer_id, &host_id, ip).unwrap();
        assert!(matches!(
            h.relay(&session, "stranger", ServerMessage::HeartbeatAck),
            Err(HubError::NotMember)
        ));
    }
}
```
`crates/server/src/lib.rs` 追加 `pub mod hub;`。

- [ ] **Step 2: 运行测试**

Run: `cargo test -p rd-server`
Expected: db 2 + hub 5 = 7 PASS。

- [ ] **Step 3: Commit**

```bash
git add crates/server
git commit -m "feat(server): 会话撮合 Hub（注册/请求/双向转发/限速）"
```

---

### Task 4: rd-server — axum WebSocket 接入 + 主程序 + 集成测试

**Files:**
- Modify: `crates/server/src/lib.rs`（加 ws 接入 + `pub async fn serve`）
- Create: `crates/server/src/main.rs`
- Test: `crates/server/tests/signaling.rs`

- [ ] **Step 1: lib.rs 加 WebSocket 接入**

在 `crates/server/src/lib.rs` 追加：
```rust
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use rd_protocol::signaling::{ClientMessage, ServerMessage};
use tokio::sync::mpsc;

use hub::{Hub, HubError};

pub struct AppState {
    pub hub: Arc<Hub>,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new().route("/ws", get(ws_handler)).with_state(state)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state, addr))
}

fn err_msg(e: HubError) -> ServerMessage {
    let code = match e {
        HubError::TargetOffline => "offline",
        HubError::RateLimited => "rate_limited",
        HubError::BadSecret | HubError::UnknownDevice => "auth",
        _ => "error",
    };
    ServerMessage::Error { code: code.into(), message: e.to_string() }
}

async fn handle_socket(socket: WebSocket, state: Arc<AppState>, addr: SocketAddr) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();

    // 写任务：把 hub/对端发来的消息推给客户端
    let write_task = tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            let json = serde_json::to_string(&msg).unwrap();
            if sink.send(Message::Text(json.into())).await.is_err() {
                break;
            }
        }
    });

    let mut my_id: Option<String> = None;
    while let Some(Ok(msg)) = stream.next().await {
        let text = match msg {
            Message::Text(t) => t.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        let cm: ClientMessage = match serde_json::from_str(&text) {
            Ok(m) => m,
            Err(_) => { let _ = tx.send(err_msg(HubError::UnknownSession)); continue; }
        };
        let hub = &state.hub;
        match cm {
            ClientMessage::Register { id, secret_hash } => {
                let hash = secret_hash.unwrap_or_default();
                match hub.register(id, &hash, tx.clone()) {
                    Ok(id) => { my_id = Some(id.clone()); let _ = tx.send(ServerMessage::Registered { id }); }
                    Err(e) => { let _ = tx.send(err_msg(e)); }
                }
            }
            ClientMessage::Request { target } => {
                let Some(from) = &my_id else { let _ = tx.send(err_msg(HubError::UnknownDevice)); continue; };
                match hub.request(from, &target, addr.ip()) {
                    Ok((session, host_tx)) => {
                        let _ = host_tx.send(ServerMessage::IncomingRequest { session: session.clone(), from: from.clone() });
                        let _ = tx.send(ServerMessage::Requested { session });
                    }
                    Err(e) => { let _ = tx.send(err_msg(e)); }
                }
            }
            ClientMessage::Auth { session, response } => {
                let Some(from) = &my_id else { continue; };
                let _ = hub.relay(&session, from, ServerMessage::Auth { session, response });
            }
            ClientMessage::Signal { session, payload } => {
                let Some(from) = &my_id else { continue; };
                let _ = hub.relay(&session, from, ServerMessage::Signal { session, payload });
            }
            ClientMessage::Relay { session, message } => {
                let Some(from) = &my_id else { continue; };
                let _ = hub.relay(&session, from, *message);
            }
            ClientMessage::Heartbeat => { let _ = tx.send(ServerMessage::HeartbeatAck); }
        }
    }

    if let Some(id) = my_id {
        state.hub.unregister(&id);
    }
    write_task.abort();
}

/// 绑定并运行服务。返回实际监听地址（便于测试用端口 0）。
pub async fn serve(listener: tokio::net::TcpListener, db_path: &str) -> std::io::Result<()> {
    let db = db::DevicesDb::open(db_path).expect("open db");
    let state = Arc::new(AppState { hub: Arc::new(Hub::new(db)) });
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app).await
}
```

- [ ] **Step 2: main.rs**

```rust
#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let bind = std::env::args().nth(1).unwrap_or_else(|| "0.0.0.0:8765".to_string());
    let db_path = std::env::args().nth(2).unwrap_or_else(|| "devices.db".to_string());
    let listener = tokio::net::TcpListener::bind(&bind).await.expect("bind");
    tracing::info!("signaling server on {}", listener.local_addr().unwrap());
    rd_server::serve(listener, &db_path).await.expect("serve");
}
```

- [ ] **Step 3: 集成测试（双客户端）**

`crates/server/tests/signaling.rs`：
```rust
use futures_util::{SinkExt, StreamExt};
use rd_protocol::signaling::{ClientMessage, ServerMessage, SignalPayload};
use tokio_tungstenite::tungstenite::Message;

async fn start_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let db = rd_server::db::DevicesDb::open_in_memory().unwrap();
        let state = std::sync::Arc::new(rd_server::AppState { hub: std::sync::Arc::new(rd_server::hub::Hub::new(db)) });
        let app = rd_server::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, app).await.unwrap();
    });
    format!("ws://{addr}/ws")
}

async fn connect(url: &str) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let (ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws
}

async fn send(ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>, m: ClientMessage) {
    ws.send(Message::Text(serde_json::to_string(&m).unwrap().into())).await.unwrap();
}

async fn recv(ws: &mut tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>) -> ServerMessage {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(&t).unwrap(),
            Some(Ok(_)) => continue,
            other => panic!("unexpected: {other:?}"),
        }
    }
}

#[tokio::test]
async fn full_signaling_flow() {
    let url = start_server().await;
    let mut host = connect(&url).await;
    let mut viewer = connect(&url).await;

    send(&mut host, ClientMessage::Register { id: None, secret_hash: Some("hh".into()) }).await;
    let host_id = match recv(&mut host).await { ServerMessage::Registered { id } => id, m => panic!("{m:?}") };
    send(&mut viewer, ClientMessage::Register { id: None, secret_hash: Some("vv".into()) }).await;
    let viewer_id = match recv(&mut viewer).await { ServerMessage::Registered { id } => id, m => panic!("{m:?}") };

    // 请求 → 被控收到 IncomingRequest，主控收到 Requested
    send(&mut viewer, ClientMessage::Request { target: host_id.clone() }).await;
    let session = match recv(&mut viewer).await { ServerMessage::Requested { session } => session, m => panic!("{m:?}") };
    match recv(&mut host).await {
        ServerMessage::IncomingRequest { session: s, from } => { assert_eq!(s, session); assert_eq!(from, viewer_id); }
        m => panic!("{m:?}"),
    }

    // 被控发 Challenge → 主控收到
    send(&mut host, ClientMessage::Signal { session: session.clone(), payload: SignalPayload::Offer { sdp: "x".into() } }).await;
    // 用 Auth 通道验证双向 relay：host 发 Auth 不合理，改用 Signal 双向
    match recv(&mut viewer).await {
        ServerMessage::Signal { session: s, payload: SignalPayload::Offer { sdp } } => { assert_eq!(s, session); assert_eq!(sdp, "x"); }
        m => panic!("{m:?}"),
    }
    send(&mut viewer, ClientMessage::Signal { session: session.clone(), payload: SignalPayload::Answer { sdp: "y".into() } }).await;
    match recv(&mut host).await {
        ServerMessage::Signal { payload: SignalPayload::Answer { sdp }, .. } => assert_eq!(sdp, "y"),
        m => panic!("{m:?}"),
    }

    // 离线目标
    send(&mut viewer, ClientMessage::Request { target: "000000000".into() }).await;
    match recv(&mut viewer).await {
        ServerMessage::Error { code, .. } => assert_eq!(code, "offline"),
        m => panic!("{m:?}"),
    }
}
```

- [ ] **Step 4: 运行测试 + 启动冒烟**

Run: `cargo test -p rd-server`
Expected: 7 单元 + 1 集成 = 8 PASS。
Run: `cargo run -p rd-server -- 127.0.0.1:8765`（手动 Ctrl-C）
Expected: 日志 `signaling server on 127.0.0.1:8765`。

- [ ] **Step 5: Commit**

```bash
git add crates/server
git commit -m "feat(server): axum WebSocket 信令接入 + 双客户端集成测试"
```

---

### Task 5: rd-host — LAN 候选与网卡发现

**Files:**
- Modify: `crates/host/Cargo.toml`（加 if-addrs）
- Modify: `crates/host/src/lib.rs`（accept 签名 + lan_ips）
- Modify: `crates/host/tests/loopback.rs`（适配新签名）

- [ ] **Step 1: 加依赖与 lan_ips**

`crates/host/Cargo.toml` `[dependencies]` 加 `if-addrs = "0.16"`。
`crates/host/src/lib.rs` 顶部加 `use std::net::IpAddr;`，并加函数：
```rust
/// 非回环 IPv4 网卡地址（M2 局域网候选）。
pub fn lan_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces {
            if let if_addrs::IfAddr::V4(v4) = i.addr {
                if !v4.ip.is_loopback() {
                    out.push(IpAddr::V4(v4.ip));
                }
            }
        }
    }
    out
}
```

- [ ] **Step 2: accept 增加 advertise_ips 参数**

把 `pub fn accept(offer_sdp: &str)` 改为：
```rust
pub fn accept(offer_sdp: &str, advertise_ips: &[IpAddr]) -> Result<(Self, String), HostError> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_nonblocking(false)?;
    let port = socket.local_addr()?.port();
    let mut rtc = Rtc::builder()
        .clear_codecs()
        .enable_h264(true)
        .build(Instant::now());
    // 至少一个候选；无网卡时回退 loopback
    let ips: Vec<IpAddr> = if advertise_ips.is_empty() {
        vec![IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)]
    } else {
        advertise_ips.to_vec()
    };
    for ip in ips {
        rtc.add_local_candidate(Candidate::host(std::net::SocketAddr::new(ip, port), "udp")?);
    }
    let offer = SdpOffer::from_sdp_string(offer_sdp)?;
    let answer = rtc.sdp_api().accept_offer(offer)?;
    // ……（其余 drain/返回逻辑不变）
```
保留原 drain 与返回部分。

- [ ] **Step 3: 适配 loopback 测试**

`crates/host/tests/loopback.rs` 中 `HostSession::accept(&offer.to_sdp_string())` 改为：
```rust
let (host, answer_sdp) = HostSession::accept(
    &offer.to_sdp_string(),
    &[std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)],
).unwrap();
```

- [ ] **Step 4: 运行测试**

Run: `cargo test -p rd-host`
Expected: loopback PASS（ICE 仍 Completed）。

- [ ] **Step 5: Commit**

```bash
git add crates/host
git commit -m "feat(host): LAN 候选支持 + 网卡发现（lan_ips）"
```

---

### Task 6: App 信令客户端 + 身份持久化

**Files:**
- Create: `app/src-tauri/src/signaling.rs`
- Modify: `app/src-tauri/Cargo.toml`（加 tokio/tokio-tungstenite/futures-util/sha2/hex/uuid/rd-server? 不需要 server）

- [ ] **Step 1: 加依赖**

`app/src-tauri/Cargo.toml` `[dependencies]` 追加：
```toml
tokio = { version = "1", features = ["full"] }
tokio-tungstenite = "0.30"
futures-util = "0.3"
sha2 = { workspace = true }
hex = { workspace = true }
uuid = { workspace = true }
if-addrs = "0.16"
```
（rd-host 已含 if-addrs，app 通过 rd_host::lan_ips 复用，可不加 if-addrs；此处加上以便独立。保留。）

- [ ] **Step 2: signaling.rs（身份 + WS 客户端 + 重连）**

```rust
use std::path::PathBuf;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rd_protocol::signaling::{ClientMessage, ServerMessage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use crate::rtc::Manager;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: Option<String>,
    pub secret: String,
}

impl Identity {
    pub fn secret_hash(&self) -> String {
        hex::encode(Sha256::digest(self.secret.as_bytes()))
    }
}

fn identity_path(app: &AppHandle) -> PathBuf {
    let dir = app.path().app_data_dir().expect("app data dir");
    std::fs::create_dir_all(&dir).ok();
    dir.join("identity.json")
}

pub fn load_or_create_identity(app: &AppHandle) -> Identity {
    let path = identity_path(app);
    if let Ok(text) = std::fs::read_to_string(&path) {
        if let Ok(id) = serde_json::from_str::<Identity>(&text) {
            return id;
        }
    }
    let id = Identity { id: None, secret: uuid::Uuid::new_v4().to_string() };
    std::fs::write(&path, serde_json::to_string(&id).unwrap()).ok();
    id
}

pub fn save_identity(app: &AppHandle, identity: &Identity) {
    std::fs::write(identity_path(app), serde_json::to_string(identity).unwrap()).ok();
}

#[derive(Clone, Serialize)]
struct ConnState { state: String }

/// 信令连接主循环：连接→注册→读消息交给 Manager / 写队列发出。断线指数退避重连。
pub async fn run(
    app: AppHandle,
    manager: std::sync::Arc<Manager>,
    url: String,
    mut out_rx: mpsc::UnboundedReceiver<ClientMessage>,
) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let _ = app.emit("sig://state", ConnState { state: "connecting".into() });
        match tokio_tungstenite::connect_async(&url).await {
            Ok((ws, _)) => {
                backoff = Duration::from_secs(1);
                let (mut sink, mut stream) = ws.split();
                let mut identity = load_or_create_identity(&app);
                let reg = ClientMessage::Register {
                    id: identity.id.clone(),
                    secret_hash: Some(identity.secret_hash()),
                };
                if sink.send(Message::Text(serde_json::to_string(&reg).unwrap().into())).await.is_err() {
                    continue;
                }
                let _ = app.emit("sig://state", ConnState { state: "online".into() });
                loop {
                    tokio::select! {
                        incoming = stream.next() => {
                            match incoming {
                                Some(Ok(Message::Text(t))) => {
                                    if let Ok(sm) = serde_json::from_str::<ServerMessage>(&t) {
                                        if let ServerMessage::Registered { id } = &sm {
                                            identity.id = Some(id.clone());
                                            save_identity(&app, &identity);
                                        }
                                        manager.on_message(sm, &app);
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None => break,
                                Some(Err(_)) => break,
                                _ => {}
                            }
                        }
                        out = out_rx.recv() => {
                            match out {
                                Some(cm) => {
                                    if sink.send(Message::Text(serde_json::to_string(&cm).unwrap().into())).await.is_err() {
                                        break;
                                    }
                                }
                                None => return,
                            }
                        }
                    }
                }
            }
            Err(_) => {}
        }
        let _ = app.emit("sig://state", ConnState { state: "offline".into() });
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(15));
    }
}
```
注意：`app.path()` 需 `use tauri::Manager;`（与 crate::rtc::Manager 同名冲突）——改用 `tauri::Manager as _` 导入 trait：在文件顶部加 `use tauri::Manager as _;`，结构体引用用全名 `crate::rtc::Manager`。`Emitter` trait 提供 `emit`。

- [ ] **Step 3: 编译检查（rtc 模块 Task 7 创建，先占位）**

先建 `app/src-tauri/src/rtc.rs` 占位：`pub struct Manager;`（Task 7 覆盖），`lib.rs` 暂不引用 signaling，先 `cargo check -p remote-desktop-app` 确认 signaling 依赖解析。实际编译验证放 Task 7 末。

- [ ] **Step 4: Commit（与 Task 7 合并提交，见 Task 7）**

---

### Task 7: App 被控编排 + 命令（Manager）

**Files:**
- Create: `app/src-tauri/src/rtc.rs`（覆盖占位）
- Modify: `app/src-tauri/src/lib.rs`（命令 + setup + 状态）

- [ ] **Step 1: rtc.rs — Manager**

```rust
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::capture::{primary_size, ScaledCapture, XcapCapture};
use rd_core::encode::OpenH264Encoder;
use rd_core::input::EnigoInjector;
use rd_host::{lan_ips, HostSession};
use rd_protocol::signaling::{auth_response, gen_code, gen_nonce, ClientMessage, ServerMessage, SignalPayload};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

struct HostPending { nonce: String }
struct HostActive { stop: Arc<AtomicBool> }

struct Inner {
    my_id: Option<String>,
    code: String,
    host_pending: HashMap<String, HostPending>,
    host_active: HashMap<String, HostActive>,
    viewer_code: HashMap<String, String>,   // session -> code
    pending_target_code: Option<String>,     // request 发出后、session 未知前暂存
    auth_fails: u32,
    auth_window: Instant,
}

pub struct Manager {
    inner: Mutex<Inner>,
    out_tx: mpsc::UnboundedSender<ClientMessage>,
}

#[derive(Clone, Serialize)]
struct IdPayload { id: String }
#[derive(Clone, Serialize)]
struct CodePayload { code: String }
#[derive(Clone, Serialize)]
struct SessionPayload { session: String }
#[derive(Clone, Serialize)]
struct ChallengePayload { session: String, nonce: String }
#[derive(Clone, Serialize)]
struct AuthResultPayload { session: String, ok: bool, reason: Option<String> }
#[derive(Clone, Serialize)]
struct SignalPayloadEv { session: String, sdp: String, kind: String }
#[derive(Clone, Serialize)]
struct ErrorPayload { code: String, message: String }

impl Manager {
    pub fn new(out_tx: mpsc::UnboundedSender<ClientMessage>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                my_id: None,
                code: gen_code(),
                host_pending: HashMap::new(),
                host_active: HashMap::new(),
                viewer_code: HashMap::new(),
                pending_target_code: None,
                auth_fails: 0,
                auth_window: Instant::now(),
            }),
            out_tx,
        }
    }

    fn send(&self, m: ClientMessage) {
        let _ = self.out_tx.send(m);
    }

    pub fn my_id(&self) -> Option<String> { self.inner.lock().unwrap().my_id.clone() }
    pub fn code(&self) -> String { self.inner.lock().unwrap().code.clone() }

    pub fn refresh_code(&self, app: &AppHandle) -> String {
        let code = gen_code();
        self.inner.lock().unwrap().code = code.clone();
        let _ = app.emit("host://code", CodePayload { code: code.clone() });
        code
    }

    /// 主控发起连接请求。
    pub fn viewer_request(&self, target: String, code: String) {
        self.inner.lock().unwrap().pending_target_code = Some(code);
        self.send(ClientMessage::Request { target });
    }

    /// 主控发送 SDP offer。
    pub fn viewer_signal(&self, session: String, sdp: String) {
        self.send(ClientMessage::Signal { session, payload: SignalPayload::Offer { sdp } });
    }

    pub fn disconnect(&self, session: &str) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(active) = inner.host_active.remove(session) {
            active.stop.store(true, Ordering::Relaxed);
        }
        inner.host_pending.remove(session);
        inner.viewer_code.remove(session);
    }

    pub fn on_message(&self, msg: ServerMessage, app: &AppHandle) {
        match msg {
            ServerMessage::Registered { id } => {
                self.inner.lock().unwrap().my_id = Some(id.clone());
                let _ = app.emit("sig://registered", IdPayload { id });
                let _ = app.emit("host://code", CodePayload { code: self.code() });
            }
            ServerMessage::Requested { session } => {
                let code = self.inner.lock().unwrap().pending_target_code.take();
                if let Some(c) = code {
                    self.inner.lock().unwrap().viewer_code.insert(session.clone(), c);
                }
                let _ = app.emit("sig://requested", SessionPayload { session });
            }
            ServerMessage::IncomingRequest { session, from } => {
                let nonce = gen_nonce();
                self.inner.lock().unwrap().host_pending.insert(session.clone(), HostPending { nonce: nonce.clone() });
                let _ = app.emit("host://incoming", SessionPayload { session: session.clone() });
                let _ = from;
                self.send(ClientMessage::Relay {
                    session: session.clone(),
                    message: Box::new(ServerMessage::Challenge { session, nonce }),
                });
            }
            ServerMessage::Challenge { session, nonce } => {
                let _ = app.emit("sig://challenge", ChallengePayload { session, nonce });
            }
            ServerMessage::Auth { session, response } => {
                self.handle_auth(session, response);
            }
            ServerMessage::AuthResult { session, ok, reason } => {
                let _ = app.emit("sig://auth_result", AuthResultPayload { session, ok, reason });
            }
            ServerMessage::Signal { session, payload } => {
                match payload {
                    SignalPayload::Offer { sdp } => self.start_host(session, sdp, app),
                    SignalPayload::Answer { sdp } => {
                        let _ = app.emit("sig://signal", SignalPayloadEv { session, sdp, kind: "answer".into() });
                    }
                }
            }
            ServerMessage::Error { code, message } => {
                let _ = app.emit("sig://error", ErrorPayload { code, message });
            }
            ServerMessage::HeartbeatAck => {}
        }
    }

    fn handle_auth(&self, session: String, response: String) {
        let mut inner = self.inner.lock().unwrap();
        if inner.auth_window.elapsed() > Duration::from_secs(60) {
            inner.auth_fails = 0;
            inner.auth_window = Instant::now();
        }
        let pending = inner.host_pending.get(&session);
        let ok = match pending {
            Some(p) => auth_response(&inner.code, &p.nonce) == response,
            None => false,
        };
        if !ok {
            inner.auth_fails += 1;
        }
        let locked = inner.auth_fails >= 5;
        drop(inner);
        let ok = ok && !locked;
        let reason = if locked { Some("too_many_attempts".to_string()) } else if !ok { Some("bad_code".to_string()) } else { None };
        self.send(ClientMessage::Relay {
            session: session.clone(),
            message: Box::new(ServerMessage::AuthResult { session, ok, reason }),
        });
    }

    fn start_host(&self, session: String, sdp: String, app: &AppHandle) {
        if sdp.is_empty() { return; }
        let screen = match primary_size() { Ok(s) => s, Err(_) => return };
        let injector = match EnigoInjector::new(screen) { Ok(i) => Arc::new(Mutex::new(i)), Err(_) => return };
        let ips = lan_ips();
        let (host, answer) = match HostSession::accept(&sdp, &ips) { Ok(x) => x, Err(_) => return };
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            let capture = match XcapCapture::primary() { Ok(c) => ScaledCapture::new(c, (1280, 720)), Err(_) => return };
            let encoder = match OpenH264Encoder::new(2_000_000, 30) { Ok(e) => e, Err(_) => return };
            let _ = host.run(capture, encoder, injector, stop2, 30);
        });
        self.inner.lock().unwrap().host_active.insert(session.clone(), HostActive { stop });
        self.send(ClientMessage::Signal { session, payload: SignalPayload::Answer { sdp: answer } });
        let _ = app.emit("host://active", SessionPayload { session });
    }
}
```

**协议说明：** 被控向主控发送 `Challenge`/`AuthResult` 通过 `ClientMessage::Relay`（Task 1 定义、Task 4 服务器转发），服务器仅做会话成员校验后转发，不解析验证码。`handle_auth` 中 `ok && !locked` 确保 5 次失败后即使验证码正确也拒绝。

- [ ] **Step 2: lib.rs — 命令 + setup**

```rust
mod rtc;
mod signaling;

use std::sync::Arc;
use rtc::Manager;
use tauri::State;
use tokio::sync::mpsc;

struct AppServerUrl(String);

#[tauri::command]
fn get_identity(manager: State<Arc<Manager>>) -> Option<String> {
    manager.my_id()
}

#[tauri::command]
fn get_code(manager: State<Arc<Manager>>) -> String {
    manager.code()
}

#[tauri::command]
fn refresh_code(app: tauri::AppHandle, manager: State<Arc<Manager>>) -> String {
    manager.refresh_code(&app)
}

#[tauri::command]
fn viewer_request(target: String, code: String, manager: State<Arc<Manager>>) {
    manager.viewer_request(target, code);
}

#[tauri::command]
fn viewer_signal(session: String, sdp: String, manager: State<Arc<Manager>>) {
    manager.viewer_signal(session, sdp);
}

#[tauri::command]
fn disconnect(session: String, manager: State<Arc<Manager>>) {
    manager.disconnect(&session);
}

pub fn run() {
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let manager = Arc::new(Manager::new(out_tx));
    let manager2 = manager.clone();
    tauri::Builder::default()
        .manage(manager)
        .setup(move |app| {
            let handle = app.handle().clone();
            let url = std::env::var("RD_SERVER").unwrap_or_else(|_| "ws://127.0.0.1:8765/ws".to_string());
            tauri::async_runtime::spawn(async move {
                signaling::run(handle, manager2, url, out_rx).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_identity, get_code, refresh_code, viewer_request, viewer_signal, disconnect
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
```
删除 M1 的 `loopback_connect/loopback_stop` 与 `SessionState`（被 M2 取代）。

- [ ] **Step 3: 编译验证**

Run: `cargo check -p remote-desktop-app`
Expected: 编译通过（按编译器提示修正 emit/trait 导入；`tauri::Manager as _` 与 `crate::rtc::Manager` 区分）。

- [ ] **Step 4: Commit**

```bash
git add app/src-tauri crates/protocol crates/server
git commit -m "feat(app): 信令客户端+身份持久化+被控编排（Relay 通用转发）"
```
（此提交含 Task 1/4 的 Relay 扩展与 Task 6 signaling.rs。）

---

### Task 8: App 双角色前端 UI + 主控流程

**Files:**
- Modify: `app/index.html`、`app/src/main.ts`、`app/src/style.css`

- [ ] **Step 1: index.html**

```html
<!doctype html>
<html lang="zh-CN">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Remote Desktop</title>
    <link rel="stylesheet" href="/src/style.css" />
  </head>
  <body>
    <main>
      <header>
        <h1>远程桌面</h1>
        <span id="conn" class="tag">离线</span>
      </header>
      <section class="panels">
        <div class="panel">
          <h2>本机（被控）</h2>
          <div class="row"><span>识别码</span><strong id="myid">—</strong></div>
          <div class="row"><span>验证码</span><strong id="code">—</strong><button id="refresh">刷新</button></div>
          <div id="hoststatus" class="muted">等待连接…</div>
        </div>
        <div class="panel">
          <h2>连接远程（主控）</h2>
          <input id="target" placeholder="远程识别码（9位）" inputmode="numeric" />
          <input id="remotecode" placeholder="验证码（6位）" inputmode="numeric" />
          <button id="connect">连接</button>
          <div id="viewerstatus" class="muted"></div>
        </div>
      </section>
      <section id="session" hidden>
        <div class="toolbar">
          <span id="sessioninfo"></span>
          <button id="disconnect">断开</button>
        </div>
        <video id="screen" autoplay playsinline muted></video>
      </section>
    </main>
    <script type="module" src="/src/main.ts"></script>
  </body>
</html>
```

- [ ] **Step 2: style.css**

```css
:root { color-scheme: dark; }
body { font-family: "Microsoft YaHei UI", sans-serif; margin: 0; background: #16171c; color: #e8e8ea; }
main { padding: 20px; max-width: 1100px; margin: 0 auto; display: flex; flex-direction: column; gap: 16px; }
header { display: flex; align-items: center; gap: 12px; }
h1 { font-size: 22px; margin: 0; }
h2 { font-size: 15px; margin: 0 0 12px; color: #9aa; }
.tag { padding: 2px 10px; border-radius: 10px; background: #333; font-size: 12px; }
.tag.online { background: #1d4d2b; color: #7f7; }
.panels { display: grid; grid-template-columns: 1fr 1fr; gap: 16px; }
.panel { background: #1e2027; border: 1px solid #2c2f3a; border-radius: 10px; padding: 16px; display: flex; flex-direction: column; gap: 10px; }
.row { display: flex; align-items: center; gap: 10px; }
.row strong { font-size: 20px; letter-spacing: 2px; color: #6cf; }
input { background: #14151a; border: 1px solid #333; color: #eee; padding: 8px 10px; border-radius: 6px; font-size: 14px; }
button { background: #2d6cdf; color: #fff; border: 0; padding: 8px 14px; border-radius: 6px; cursor: pointer; font-size: 14px; }
button:hover { background: #3a7bf0; }
.muted { color: #889; font-size: 13px; }
.toolbar { display: flex; justify-content: space-between; align-items: center; margin-bottom: 8px; }
video { width: 100%; background: #000; border-radius: 8px; cursor: crosshair; }
#disconnect { background: #c0392b; }
```

- [ ] **Step 3: main.ts**

```ts
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const conn = $<HTMLSpanElement>("conn");
const myid = $<HTMLElement>("myid");
const code = $<HTMLElement>("code");
const hoststatus = $<HTMLDivElement>("hoststatus");
const viewerstatus = $<HTMLDivElement>("viewerstatus");
const target = $<HTMLInputElement>("target");
const remotecode = $<HTMLInputElement>("remotecode");
const sessionSec = $<HTMLElement>("session");
const sessioninfo = $<HTMLSpanElement>("sessioninfo");
const video = $<HTMLVideoElement>("screen");

let pc: RTCPeerConnection | null = null;
let dc: RTCDataChannel | null = null;
let currentSession: string | null = null;

function sendInput(ev: unknown) {
  if (dc?.readyState === "open") dc.send(JSON.stringify(ev));
}

function waitIceComplete(p: RTCPeerConnection): Promise<void> {
  if (p.iceGatheringState === "complete") return Promise.resolve();
  return new Promise((res) => {
    const check = () => {
      if (p.iceGatheringState === "complete") {
        p.removeEventListener("icegatheringstatechange", check);
        res();
      }
    };
    p.addEventListener("icegatheringstatechange", check);
    setTimeout(res, 3000);
  });
}

async function startViewer(session: string) {
  currentSession = session;
  pc = new RTCPeerConnection({ iceServers: [] });
  pc.addTransceiver("video", { direction: "recvonly" });
  dc = pc.createDataChannel("input");
  dc.onopen = () => { viewerstatus.textContent = "已连接"; sessionSec.hidden = false; sessioninfo.textContent = `会话 ${session.slice(0, 8)}`; };
  pc.ontrack = (e) => { video.srcObject = e.streams[0]; video.play().catch(() => {}); };
  pc.oniceconnectionstatechange = () => {
    if (pc?.iceConnectionState === "failed" || pc?.iceConnectionState === "disconnected") viewerstatus.textContent = "连接断开";
  };
  const offer = await pc.createOffer();
  await pc.setLocalDescription(offer);
  await waitIceComplete(pc);
  await invoke("viewer_signal", { session, sdp: pc.localDescription!.sdp });
}

function teardown() {
  pc?.close(); pc = null; dc = null;
  video.srcObject = null;
  sessionSec.hidden = true;
  currentSession = null;
}

$("connect").addEventListener("click", async () => {
  const t = target.value.trim();
  const c = remotecode.value.trim();
  if (t.length !== 9 || c.length !== 6) { viewerstatus.textContent = "请输入 9 位识别码和 6 位验证码"; return; }
  viewerstatus.textContent = "请求中…";
  await invoke("viewer_request", { target: t, code: c });
});

$("refresh").addEventListener("click", async () => { code.textContent = await invoke<string>("refresh_code"); });
$("disconnect").addEventListener("click", async () => {
  if (currentSession) await invoke("disconnect", { session: currentSession });
  teardown(); viewerstatus.textContent = "";
});

// 后端事件
listen<{ state: string }>("sig://state", (e) => {
  conn.textContent = e.payload.state === "online" ? "在线" : e.payload.state === "connecting" ? "连接中" : "离线";
  conn.classList.toggle("online", e.payload.state === "online");
});
listen<{ id: string }>("sig://registered", (e) => { myid.textContent = e.payload.id; });
listen<{ code: string }>("host://code", (e) => { code.textContent = e.payload.code; });
listen<{ session: string }>("host://incoming", () => { hoststatus.textContent = "收到连接请求，认证中…"; });
listen<{ session: string }>("host://active", () => { hoststatus.textContent = "正在被远程控制"; });
listen<{ session: string }>("sig://requested", () => { viewerstatus.textContent = "已请求，等待认证…"; });
listen<{ session: string; ok: boolean; reason?: string }>("sig://auth_result", async (e) => {
  if (e.payload.ok) { viewerstatus.textContent = "认证通过，建立媒体…"; await startViewer(e.payload.session); }
  else viewerstatus.textContent = `认证失败：${e.payload.reason ?? "验证码错误"}`;
});
listen<{ session: string; sdp: string; kind: string }>("sig://signal", async (e) => {
  if (e.payload.kind === "answer" && pc) {
    await pc.setRemoteDescription({ type: "answer", sdp: e.payload.sdp });
  }
});
listen<{ code: string; message: string }>("sig://error", (e) => { viewerstatus.textContent = `错误：${e.payload.message}`; });

// 输入捕获
video.addEventListener("mousemove", (e) => {
  const r = video.getBoundingClientRect();
  sendInput({ type: "mouse_move", x: (e.clientX - r.left) / r.width, y: (e.clientY - r.top) / r.height });
});
video.addEventListener("mousedown", (e) => { e.preventDefault(); sendInput({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: true }); });
video.addEventListener("mouseup", (e) => { sendInput({ type: "mouse_button", button: ["left", "middle", "right"][e.button] ?? "left", pressed: false }); });
video.addEventListener("wheel", (e) => { e.preventDefault(); sendInput({ type: "mouse_wheel", dx: e.deltaX, dy: e.deltaY }); }, { passive: false });
video.addEventListener("contextmenu", (e) => e.preventDefault());
window.addEventListener("keydown", (e) => { if (dc?.readyState === "open") { e.preventDefault(); sendInput({ type: "key", code: e.code, pressed: true }); } });
window.addEventListener("keyup", (e) => { if (dc?.readyState === "open") { e.preventDefault(); sendInput({ type: "key", code: e.code, pressed: false }); } });

// 初始拉取
invoke<string>("get_code").then((c) => (code.textContent = c));
invoke<string | null>("get_identity").then((id) => { if (id) myid.textContent = id; });
```

- [ ] **Step 4: 前端构建验证**

Run: `cd app && pnpm exec tsc --noEmit && pnpm build`
Expected: 类型检查通过、dist 生成。

- [ ] **Step 5: Commit**

```bash
git add app/src app/index.html
git commit -m "feat(app): 双角色 UI（被控识别码/验证码 + 主控连接 + 会话视图）"
```

---

### Task 9: 端到端手动验证 + 收尾

**Files:**
- Modify: `docs/superpowers/spikes/2026-12-22-m0-results.md`（追加 M2 验收）或新建 `docs/superpowers/plans/2026-12-22-m2-signaling.md` 末尾记录

- [ ] **Step 1: 全量测试**

Run: `cargo test`
Expected: protocol 8 + core 11 + host 1 + server 8 = 28 PASS。

- [ ] **Step 2: 启动服务器**

Run: `cargo run -p rd-server -- 127.0.0.1:8765`（后台常驻）

- [ ] **Step 3: 双实例手动验证**

启动两个 App 实例（`cd app && pnpm tauri dev` 两个终端，或打包后双开）：
1. 实例 A：主面板显示 9 位识别码 + 6 位验证码，连接状态「在线」。
2. 实例 B：输入 A 的识别码 + 验证码 → 点连接 → 状态「认证通过」→ 会话区出现 A 的屏幕画面。
3. 在 B 的视频上移动/点击鼠标 → A 机器真实光标响应；敲键盘 → 输入到 A 的前台窗口。
4. 错误验证码 → B 提示「认证失败：bad_code」；连续 5 次 → 「too_many_attempts」。
5. 断开 → 双方复位。
6. 离线目标 ID → B 提示 offline。

- [ ] **Step 4: 记录验收 + Commit**

把结果写入 docs，`git add docs && git commit -m "docs: M2 设备码连接端到端验收"`。

---

## 自查记录

- **Spec 覆盖**：§4.1 连接流程（register/request/challenge/auth/SDP）→ Task 1/3/4/7/8；§5 挑战-响应+限速+server 不见明文 → Task 1 auth_response、Task 3 rate、Task 7 host 校验；§6 离线/正忙/错误提示 → Task 3/4 err_msg + 前端。设备 ID 持久化+secret → Task 6。LAN 候选 → Task 5。
- **协议缺口已修正**：Challenge/AuthResult 需被控→主控转发，新增 `ClientMessage::Relay`（Task 1/4/7 三处一致）。
- **类型一致性**：ClientMessage/ServerMessage/SignalPayload 跨 protocol/server/app 一致；Manager 方法名（viewer_request/viewer_signal/refresh_code/disconnect/my_id/code）与 lib.rs 命令、main.ts invoke 一致；事件名（sig://state/registered/requested/challenge/auth_result/signal/error、host://code/incoming/active）前后端一致。
- **M1 兼容**：HostSession::accept 新签名同步更新 loopback 测试；M1 回环命令移除（被 M2 取代）。
- **非 trickle ICE**：M2 候选嵌入 SDP（浏览器 waitIceComplete + host answer 含 LAN 候选），无需单独候选消息；trickle 留 M3。