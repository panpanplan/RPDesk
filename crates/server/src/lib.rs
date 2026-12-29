pub mod db;
pub mod hub;
mod account;

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::sync::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use rd_protocol::signaling::{AccountAction, ClientMessage, ServerMessage};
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
    let secure = connection_secure(addr.ip(), *trusted, &headers);
    ws.on_upgrade(move |socket| handle_socket(socket, state, ip, secure))
}

/// 判断信令连接是否具备传输安全：
/// - 直连对端为本机回环（客户端与服务器同机，无跨网明文段）；
/// - 直连对端是 RD_TRUSTED_PROXY 指定的可信反代，且 `X-Forwarded-Proto: https`
///   （本服务不终结 TLS，远程明文直连一律视为不安全，拒绝其上的凭据传输）。
fn connection_secure(peer: IpAddr, trusted: Option<IpAddr>, headers: &HeaderMap) -> bool {
    if peer.is_loopback() {
        return true;
    }
    if Some(peer) == trusted {
        return headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().eq_ignore_ascii_case("https"))
            .unwrap_or(false);
    }
    false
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

async fn handle_socket(socket: WebSocket, state: Arc<AppState>, ip: IpAddr, secure: bool) {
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
    let mut account_id: Option<i64> = None;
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
            ClientMessage::Account { request_id, action } => {
                // 传输安全门控：明文密码只在安全连接（回环或 WSS）上接受，防止跨网明文嗅探。
                if !secure
                    && matches!(action, AccountAction::Register { .. } | AccountAction::Login { .. })
                {
                    let _ = tx.send(ServerMessage::AccountReply {
                        request_id,
                        result: Err("账号密码只能通过安全连接（wss://）传输".into()),
                    });
                    continue;
                }
                let Some(current) = my_id.clone() else {
                    let _ = tx.send(ServerMessage::AccountReply { request_id, result: Err("设备尚未注册".into()) });
                    continue;
                };
                // Bound password hashing work and limit attempts per source IP.
                static ATTEMPTS: OnceLock<Mutex<HashMap<IpAddr, (u32, Instant)>>> = OnceLock::new();
                static HASH_SLOTS: OnceLock<Arc<tokio::sync::Semaphore>> = OnceLock::new();
                let hashing = matches!(&action, AccountAction::Register { .. } | AccountAction::Login { .. });
                let mut permit = None;
                if hashing {
                    let mut attempts = ATTEMPTS.get_or_init(Default::default).lock().unwrap();
                    let now = Instant::now();
                    attempts.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(60));
                    if attempts.len() >= 10_000 && !attempts.contains_key(&ip) {
                        let _ = tx.send(ServerMessage::AccountReply { request_id, result: Err("服务繁忙，请稍后重试".into()) });
                        continue;
                    }
                    let entry = attempts.entry(ip).or_insert((0, now));
                    entry.0 = entry.0.saturating_add(1);
                    let allowed = entry.0 <= 10;
                    drop(attempts);
                    if allowed {
                        permit = HASH_SLOTS.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(4)))
                            .clone().try_acquire_owned().ok();
                    }
                    if permit.is_none() {
                        let _ = tx.send(ServerMessage::AccountReply { request_id, result: Err("尝试次数过多，请稍后重试".into()) });
                        continue;
                    }
                }
                let hub = state.hub.clone();
                let previous = account_id;
                let response = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    hub.account_action(previous, &current, action)
                }).await;
                let result = match response {
                    Ok((next, result)) => { account_id = next; result }
                    Err(_) => Err("账号服务暂时不可用".into()),
                };
                let _ = tx.send(ServerMessage::AccountReply { request_id, result });
            }
            ClientMessage::Register { id, secret_hash } => {
                // secret_hash 本身即设备凭据：被截获者可在设备离线时冒充上线，同样只走安全连接。
                if !secure {
                    let _ = tx.send(ServerMessage::Error {
                        code: "insecure".into(),
                        message: "信令连接不安全，设备凭据拒绝传输：请改用 wss:// 或本机回环连接".into(),
                    });
                    continue;
                }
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers(proto: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(proto) = proto {
            headers.insert("x-forwarded-proto", HeaderValue::from_str(proto).unwrap());
        }
        headers
    }

    #[test]
    fn loopback_direct_is_secure() {
        assert!(connection_secure("127.0.0.1".parse().unwrap(), None, &headers(None)));
        assert!(connection_secure("::1".parse().unwrap(), None, &headers(None)));
    }

    #[test]
    fn remote_direct_is_insecure_even_with_forwarded_headers() {
        assert!(!connection_secure("203.0.113.10".parse().unwrap(), None, &headers(None)));
        // 未配置可信代理时，转发头可被任意客户端伪造，不得采信。
        assert!(!connection_secure("203.0.113.10".parse().unwrap(), None, &headers(Some("https"))));
    }

    #[test]
    fn trusted_proxy_follows_forwarded_proto() {
        let proxy: IpAddr = "10.0.0.2".parse().unwrap();
        assert!(connection_secure(proxy, Some(proxy), &headers(Some("https"))));
        assert!(connection_secure(proxy, Some(proxy), &headers(Some("HTTPS"))));
        assert!(!connection_secure(proxy, Some(proxy), &headers(Some("http"))));
        assert!(!connection_secure(proxy, Some(proxy), &headers(None)));
        // 来自其他地址的连接不因配置了可信代理而放行。
        assert!(!connection_secure("10.0.0.3".parse().unwrap(), Some(proxy), &headers(Some("https"))));
    }
}
