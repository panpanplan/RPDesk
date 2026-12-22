#[tokio::main]
async fn main() {
    tracing_subscriber::fmt::init();
    let bind = std::env::args().nth(1).unwrap_or_else(|| "0.0.0.0:8765".to_string());
    let db_path = std::env::args().nth(2).unwrap_or_else(|| "devices.db".to_string());
    let listener = tokio::net::TcpListener::bind(&bind).await.expect("bind");
    tracing::info!("signaling server on {}", listener.local_addr().unwrap());
    rd_server::serve(listener, &db_path).await.expect("serve");
}