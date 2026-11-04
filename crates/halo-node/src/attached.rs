//! The node API a halo node answers the programs on its own computer, such as a machine or git: a
//! read goes to its source as asked, and a frame or a blob put goes through its relay on the lane,
//! a put at the client class so an upload yields to the egress the lane carries.
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{OriginalUri, Request, State};
use axum::http::{HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use egress_lane::member::{self, Call, Replied};
use egress_lane::{read, with_causes};
use futures::{SinkExt as _, StreamExt as _};
use halo::Class;
use node::BLOCK_BYTES;
use noded::wire::route;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::egress::lane::Relayed;

struct Attached {
    source: String,
    http: reqwest::Client,
    relaying: watch::Receiver<Option<Relayed>>,
}

pub(crate) fn routes(source: String, relaying: watch::Receiver<Option<Relayed>>) -> Router {
    let attached = Arc::new(Attached {
        source,
        http: reqwest::Client::new(),
        relaying,
    });
    Router::new()
        .route(route::SUBMIT, post(submit))
        .route(route::BLOB_PUT, post(put))
        .route(route::BLOB_PUT_PART, post(put_part))
        .route(&format!("{}/{{*program}}", route::CHANGES), get(socket))
        .route(&format!("{}/{{*program}}", route::WATCH), get(socket))
        .route(route::HEADS, get(socket))
        .route("/v1/{*rest}", any(proxied))
        .with_state(attached)
}

async fn submit(State(attached): State<Arc<Attached>>, request: Request) -> Response {
    attached.called(Call::Submit, request).await
}

async fn put(State(attached): State<Arc<Attached>>, request: Request) -> Response {
    attached.called(Call::Put, request).await
}

async fn put_part(State(attached): State<Arc<Attached>>, request: Request) -> Response {
    attached.called(Call::PutPart, request).await
}

async fn proxied(State(attached): State<Arc<Attached>>, request: Request) -> Response {
    attached.proxied(request).await
}

async fn socket(
    State(attached): State<Arc<Attached>>,
    OriginalUri(uri): OriginalUri,
    upgrade: WebSocketUpgrade,
) -> Response {
    let at = uri.path_and_query().map_or(uri.path(), |at| at.as_str());
    let url = format!("{}{at}", attached.source.replacen("http", "ws", 1));
    upgrade.on_upgrade(move |socket| relayed_socket(socket, url))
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
    async fn called(&self, call: Call, request: Request) -> Response {
        let relayed = self.relaying.borrow().clone();
        let Some(relayed) = relayed else {
            let said = "this halo node holds no relay node yet";
            return unreached(StatusCode::SERVICE_UNAVAILABLE, said);
        };
        match called(&relayed, call, request).await {
            Ok(replied) => {
                let status =
                    StatusCode::from_u16(replied.status).unwrap_or(StatusCode::BAD_GATEWAY);
                (status, replied.body).into_response()
            }
            Err(said) => unreached(StatusCode::BAD_GATEWAY, said),
        }
    }

    async fn proxied(&self, request: Request) -> Response {
        let (parts, body) = request.into_parts();
        let at = parts
            .uri
            .path_and_query()
            .map_or(parts.uri.path(), |at| at.as_str());
        let url = format!("{}{at}", self.source);
        let body = reqwest::Body::wrap_stream(body.into_data_stream());
        let mut asked = self.http.request(parts.method, url).body(body);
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

async fn called(relayed: &Relayed, call: Call, request: Request) -> Result<Replied, String> {
    let class = match call {
        Call::Submit => Class::Member,
        Call::Put | Call::PutPart => Class::Client,
    };
    let relay = &relayed.relay;
    let stream = relayed
        .streams
        .open(relay, class, call.meta())
        .await
        .map_err(|error| format!("the relay node {relay} took no call: {error}"))?;
    let cut = |error: std::io::Error| {
        format!(
            "the relay node {relay} cut the call: {}",
            with_causes(&error)
        )
    };
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut body = request.into_body().into_data_stream();
    while let Some(chunk) = body.next().await {
        let chunk =
            chunk.map_err(|error| format!("the call's body did not arrive whole: {error}"))?;
        member::send(&mut writer, &chunk).await.map_err(cut)?;
    }
    member::end(&mut writer).await.map_err(cut)?;
    read::<_, Replied>(&mut reader, BLOCK_BYTES)
        .await
        .map_err(cut)
}

async fn relayed_socket(mut socket: WebSocket, url: String) {
    let unbounded = WebSocketConfig {
        max_message_size: None,
        max_frame_size: None,
        ..WebSocketConfig::default()
    };
    let connected = tokio_tungstenite::connect_async_with_config(url, Some(unbounded), false).await;
    let Ok((far, _)) = connected else {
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
