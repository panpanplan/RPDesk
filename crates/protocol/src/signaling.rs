use hmac::{Hmac, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::Sha256;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AccountAction {
    Register { username: String, password: String },
    Login { username: String, password: String },
    Logout,
    List,
    LinkCurrent { name: String },
    Rename { id: String, name: String },
    Remove { id: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccountDevice {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AccountData {
    Profile { username: String },
    Devices { devices: Vec<AccountDevice> },
    Done,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SignalPayload {
    Offer { sdp: String },
    Answer { sdp: String },
    Candidate { candidate: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Account { request_id: String, action: AccountAction },
    Register { id: Option<String>, secret_hash: Option<String> },
    Request { target: String },
    Auth { session: String, response: String },
    Signal { session: String, payload: SignalPayload },
    /// 通用转发：把一条 ServerMessage 发给会话对端（被控发 Challenge/AuthResult 用）。
    Relay { session: String, message: Box<ServerMessage> },
    CloseSession { session: String },
    Heartbeat,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    AccountReply { request_id: String, result: Result<AccountData, String> },
    Registered { id: String },
    Requested { session: String },
    IncomingRequest { session: String, from: String },
    Challenge { session: String, nonce: String },
    Auth { session: String, response: String },
    AuthResult { session: String, ok: bool, reason: Option<String> },
    Signal { session: String, payload: SignalPayload },
    SessionClosed { session: String },
    Error { code: String, message: String },
    HeartbeatAck,
}

/// 挑战-响应中的角色标签：提交响应的一方固定为主控（viewer）。
pub const AUTH_ROLE_VIEWER: &str = "viewer";

/// 挑战-响应（过渡方案）：HMAC-SHA256(secret, nonce ‖ NUL ‖ session ‖ NUL ‖ role) 的十六进制。
/// 相比早期 SHA256(code + nonce) 的明文拼接：
/// - secret 作为 HMAC 密钥，且 session 与 role 参与绑定，截获单个 (nonce, response) 对
///   无法跨会话/跨角色重放；
/// - 配合 gen_code 加长的随机验证码，显著抬高服务器侧离线枚举成本。
/// 注意：这仍是过渡方案——同时可见 nonce 与 response 的攻击者可对弱 secret 离线穷举，
/// 彻底修复需要 PAKE（SPAKE2/OPAQUE）。
pub fn auth_response(secret: &str, nonce: &str, session: &str, role: &str) -> String {
    let mut mac = <Hmac<Sha256>>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(nonce.as_bytes());
    mac.update(&[0u8]);
    mac.update(session.as_bytes());
    mac.update(&[0u8]);
    mac.update(role.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// 8 位无歧义字符验证码（去掉 0/O/1/I）：32^8 ≈ 2^40，
/// 配合 HMAC 挑战-响应抬高离线枚举成本。
pub fn gen_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    (0..8)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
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
            ClientMessage::Relay { session: "s".into(), message: Box::new(ServerMessage::Challenge { session: "s".into(), nonce: "n".into() }) },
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
    fn auth_response_is_deterministic_and_context_bound() {
        let r = auth_response("secret", "nonce", "session-1", AUTH_ROLE_VIEWER);
        assert_eq!(r.len(), 64);
        assert_eq!(r, auth_response("secret", "nonce", "session-1", AUTH_ROLE_VIEWER));
        // 绑定 session / role / secret / nonce：任一变化都必须得出不同响应。
        assert_ne!(r, auth_response("secret", "nonce", "session-2", AUTH_ROLE_VIEWER));
        assert_ne!(r, auth_response("secret", "nonce", "session-1", "host"));
        assert_ne!(r, auth_response("secret2", "nonce", "session-1", AUTH_ROLE_VIEWER));
        assert_ne!(r, auth_response("secret", "nonce2", "session-1", AUTH_ROLE_VIEWER));
    }

    #[test]
    fn gen_code_is_eight_unambiguous_chars() {
        for _ in 0..50 {
            let c = gen_code();
            assert_eq!(c.len(), 8);
            assert!(c.chars().all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit()));
            // 无歧义字符集：不含 0/O/1/I。
            assert!(!c.contains('0') && !c.contains('O') && !c.contains('1') && !c.contains('I'));
        }
    }
}
