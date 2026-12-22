use std::collections::HashSet;
use std::net::SocketAddr;
use tokio::net::UdpSocket;
use crate::turn::TurnClient;

/// 收到的包：数据长度 + 源地址 + 本端目的地址（喂 str0m Input::Receive）。
pub struct Incoming {
    pub n: usize,
    pub source: SocketAddr,
    pub dest: SocketAddr,
}

pub struct IceTransport {
    media: UdpSocket,
    media_addr: SocketAddr,
    turn: Option<TurnClient>,
    peer_relays: HashSet<SocketAddr>,
}

impl IceTransport {
    pub fn new(media: UdpSocket, turn: Option<TurnClient>, media_dest: SocketAddr) -> std::io::Result<Self> {
        Ok(Self { media, media_addr: media_dest, turn, peer_relays: HashSet::new() })
    }

    pub fn media_addr(&self) -> SocketAddr {
        self.media_addr
    }
    pub fn has_turn(&self) -> bool {
        self.turn.is_some()
    }

    pub fn add_peer_relay(&mut self, addr: SocketAddr) {
        self.peer_relays.insert(addr);
    }

    pub fn is_relay_dest(&self, dest: SocketAddr) -> bool {
        self.turn.is_some() && self.peer_relays.contains(&dest)
    }

    /// 发送 str0m Transmit：对端 relay → 经 TURN；否则直连。
    pub async fn send(&self, data: &[u8], dest: SocketAddr) -> std::io::Result<()> {
        if self.is_relay_dest(dest) {
            if let Some(t) = &self.turn {
                let _ = t.send_to(data, dest).await;
                return Ok(());
            }
        }
        self.media.send_to(data, dest).await?;
        Ok(())
    }

    /// 收直连媒体包。
    pub async fn recv_media(&self, buf: &mut [u8]) -> std::io::Result<Incoming> {
        let (n, source) = self.media.recv_from(buf).await?;
        Ok(Incoming { n, source, dest: self.media_addr })
    }

    /// 收 TURN 中继包；无 TURN 时返回 None。host loop 用独立 buf 以 select 驱动两路。
    pub async fn recv_turn(&self, buf: &mut [u8]) -> Option<std::io::Result<Incoming>> {
        let t = self.turn.as_ref()?;
        let r = t.recv_from(buf).await;
        Some(match r {
            Ok((n, source)) => Ok(Incoming { n, source, dest: t.relay_addr() }),
            Err(e) => Err(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())),
        })
    }

    #[cfg(test)]
    pub fn new_without_turn_for_test() -> Self {
        let std_sock = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        std_sock.set_nonblocking(true).unwrap();
        let media = UdpSocket::from_std(std_sock).unwrap();
        let addr = media.local_addr().unwrap();
        Self::new(media, None, addr).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[tokio::test]
    async fn relay_dest_detected() {
        let mut t = IceTransport::new_without_turn_for_test();
        // 无 TURN 时即使加入 peer_relay 也不走中继
        t.add_peer_relay(addr("1.2.3.4:5000"));
        assert!(!t.is_relay_dest(addr("1.2.3.4:5000")));
    }

    #[tokio::test]
    async fn no_turn_means_never_relay() {
        let t = IceTransport::new_without_turn_for_test();
        assert!(!t.is_relay_dest(addr("1.2.3.4:5000")));
        assert!(!t.has_turn());
    }
}