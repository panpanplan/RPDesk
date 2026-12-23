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
    viewer_code: HashMap<String, String>,
    pending_target_code: Option<String>,
    auth_fails: u32,
    auth_window: Instant,
}

pub struct Manager {
    inner: Mutex<Inner>,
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
            inner: Mutex::new(Inner {
                my_id: None,
                code: gen_code(),
                state: "offline".into(),
                ice_cfg: ice_cfg_from_env(),
                host_pending: HashMap::new(),
                viewer_code: HashMap::new(),
                pending_target_code: None,
                auth_fails: 0,
                auth_window: Instant::now(),
            }),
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

    pub fn refresh_code(&self, app: &AppHandle) -> String {
        let code = gen_code();
        self.inner.lock().unwrap().code = code.clone();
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
        {
            let mut reg = self.host_reg.lock().unwrap();
            if let Some(stop) = reg.stop.remove(session) {
                stop.store(true, Ordering::Relaxed);
            }
            reg.cand_tx.remove(session);
        }
        let mut inner = self.inner.lock().unwrap();
        inner.host_pending.remove(session);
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
                self.inner.lock().unwrap().host_pending.insert(session.clone(), HostPending { nonce: nonce.clone() });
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
            Some(p) => auth_response(&inner.code, &p.nonce) == response,
            None => false,
        };
        if !ok {
            inner.auth_fails += 1;
        }
        let locked = inner.auth_fails >= 5;
        drop(inner);
        let ok = ok && !locked;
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
        let screen = match primary_size() {
            Ok(s) => s,
            Err(_) => return,
        };
        let injector = match EnigoInjector::new(screen) {
            Ok(i) => Arc::new(Mutex::new(i)),
            Err(_) => return,
        };
        let ips = lan_ips();
        let ice_cfg = self.inner.lock().unwrap().ice_cfg.clone();
        let out_tx = self.out_tx.clone();
        let host_reg = self.host_reg.clone();
        let app2 = app.clone();
        // 专用 std 线程 + current-thread runtime：XcapCapture(Monitor) 非 Send，
        // 不能放要求 Send 的 async spawn；block_on 在当前线程驱动 async run 无 Send 约束。
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let (cand_tx, cand_rx) = mpsc::unbounded_channel();
                let stop = Arc::new(AtomicBool::new(false));
                {
                    let mut reg = host_reg.lock().unwrap();
                    reg.cand_tx.insert(session.clone(), cand_tx);
                    reg.stop.insert(session.clone(), stop.clone());
                }
                let sess = session.clone();
                let tx = out_tx.clone();
                let on_cand = move |c: String| {
                    let _ = tx.send(ClientMessage::Signal {
                        session: sess.clone(),
                        payload: SignalPayload::Candidate { candidate: c },
                    });
                };
                let (host, answer) = match HostSession::accept(&sdp, &ips, &ice_cfg, on_cand).await {
                    Ok(x) => x,
                    Err(e) => {
                        eprintln!("host accept failed: {e}");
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
                let v_stop = stop.clone(); let v_bit = bitrate.clone(); let v_key = keyframe.clone();
                std::thread::spawn(move || {
                    use rd_core::capture::Capture;
                    let target = (1920u32, 1080u32);
                    // 捕获：DXGI 优先 xcap 兜底，Box<dyn Capture> 擦除类型，缩放 1080p
                    let capture: Box<dyn Capture> = {
                        #[cfg(windows)]
                        {
                            match rd_core::capture::DxgiCapture::primary() {
                                Ok(c) => Box::new(rd_core::capture::ScaledCapture::new(c, target)),
                                Err(_) => match rd_core::capture::XcapCapture::primary() {
                                    Ok(c) => Box::new(rd_core::capture::ScaledCapture::new(c, target)),
                                    Err(_) => return,
                                },
                            }
                        }
                        #[cfg(not(windows))]
                        {
                            match rd_core::capture::XcapCapture::primary() {
                                Ok(c) => Box::new(rd_core::capture::ScaledCapture::new(c, target)),
                                Err(_) => return,
                            }
                        }
                    };
                    // 编码器：MF 硬编优先（事件循环），openh264 软编兜底（fps 拉接口）
                    #[cfg(windows)]
                    if let Ok(enc) = rd_core::hwenc::MfEncoder::new(target.0, target.1, 30, v_bit.load(Ordering::Relaxed)) {
                        rd_core::video::run_mf_video_loop(capture, enc, v_stop, v_bit, v_key, video_tx);
                        return;
                    }
                    let enc = match rd_core::encode::OpenH264Encoder::new(v_bit.load(Ordering::Relaxed), 30) {
                        Ok(e) => e, Err(_) => return,
                    };
                    rd_core::video::run_video_loop(capture, enc, v_stop, 30, v_bit, v_key, video_tx);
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
                if let Err(e) = host.run(injector, stop, bitrate, keyframe, (500_000, 4_000_000), cand_rx, audio_rx, video_rx).await {
                    eprintln!("host run ended: {e}");
                }
                let mut reg = host_reg.lock().unwrap();
                reg.stop.remove(&session);
                reg.cand_tx.remove(&session);
            });
        });
    }
}