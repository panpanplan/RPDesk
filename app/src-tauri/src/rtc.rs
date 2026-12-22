use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rd_core::capture::{primary_size, ScaledCapture, XcapCapture};
use rd_core::encode::OpenH264Encoder;
use rd_core::input::EnigoInjector;
use rd_host::{lan_ips, HostSession};
use rd_protocol::signaling::{
    auth_response, gen_code, gen_nonce, ClientMessage, ServerMessage, SignalPayload,
};
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tokio::sync::mpsc;

struct HostPending {
    nonce: String,
}
struct HostActive {
    stop: Arc<AtomicBool>,
}

struct Inner {
    my_id: Option<String>,
    code: String,
    state: String,
    host_pending: HashMap<String, HostPending>,
    host_active: HashMap<String, HostActive>,
    viewer_code: HashMap<String, String>,
    pending_target_code: Option<String>,
    auth_fails: u32,
    auth_window: Instant,
}

pub struct Manager {
    inner: Mutex<Inner>,
    out_tx: mpsc::UnboundedSender<ClientMessage>,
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

impl Manager {
    pub fn new(out_tx: mpsc::UnboundedSender<ClientMessage>) -> Self {
        Self {
            inner: Mutex::new(Inner {
                my_id: None,
                code: gen_code(),
                state: "offline".into(),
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

    pub fn my_id(&self) -> Option<String> {
        self.inner.lock().unwrap().my_id.clone()
    }
    pub fn code(&self) -> String {
        self.inner.lock().unwrap().code.clone()
    }
    pub fn state(&self) -> String {
        self.inner.lock().unwrap().state.clone()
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
                // 主控侧：用暂存的验证码计算响应并回 Auth。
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
        let (host, answer) = match HostSession::accept(&sdp, &ips) {
            Ok(x) => x,
            Err(_) => return,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        std::thread::spawn(move || {
            let capture = match XcapCapture::primary() {
                Ok(c) => ScaledCapture::new(c, (1280, 720)),
                Err(_) => return,
            };
            let encoder = match OpenH264Encoder::new(2_000_000, 30) {
                Ok(e) => e,
                Err(_) => return,
            };
            let _ = host.run(capture, encoder, injector, stop2, 30);
        });
        self.inner.lock().unwrap().host_active.insert(session.clone(), HostActive { stop });
        self.send(ClientMessage::Signal { session: session.clone(), payload: SignalPayload::Answer { sdp: answer } });
        let _ = app.emit("host://active", SessionPayload { session });
    }
}