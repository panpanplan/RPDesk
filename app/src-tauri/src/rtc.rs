use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(desktop)]
use rd_core::capture::{displays, DisplaySelection};
#[cfg(desktop)]
use rd_core::input::EnigoInjector;
#[cfg(desktop)]
use rd_host::{lan_ips, HostSession, IceConfig};
use rd_ice::turn::{TurnConfig, TurnTransport};

/// 移动 target 不编译 rd-host（其内部依赖桌面捕获/注入 crate），
/// 但观看端 `ice_servers` 仍需要同一份 ICE 配置；此处给出等价的轻量结构。
#[cfg(mobile)]
#[derive(Clone, Default)]
struct IceConfig {
    stun_server: Option<String>,
    turn: Option<TurnConfig>,
}
use rd_protocol::signaling::{
    auth_response, gen_code, gen_nonce, AccountAction, AccountData, AUTH_ROLE_VIEWER, ClientMessage, ServerMessage,
    SignalPayload,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

struct HostPending {
    nonce: String,
    created: Instant,
    peer: Option<String>,
}

#[derive(Default)]
struct HostReg {
    stop: HashMap<String, Arc<AtomicBool>>,
    cand_tx: HashMap<String, mpsc::UnboundedSender<String>>,
    /// 被控会话的 host/video/audio 线程句柄，供应用退出时带超时 join，
    /// 保证采集/编码等 !Send 原生对象在其所属线程内释放。
    handles: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// 来源设备 ID 是否在本账号绑定设备列表中（同账号免密的核心判定，抽成纯函数便于单测）。
fn peer_bound_to_account(devices: &[rd_protocol::signaling::AccountDevice], peer: &str) -> bool {
    devices.iter().any(|device| device.id == peer)
}

struct Inner {
    my_id: Option<String>,
    code: String,
    fixed_access: Option<String>,
    fixed_access_error: bool,
    fixed_account: Option<String>,
    audit_path: Option<std::path::PathBuf>,
    state: String,
    ice_cfg: IceConfig,
    host_pending: HashMap<String, HostPending>,
    host_authorized: HashMap<String, Instant>,
    /// 已授权但尚未建立会话的来源设备 ID（session → peer），供连接提示条展示"谁在控制本机"。
    host_peers: HashMap<String, String>,
    active_host: Option<String>,
    /// 当前被控会话的来源设备 ID 与建立时间（Unix 秒），随会话结束清空。
    host_peer: Option<String>,
    host_since: u64,
    viewer_code: HashMap<String, String>,
    pending_target_code: Option<String>,
    // 独立会话窗口的启动参数（主窗口写入，会话窗口 take 走）。
    session_launch: Option<SessionLaunch>,
    // 本端作为主控观看者时已认证通过的会话 id，用于会话窗口关闭时精确断开。
    viewer_session: Option<String>,
    auth_fails: u32,
    auth_window: Instant,
    /// 本端信令连接上是否已通过账号登录/注册（AccountReply Profile 置位，Logout Done 清除）。
    /// 仅用于同账号免密开关的快速前置判断；最终信任以 AccountAction::List 实时结果为准。
    account_logged_in: bool,
}

impl Inner {
    fn claim_host(&mut self, session: &str) -> bool {
        let authorized = self.host_authorized.remove(session)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if !authorized || self.active_host.is_some() {
            return false;
        }
        self.active_host = Some(session.into());
        self.host_peer = self.host_peers.remove(session);
        true
    }
}

pub struct Manager {
    inner: Arc<Mutex<Inner>>,
    out_tx: mpsc::UnboundedSender<ClientMessage>,
    host_reg: Arc<Mutex<HostReg>>,
    account_pending: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<Result<AccountData, String>>>>>,
    account_transport: AtomicBool,
}

#[derive(Clone, Serialize)]
struct IdPayload {
    id: String,
}
#[derive(Clone, Serialize)]
struct CodePayload {
    code: String,
}
#[derive(Clone, Serialize)]
struct SessionPayload {
    session: String,
}
/// 被控会话建立事件与 `get_host_session` 的展示数据。
#[derive(Clone, Serialize)]
pub struct HostSessionInfo {
    pub session: String,
    pub peer: Option<String>,
    /// 会话建立的 Unix 秒；0 表示不可用，前端按当前时间兜底。
    pub since: u64,
}
#[derive(Clone, Serialize)]
struct AuthResultPayload {
    session: String,
    ok: bool,
    reason: Option<String>,
}
#[derive(Clone, Serialize)]
struct SignalPayloadEv {
    session: String,
    sdp: String,
    kind: String,
}
#[derive(Clone, Serialize)]
struct ErrorPayload {
    code: String,
    message: String,
}
/// 主窗口发起连接后暂存的会话启动参数，由独立会话窗口加载时取走。
#[derive(Clone, Serialize)]
pub struct SessionLaunch {
    pub target: String,
    pub code: String,
}

fn ice_cfg_from_env() -> IceConfig {
    let stun = std::env::var("RD_STUN").ok();
    let turn = std::env::var("RD_TURN_SERVER").ok().map(|server| TurnConfig {
        stun_server: stun.clone().unwrap_or_else(|| server.clone()),
        turn_server: server,
        username: std::env::var("RD_TURN_USER").unwrap_or_default(),
        password: std::env::var("RD_TURN_PASS").unwrap_or_default(),
        realm: std::env::var("RD_TURN_REALM").unwrap_or_default(),
        transport: TurnTransport::from_env(),
    });
    IceConfig { stun_server: stun, turn }
}

impl Manager {
    pub fn new(out_tx: mpsc::UnboundedSender<ClientMessage>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                my_id: None,
                code: gen_code(),
                fixed_access: None,
                fixed_access_error: false,
                fixed_account: None,
                audit_path: None,
                state: "offline".into(),
                ice_cfg: ice_cfg_from_env(),
                host_pending: HashMap::new(),
                host_authorized: HashMap::new(),
                host_peers: HashMap::new(),
                active_host: None,
                host_peer: None,
                host_since: 0,
                viewer_code: HashMap::new(),
                pending_target_code: None,
                session_launch: None,
                viewer_session: None,
                auth_fails: 0,
                auth_window: Instant::now(),
                account_logged_in: false,
            })),
            out_tx,
            host_reg: Arc::new(Mutex::new(HostReg::default())),
            account_pending: Arc::new(Mutex::new(HashMap::new())),
            account_transport: AtomicBool::new(false),
        }
    }

    pub fn set_account_transport(&self, secure: bool) {
        self.account_transport.store(secure, Ordering::Relaxed);
    }

    pub async fn account_action(&self, action: AccountAction) -> Result<AccountData, String> {
        if !self.account_transport.load(Ordering::Relaxed) {
            return Err("账号功能需要 WSS 或本机回环信令地址".into());
        }
        if self.my_id().is_none() { return Err("信令服务器离线".into()); }
        let request_id = gen_nonce();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.account_pending.lock().unwrap().insert(request_id.clone(), tx);
        self.send(ClientMessage::Account { request_id: request_id.clone(), action });
        let result = tokio::time::timeout(Duration::from_secs(30), rx).await;
        self.account_pending.lock().unwrap().remove(&request_id);
        match result {
            Ok(Ok(result)) => result,
            _ => Err("账号请求超时或信令连接已断开".into()),
        }
    }

    fn send(&self, m: ClientMessage) {
        let _ = self.out_tx.send(m);
    }

    pub fn my_id(&self) -> Option<String> {
        self.inner.lock().unwrap().my_id.clone()
    }
    pub fn code(&self) -> String {
        let inner = self.inner.lock().unwrap();
        if inner.fixed_access_error { "凭据库不可用".into() }
        else if inner.fixed_access.is_some() { "固定密码模式".into() } else { inner.code.clone() }
    }

    pub fn load_fixed_access(&self, directory: &std::path::Path) {
        use sha2::{Digest, Sha256};
        let account = hex::encode(Sha256::digest(directory.to_string_lossy().as_bytes()));
        {
            let mut inner = self.inner.lock().unwrap();
            inner.fixed_account = Some(account.clone());
            inner.audit_path = Some(directory.join("access.jsonl"));
        }
        match crate::fixed_access::load(&account) {
            Ok(secret) => self.inner.lock().unwrap().fixed_access = secret,
            Err(error) => {
                self.inner.lock().unwrap().fixed_access_error = true;
                eprintln!("固定密码加载失败，已禁止远程认证: {error}");
            }
        }
    }

    pub fn fixed_access(&self) -> Option<String> { self.inner.lock().unwrap().fixed_access.clone() }

    pub fn fixed_access_status(&self) -> (bool, bool) {
        let inner = self.inner.lock().unwrap();
        (inner.fixed_access.is_some(), inner.fixed_access_error)
    }

    pub fn set_fixed_access(&self, enabled: bool) -> Result<(), String> {
        let account = self.inner.lock().unwrap().fixed_account.clone().ok_or("凭据库尚未初始化")?;
        let secret = if enabled {
            if let Some(secret) = self.fixed_access() { Some(secret) } else {
                let secret = uuid::Uuid::new_v4().simple().to_string();
                crate::fixed_access::save(&account, &secret)?;
                Some(secret)
            }
        } else {
            crate::fixed_access::remove(&account)?;
            None
        };
        let mut inner = self.inner.lock().unwrap();
        inner.fixed_access = secret;
        inner.fixed_access_error = false;
        inner.host_pending.clear();
        inner.host_authorized.clear();
        inner.host_peers.clear();
        inner.code = gen_code();
        let active = inner.active_host.clone();
        drop(inner);
        if let Some(session) = active { self.disconnect(&session); }
        Ok(())
    }

    pub fn rotate_fixed_access(&self) -> Result<(), String> {
        let account = {
            let inner = self.inner.lock().unwrap();
            if inner.fixed_access.is_none() { return Err("固定密码未启用".into()); }
            inner.fixed_account.clone().ok_or("凭据库尚未初始化")?
        };
        let secret = uuid::Uuid::new_v4().simple().to_string();
        crate::fixed_access::save(&account, &secret)?;
        let mut inner = self.inner.lock().unwrap();
        inner.fixed_access = Some(secret);
        inner.host_pending.clear();
        inner.host_authorized.clear();
        inner.host_peers.clear();
        let active = inner.active_host.clone();
        drop(inner);
        if let Some(session) = active { self.disconnect(&session); }
        Ok(())
    }
    pub fn state(&self) -> String {
        self.inner.lock().unwrap().state.clone()
    }

    /// 当前被控会话的展示信息，供连接提示条启动时补齐（事件早于窗口创建）。
    pub fn active_host_info(&self) -> Option<HostSessionInfo> {
        let inner = self.inner.lock().unwrap();
        inner.active_host.as_ref().map(|session| HostSessionInfo {
            session: session.clone(),
            peer: inner.host_peer.clone(),
            since: inner.host_since,
        })
    }

    pub fn active_host_session(&self) -> Option<String> {
        self.inner.lock().unwrap().active_host.clone()
    }

    pub fn ice_servers_json(&self) -> serde_json::Value {
        let inner = self.inner.lock().unwrap();
        let cfg = &inner.ice_cfg;
        let mut servers = Vec::new();
        if let Some(s) = &cfg.stun_server {
            servers.push(serde_json::json!({ "urls": format!("stun:{s}") }));
        }
        if let Some(t) = &cfg.turn {
            // 同一组凭据下发多种传输：浏览器按网络环境自行选择。
            // - turn/UDP：默认低延迟；
            // - turn/TCP：封锁 UDP 的网络走 coturn 3478 TCP；
            // - turns/TLS：若配置 RD_TURN_TLS_SERVER（通常指向 coturn 443 TLS），
            //   严格企业网/校园网下伪装成 HTTPS 出站。
            let mut urls = vec![
                format!("turn:{}?transport=udp", t.turn_server),
                format!("turn:{}?transport=tcp", t.turn_server),
            ];
            if let Ok(tls_server) = std::env::var("RD_TURN_TLS_SERVER") {
                if !tls_server.trim().is_empty() {
                    urls.push(format!("turns:{}?transport=tcp", tls_server.trim()));
                }
            }
            servers.push(serde_json::json!({
                "urls": urls,
                "username": t.username,
                "credential": t.password,
            }));
        }
        serde_json::Value::Array(servers)
    }

    pub fn set_state(&self, app: &AppHandle, state: &str) {
        self.inner.lock().unwrap().state = state.to_string();
        let _ = app.emit("sig://state", serde_json::json!({ "state": state }));
    }

    pub fn signaling_lost(&self) {
        self.account_pending.lock().unwrap().clear();
        let reg = self.host_reg.lock().unwrap();
        for stop in reg.stop.values() {
            stop.store(true, Ordering::Relaxed);
        }
        drop(reg);
        let mut inner = self.inner.lock().unwrap();
        inner.my_id = None;
        inner.host_pending.clear();
        inner.host_authorized.clear();
        inner.host_peers.clear();
        inner.viewer_code.clear();
        inner.pending_target_code = None;
        inner.session_launch = None;
        inner.viewer_session = None;
    }

    /// 应用退出前的优雅关停：置位全部被控会话停止信号，并带超时回收
    /// audio → video → host 线程。video 线程内部会先 join 采集线程，使
    /// CoreGraphics/VideoToolbox 等 !Send 原生对象在其所属线程 drop，
    /// 避免进程拆除时后台线程仍在原生调用中触发 SIGTRAP（退出码 133）。
    pub fn graceful_shutdown(&self) {
        let stops: Vec<Arc<AtomicBool>> = {
            let reg = self.host_reg.lock().unwrap();
            reg.stop.values().cloned().collect()
        };
        for stop in stops {
            stop.store(true, Ordering::Relaxed);
        }
        let handles: Vec<std::thread::JoinHandle<()>> = {
            let reg = self.host_reg.lock().unwrap();
            let mut handles = reg.handles.lock().unwrap();
            std::mem::take(&mut *handles)
        };
        // 句柄按 host、video、audio 顺序压入；逆序弹出即 audio→video→host，
        // 先停媒体生产/编码线程并释放原生资源，最后回收驱动 host.run 的线程。
        for handle in handles.into_iter().rev() {
            join_with_timeout(handle, Duration::from_secs(2));
        }
    }

    pub fn refresh_code(&self, app: &AppHandle) -> String {
        if self.fixed_access_status() != (false, false) { return self.code(); }
        let code = gen_code();
        let mut inner = self.inner.lock().unwrap();
        inner.code = code.clone();
        inner.host_pending.clear();
        inner.host_authorized.clear();
        inner.host_peers.clear();
        drop(inner);
        let _ = app.emit("host://code", CodePayload { code: code.clone() });
        code
    }

    pub fn viewer_request(&self, target: String, code: String) {
        self.inner.lock().unwrap().pending_target_code = Some(code);
        self.send(ClientMessage::Request { target });
    }

    /// 主窗口校验通过后暂存连接参数，随后创建会话窗口。
    pub fn prepare_session_launch(&self, target: String, code: String) {
        self.inner.lock().unwrap().session_launch = Some(SessionLaunch { target, code });
    }

    /// 会话窗口前端加载后取走启动参数（一次性）。
    pub fn take_session_launch(&self) -> Option<SessionLaunch> {
        self.inner.lock().unwrap().session_launch.take()
    }

    /// 会话窗口关闭（窗口按钮或原生关闭）时调用：幂等地断开观看会话并清理暂存参数。
    pub fn session_window_closing(&self) {
        let session = {
            let mut inner = self.inner.lock().unwrap();
            inner.session_launch = None;
            inner.pending_target_code = None;
            inner.viewer_session.take()
        };
        if let Some(session) = session {
            self.disconnect(&session);
        }
    }

    pub fn viewer_signal(&self, session: String, sdp: String) {
        self.send(ClientMessage::Signal { session, payload: SignalPayload::Offer { sdp } });
    }

    pub fn viewer_candidate(&self, session: String, candidate: String) {
        self.send(ClientMessage::Signal { session, payload: SignalPayload::Candidate { candidate } });
    }

    pub fn disconnect(&self, session: &str) {
        self.send(ClientMessage::CloseSession { session: session.into() });
        self.disconnect_local(session);
    }

    fn disconnect_local(&self, session: &str) {
        {
            let mut reg = self.host_reg.lock().unwrap();
            if let Some(stop) = reg.stop.remove(session) {
                stop.store(true, Ordering::Relaxed);
            }
            reg.cand_tx.remove(session);
        }
        let mut inner = self.inner.lock().unwrap();
        inner.host_pending.remove(session);
        inner.host_authorized.remove(session);
        inner.host_peers.remove(session);
        inner.viewer_code.remove(session);
    }

    pub fn on_message(&self, msg: ServerMessage, app: &AppHandle) {
        match msg {
            ServerMessage::AccountReply { request_id, result } => {
                match &result {
                    Ok(AccountData::Profile { .. }) => {
                        self.inner.lock().unwrap().account_logged_in = true;
                    }
                    Ok(AccountData::Done) => {
                        self.inner.lock().unwrap().account_logged_in = false;
                    }
                    _ => {}
                }
                if let Some(tx) = self.account_pending.lock().unwrap().remove(&request_id) {
                    let _ = tx.send(result);
                }
            }
            ServerMessage::Registered { id } => {
                self.inner.lock().unwrap().my_id = Some(id.clone());
                let _ = app.emit("sig://registered", IdPayload { id });
                let _ = app.emit("host://code", CodePayload { code: self.code() });
                self.set_state(app, "online");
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
                let mut inner = self.inner.lock().unwrap();
                inner.host_pending.retain(|_, p| p.created.elapsed() < Duration::from_secs(60));
                inner.host_authorized.retain(|_, t| t.elapsed() < Duration::from_secs(60));
                let authorized: Vec<String> = inner.host_authorized.keys().cloned().collect();
                inner.host_peers.retain(|session, _| authorized.contains(session));
                if inner.active_host.is_some() || inner.host_pending.len() >= 128 {
                    drop(inner);
                    self.send(ClientMessage::Relay {
                        session: session.clone(),
                        message: Box::new(ServerMessage::AuthResult {
                            session, ok: false, reason: Some("busy".into()),
                        }),
                    });
                    return;
                }
                inner.host_pending.insert(session.clone(), HostPending { nonce: nonce.clone(), created: Instant::now(), peer: Some(from.clone()) });
                drop(inner);
                let _ = app.emit("host://incoming", SessionPayload { session: session.clone() });
                // 同账号免密：开关开启 + 本连接已登录账号 + 安全传输（WSS/回环）时，
                // 先做账号绑定校验，校验未决前不发 Challenge，避免空验证码 Auth 抢跑导致会话被关。
                let passwordless_armed = crate::settings::same_account_free(app)
                    && self.inner.lock().unwrap().account_logged_in
                    && self.account_transport.load(Ordering::Relaxed);
                if passwordless_armed {
                    self.spawn_same_account_check(session, from);
                } else {
                    self.send(ClientMessage::Relay {
                        session: session.clone(),
                        message: Box::new(ServerMessage::Challenge { session, nonce }),
                    });
                }
            }
            ServerMessage::Challenge { session, nonce } => {
                let code = self.inner.lock().unwrap().viewer_code.get(&session).cloned();
                if let Some(c) = code {
                    let response = auth_response(&c, &nonce, &session, AUTH_ROLE_VIEWER);
                    self.send(ClientMessage::Auth { session, response });
                }
            }
            ServerMessage::Auth { session, response } => {
                self.handle_auth(session, response);
            }
            ServerMessage::AuthResult { session, ok, reason } => {
                let mut inner = self.inner.lock().unwrap();
                inner.viewer_code.remove(&session);
                if ok {
                    inner.viewer_session = Some(session.clone());
                } else if inner.viewer_session.as_deref() == Some(session.as_str()) {
                    inner.viewer_session = None;
                }
                drop(inner);
                let _ = app.emit("sig://auth_result", AuthResultPayload { session, ok, reason });
            }
            ServerMessage::Signal { session, payload } => match payload {
                SignalPayload::Offer { sdp } => self.start_host(session, sdp, app),
                SignalPayload::Answer { sdp } => {
                    let _ = app.emit("sig://signal", SignalPayloadEv { session, sdp, kind: "answer".into() });
                }
                SignalPayload::Candidate { candidate } => {
                    // 有活跃 host 会话 → 注入被控端；否则是主控收到的 host 候选 → 下发前端。
                    let tx = self.host_reg.lock().unwrap().cand_tx.get(&session).cloned();
                    if let Some(tx) = tx {
                        let _ = tx.send(candidate);
                    } else {
                        let _ = app.emit("sig://signal", SignalPayloadEv { session, sdp: candidate, kind: "candidate".into() });
                    }
                }
            },
            ServerMessage::Error { code, message } => {
                let _ = app.emit("sig://error", ErrorPayload { code, message });
            }
            ServerMessage::SessionClosed { session } => {
                self.disconnect_local(&session);
                let mut inner = self.inner.lock().unwrap();
                if inner.viewer_session.as_deref() == Some(session.as_str()) {
                    inner.viewer_session = None;
                }
                drop(inner);
                let _ = app.emit("sig://closed", SessionPayload { session });
            }
            ServerMessage::HeartbeatAck => {}
        }
    }

    /// 同账号免密：实时拉取本账号绑定设备列表，来源设备在列表中则直接回 AuthResult ok；
    /// 未登录/超时/列表失败/设备不匹配时补发 Challenge，安全回退到验证码流程。
    fn spawn_same_account_check(&self, session: String, peer: String) {
        let request_id = gen_nonce();
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.account_pending.lock().unwrap().insert(request_id.clone(), tx);
        let cleanup_id = request_id.clone();
        let account_pending = self.account_pending.clone();
        let inner = self.inner.clone();
        let out_tx = self.out_tx.clone();
        tokio::spawn(async move {
            let allowed = match tokio::time::timeout(Duration::from_secs(3), rx).await {
                Ok(Ok(Ok(AccountData::Devices { devices }))) => peer_bound_to_account(&devices, &peer),
                _ => false,
            };
            account_pending.lock().unwrap().remove(&cleanup_id);

            let mut guard = inner.lock().unwrap();
            if !guard.host_pending.contains_key(&session) {
                // 会话已关闭或被清理：放弃放行，避免向失效会话写授权。
                return;
            }
            if allowed {
                guard.host_pending.remove(&session);
                guard.host_authorized.insert(session.clone(), Instant::now());
                guard.host_peers.insert(session.clone(), peer.clone());
                let audit_path = guard.audit_path.clone();
                drop(guard);
                if let Some(path) = audit_path {
                    if let Err(error) = crate::audit::record(&path, &peer, true) {
                        eprintln!("访问记录写入失败: {error}");
                    }
                }
                let result_session = session.clone();
                let _ = out_tx.send(ClientMessage::Relay {
                    session,
                    message: Box::new(ServerMessage::AuthResult {
                        session: result_session,
                        ok: true,
                        reason: None,
                    }),
                });
            } else {
                let nonce = guard.host_pending.get(&session).map(|p| p.nonce.clone());
                drop(guard);
                if let Some(nonce) = nonce {
                    let challenge_session = session.clone();
                    let _ = out_tx.send(ClientMessage::Relay {
                        session,
                        message: Box::new(ServerMessage::Challenge { session: challenge_session, nonce }),
                    });
                }
            }
        });
        self.send(ClientMessage::Account {
            request_id,
            action: AccountAction::List,
        });
    }

    fn handle_auth(&self, session: String, response: String) {
        let mut inner = self.inner.lock().unwrap();
        // 免密校验已放行（host_authorized）后，迟到/重复的 Auth 不应再回失败并触发关会话。
        if !inner.host_pending.contains_key(&session) && inner.host_authorized.contains_key(&session) {
            return;
        }
        if inner.auth_window.elapsed() > Duration::from_secs(60) {
            inner.auth_fails = 0;
            inner.auth_window = Instant::now();
        }
        let password = inner.fixed_access.as_deref().unwrap_or(&inner.code);
        let ok = match inner.host_pending.get(&session) {
            Some(p) => p.created.elapsed() < Duration::from_secs(60)
                && {
                    use subtle::ConstantTimeEq;
                    let expected = auth_response(password, &p.nonce, &session, AUTH_ROLE_VIEWER);
                    bool::from(expected.as_bytes().ct_eq(response.as_bytes()))
                },
            None => false,
        };
        // 免密发起方在回退 Challenge 后会提交空验证码响应；这类失败是预期的流程回退，
        // 不计入暴力破解锁定，避免误点 5 次后连累正常验证码连接。
        let empty_attempt = inner
            .host_pending
            .get(&session)
            .map(|p| {
                use subtle::ConstantTimeEq;
                let empty_expected = auth_response("", &p.nonce, &session, AUTH_ROLE_VIEWER);
                bool::from(empty_expected.as_bytes().ct_eq(response.as_bytes()))
            })
            .unwrap_or(false);
        if !ok && !empty_attempt {
            inner.auth_fails += 1;
        }
        let locked = inner.auth_fails >= 5;
        let peer = inner.host_pending.remove(&session).and_then(|p| p.peer);
        let ok = ok && !locked && !inner.fixed_access_error && inner.active_host.is_none();
        if ok {
            inner.host_authorized.insert(session.clone(), Instant::now());
            if let Some(peer) = &peer {
                inner.host_peers.insert(session.clone(), peer.clone());
            }
        }
        let audit_path = inner.audit_path.clone();
        drop(inner);
        if let (Some(path), Some(peer)) = (audit_path, peer) {
            if let Err(error) = crate::audit::record(&path, &peer, ok) {
                eprintln!("访问记录写入失败: {error}");
            }
        }
        let reason = if locked {
            Some("too_many_attempts".to_string())
        } else if !ok {
            Some("bad_code".to_string())
        } else {
            None
        };
        self.send(ClientMessage::Relay {
            session: session.clone(),
            message: Box::new(ServerMessage::AuthResult { session, ok, reason }),
        });
    }

    #[cfg(desktop)]
    fn start_host(&self, session: String, sdp: String, app: &AppHandle) {
        if sdp.is_empty() {
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.claim_host(&session) {
                return;
            }
            inner.host_since = crate::host_bar::unix_secs();
        }
        let selected = crate::settings::selected_display(app);
        let display = match displays().and_then(|list| DisplaySelection::new(list, selected.as_deref())) {
            Ok(display) => display,
            Err(error) => {
                eprintln!("selected display unavailable: {error}");
                self.inner.lock().unwrap().active_host = None;
                let _ = self.out_tx.send(ClientMessage::CloseSession { session });
                return;
            }
        };
        let display = Arc::new(display);
        // 会话建立时先枚举当前屏幕支持的 OS 分辨率，供观看端「显示」菜单展示。
        // CGDisplayCopyAllDisplayModes / EnumDisplaySettingsW 是可能耗时数十毫秒的
        // 阻塞式系统调用，放到独立线程执行，避免卡住信令 async 循环；枚举完成后
        // revision 推进，host 循环会自动补发 display_state。
        {
            let display = display.clone();
            let key = display.active().key;
            std::thread::Builder::new()
                .name("rd-display-modes".to_string())
                .spawn(move || match rd_core::displayctl::list_modes(&key) {
                    Ok(modes) => display.set_modes(modes),
                    Err(error) => eprintln!("display modes enumerate failed: {error}"),
                })
                .ok();
        }
        let injector = match EnigoInjector::with_displays(display.clone()) {
            Ok(i) => Arc::new(Mutex::new(i)),
            Err(_) => {
                self.inner.lock().unwrap().active_host = None;
                return;
            }
        };
        let ips = lan_ips();
        let ice_cfg = self.inner.lock().unwrap().ice_cfg.clone();
        let out_tx = self.out_tx.clone();
        let host_reg = self.host_reg.clone();
        let inner = self.inner.clone();
        let app2 = app.clone();
        let (cand_tx, cand_rx) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        {
            let mut reg = host_reg.lock().unwrap();
            reg.cand_tx.insert(session.clone(), cand_tx);
            reg.stop.insert(session.clone(), stop.clone());
        }
        // 专用 std 线程 + current-thread runtime：XcapCapture(Monitor) 非 Send，
        // 不能放要求 Send 的 async spawn；block_on 在当前线程驱动 async run 无 Send 约束。
        let host_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let sess = session.clone();
                let tx = out_tx.clone();
                let on_cand = move |c: String| {
                    let _ = tx.send(ClientMessage::Signal {
                        session: sess.clone(),
                        payload: SignalPayload::Candidate { candidate: c },
                    });
                };
                if stop.load(Ordering::Relaxed) {
                    inner.lock().unwrap().active_host = None;
                    return;
                }
                let (mut host, answer) = match HostSession::accept(&sdp, &ips, &ice_cfg, on_cand).await {
                    Ok(x) => x,
                    Err(e) => {
                        eprintln!("host accept failed: {e}");
                        let mut inner = inner.lock().unwrap();
                        inner.active_host = None;
                        let mut reg = host_reg.lock().unwrap();
                        reg.stop.remove(&session);
                        reg.cand_tx.remove(&session);
                        return;
                    }
                };
                host.set_clipboard_receive(crate::settings::clipboard_receive(&app2));
                host.set_clipboard_share(crate::settings::clipboard_share(&app2));
                // 观看端静音消息经 host 写入此门控，音频线程据此跳过 Opus 编码。
                let audio_enabled = Arc::new(std::sync::atomic::AtomicBool::new(true));
                host.set_audio_gate(audio_enabled.clone());
                if crate::settings::remote_display_switch(&app2) {
                    host.set_display_selection(Some(display.clone()));
                }
                if crate::settings::file_receive_enabled(&app2) {
                    host.set_file_directory(crate::settings::file_receive_directory(&app2).ok());
                }
                let _ = out_tx.send(ClientMessage::Signal {
                    session: session.clone(),
                    payload: SignalPayload::Answer { sdp: answer },
                });
                let info = {
                    let inner = inner.lock().unwrap();
                    HostSessionInfo {
                        session: session.clone(),
                        peer: inner.host_peer.clone(),
                        since: inner.host_since,
                    }
                };
                let _ = app2.emit("host://active", info);
                crate::host_bar::open(&app2);
                crate::host_bar::set_tray_active(&app2, true);
                // 视频线程：捕获器/编码器线程内创建（!Send 独占），BWE/关键帧经共享原子。
                let (video_tx, video_rx) = mpsc::channel(4); // bounded 满丢帧
                // 屏幕内容起步 4Mbps；运行期由 str0m BWE 在 1–8Mbps 区间回写（见 host.run）。
                let bitrate = Arc::new(std::sync::atomic::AtomicU32::new(4_000_000));
                let keyframe = Arc::new(std::sync::atomic::AtomicBool::new(false));
                // quality=用户手动档（host run 的 DataChannel 写入）；effective_quality 是
                // 弱网自适应后的实际捕获档，fps_cap 是自适应帧率上限，dropped 为发送丢帧计数。
                let quality = Arc::new(std::sync::atomic::AtomicU32::new(1));
                let effective_quality = Arc::new(std::sync::atomic::AtomicU32::new(1));
                // 观看端显式选择远程分辨率后锁定采集尺寸；0=跟随画质/弱网自适应。
                let resolution = Arc::new(std::sync::atomic::AtomicU64::new(0));
                let fps_cap = Arc::new(std::sync::atomic::AtomicU32::new(30));
                let dropped = Arc::new(std::sync::atomic::AtomicU64::new(0));
                rd_core::video::spawn_adaptive_controller(
                    stop.clone(),
                    quality.clone(),
                    effective_quality.clone(),
                    fps_cap.clone(),
                    bitrate.clone(),
                    dropped.clone(),
                );
                let v_effective = effective_quality.clone();
                let v_resolution = resolution.clone();
                let v_fps = fps_cap.clone();
                let v_dropped = dropped.clone();
                let v_stop = stop.clone(); let v_bit = bitrate.clone(); let v_key = keyframe.clone();
                let video_handle = std::thread::spawn(move || {
                    // 采集分项计时：统计行分别显示 grab（系统抓屏）与 resize（缩放）。
                    let capture_timings = Arc::new(rd_core::capture::CaptureTimings::default());
                    // Windows：MF 硬编优先，循环内随画质/分辨率重建编码器；仅当 MF 初始不可用
                    // 或发生致命错误返回时，才在同线程用 OpenH264 软编兜底（fps 拉接口）。
                    // 自适应线程改写 v_effective 后，MF 循环经 capture.size() 检测尺寸并重建。
                    // 平台采集器含 !Send 句柄，必须在实际驱动它的线程内创建。
                    #[cfg(windows)]
                    let capture = {
                        let switching = match rd_core::capture::SwitchingCapture::new(display, v_key.clone()) {
                            Ok(capture) => capture,
                            Err(error) => {
                                eprintln!("capture initialization failed: {error}");
                                return;
                            }
                        };
                        let mut capture = rd_core::capture::QualityCapture::new(
                            switching,
                            v_effective.clone(),
                            v_resolution.clone(),
                        )
                        .with_timings(capture_timings.clone());
                        capture = rd_core::video::run_mf_video_loop(
                            capture,
                            v_stop.clone(),
                            30,
                            v_bit.clone(),
                            v_key.clone(),
                            video_tx.clone(),
                            v_effective.clone(),
                            Some(capture_timings.clone()),
                        );
                        if v_stop.load(Ordering::Relaxed) {
                            return;
                        }
                        eprintln!("[video] MF path ended; switching to OpenH264 software encoding");
                        capture
                    };
                    // macOS 优先 VideoToolbox 硬编；创建失败回退 OpenH264 软编。
                    // Box<dyn VideoEncoder> 擦除后端类型，run_video_loop 对两者统一驱动。
                    let enc: Box<dyn rd_core::encode::VideoEncoder> = {
                        #[cfg(target_os = "macos")]
                        {
                            match rd_core::vtenc::VideoToolboxEncoder::new(
                                1920,
                                1080,
                                30,
                                v_bit.load(Ordering::Relaxed),
                            ) {
                                Ok(hardware) => {
                                    eprintln!("[video] VideoToolbox H.264 hardware encoder started");
                                    Box::new(hardware)
                                }
                                Err(error) => {
                                    eprintln!("[video] VideoToolbox unavailable ({error}); fallback to OpenH264");
                                    match rd_core::encode::OpenH264Encoder::new(
                                        v_bit.load(Ordering::Relaxed),
                                        30,
                                    ) {
                                        Ok(software) => Box::new(software),
                                        Err(_) => return,
                                    }
                                }
                            }
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            match rd_core::encode::OpenH264Encoder::new(
                                v_bit.load(Ordering::Relaxed),
                                30,
                            ) {
                                Ok(software) => Box::new(software),
                                Err(_) => return,
                            }
                        }
                    };
                    #[cfg(not(windows))]
                    {
                        // macOS/Linux：采集器（含 !Send 平台句柄）在独立采集线程内由工厂
                        // 创建，与本编码线程构成深度 1 最新帧槽流水线，grab 与 enc 并行。
                        let factory_timings = capture_timings.clone();
                        let factory_key = v_key.clone();
                        rd_core::video::run_video_loop_pipelined(
                            move || {
                                let switching =
                                    rd_core::capture::SwitchingCapture::new(display, factory_key)?;
                                let capture = rd_core::capture::QualityCapture::new(
                                    switching,
                                    v_effective,
                                    v_resolution,
                                )
                                .with_timings(factory_timings);
                                Ok(capture)
                            },
                            enc,
                            v_stop,
                            30,
                            v_bit,
                            v_key,
                            video_tx,
                            v_fps,
                            v_dropped,
                            Some(capture_timings),
                        );
                    }
                    #[cfg(windows)]
                    rd_core::video::run_video_loop(
                        capture,
                        enc,
                        v_stop,
                        30,
                        v_bit,
                        v_key,
                        video_tx,
                        v_fps,
                        v_dropped,
                        Some(capture_timings),
                    );
                });
                host_reg
                    .lock()
                    .unwrap()
                    .handles
                    .lock()
                    .unwrap()
                    .push(video_handle);
                // 音频线程：环回捕获 → opus 编码 → 送 run loop 转发。
                // 有界通道（8 帧 ≈ 160ms）：网络/run loop 来不及消费时丢新帧，
                // 与视频一致优先实时性，避免无界队列在阻塞时堆积内存与延迟。
                let (audio_tx, audio_rx) = mpsc::channel::<Vec<u8>>(8);
                let audio_fb = rd_core::audio::FrameBuffer::default();
                let audio_stop = stop.clone();
                let audio_handle = std::thread::spawn(move || {
                    let _cap = match rd_core::audio::LoopbackCapture::start(audio_fb.clone()) {
                        Ok(c) => c,
                        Err(e) => {
                            eprintln!("audio capture unavailable: {e}");
                            return;
                        }
                    };
                    let enc = match rd_core::audio::OpusEncoder::new() {
                        Ok(e) => e,
                        Err(_) => return,
                    };
                    while !audio_stop.load(Ordering::Relaxed) {
                        // 仅在攒满 20ms 真实样本时编码单声道帧；无新样本则跳过，不补零、不发静音包
                        // （Opus DTX 由编码器内部处理持续静音）。
                        if let Some(frame) = audio_fb.take_mono_frame_if_ready() {
                            // 观看端静音期间持续排空采集缓冲但跳过编码/发送，恢复时无积压爆音。
                            if audio_enabled.load(Ordering::Relaxed) {
                                if let Ok(packet) = enc.encode(&frame) {
                                    match audio_tx.try_send(packet) {
                                        Ok(()) => {}
                                        Err(mpsc::error::TrySendError::Full(_)) => {
                                            // 接收端积压：丢弃这一实时音频帧。
                                        }
                                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                                    }
                                }
                            }
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                });
                host_reg
                    .lock()
                    .unwrap()
                    .handles
                    .lock()
                    .unwrap()
                    .push(audio_handle);
                if let Err(e) = host.run(injector, stop.clone(), bitrate, keyframe, quality, resolution, (1_000_000, 8_000_000), cand_rx, audio_rx, video_rx).await {
                    eprintln!("host run ended: {e}");
                }
                stop.store(true, Ordering::Relaxed);
                let _ = out_tx.send(ClientMessage::CloseSession { session: session.clone() });
                let mut reg = host_reg.lock().unwrap();
                reg.stop.remove(&session);
                reg.cand_tx.remove(&session);
                drop(reg);
                let mut inner = inner.lock().unwrap();
                inner.active_host = None;
                inner.host_peer = None;
                inner.host_since = 0;
                inner.host_peers.remove(&session);
                inner.code = gen_code();
                let display_code = if inner.fixed_access_error { "凭据库不可用".into() }
                    else if inner.fixed_access.is_some() { "固定密码模式".into() } else { inner.code.clone() };
                let _ = app2.emit("host://code", CodePayload { code: display_code });
                let _ = app2.emit("host://ended", SessionPayload { session });
                crate::host_bar::close(&app2);
                crate::host_bar::set_tray_active(&app2, false);
            });
        });
        self.host_reg
            .lock()
            .unwrap()
            .handles
            .lock()
            .unwrap()
            .push(host_handle);
    }
}

/// 移动端仅作为观看端，不接受被控会话；收到误投的 Offer 直接关闭，
/// 保持 on_message 的状态机在两端一致。
#[cfg(mobile)]
impl Manager {
    fn start_host(&self, session: String, _sdp: String, _app: &AppHandle) {
        eprintln!("[mobile] host offer rejected (viewer-only build): {session}");
        self.disconnect(&session);
    }
}

/// 等待线程结束，最多 `timeout`；超时则放弃等待（仅用于进程退出路径，
/// 残留线程会随进程终止），避免原生调用异常卡死退出流程。
fn join_with_timeout(handle: std::thread::JoinHandle<()>, timeout: Duration) {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = handle.join();
        let _ = tx.send(());
    });
    let _ = rx.recv_timeout(timeout);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_claim_requires_successful_auth_and_is_single_use() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let manager = Manager::new(tx);
        let nonce = gen_nonce();
        manager.inner.lock().unwrap().host_pending.insert(
            "session".into(),
            HostPending { peer: None, nonce: nonce.clone(), created: Instant::now() },
        );
        assert!(!manager.inner.lock().unwrap().claim_host("session"));
        manager.handle_auth("session".into(), auth_response(&manager.code(), &nonce, "session", AUTH_ROLE_VIEWER));
        let mut inner = manager.inner.lock().unwrap();
        assert!(inner.claim_host("session"));
        assert!(!inner.claim_host("session"));
        inner.host_authorized.insert("other".into(), Instant::now());
        assert!(!inner.claim_host("other"));
    }

    #[test]
    fn failed_auth_cannot_start_host() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let manager = Manager::new(tx);
        manager.inner.lock().unwrap().host_pending.insert(
            "session".into(),
            HostPending { peer: None, nonce: gen_nonce(), created: Instant::now() },
        );
        manager.handle_auth("session".into(), "wrong".into());
        assert!(!manager.inner.lock().unwrap().claim_host("session"));
    }

    #[test]
    fn fixed_access_rejects_temporary_code_and_requires_available_credentials() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let manager = Manager::new(tx);
        let nonce = gen_nonce();
        let secret = uuid::Uuid::new_v4().simple().to_string();
        let temporary = {
            let mut inner = manager.inner.lock().unwrap();
            inner.fixed_access = Some(secret.clone());
            inner.host_pending.insert("temporary".into(), HostPending { peer: None, nonce: nonce.clone(), created: Instant::now() });
            inner.code.clone()
        };
        manager.handle_auth("temporary".into(), auth_response(&temporary, &nonce, "temporary", AUTH_ROLE_VIEWER));
        assert!(!manager.inner.lock().unwrap().claim_host("temporary"));
        manager.inner.lock().unwrap().host_pending.insert("fixed".into(), HostPending { peer: None, nonce: nonce.clone(), created: Instant::now() });
        manager.handle_auth("fixed".into(), auth_response(&secret, &nonce, "fixed", AUTH_ROLE_VIEWER));
        assert!(manager.inner.lock().unwrap().claim_host("fixed"));
    }

    #[test]
    fn credential_store_error_blocks_authentication() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let manager = Manager::new(tx);
        let nonce = gen_nonce();
        let code = {
            let mut inner = manager.inner.lock().unwrap();
            inner.fixed_access_error = true;
            inner.host_pending.insert("session".into(), HostPending { peer: None, nonce: nonce.clone(), created: Instant::now() });
            inner.code.clone()
        };
        manager.handle_auth("session".into(), auth_response(&code, &nonce, "session", AUTH_ROLE_VIEWER));
        assert!(!manager.inner.lock().unwrap().claim_host("session"));
    }

    #[test]
    fn peer_binding_check_matches_only_listed_device_id() {
        let devices = vec![
            rd_protocol::signaling::AccountDevice {
                id: "111222333".into(), name: "mac-mini".into(), online: true, current: true,
            },
            rd_protocol::signaling::AccountDevice {
                id: "444555666".into(), name: "win-tv".into(), online: false, current: false,
            },
        ];
        assert!(peer_bound_to_account(&devices, "444555666"));
        assert!(!peer_bound_to_account(&devices, "999888777"));
        assert!(!peer_bound_to_account(&[], "111222333"));
    }

    #[test]
    fn late_auth_after_passwordless_approval_is_ignored() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let manager = Manager::new(tx);
        // 免密放行后的状态：pending 已移除，authorized 存在。
        manager.inner.lock().unwrap().host_authorized.insert("session".into(), Instant::now());
        manager.handle_auth("session".into(), "stale-response".into());
        // 不应回任何 AuthResult（否则服务器会按 ok:false 关闭已授权会话）。
        assert!(rx.try_recv().is_err());
        assert!(manager.inner.lock().unwrap().host_authorized.contains_key("session"));
    }

    #[test]
    fn empty_code_fallback_failure_does_not_count_toward_lockout() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let manager = Manager::new(tx);
        let nonce = gen_nonce();
        manager.inner.lock().unwrap().host_pending.insert(
            "session".into(),
            HostPending { peer: Some("111222333".into()), nonce: nonce.clone(), created: Instant::now() },
        );
        // 免密发起方在回退 Challenge 后提交的空验证码响应。
        manager.handle_auth("session".into(), auth_response("", &nonce, "session", AUTH_ROLE_VIEWER));
        assert_eq!(manager.inner.lock().unwrap().auth_fails, 0);
        assert!(!manager.inner.lock().unwrap().host_authorized.contains_key("session"));
        let msg = rx.try_recv().expect("should still reply AuthResult bad_code");
        match msg {
            ClientMessage::Relay { message, .. } => match *message {
                ServerMessage::AuthResult { ok, reason, .. } => {
                    assert!(!ok);
                    assert_eq!(reason.as_deref(), Some("bad_code"));
                }
                other => panic!("unexpected server message: {other:?}"),
            },
            other => panic!("unexpected client message: {other:?}"),
        }
    }
}
