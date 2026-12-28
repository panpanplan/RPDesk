use std::time::Duration;

use rd_ice::{stun::srflx, turn::{TurnClient, TurnConfig, TurnTransport}};
use tokio::net::UdpSocket;

#[tokio::test]
#[ignore = "requires a public TURN server and a reachable UDP mapping"]
async fn relay_round_trip() {
    let server = std::env::var("RD_TURN_SERVER").expect("RD_TURN_SERVER");
    let cfg = TurnConfig {
        turn_server: server.clone(),
        stun_server: server.clone(),
        username: std::env::var("RD_TURN_USER").expect("RD_TURN_USER"),
        password: std::env::var("RD_TURN_PASS").expect("RD_TURN_PASS"),
        realm: std::env::var("RD_TURN_REALM").expect("RD_TURN_REALM"),
        transport: TurnTransport::from_env(),
    };
    let peer = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let peer_addr = srflx(&peer, server.parse().unwrap()).await.unwrap();
    let client = TurnClient::connect(cfg).await.unwrap();
    let relay_addr = client.relay_addr();
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        // Create permission for the peer's public IP, then open its NAT
        // mapping toward the actual relay address.
        client.send_to(b"permission", peer_addr).await.unwrap();
        peer.send_to(b"relay probe", relay_addr).await.unwrap();
        let mut buf = [0u8; 1024];
        let (n, source) = client.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"relay probe");
        client.send_to(b"relay reply", source).await.unwrap();
        let (n, _) = peer.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"relay reply");
    }).await;
    client.close().await;
    println!("relay round trip via {relay_addr}");
    result.expect("relay data timed out");
}
