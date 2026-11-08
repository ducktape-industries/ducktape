use std::os::unix::fs::PermissionsExt as _;

use axum::Router;
use axum::extract::ws::{Message, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use futures::StreamExt as _;
use tokio_tungstenite::tungstenite;

use super::*;

fn socket_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("halo-tunnel-{}-{name}.sock", std::process::id()))
}

async fn pushed(upgrade: WebSocketUpgrade) -> impl IntoResponse {
    upgrade.on_upgrade(|mut socket| async move {
        let _ = socket.send(Message::Binary(vec![7u8].into())).await;
    })
}

#[test]
fn a_tunnel_socket_replaces_a_stale_one_and_only_its_owner_may_use_it() {
    let path = socket_path("bind");
    std::fs::write(&path, b"left by an earlier run").unwrap();
    let tunnel = Tunnel::bind(&path, Class::Member).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    drop(tunnel);
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn a_client_over_a_unix_socket_reaches_its_node_by_http_and_by_websocket() {
    let path = socket_path("client");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).unwrap();
    let app = Router::new()
        .route("/v1/answer", get(|| async { "over unix" }))
        .route("/v1/pushed", get(pushed));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = Client::over_unix(path.clone()).unwrap();
    let answer = client
        .http()
        .get(format!("{}/v1/answer", client.base()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(answer, "over unix");
    let url = format!("{}/v1/pushed", client.base().replacen("http", "ws", 1));
    let mut socket = client.websocket(url, None).await.unwrap();
    let pushed = socket.next().await.unwrap().unwrap();
    assert_eq!(pushed, tungstenite::Message::Binary(vec![7u8]));
    let _ = std::fs::remove_file(&path);
}
