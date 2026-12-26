use futures_util::{SinkExt, StreamExt};
use rd_protocol::signaling::{ClientMessage, ServerMessage, SignalPayload};
use tokio_tungstenite::tungstenite::Message;

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn start_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let db = rd_server::db::DevicesDb::open_in_memory().unwrap();
        let state = std::sync::Arc::new(rd_server::AppState { hub: std::sync::Arc::new(rd_server::hub::Hub::new(db)) });
        let app = rd_server::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>();
        axum::serve(listener, app).await.unwrap();
    });
    format!("ws://{addr}/ws")
}

async fn connect(url: &str) -> Ws {
    let (ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    ws
}

async fn send(ws: &mut Ws, m: ClientMessage) {
    ws.send(Message::Text(serde_json::to_string(&m).unwrap().into())).await.unwrap();
}

async fn recv(ws: &mut Ws) -> ServerMessage {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(t))) => return serde_json::from_str(&t).unwrap(),
            Some(Ok(_)) => continue,
            other => panic!("unexpected: {other:?}"),
        }
    }
}

#[tokio::test]
async fn full_signaling_flow() {
    let url = start_server().await;
    let mut host = connect(&url).await;
    let mut viewer = connect(&url).await;

    send(&mut host, ClientMessage::Register { id: None, secret_hash: Some("hh".into()) }).await;
    let host_id = match recv(&mut host).await { ServerMessage::Registered { id } => id, m => panic!("{m:?}") };
    send(&mut viewer, ClientMessage::Register { id: None, secret_hash: Some("vv".into()) }).await;
    let viewer_id = match recv(&mut viewer).await { ServerMessage::Registered { id } => id, m => panic!("{m:?}") };

    send(&mut viewer, ClientMessage::Request { target: host_id.clone() }).await;
    let session = match recv(&mut viewer).await { ServerMessage::Requested { session } => session, m => panic!("{m:?}") };
    match recv(&mut host).await {
        ServerMessage::IncomingRequest { session: s, from } => { assert_eq!(s, session); assert_eq!(from, viewer_id); }
        m => panic!("{m:?}"),
    }

    // 被控通过 Relay 发 Challenge → 主控收到
    send(&mut host, ClientMessage::Relay {
        session: session.clone(),
        message: Box::new(ServerMessage::Challenge { session: session.clone(), nonce: "n".into() }),
    }).await;
    match recv(&mut viewer).await {
        ServerMessage::Challenge { session: s, nonce } => { assert_eq!(s, session); assert_eq!(nonce, "n"); }
        m => panic!("{m:?}"),
    }

    // 主控 Auth → 被控收到
    send(&mut viewer, ClientMessage::Auth { session: session.clone(), response: "r".into() }).await;
    match recv(&mut host).await {
        ServerMessage::Auth { session: s, response } => { assert_eq!(s, session); assert_eq!(response, "r"); }
        m => panic!("{m:?}"),
    }
    send(&mut host, ClientMessage::Relay {
        session: session.clone(),
        message: Box::new(ServerMessage::AuthResult { session: session.clone(), ok: true, reason: None }),
    }).await;
    assert!(matches!(recv(&mut viewer).await, ServerMessage::AuthResult { ok: true, .. }));

    // SDP 双向
    send(&mut viewer, ClientMessage::Signal { session: session.clone(), payload: SignalPayload::Offer { sdp: "x".into() } }).await;
    match recv(&mut host).await {
        ServerMessage::Signal { session: s, payload: SignalPayload::Offer { sdp } } => { assert_eq!(s, session); assert_eq!(sdp, "x"); }
        m => panic!("{m:?}"),
    }
    send(&mut host, ClientMessage::Signal { session: session.clone(), payload: SignalPayload::Answer { sdp: "y".into() } }).await;
    match recv(&mut viewer).await {
        ServerMessage::Signal { payload: SignalPayload::Answer { sdp }, .. } => assert_eq!(sdp, "y"),
        m => panic!("{m:?}"),
    }

    // 离线目标
    send(&mut viewer, ClientMessage::Request { target: "000000000".into() }).await;
    match recv(&mut viewer).await {
        ServerMessage::Error { code, .. } => assert_eq!(code, "offline"),
        m => panic!("{m:?}"),
    }
}
