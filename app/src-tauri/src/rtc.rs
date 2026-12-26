use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::capture::primary_size;
use rd_core::input::EnigoInjector;
use rd_host::{lan_ips, HostSession, IceConfig};
use rd_ice::turn::TurnConfig;
use rd_protocol::signaling::{
    auth_response, gen_code, gen_nonce, ClientMessage, ServerMessage, SignalPayload,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

struct HostPending {
    nonce: String,
    created: Instant,
}

#[derive(Default)]
struct HostReg {
    stop: HashMap<String, Arc<AtomicBool>>,
    cand_tx: HashMap<String, mpsc::UnboundedSender<String>>,
}

struct Inner {
    my_id: Option<String>,
    code: String,
    state: String,
    ice_cfg: IceConfig,
    host_pending: HashMap<String, HostPending>,
    host_authorized: HashMap<String, Instant>,
    active_host: Option<String>,
    viewer_code: HashMap<String, String>,
    pending_target_code: Option<String>,
    auth_fails: u32,
    auth_window: Instant,
}

impl Inner {
    fn claim_host(&mut self, session: &str) -> bool {
        let authorized = self.host_authorized.remove(session)
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        if !authorized || self.active_host.is_some() {
            return false;
        }
        self.active_host = Some(session.into());
        true
    }
}

pub struct Manager {
    inner: Arc<Mutex<Inner>>,
    out_tx: mpsc::UnboundedSender<ClientMessage>,
    host_reg: Arc<Mutex<HostReg>>,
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

fn ice_cfg_from_env() -> IceConfig {
    let stun = std::env::var("RD_STUN").ok();
    let turn = std::env::var("RD_TURN_SERVER").ok().map(|server| TurnConfig {
        stun_server: stun.clone().unwrap_or_else(|| server.clone()),
        turn_server: server,
        username: std::env::var("RD_TURN_USER").unwrap_or_default(),
        password: std::env::var("RD_TURN_PASS").unwrap_or_default(),
        realm: std::env::var("RD_TURN_REALM").unwrap_or_default(),
    });
    IceConfig { stun_server: stun, turn }
}

impl Manager {
    pub fn new(out_tx: mpsc::UnboundedSender<ClientMessage>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                my_id: None,
                code: gen_code(),
                state: "offline".into(),
                ice_cfg: ice_cfg_from_env(),
                host_pending: HashMap::new(),
                host_authorized: HashMap::new(),
                active_host: None,
                viewer_code: HashMap::new(),
                pending_target_code: None,
                auth_fails: 0,
                auth_window: Instant::now(),
            })),
            out_tx,
            host_reg: Arc::new(Mutex::new(HostReg::default())),
        }
    }

    fn send(&self, m: ClientMessage) {
        let _ = self.out_tx.send(m);
    }

    pub fn my_id(&self) -> Option<String> {
        self.inner.lock().unwrap().my_id.clone()
    }
    pub fn code(&self) -> String {
        self.inner.lock().unwrap().code.clone()
    }
    pub fn state(&self) -> String {
        self.inner.lock().unwrap().state.clone()
    }

    pub fn ice_servers_json(&self) -> serde_json::Value {
        let inner = self.inner.lock().unwrap();
        let cfg = &inner.ice_cfg;
        let mut servers = Vec::new();
        if let Some(s) = &cfg.stun_server {
            servers.push(serde_json::json!({ "urls": format!("stun:{s}") }));
        }
        if let Some(t) = &cfg.turn {
            servers.push(serde_json::json!({
                "urls": format!("turn:{}", t.turn_server),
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
        let reg = self.host_reg.lock().unwrap();
        for stop in reg.stop.values() {
            stop.store(true, Ordering::Relaxed);
        }
        drop(reg);
        let mut inner = self.inner.lock().unwrap();
        inner.my_id = None;
        inner.host_pending.clear();
        inner.host_authorized.clear();
        inner.viewer_code.clear();
        inner.pending_target_code = None;
    }

    pub fn refresh_code(&self, app: &AppHandle) -> String {
        let code = gen_code();
        let mut inner = self.inner.lock().unwrap();
        inner.code = code.clone();
        inner.host_pending.clear();
        inner.host_authorized.clear();
        drop(inner);
        let _ = app.emit("host://code", CodePayload { code: code.clone() });
        code
    }

    pub fn viewer_request(&self, target: String, code: String) {
        self.inner.lock().unwrap().pending_target_code = Some(code);
        self.send(ClientMessage::Request { target });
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
        inner.viewer_code.remove(session);
    }

    pub fn on_message(&self, msg: ServerMessage, app: &AppHandle) {
        match msg {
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
                inner.host_pending.insert(session.clone(), HostPending { nonce: nonce.clone(), created: Instant::now() });
                drop(inner);
                let _ = app.emit("host://incoming", SessionPayload { session: session.clone() });
                let _ = from;
                self.send(ClientMessage::Relay {
                    session: session.clone(),
                    message: Box::new(ServerMessage::Challenge { session, nonce }),
                });
            }
            ServerMessage::Challenge { session, nonce } => {
                let code = self.inner.lock().unwrap().viewer_code.get(&session).cloned();
                if let Some(c) = code {
                    let response = auth_response(&c, &nonce);
                    self.send(ClientMessage::Auth { session, response });
                }
            }
            ServerMessage::Auth { session, response } => {
                self.handle_auth(session, response);
            }
            ServerMessage::AuthResult { session, ok, reason } => {
                self.inner.lock().unwrap().viewer_code.remove(&session);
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
                let _ = app.emit("sig://closed", SessionPayload { session });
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
        let ok = match inner.host_pending.get(&session) {
            Some(p) => p.created.elapsed() < Duration::from_secs(60)
                && auth_response(&inner.code, &p.nonce) == response,
            None => false,
        };
        if !ok {
            inner.auth_fails += 1;
        }
        let locked = inner.auth_fails >= 5;
        inner.host_pending.remove(&session);
        let ok = ok && !locked && inner.active_host.is_none();
        if ok {
            inner.host_authorized.insert(session.clone(), Instant::now());
        }
        drop(inner);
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

    fn start_host(&self, session: String, sdp: String, app: &AppHandle) {
        if sdp.is_empty() {
            return;
        }
        {
            let mut inner = self.inner.lock().unwrap();
            if !inner.claim_host(&session) {
                return;
            }
        }
        let screen = match primary_size() {
            Ok(s) => s,
            Err(_) => {
                self.inner.lock().unwrap().active_host = None;
                return;
            }
        };
        let injector = match EnigoInjector::new(screen) {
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
        std::thread::spawn(move || {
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
                let (host, answer) = match HostSession::accept(&sdp, &ips, &ice_cfg, on_cand).await {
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
                let _ = out_tx.send(ClientMessage::Signal {
                    session: session.clone(),
                    payload: SignalPayload::Answer { sdp: answer },
                });
                let _ = app2.emit("host://active", SessionPayload { session: session.clone() });
                // 视频线程：捕获器/编码器线程内创建（!Send 独占），BWE/关键帧经共享原子。
                let (video_tx, video_rx) = mpsc::channel(4); // bounded 满丢帧
                let bitrate = Arc::new(std::sync::atomic::AtomicU32::new(2_000_000));
                let keyframe = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let quality = Arc::new(std::sync::atomic::AtomicU32::new(1));
                let v_quality = quality.clone();
                let v_stop = stop.clone(); let v_bit = bitrate.clone(); let v_key = keyframe.clone();
                std::thread::spawn(move || {
                    use rd_core::capture::Capture;
                    #[cfg(windows)]
                    let target = (1920u32, 1080u32);
                    // 捕获：DXGI 优先 xcap 兜底，Box<dyn Capture> 擦除类型，缩放 1080p
                    let capture: Box<dyn Capture> = {
                        #[cfg(windows)]
                        {
                            match rd_core::capture::DxgiCapture::primary() {
                                Ok(c) => Box::new(c),
                                Err(_) => match rd_core::capture::XcapCapture::primary() {
                                    Ok(c) => Box::new(c),
                                    Err(_) => return,
                                },
                            }
                        }
                        #[cfg(not(windows))]
                        {
                            match rd_core::capture::XcapCapture::primary() {
                                Ok(c) => Box::new(c),
                                Err(_) => return,
                            }
                        }
                    };
                    let capture = rd_core::capture::QualityCapture::new(capture, v_quality.clone());
                    // 编码器：MF 硬编优先（事件循环），openh264 软编兜底（fps 拉接口）
                    #[cfg(windows)]
                    let capture = {
                        let mut capture = capture;
                        if let Ok(enc) = rd_core::hwenc::MfEncoder::new(target.0, target.1, 30, v_bit.load(Ordering::Relaxed)) {
                            capture = rd_core::video::run_mf_video_loop(
                                capture, enc, v_stop.clone(), v_bit.clone(), v_key.clone(), video_tx.clone(), v_quality.clone(),
                            );
                            if v_stop.load(Ordering::Relaxed) {
                                return;
                            }
                            eprintln!("MF video path ended; switching to software encoding");
                        }
                        capture
                    };
                    let enc = match rd_core::encode::OpenH264Encoder::new(v_bit.load(Ordering::Relaxed), 30) {
                        Ok(e) => e, Err(_) => return,
                    };
                    rd_core::video::run_video_loop(capture, enc, v_stop, 30, v_bit, v_key, video_tx, v_quality);
                });
                // 音频线程：环回捕获 → opus 编码 → 送 run loop 转发。
                let (audio_tx, audio_rx) = mpsc::unbounded_channel();
                let audio_fb = rd_core::audio::FrameBuffer::default();
                let audio_stop = stop.clone();
                std::thread::spawn(move || {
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
                        let frame = audio_fb.take_frame();
                        if let Ok(packet) = enc.encode(&frame) {
                            if audio_tx.send(packet).is_err() {
                                break;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                });
                if let Err(e) = host.run(injector, stop.clone(), bitrate, keyframe, quality, (500_000, 4_000_000), cand_rx, audio_rx, video_rx).await {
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
                inner.code = gen_code();
                let _ = app2.emit("host://code", CodePayload { code: inner.code.clone() });
                let _ = app2.emit("host://ended", SessionPayload { session });
            });
        });
    }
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
            HostPending { nonce: nonce.clone(), created: Instant::now() },
        );
        assert!(!manager.inner.lock().unwrap().claim_host("session"));
        manager.handle_auth("session".into(), auth_response(&manager.code(), &nonce));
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
            HostPending { nonce: gen_nonce(), created: Instant::now() },
        );
        manager.handle_auth("session".into(), "wrong".into());
        assert!(!manager.inner.lock().unwrap().claim_host("session"));
    }
}
