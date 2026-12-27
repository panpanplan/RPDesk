use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
    fn auth_response_is_deterministic_sha256() {
        let r = auth_response("123456", "nonce");
        assert_eq!(r.len(), 64);
        assert_eq!(r, auth_response("123456", "nonce"));
        assert_ne!(r, auth_response("123457", "nonce"));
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
