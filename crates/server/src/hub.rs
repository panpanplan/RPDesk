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
    #[error("db: {0}")]
    Db(#[from] crate::db::DbError),
}

struct Session {
    host: String,
    viewer: String,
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

    pub fn unregister(&self, id: &str) {
        self.online.lock().unwrap().remove(id);
    }

    /// 主控请求连接目标。返回 (session_id, 被控端 tx)。
    pub fn request(&self, from: &str, target: &str, ip: IpAddr) -> Result<(String, Tx), HubError> {
        if !self.rate.lock().unwrap().allow(ip) {
            return Err(HubError::RateLimited);
        }
        let online = self.online.lock().unwrap();
        let host_tx = online.get(target).ok_or(HubError::TargetOffline)?.clone();
        let session = rd_protocol::signaling::gen_nonce();
        self.sessions.lock().unwrap().insert(
            session.clone(),
            Session { host: target.to_string(), viewer: from.to_string() },
        );
        Ok((session, host_tx))
    }

    /// 把消息转发给会话的另一方。
    pub fn relay(&self, session: &str, from: &str, msg: ServerMessage) -> Result<(), HubError> {
        let sessions = self.sessions.lock().unwrap();
        let s = sessions.get(session).ok_or(HubError::UnknownSession)?;
        let other = if from == s.host {
            &s.viewer
        } else if from == s.viewer {
            &s.host
        } else {
            return Err(HubError::NotMember);
        };
        let online = self.online.lock().unwrap();
        let tx = online.get(other).ok_or(HubError::TargetOffline)?;
        let _ = tx.send(msg);
        Ok(())
    }

    pub fn close_session(&self, session: &str) {
        self.sessions.lock().unwrap().remove(session);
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
}