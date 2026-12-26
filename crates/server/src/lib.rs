pub mod db;
pub mod hub;

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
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
    headers: HeaderMap,
) -> impl IntoResponse {
    static TRUSTED_PROXY: OnceLock<Option<IpAddr>> = OnceLock::new();
    let trusted = TRUSTED_PROXY.get_or_init(|| {
        std::env::var("RD_TRUSTED_PROXY").ok().and_then(|s| s.parse().ok())
    });
    let ip = if Some(addr.ip()) == *trusted {
        headers.get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<IpAddr>().ok())
            .unwrap_or(addr.ip())
    } else {
        addr.ip()
    };
    ws.on_upgrade(move |socket| handle_socket(socket, state, ip))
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

async fn handle_socket(socket: WebSocket, state: Arc<AppState>, ip: IpAddr) {
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<ServerMessage>();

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
                if my_id.is_some() || secret_hash.as_deref().unwrap_or_default().is_empty() {
                    let _ = tx.send(err_msg(HubError::BadSecret));
                    continue;
                }
                let hash = secret_hash.unwrap_or_default();
                match hub.register(id, &hash, tx.clone()) {
                    Ok(id) => { my_id = Some(id.clone()); let _ = tx.send(ServerMessage::Registered { id }); }
                    Err(e) => { let _ = tx.send(err_msg(e)); }
                }
            }
            ClientMessage::Request { target } => {
                let Some(from) = &my_id else { let _ = tx.send(err_msg(HubError::UnknownDevice)); continue; };
                match hub.request(from, &target, ip) {
                    Ok((session, host_tx)) => {
                        let _ = host_tx.send(ServerMessage::IncomingRequest { session: session.clone(), from: from.clone() });
                        let _ = tx.send(ServerMessage::Requested { session });
                    }
                    Err(e) => { let _ = tx.send(err_msg(e)); }
                }
            }
            ClientMessage::Auth { session, response } => {
                let Some(from) = &my_id else { continue; };
                let msg = ServerMessage::Auth { session: session.clone(), response };
                let _ = hub.relay(&session, from, msg);
            }
            ClientMessage::Signal { session, payload } => {
                let Some(from) = &my_id else { continue; };
                let msg = ServerMessage::Signal { session: session.clone(), payload };
                let _ = hub.relay(&session, from, msg);
            }
            ClientMessage::Relay { session, message } => {
                let Some(from) = &my_id else { continue; };
                let failed = matches!(&*message, ServerMessage::AuthResult { ok: false, .. });
                if hub.relay(&session, from, *message).is_ok() && failed {
                    hub.close_session(&session);
                }
            }
            ClientMessage::CloseSession { session } => {
                if let Some(from) = &my_id {
                    let _ = hub.end_session(&session, from);
                }
            }
            ClientMessage::Heartbeat => { let _ = tx.send(ServerMessage::HeartbeatAck); }
        }
    }

    if let Some(id) = my_id {
        state.hub.unregister(&id, &tx);
    }
    write_task.abort();
}

/// 绑定并运行服务。
pub async fn serve(listener: tokio::net::TcpListener, db_path: &str) -> std::io::Result<()> {
    let db = db::DevicesDb::open(db_path).expect("open db");
    let state = Arc::new(AppState { hub: Arc::new(Hub::new(db)) });
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, app).await
}
