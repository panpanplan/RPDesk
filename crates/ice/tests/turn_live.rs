use rd_ice::turn::{TurnClient, TurnConfig, TurnTransport};

#[tokio::test]
#[ignore = "needs a TURN server; set RD_TURN_* env, run --ignored"]
async fn turn_allocate() {
    let cfg = TurnConfig {
        turn_server: std::env::var("RD_TURN_SERVER").unwrap_or_else(|_| "127.0.0.1:3478".into()),
        stun_server: std::env::var("RD_TURN_SERVER").unwrap_or_else(|_| "127.0.0.1:3478".into()),
        username: std::env::var("RD_TURN_USER").unwrap_or_else(|_| "rd".into()),
        password: std::env::var("RD_TURN_PASS").unwrap_or_else(|_| "rdpass".into()),
        realm: std::env::var("RD_TURN_REALM").unwrap_or_else(|_| "rd".into()),
        transport: TurnTransport::from_env(),
    };
    let client = TurnClient::connect(cfg).await.expect("allocate failed");
    println!("relay addr = {}", client.relay_addr());
    assert_ne!(client.relay_addr().port(), 0);
    client.close().await;
}