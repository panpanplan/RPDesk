use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::UdpSocket;
use turn::client::{Client, ClientConfig};
use webrtc_util::conn::Conn;

#[derive(Debug, thiserror::Error)]
pub enum TurnError {
    #[error("turn: {0}")]
    Turn(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone)]
pub struct TurnConfig {
    pub turn_server: String,
    pub stun_server: String,
    pub username: String,
    pub password: String,
    pub realm: String,
}

pub struct TurnClient {
    client: Client,
    relay: Arc<dyn Conn + Send + Sync>,
    relay_addr: SocketAddr,
}

impl TurnClient {
    pub async fn connect(cfg: TurnConfig) -> Result<Self, TurnError> {
        let sock = UdpSocket::bind("0.0.0.0:0").await?;
        let conn: Arc<dyn Conn + Send + Sync> = Arc::new(sock);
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
