use std::io;
use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpStream, UdpSocket};
use turn::client::{Client, ClientConfig};
use webrtc_util::conn::Conn;

#[derive(Debug, thiserror::Error)]
pub enum TurnError {
    #[error("turn: {0}")]
    Turn(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// 到 TURN 服务器的控制/中继传输协议。
/// - Udp（默认）：标准 UDP TURN，延迟最低；
/// - Tcp：RFC 5766 over TCP，严格企业网/校园网封锁出站 UDP 时的兜底，
///   可配合 coturn 443 端口伪装成 HTTPS 流量。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TurnTransport {
    #[default]
    Udp,
    Tcp,
}

impl TurnTransport {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "tcp" | "turn/tcp" => Self::Tcp,
            _ => Self::Udp,
        }
    }

    pub fn from_env() -> Self {
        std::env::var("RD_TURN_TRANSPORT")
            .map(|v| Self::parse(&v))
            .unwrap_or_default()
    }
}

#[derive(Clone)]
pub struct TurnConfig {
    pub turn_server: String,
    pub stun_server: String,
    pub username: String,
    pub password: String,
    pub realm: String,
    pub transport: TurnTransport,
}

pub struct TurnClient {
    client: Client,
    relay: Arc<dyn Conn + Send + Sync>,
    relay_addr: SocketAddr,
}

impl TurnClient {
    pub async fn connect(cfg: TurnConfig) -> Result<Self, TurnError> {
        let conn: Arc<dyn Conn + Send + Sync> = match cfg.transport {
            TurnTransport::Udp => {
                let sock = UdpSocket::bind("0.0.0.0:0").await?;
                Arc::new(sock)
            }
            TurnTransport::Tcp => {
                // turn_server 形如 turn.example.com:443；TCP 连接同时承载
                // TURN 控制事务、Send indication 与 ChannelData（同一条 5 元组）。
                let stream = TcpStream::connect(cfg.turn_server.as_str()).await?;
                stream.set_nodelay(true)?;
                let local = stream.local_addr()?;
                let peer = stream.peer_addr()?;
                Arc::new(TcpFramedConn::new(stream, local, peer))
            }
        };
        let config = ClientConfig {
            stun_serv_addr: cfg.stun_server,
            turn_serv_addr: cfg.turn_server,
            username: cfg.username,
            password: cfg.password,
            realm: cfg.realm,
            software: "rd-ice".to_string(),
            rto_in_ms: 200,
            conn,
            vnet: None,
        };
        let client = Client::new(config).await.map_err(|e| TurnError::Turn(e.to_string()))?;
        // listen() starts the receive loop. Start it before allocate() locks
        // the client while waiting for the transaction response.
        client.listen().await.map_err(|e| TurnError::Turn(e.to_string()))?;
        let relay_conn = client.allocate().await.map_err(|e| TurnError::Turn(e.to_string()))?;
        let relay: Arc<dyn Conn + Send + Sync> = Arc::new(relay_conn);
        let relay_addr = relay.local_addr().map_err(|e| TurnError::Turn(e.to_string()))?;
        Ok(Self { client, relay, relay_addr })
    }

    pub fn relay_addr(&self) -> SocketAddr {
        self.relay_addr
    }

    pub async fn send_to(&self, data: &[u8], target: SocketAddr) -> Result<usize, TurnError> {
        self.relay.send_to(data, target).await.map_err(|e| TurnError::Turn(e.to_string()))
    }

    pub async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddr), TurnError> {
        self.relay.recv_from(buf).await.map_err(|e| TurnError::Turn(e.to_string()))
    }

    pub async fn close(&self) {
        let _ = self.client.close().await;
    }
}

/// TCP 上的 TURN/STUN 分帧连接，把字节流适配成 `Conn` 的数据报语义。
///
/// 两类消息都在头部偏移 2..4 给出**不含头部**的 body 长度：
/// - STUN 消息（type < 0x4000）：20 字节头 + body；
/// - ChannelData（0x4000..=0x7FFF）：4 字节头 + body。
///
/// 接收侧在累积缓冲中切出完整帧，每次 `recv_from` 恰好返回一帧，
/// 与 UDP socket 的行为一致，turn crate 的事务/解复用逻辑无需感知传输差异。
struct TcpFramedConn {
    local: SocketAddr,
    peer: SocketAddr,
    read: tokio::sync::Mutex<ReadHalf>,
    write: tokio::sync::Mutex<OwnedWriteHalf>,
}

struct ReadHalf {
    inner: OwnedReadHalf,
    buf: Vec<u8>,
}

impl TcpFramedConn {
    fn new(stream: TcpStream, local: SocketAddr, peer: SocketAddr) -> Self {
        let (read, write) = stream.into_split();
        Self {
            local,
            peer,
            read: tokio::sync::Mutex::new(ReadHalf { inner: read, buf: Vec::new() }),
            write: tokio::sync::Mutex::new(write),
        }
    }

    /// 返回缓冲中第一帧的总长度（含头）；数据不足无法解析长度时返回 None。
    fn first_frame_total_len(buf: &[u8]) -> Option<usize> {
        if buf.len() < 4 {
            return None;
        }
        let typ = u16::from_be_bytes([buf[0], buf[1]]);
        let body_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
        let header_len = if typ < 0x4000 { 20 } else { 4 };
        Some(header_len + body_len)
    }
}

#[async_trait]
impl Conn for TcpFramedConn {
    async fn connect(&self, _addr: SocketAddr) -> webrtc_util::Result<()> {
        // TCP 连接在构造时已经建立。
        Ok(())
    }

    async fn recv(&self, buf: &mut [u8]) -> webrtc_util::Result<usize> {
        let (n, _) = self.recv_from(buf).await?;
        Ok(n)
    }

    async fn recv_from(&self, buf: &mut [u8]) -> webrtc_util::Result<(usize, SocketAddr)> {
        let mut state = self.read.lock().await;
        loop {
            if let Some(total) = Self::first_frame_total_len(&state.buf) {
                if state.buf.len() >= total {
                    if total > buf.len() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "turn tcp frame exceeds receive buffer",
                        )
                        .into());
                    }
                    buf[..total].copy_from_slice(&state.buf[..total]);
                    state.buf.drain(..total);
                    return Ok((total, self.peer));
                }
            }
            // 分开借用，避免 read_buf 的接收缓冲与 reader 自身可变借用冲突。
            let ReadHalf { inner, buf: acc } = &mut *state;
            let n = inner.read_buf(acc).await?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "turn tcp connection closed by server",
                )
                .into());
            }
        }
    }

    async fn send(&self, buf: &[u8]) -> webrtc_util::Result<usize> {
        let mut write = self.write.lock().await;
        write.write_all(buf).await?;
        Ok(buf.len())
    }

    async fn send_to(
        &self,
        buf: &[u8],
        _target: SocketAddr,
    ) -> webrtc_util::Result<usize> {
        // TCP 上所有消息都发往唯一的 TURN 服务器，忽略数据报目标地址。
        self.send(buf).await
    }

    fn local_addr(&self) -> webrtc_util::Result<SocketAddr> {
        Ok(self.local)
    }

    fn remote_addr(&self) -> Option<SocketAddr> {
        Some(self.peer)
    }

    async fn close(&self) -> webrtc_util::Result<()> {
        let mut write = self.write.lock().await;
        write.shutdown().await?;
        Ok(())
    }

    fn as_any(&self) -> &(dyn std::any::Any + Send + Sync) {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_parsing() {
        assert_eq!(TurnTransport::parse("udp"), TurnTransport::Udp);
        assert_eq!(TurnTransport::parse("TCP"), TurnTransport::Tcp);
        assert_eq!(TurnTransport::parse(" turn/tcp "), TurnTransport::Tcp);
        assert_eq!(TurnTransport::parse("tls"), TurnTransport::Udp);
    }

    #[test]
    fn frame_length_distinguishes_stun_and_channel_data() {
        // STUN Binding Request：type 0x0001，body 长度 0 → 20 字节整帧。
        let stun = [0x00u8, 0x01, 0x00, 0x00];
        assert_eq!(TcpFramedConn::first_frame_total_len(&stun), Some(20));
        // ChannelData：0x4000，body 长度 9 → 4 + 9。
        let ch = [0x40u8, 0x00, 0x00, 0x09];
        assert_eq!(TcpFramedConn::first_frame_total_len(&ch), Some(13));
        // 不足 4 字节无法解析。
        assert_eq!(TcpFramedConn::first_frame_total_len(&[0x00, 0x01]), None);
    }
}
