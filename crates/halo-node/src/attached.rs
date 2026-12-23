//! The node API a halo node answers the programs on its own computer, such as git: each
//! call goes as asked over halo to its relay, at the client class, so it yields to the egress the
//! halo node serves.
#[cfg(test)]
mod tests;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, Request, State};
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::{HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use futures::{SinkExt as _, StreamExt as _};
use node_client::Client;
use node_client::wire::{READ_HEADER, SESSION_MESSAGE_BYTES, SOCKET_PROTOCOL, read_pass, route};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

struct Attached {
    source: Client,
}

pub(crate) fn routes(source: Client) -> Router {
    let attached = Arc::new(Attached { source });
    Router::new()
        .route(&format!("{}/{{*program}}", route::CHANGES), get(socket))
        .route(&format!("{}/{{*program}}", route::WATCH), get(socket))
        .route(route::HEADS, get(socket))
        .route(route::SESSION, get(socket))
        .route(route::LANE_CALL, any(proxied))
        .route("/v1/{*rest}", any(proxied))
        .with_state(attached)
}

async fn proxied(State(attached): State<Arc<Attached>>, request: Request) -> Response {
    attached.proxied(request).await
}

async fn socket(
    State(attached): State<Arc<Attached>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let at = uri.path_and_query().map_or(uri.path(), |at| at.as_str());
    let url = format!("{}{at}", attached.source.base().replacen("http", "ws", 1));
    let source = attached.source.clone();
    let said = |name: &str| headers.get(name)?.to_str().ok();
    let protocols = said(SEC_WEBSOCKET_PROTOCOL.as_str());
    let pass = read_pass(said(READ_HEADER), protocols, uri.query()).map(str::to_owned);
    upgrade
        .max_message_size(SESSION_MESSAGE_BYTES)
        .max_frame_size(SESSION_MESSAGE_BYTES)
        .protocols([SOCKET_PROTOCOL])
        .on_upgrade(move |socket| relayed_socket(socket, source, url, pass))
}

fn unreached(status: StatusCode, said: impl std::fmt::Display) -> Response {
    (status, said.to_string()).into_response()
}

fn forwarded(name: &HeaderName) -> bool {
    let hop = matches!(
        name.as_str(),
        "host"
            | "connection"
            | "content-length"
            | "transfer-encoding"
            | "upgrade"
            | "keep-alive"
            | "te"
            | "trailer"
            | "proxy-connection"
    );
    !hop
}

impl Attached {
    async fn proxied(&self, request: Request) -> Response {
        let (parts, body) = request.into_parts();
        let at = parts
            .uri
            .path_and_query()
            .map_or(parts.uri.path(), |at| at.as_str());
        let url = format!("{}{at}", self.source.base());
        let body = reqwest::Body::wrap_stream(body.into_data_stream());
        let mut asked = self.source.http().request(parts.method, url).body(body);
        for (name, value) in parts.headers.iter().filter(|(name, _)| forwarded(name)) {
            asked = asked.header(name, value);
        }
        let answer = match asked.send().await {
            Ok(answer) => answer,
            Err(error) => {
                let said = format!("the halo node's source did not answer: {error}");
                return unreached(StatusCode::BAD_GATEWAY, said);
            }
        };
        let mut response = Response::builder().status(answer.status());
        for (name, value) in answer.headers().iter().filter(|(name, _)| forwarded(name)) {
            response = response.header(name, value);
        }
        response
            .body(Body::from_stream(answer.bytes_stream()))
            .unwrap_or_else(|error| unreached(StatusCode::BAD_GATEWAY, error))
    }
}

async fn relayed_socket(mut socket: WebSocket, source: Client, url: String, pass: Option<String>) {
    let unbounded = WebSocketConfig {
        max_message_size: None,
        max_frame_size: None,
        ..WebSocketConfig::default()
    };
    let connected = source
        .websocket(url, pass.as_deref(), Some(unbounded))
        .await;
    let Ok(far) = connected else {
        let _ = socket.close().await;
        return;
    };
    let (mut near_out, mut near_in) = socket.split();
    let (mut far_out, mut far_in) = far.split();
    let down = async {
        while let Some(Ok(message)) = far_in.next().await {
            let message = match message {
                tungstenite::Message::Binary(bytes) => Message::Binary(bytes.into()),
                tungstenite::Message::Text(text) => Message::Text(text.into()),
                tungstenite::Message::Close(_) => break,
                _ => continue,
            };
            if near_out.send(message).await.is_err() {
                break;
            }
        }
    };
    let up = async {
        while let Some(Ok(message)) = near_in.next().await {
            let message = match message {
                Message::Binary(bytes) => tungstenite::Message::Binary(bytes.to_vec()),
                Message::Text(text) => tungstenite::Message::Text(text.as_str().to_owned()),
                Message::Close(_) => break,
                _ => continue,
            };
            if far_out.send(message).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = down => {}
        () = up => {}
    }
}
