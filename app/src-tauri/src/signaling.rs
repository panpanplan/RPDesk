use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use rd_protocol::signaling::{ClientMessage, ServerMessage};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager as _};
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
    // RD_DATA_DIR 覆盖：便于同机多开测试不同设备身份。
    let dir = match std::env::var("RD_DATA_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => app.path().app_data_dir().expect("app data dir"),
    };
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

/// 信令连接主循环：连接→注册→读消息交给 Manager / 写队列发出。断线指数退避重连。
pub async fn run(
    app: AppHandle,
    manager: Arc<Manager>,
    url: String,
    mut out_rx: mpsc::UnboundedReceiver<ClientMessage>,
) {
    let secure = url.parse::<tokio_tungstenite::tungstenite::http::Uri>().ok().is_some_and(|uri| {
        uri.scheme_str() == Some("wss") || (uri.scheme_str() == Some("ws")
            && uri.host().is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")))
    });
    manager.set_account_transport(secure);
    let mut backoff = Duration::from_secs(1);
    loop {
        manager.set_state(&app, "connecting");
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
                loop {
                    tokio::select! {
                        incoming = stream.next() => {
                            match incoming {
                                Some(Ok(Message::Text(t))) => {
                                    if let Ok(sm) = serde_json::from_str::<ServerMessage>(&t) {
                                        match &sm {
                                            ServerMessage::Registered { id } => {
                                                identity.id = Some(id.clone());
                                                save_identity(&app, &identity);
                                            }
                                            ServerMessage::Error { code, .. } if code == "auth" && identity.id.is_some() => {
                                                // 服务器不认此身份（如 DB 重置）→ 重置身份重新注册。
                                                identity.id = None;
                                                save_identity(&app, &identity);
                                                let reg = ClientMessage::Register { id: None, secret_hash: Some(identity.secret_hash()) };
                                                let _ = sink.send(Message::Text(serde_json::to_string(&reg).unwrap().into())).await;
                                            }
                                            _ => {}
                                        }
                                        manager.on_message(sm, &app);
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None => break,
                                Some(Err(error)) => {
                                    eprintln!("信令 WebSocket 读取失败: {error}");
                                    break;
                                }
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
            Err(error) => {
                eprintln!("信令连接失败，将重试: {error}");
            }
        }
        manager.signaling_lost();
        while out_rx.try_recv().is_ok() {}
        manager.set_state(&app, "offline");
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(15));
    }
}

#[cfg(test)]
mod tests {
    /// Set RD_TEST_WSS_URL to a reachable WSS signaling endpoint.
    #[tokio::test]
    #[ignore = "requires a live WSS signaling endpoint"]
    async fn live_wss_handshake() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let url = std::env::var("RD_TEST_WSS_URL").expect("set RD_TEST_WSS_URL");
        assert!(url.starts_with("wss://"));
        let (mut socket, response) = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            tokio_tungstenite::connect_async(url),
        )
        .await
        .expect("WSS handshake timed out")
        .expect("WSS handshake failed");
        assert_eq!(response.status().as_u16(), 101);
        let _ = socket.close(None).await;
    }
}
