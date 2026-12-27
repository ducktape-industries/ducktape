//! The node API a halo node answers the programs on its own computer, such as git: each call goes as asked
//! over halo to its relay, at the client class, so it yields to the egress the halo node serves. Under the
//! path only the commands the halo runs are told, what a program or a blob holds is asked as this computer.
#[cfg(test)]
mod tests;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ws::Message;
use axum::extract::{Request, State};
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::{HeaderMap, HeaderName, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use connections::http::{Socket, Upgrade};
use futures::{SinkExt as _, StreamExt as _};
use halo::Path;
use node_client::wire::{READ_HEADER, SESSION_MESSAGE_BYTES, SOCKET_PROTOCOL, read_pass, route};
use node_client::{Client, Error, Handed};
use sha2::{Digest as _, Sha256};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const LENT: &[u8] = b"ducktape:halo-lent-reads";
const ASKED_AS_THIS_COMPUTER: [&str; 10] = [
    route::QUERY,
    route::SCAN,
    route::PROGRAMS,
    route::BLOB_GET,
    route::BLOBS,
    route::BLOBS_RANGES,
    route::BLOBS_RANGES_ZSTD,
    route::BLOBS_SECTIONS,
    route::BLOBS_SIZES,
    route::BLOBS_ZSTD,
];

struct Attached {
    source: Client,
}

/// The node a confined command asks: a member at its public address, or this API on the computer's
/// loopback, which reaches the member over the halo's link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    Public(String),
    Own(SocketAddr),
    /// This API under the path that asks as this computer, so a command with no account of its own reads
    /// what the network answers its own computers.
    Lent(SocketAddr, String),
}

impl Node {
    pub(crate) fn url(&self) -> String {
        match self {
            Node::Public(url) => url.clone(),
            Node::Own(at) => crate::reachable_base(*at),
            Node::Lent(at, path) => format!("{}{path}", crate::reachable_base(*at)),
        }
    }

    pub(crate) fn loopback_port(&self) -> Option<u16> {
        match self {
            Node::Public(_) => None,
            Node::Own(at) | Node::Lent(at, _) => Some(at.port()),
        }
    }
}

/// This API as the commands the halo confines on this computer ask it.
#[derive(Clone)]
pub(crate) struct OwnApi {
    at: Option<SocketAddr>,
    lent: String,
    path_in: Arc<dyn Fn() -> Option<Path> + Send + Sync>,
}

impl OwnApi {
    pub(crate) fn new(
        bound: SocketAddr,
        key: &PrivateKey,
        path_in: impl Fn() -> Option<Path> + Send + Sync + 'static,
    ) -> OwnApi {
        let at = crate::local_socket(bound);
        let on_loopback = at.ip() == Ipv4Addr::LOCALHOST;
        OwnApi {
            at: on_loopback.then_some(at),
            lent: lent(key),
            path_in: Arc::new(path_in),
        }
    }

    pub(crate) fn lent(&self) -> Option<Node> {
        self.at.map(|at| Node::Lent(at, self.lent.clone()))
    }

    pub(crate) fn node(&self, public: Option<String>, closed: bool) -> Option<Node> {
        let own = self.at.map(Node::Own);
        let public = public.map(Node::Public);
        if closed {
            return self.lent().or(public);
        }
        match (self.path_in)() {
            Some(Path::Direct) => own.or(public),
            Some(Path::Relayed) | None => public.or(own),
        }
    }
}

fn lent(key: &PrivateKey) -> String {
    let signed = key.sign(LENT, &[]);
    let signed: &[u8] = signed.as_ref();
    format!("/{}", hex::encode(Sha256::digest(signed)))
}

pub(crate) fn routes(source: Client, key: &PrivateKey) -> Router {
    let own = source.clone().asking_as(key.clone());
    let mut as_this_computer = Router::new();
    for route in ASKED_AS_THIS_COMPUTER {
        as_this_computer = as_this_computer.route(route, any(asked_as_this_computer));
    }
    let as_asked = as_asked(source);
    let to_commands = as_asked.clone().merge(as_this_computer.with_state(own));
    as_asked.nest(&lent(key), to_commands)
}

fn as_asked(source: Client) -> Router {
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

async fn asked_as_this_computer(State(own): State<Client>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, SESSION_MESSAGE_BYTES).await {
        Ok(body) => body,
        Err(error) => return unreached(StatusCode::PAYLOAD_TOO_LARGE, error),
    };
    let its_own = |name: &HeaderName| forwarded(name) && name.as_str() != READ_HEADER;
    let headers = parts.headers.iter().filter(|(name, _)| its_own(name));
    let handed = Handed {
        method: parts.method,
        at: asked_at(&parts.uri).to_owned(),
        headers: headers
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        body,
    };
    match own.asked_for(&handed).await {
        Ok(answer) => answered(answer),
        Err(Error::Refused(refusal)) => {
            (StatusCode::BAD_REQUEST, abi::encode(&refusal)).into_response()
        }
        Err(error) => unanswered(error),
    }
}

fn asked_at(uri: &Uri) -> &str {
    uri.path_and_query().map_or(uri.path(), |at| at.as_str())
}

async fn socket(
    State(attached): State<Arc<Attached>>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Response {
    let at = asked_at(&uri);
    let url = format!("{}{at}", attached.source.base().replacen("http", "ws", 1));
    let source = attached.source.clone();
    let said = |name: &str| headers.get(name)?.to_str().ok();
    let protocols = said(SEC_WEBSOCKET_PROTOCOL.as_str());
    let pass = read_pass(said(READ_HEADER), protocols, uri.query()).map(str::to_owned);
    upgrade
        .most(SESSION_MESSAGE_BYTES)
        .protocols([SOCKET_PROTOCOL])
        .on_upgrade(move |socket| relayed_socket(socket, source, url, pass))
}

fn unreached(status: StatusCode, said: impl std::fmt::Display) -> Response {
    (status, said.to_string()).into_response()
}

fn unanswered(error: impl std::fmt::Display) -> Response {
    let said = format!("the halo node's source did not answer: {error}");
    unreached(StatusCode::BAD_GATEWAY, said)
}

fn answered(answer: reqwest::Response) -> Response {
    let mut response = Response::builder().status(answer.status());
    for (name, value) in answer.headers().iter().filter(|(name, _)| forwarded(name)) {
        response = response.header(name, value);
    }
    response
        .body(Body::from_stream(answer.bytes_stream()))
        .unwrap_or_else(|error| unreached(StatusCode::BAD_GATEWAY, error))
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
        let url = format!("{}{}", self.source.base(), asked_at(&parts.uri));
        let body = reqwest::Body::wrap_stream(body.into_data_stream());
        let mut asked = self.source.http().request(parts.method, url).body(body);
        for (name, value) in parts.headers.iter().filter(|(name, _)| forwarded(name)) {
            asked = asked.header(name, value);
        }
        match asked.send().await {
            Ok(answer) => answered(answer),
            Err(error) => unanswered(error),
        }
    }
}

async fn relayed_socket(mut socket: Socket, source: Client, url: String, pass: Option<String>) {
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
