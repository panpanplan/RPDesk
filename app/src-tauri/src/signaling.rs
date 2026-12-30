use std::path::{Path, PathBuf};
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

#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    pub id: Option<String>,
    /// 兼容旧 identity.json 的反序列化；迁移后不会再从文件写入 secret。
    #[serde(default, skip_serializing)]
    pub secret: Option<String>,
}

impl Identity {
    pub fn secret_hash(&self, secret: &str) -> String {
        hex::encode(Sha256::digest(secret.as_bytes()))
    }
}

fn identity_dir(app: &AppHandle) -> PathBuf {
    // RD_DATA_DIR 覆盖：便于同机多开测试不同设备身份，同时作为凭据库隔离键。
    let dir = match std::env::var("RD_DATA_DIR") {
        Ok(d) => PathBuf::from(d),
        Err(_) => app.path().app_data_dir().expect("app data dir"),
    };
    std::fs::create_dir_all(&dir).ok();
    dir
}

fn identity_path(app: &AppHandle) -> PathBuf {
    identity_dir(app).join("identity.json")
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
fn credential_entry(app: &AppHandle) -> Result<keyring::Entry, String> {
    // 数据目录的哈希隔离不同身份（包括 RD_DATA_DIR 多开），避免同机实例串号。
    let account = hex::encode(Sha256::digest(
        identity_dir(app).to_string_lossy().as_bytes(),
    ));
    keyring::Entry::new("com.remotedesktop.dev.identity", &account)
        .map_err(|_| "无法访问系统凭据库".into())
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
fn load_secret(app: &AppHandle) -> Result<Option<String>, String> {
    match credential_entry(app)?.get_password() {
        Ok(secret) if uuid::Uuid::parse_str(&secret).is_ok() => Ok(Some(secret)),
        Ok(_) => Err("系统凭据库中的设备密钥格式无效".into()),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(_) => Err("无法读取系统凭据库".into()),
    }
}

/// Android 临时方案：设备密钥存于应用私有目录（沙盒隔离）+ 0600 权限，
/// 并在 AndroidManifest 中关闭备份/数据提取。后续接入 Android Keystore 加密（见阶段 5 计划 D4）。
#[cfg(target_os = "android")]
fn secret_path(app: &AppHandle) -> std::path::PathBuf {
    identity_dir(app).join("device-secret")
}

#[cfg(target_os = "android")]
fn load_secret(app: &AppHandle) -> Result<Option<String>, String> {
    match std::fs::read_to_string(secret_path(app)) {
        Ok(secret) if uuid::Uuid::parse_str(secret.trim()).is_ok() => Ok(Some(secret.trim().to_owned())),
        Ok(_) => Err("设备密钥格式无效".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("无法读取设备密钥".into()),
    }
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux", target_os = "android")))]
fn load_secret(_: &AppHandle) -> Result<Option<String>, String> {
    Err("当前平台不支持系统凭据库".into())
}

#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
fn save_secret(app: &AppHandle, secret: &str) -> Result<(), String> {
    if uuid::Uuid::parse_str(secret).is_err() {
        return Err("设备密钥格式无效".into());
    }
    credential_entry(app)?
        .set_password(secret)
        .map_err(|_| "无法保存系统凭据".into())
}

#[cfg(target_os = "android")]
fn save_secret(app: &AppHandle, secret: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if uuid::Uuid::parse_str(secret).is_err() {
        return Err("设备密钥格式无效".into());
    }
    let path = secret_path(app);
    std::fs::create_dir_all(path.parent().ok_or("无效的数据目录")?)
        .map_err(|_| "无法创建数据目录".to_string())?;
    let mut file = std::fs::OpenOptions::new()
        .write(true).create(true).truncate(true).mode(0o600)
        .open(path)
        .map_err(|_| "无法保存设备密钥".to_string())?;
    file.write_all(secret.as_bytes()).map_err(|_| "无法保存设备密钥".to_string())?;
    file.sync_all().map_err(|_| "无法保存设备密钥".to_string())
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux", target_os = "android")))]
fn save_secret(_: &AppHandle, _: &str) -> Result<(), String> {
    Err("当前平台不支持系统凭据库".into())
}

/// identity.json 只存设备 ID；设备 secret 仅存系统凭据库。
fn write_identity_id(path: &Path, id: Option<&str>) -> Result<(), String> {
    let record = Identity {
        id: id.map(str::to_owned),
        secret: None,
    };
    std::fs::write(path, serde_json::to_string(&record).unwrap())
        .map_err(|_| "无法保存设备身份".into())
}

pub fn load_or_create_identity(app: &AppHandle) -> Result<(Identity, String), String> {
    let path = identity_path(app);
    let legacy: Option<Identity> = match std::fs::read_to_string(&path) {
        Ok(text) => Some(
            serde_json::from_str(&text)
                .map_err(|_| "设备身份文件损坏，请备份后删除 identity.json".to_string())?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err("无法读取设备身份文件".into()),
    };
    let (id, secret) = if let Some(old) = legacy {
        let secret = match old.secret.as_deref() {
            Some(secret) if uuid::Uuid::parse_str(secret).is_ok() => secret.to_owned(),
            Some(_) => return Err("旧设备身份文件中的密钥格式无效".into()),
            None => load_secret(app)?.ok_or_else(|| "系统凭据库中没有设备密钥".to_string())?,
        };
        // 必须先成功写入凭据库，再覆盖明文文件；任一步失败都保留旧文件可恢复。
        save_secret(app, &secret)?;
        write_identity_id(&path, old.id.as_deref())?;
        (old, secret)
    } else {
        let secret = match load_secret(app)? {
            Some(secret) => secret,
            None => {
                let secret = uuid::Uuid::new_v4().to_string();
                save_secret(app, &secret)?;
                secret
            }
        };
        let id = Identity {
            id: None,
            secret: None,
        };
        write_identity_id(&path, None)?;
        (id, secret)
    };
    Ok((id, secret))
}

pub fn save_identity(app: &AppHandle, identity: &Identity) -> Result<(), String> {
    write_identity_id(&identity_path(app), identity.id.as_deref())
}

/// 信令连接主循环：连接→注册→读消息交给 Manager / 写队列发出。断线指数退避重连。
pub async fn run(
    app: AppHandle,
    manager: Arc<Manager>,
    url: String,
    mut out_rx: mpsc::UnboundedReceiver<ClientMessage>,
) {
    let secure = url
        .parse::<tokio_tungstenite::tungstenite::http::Uri>()
        .ok()
        .is_some_and(|uri| {
            uri.scheme_str() == Some("wss")
                || (uri.scheme_str() == Some("ws")
                    && uri.host().is_some_and(|host| {
                        matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
                    }))
        });
    manager.set_account_transport(secure);
    let mut backoff = Duration::from_secs(1);
    loop {
        manager.set_state(&app, "connecting");
        match tokio_tungstenite::connect_async(&url).await {
            Ok((ws, _)) => {
                backoff = Duration::from_secs(1);
                let (mut sink, mut stream) = ws.split();
                let (mut identity, secret) = match load_or_create_identity(&app) {
                    Ok(identity) => identity,
                    Err(error) => {
                        eprintln!("设备身份加载失败: {error}");
                        manager.set_state(&app, "offline");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_secs(15));
                        continue;
                    }
                };
                let reg = ClientMessage::Register {
                    id: identity.id.clone(),
                    secret_hash: Some(identity.secret_hash(&secret)),
                };
                if sink
                    .send(Message::Text(serde_json::to_string(&reg).unwrap().into()))
                    .await
                    .is_err()
                {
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
                                                if let Err(error) = save_identity(&app, &identity) {
                                                    eprintln!("保存设备 ID 失败: {error}");
                                                }
                                            }
                                            ServerMessage::Error { code, .. } if code == "auth" && identity.id.is_some() => {
                                                // 服务器不认此身份（如 DB 重置）→ 重置身份重新注册。
                                                identity.id = None;
                                                if let Err(error) = save_identity(&app, &identity) {
                                                    eprintln!("保存设备 ID 失败: {error}");
                                                }
                                                let reg = ClientMessage::Register { id: None, secret_hash: Some(identity.secret_hash(&secret)) };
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
    use super::*;

    #[test]
    fn identity_file_contains_only_id_and_reads_legacy_secret() {
        let dir = std::env::temp_dir().join(format!("rpdesk-identity-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity.json");
        write_identity_id(&path, Some("123456789")).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("secret"));
        let record: Identity = serde_json::from_str(&text).unwrap();
        assert_eq!(record.id.as_deref(), Some("123456789"));
        assert!(record.secret.is_none());

        let secret = uuid::Uuid::new_v4().to_string();
        let legacy = format!(r#"{{"id":"123456789","secret":"{secret}"}}"#);
        let old: Identity = serde_json::from_str(&legacy).unwrap();
        assert_eq!(old.secret.as_deref(), Some(secret.as_str()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
