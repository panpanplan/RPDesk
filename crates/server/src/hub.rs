use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rd_protocol::signaling::ServerMessage;
use tokio::sync::mpsc;

use crate::db::DevicesDb;

pub type Tx = mpsc::UnboundedSender<ServerMessage>;

#[derive(Debug, thiserror::Error)]
pub enum HubError {
    #[error("unknown device")]
    UnknownDevice,
    #[error("bad secret")]
    BadSecret,
    #[error("target offline")]
    TargetOffline,
    #[error("rate limited")]
    RateLimited,
    #[error("unknown session")]
    UnknownSession,
    #[error("not a session member")]
    NotMember,
    #[error("message not allowed in this direction")]
    InvalidMessage,
    #[error("db: {0}")]
    Db(#[from] crate::db::DbError),
}

struct Session {
    host: String,
    viewer: String,
    created: Instant,
    authorized: bool,
}

/// 每 IP 每 60s 最多 10 次 Request。
struct RateLimiter {
    hits: HashMap<IpAddr, (u32, Instant)>,
}

impl RateLimiter {
    fn allow(&mut self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let entry = self.hits.entry(ip).or_insert((0, now));
        if now.duration_since(entry.1) > Duration::from_secs(60) {
            *entry = (0, now);
        }
        entry.0 += 1;
        entry.0 <= 10
    }
}

pub struct Hub {
    db: DevicesDb,
    online: Mutex<HashMap<String, Tx>>,
    sessions: Mutex<HashMap<String, Session>>,
    rate: Mutex<RateLimiter>,
}

impl Hub {
    pub fn new(db: DevicesDb) -> Self {
        Self {
            db,
            online: Mutex::new(HashMap::new()),
            sessions: Mutex::new(HashMap::new()),
            rate: Mutex::new(RateLimiter { hits: HashMap::new() }),
        }
    }

    pub fn account_action(
        &self, session: Option<i64>, current: &str,
        action: rd_protocol::signaling::AccountAction,
    ) -> (Option<i64>, Result<rd_protocol::signaling::AccountData, String>) {
        let online = self.online.lock().unwrap().keys().cloned().collect();
        crate::account::execute(&self.db, session, current, &online, action)
    }

    /// 注册上线。id=None 分配新 ID；Some 则校验 secret。返回设备 ID。
    pub fn register(&self, id: Option<String>, secret_hash: &str, tx: Tx) -> Result<String, HubError> {
        let id = match id {
            None => self.db.allocate(secret_hash)?,
            Some(id) => {
                if !self.db.verify(&id, secret_hash)? {
                    return Err(HubError::BadSecret);
                }
                id
            }
        };
        self.online.lock().unwrap().insert(id.clone(), tx);
        Ok(id)
    }

    pub fn unregister(&self, id: &str, tx: &Tx) {
        let mut online = self.online.lock().unwrap();
        if !online.get(id).is_some_and(|current| current.same_channel(tx)) {
            return;
        }
        online.remove(id);
        drop(online);
        let sessions: Vec<String> = self.sessions.lock().unwrap().iter()
            .filter(|(_, s)| s.host == id || s.viewer == id)
            .map(|(id, _)| id.clone()).collect();
        for session in sessions {
            let _ = self.end_session(&session, id);
        }
    }

    /// 主控请求连接目标。返回 (session_id, 被控端 tx)。
    pub fn request(&self, from: &str, target: &str, ip: IpAddr) -> Result<(String, Tx), HubError> {
        if from == target {
            return Err(HubError::InvalidMessage);
        }
        if !self.rate.lock().unwrap().allow(ip) {
            return Err(HubError::RateLimited);
        }
        let host_tx = self.online.lock().unwrap().get(target).ok_or(HubError::TargetOffline)?.clone();
        let session = rd_protocol::signaling::gen_nonce();
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, s| s.authorized || s.created.elapsed() < Duration::from_secs(60));
        if sessions.len() >= 4096 {
            return Err(HubError::RateLimited);
        }
        sessions.insert(
            session.clone(),
            Session { host: target.to_string(), viewer: from.to_string(), created: Instant::now(), authorized: false },
        );
        Ok((session, host_tx))
    }

    /// 把消息转发给会话的另一方。
    pub fn relay(&self, session: &str, from: &str, msg: ServerMessage) -> Result<(), HubError> {
        let mut sessions = self.sessions.lock().unwrap();
        let s = sessions.get_mut(session).ok_or(HubError::UnknownSession)?;
        if !s.authorized && s.created.elapsed() >= Duration::from_secs(60) {
            return Err(HubError::UnknownSession);
        }
        if from != s.host && from != s.viewer {
            return Err(HubError::NotMember);
        }
        let allowed = match &msg {
            ServerMessage::Challenge { session: id, .. }
            | ServerMessage::AuthResult { session: id, .. } => id == session && from == s.host,
            ServerMessage::Auth { session: id, .. } => id == session && from == s.viewer,
            ServerMessage::Signal { session: id, payload } => {
                use rd_protocol::signaling::SignalPayload;
                s.authorized && id == session && match payload {
                    SignalPayload::Offer { .. } => from == s.viewer,
                    SignalPayload::Answer { .. } => from == s.host,
                    SignalPayload::Candidate { .. } => from == s.viewer || from == s.host,
                }
            }
            _ => false,
        };
        if !allowed {
            return Err(HubError::InvalidMessage);
        }
        if matches!(&msg, ServerMessage::AuthResult { ok: true, .. }) {
            s.authorized = true;
        }
        let other = if from == s.host {
            &s.viewer
        } else if from == s.viewer {
            &s.host
        } else {
            return Err(HubError::NotMember);
        };
        let other = other.clone();
        drop(sessions);
        let online = self.online.lock().unwrap();
        let tx = online.get(&other).ok_or(HubError::TargetOffline)?;
        let _ = tx.send(msg);
        Ok(())
    }

    pub fn close_session(&self, session: &str) {
        self.sessions.lock().unwrap().remove(session);
    }

    pub fn end_session(&self, session: &str, from: &str) -> Result<(), HubError> {
        let mut sessions = self.sessions.lock().unwrap();
        let s = sessions.get(session).ok_or(HubError::UnknownSession)?;
        let other = if from == s.host { s.viewer.clone() }
            else if from == s.viewer { s.host.clone() }
            else { return Err(HubError::NotMember); };
        sessions.remove(session);
        drop(sessions);
        if let Some(tx) = self.online.lock().unwrap().get(&other) {
            let _ = tx.send(ServerMessage::SessionClosed { session: session.into() });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub() -> (Hub, Tx, mpsc::UnboundedReceiver<ServerMessage>, Tx, mpsc::UnboundedReceiver<ServerMessage>) {
        let h = Hub::new(DevicesDb::open_in_memory().unwrap());
        let (htx, hrx) = mpsc::unbounded_channel();
        let (vtx, vrx) = mpsc::unbounded_channel();
        (h, htx, hrx, vtx, vrx)
    }

    #[test]
    fn register_allocates_and_verifies() {
        let (h, htx, _hrx, ..) = hub();
        let id = h.register(None, "hash", htx).unwrap();
        assert_eq!(id.len(), 9);
        let (htx2, _hrx2) = mpsc::unbounded_channel();
        assert!(h.register(Some(id.clone()), "hash", htx2).is_ok());
        let (htx3, _hrx3) = mpsc::unbounded_channel();
        assert!(matches!(h.register(Some(id), "wrong", htx3), Err(HubError::BadSecret)));
    }

    #[test]
    fn request_routes_and_relay_reaches_other_party() {
        let (h, htx, mut hrx, vtx, mut vrx) = hub();
        let host_id = h.register(None, "h", htx).unwrap();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        let (session, host_tx) = h.request(&viewer_id, &host_id, ip).unwrap();
        host_tx.send(ServerMessage::IncomingRequest { session: session.clone(), from: viewer_id.clone() }).unwrap();
        assert!(matches!(hrx.try_recv(), Ok(ServerMessage::IncomingRequest { .. })));
        h.relay(&session, &host_id, ServerMessage::Challenge { session: session.clone(), nonce: "n".into() }).unwrap();
        assert!(matches!(vrx.try_recv(), Ok(ServerMessage::Challenge { .. })));
        h.relay(&session, &viewer_id, ServerMessage::Auth { session: session.clone(), response: "r".into() }).unwrap();
        assert!(matches!(hrx.try_recv(), Ok(ServerMessage::Auth { .. })));
    }

    #[test]
    fn request_offline_target_errors() {
        let (h, _htx, _hrx, vtx, _vrx) = hub();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        assert!(matches!(h.request(&viewer_id, "999999999", ip), Err(HubError::TargetOffline)));
    }

    #[test]
    fn rate_limit_blocks_after_ten() {
        let (h, htx, _hrx, vtx, _vrx) = hub();
        let host_id = h.register(None, "h", htx).unwrap();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "9.9.9.9".parse().unwrap();
        for _ in 0..10 {
            assert!(h.request(&viewer_id, &host_id, ip).is_ok());
        }
        assert!(matches!(h.request(&viewer_id, &host_id, ip), Err(HubError::RateLimited)));
    }

    #[test]
    fn relay_non_member_errors() {
        let (h, htx, _hrx, vtx, _vrx) = hub();
        let host_id = h.register(None, "h", htx).unwrap();
        let viewer_id = h.register(None, "v", vtx).unwrap();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        let (session, _) = h.request(&viewer_id, &host_id, ip).unwrap();
        assert!(matches!(
            h.relay(&session, "stranger", ServerMessage::HeartbeatAck),
            Err(HubError::NotMember)
        ));
    }

    #[test]
    fn relay_rejects_spoofed_messages_and_reversed_sdp() {
        use rd_protocol::signaling::SignalPayload;
        let (h, htx, _hrx, vtx, _vrx) = hub();
        let host = h.register(None, "h", htx).unwrap();
        let viewer = h.register(None, "v", vtx).unwrap();
        let (session, _) = h.request(&viewer, &host, "127.0.0.1".parse().unwrap()).unwrap();
        let spoof = ServerMessage::AuthResult { session: session.clone(), ok: true, reason: None };
        assert!(matches!(h.relay(&session, &viewer, spoof), Err(HubError::InvalidMessage)));
        let offer = ServerMessage::Signal {
            session: session.clone(), payload: SignalPayload::Offer { sdp: "v=0".into() },
        };
        assert!(matches!(h.relay(&session, &host, offer), Err(HubError::InvalidMessage)));
        let wrong_session = ServerMessage::Challenge { session: "other".into(), nonce: "n".into() };
        assert!(matches!(h.relay(&session, &host, wrong_session), Err(HubError::InvalidMessage)));
    }

    #[test]
    fn media_signaling_requires_host_approval() {
        use rd_protocol::signaling::SignalPayload;
        let (h, htx, _hrx, vtx, mut vrx) = hub();
        let host = h.register(None, "h", htx).unwrap();
        let viewer = h.register(None, "v", vtx).unwrap();
        let (session, _) = h.request(&viewer, &host, "127.0.0.1".parse().unwrap()).unwrap();
        let offer = ServerMessage::Signal {
            session: session.clone(), payload: SignalPayload::Offer { sdp: "v=0".into() },
        };
        assert!(matches!(h.relay(&session, &viewer, offer.clone()), Err(HubError::InvalidMessage)));
        h.relay(&session, &host, ServerMessage::AuthResult {
            session: session.clone(), ok: true, reason: None,
        }).unwrap();
        assert!(matches!(vrx.try_recv(), Ok(ServerMessage::AuthResult { ok: true, .. })));
        h.relay(&session, &viewer, offer).unwrap();
    }

    #[test]
    fn ending_session_requires_membership_and_notifies_peer() {
        let (h, htx, mut hrx, vtx, _vrx) = hub();
        let host = h.register(None, "h", htx).unwrap();
        let viewer = h.register(None, "v", vtx).unwrap();
        let (session, _) = h.request(&viewer, &host, "127.0.0.1".parse().unwrap()).unwrap();
        assert!(matches!(h.end_session(&session, "other"), Err(HubError::NotMember)));
        h.end_session(&session, &viewer).unwrap();
        assert!(matches!(hrx.try_recv(), Ok(ServerMessage::SessionClosed { .. })));
        assert!(matches!(h.end_session(&session, &viewer), Err(HubError::UnknownSession)));
    }

    #[test]
    fn old_connection_cannot_unregister_replacement() {
        let (h, old, _hrx, viewer_tx, _vrx) = hub();
        let id = h.register(None, "h", old.clone()).unwrap();
        let (new, _new_rx) = mpsc::unbounded_channel();
        h.register(Some(id.clone()), "h", new).unwrap();
        h.unregister(&id, &old);
        let viewer = h.register(None, "v", viewer_tx).unwrap();
        assert!(h.request(&viewer, &id, "127.0.0.1".parse().unwrap()).is_ok());
    }
}
