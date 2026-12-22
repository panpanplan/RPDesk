use std::net::{SocketAddr, ToSocketAddrs};
use tokio::net::UdpSocket;

#[tokio::test]
#[ignore = "needs internet; run with --ignored"]
async fn srflx_from_public_stun() {
    let socket = UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let server: SocketAddr = "stun.l.google.com:19302"
        .to_socket_addrs()
        .unwrap()
        .next()
        .unwrap();
    let addr = rd_ice::stun::srflx(&socket, server).await.unwrap();
    println!("srflx = {addr}");
    assert!(!addr.ip().is_loopback());
}