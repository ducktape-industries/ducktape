//! The node API a halo node answers the programs on its own computer, such as git: each call goes as asked
//! over halo to its relay, at the client class, so it yields to the egress the halo node serves. Under the
//! address one command the halo runs was told (`lent`), what a program or a blob holds, what a program changes
//! and the node's health are asked as this computer, as far as that command may read.
pub(crate) mod lent;
#[cfg(test)]
mod tests;
pub(crate) mod way;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use std::collections::{BTreeMap, HashMap};

use abi::role::halo::Reads;
use abi::{BlobId, ProgramId, Refusal, reason};
use axum::body::{Body, Bytes};
use axum::extract::ws::Message;
use axum::extract::{Path as Named, Request, State};
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, StatusCode, Uri};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Extension, Router};
use connections::http::{Socket, Upgrade};
use futures::{SinkExt as _, StreamExt as _};
use halo::Path;
use node_client::wire::{READ_HEADER, SESSION_MESSAGE_BYTES, SOCKET_PROTOCOL, read_pass, route};
use node_client::{Client, Error, Handed};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::placed::{renames, with_causes};
use lent::{Lender, Says, UNDER};

const ASKED_AS_THIS_COMPUTER: [&str; 10] = [
    route::QUERY,
    route::SCAN,
    route::BLOB_GET,
    route::BLOBS,
    route::BLOBS_RANGES,
    route::BLOBS_RANGES_ZSTD,
    route::BLOBS_SECTIONS,
    route::BLOBS_SIZES,
    route::BLOBS_ZSTD,
    route::HEALTH,
];

struct Attached {
    source: Client,
}

/// The door as the commands of this computer reach it.
struct Lending {
    /// Asks as this computer.
    own: Client,
    attached: Arc<Attached>,
    lender: Arc<Lender>,
}

/// This API as the commands the halo runs on this computer ask it.
#[derive(Clone)]
pub(crate) struct OwnApi {
    at: Option<SocketAddr>,
    pub(crate) lender: Arc<Lender>,
    path_in: Arc<dyn Fn() -> Option<Path> + Send + Sync>,
}

impl OwnApi {
    pub(crate) fn new(
        bound: SocketAddr,
        lender: Arc<Lender>,
        path_in: impl Fn() -> Option<Path> + Send + Sync + 'static,
    ) -> OwnApi {
        let at = crate::local_socket(bound);
        let on_loopback = at.ip() == Ipv4Addr::LOCALHOST;
        OwnApi {
            at: on_loopback.then_some(at),
            lender,
            path_in: Arc::new(path_in),
        }
    }
}

pub(crate) fn routes(source: Client, lender: Arc<Lender>) -> Router {
    let own = source.clone().asking_as(lender.computer().clone());
    let changes = format!("{}/{{*program}}", route::CHANGES);
    let attached = Arc::new(Attached { source });
    let lending = Arc::new(Lending {
        own,
        attached: attached.clone(),
        lender: lender.clone(),
    });
    let mut as_this_computer = Router::new()
        .route(&changes, get(socket_as_this_computer))
        .route(route::PROGRAMS, any(programs_as_this_computer));
    for route in ASKED_AS_THIS_COMPUTER {
        as_this_computer = as_this_computer.route(route, any(asked_as_this_computer));
    }
    let to_commands = as_asked(attached.clone()).merge(as_this_computer.with_state(lending));
    let to_one = (to_commands.clone()).route_layer(from_fn_with_state(lender.clone(), told_to_one));
    let to_all = to_commands.route_layer(from_fn_with_state(lender.clone(), told_to_all));
    as_asked(attached.clone())
        .route(&changes, get(socket).with_state(attached))
        .nest(&lender.told_to_all(), to_all)
        .nest(&format!("{UNDER}/{{told}}"), to_one)
}

async fn told_to_one(
    State(lender): State<Arc<Lender>>,
    Named(named): Named<HashMap<String, String>>,
    mut request: Request,
    next: Next,
) -> Response {
    let told = named.get("told").cloned().unwrap_or_default();
    let says = tokio::task::spawn_blocking(move || lender.answers(&told)).await;
    match says.ok().flatten() {
        Some(says) => {
            request.extensions_mut().insert(Some(Arc::new(says)));
            next.run(request).await
        }
        None => over(),
    }
}

async fn told_to_all(
    State(lender): State<Arc<Lender>>,
    mut request: Request,
    next: Next,
) -> Response {
    let answers = tokio::task::spawn_blocking(move || lender.answers_all()).await;
    if !answers.unwrap_or_default() {
        return over();
    }
    request.extensions_mut().insert(None::<Arc<Says>>);
    next.run(request).await
}

fn over() -> Response {
    let said = "this address was told to one command, and answers while that runs";
    unreached(StatusCode::NOT_FOUND, said)
}

/// What the address a command was told says, none where it was told the one a halo from before told all.
type Told = Extension<Option<Arc<Says>>>;

fn may_read(says: Option<&Says>, program: &str) -> bool {
    match says.map(|says| &says.reads) {
        None | Some(Reads::Everything) => true,
        Some(Reads::These(programs)) => programs.iter().any(|named| named == program),
        Some(Reads::Nothing) => false,
    }
}

fn as_asked(attached: Arc<Attached>) -> Router {
    Router::new()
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

async fn asked_as_this_computer(
    State(lending): State<Arc<Lending>>,
    Extension(says): Told,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, SESSION_MESSAGE_BYTES).await {
        Ok(body) => body,
        Err(error) => return unreached(StatusCode::PAYLOAD_TOO_LARGE, error),
    };
    let handed = handed(&parts, body);
    match lending.may_ask(says.as_deref(), &parts, &handed) {
        Ok(May::AsThisComputer) => {}
        Ok(May::AsItself) => {
            let request = Request::from_parts(parts, Body::from(handed.body));
            return lending.attached.proxied(request).await;
        }
        Err(refusal) => return refused(&refusal),
    }
    match lending.own.asked_for(&handed).await {
        Ok(answer) => answered(answer),
        Err(error) => failed(error),
    }
}

fn failed(error: Error) -> Response {
    match error {
        Error::Refused(refusal) => refused(&refusal),
        error => unanswered(with_causes(&error)),
    }
}

/// Lists what the door answers of the network, as a node lists to each reader what it answers them.
async fn programs_as_this_computer(
    State(lending): State<Arc<Lending>>,
    Extension(says): Told,
    request: Request,
) -> Response {
    match says.as_deref().map(|says| &says.reads) {
        Some(Reads::These(programs)) => lending.listed(programs, request).await,
        _ => asked_as_this_computer(State(lending), Extension(says), request).await,
    }
}

fn refused(refusal: &Refusal) -> Response {
    (StatusCode::BAD_REQUEST, abi::encode(refusal)).into_response()
}

fn handed(parts: &Parts, body: Bytes) -> Handed {
    let its_own = |name: &HeaderName| forwarded(name) && name.as_str() != READ_HEADER;
    let headers = parts.headers.iter().filter(|(name, _)| its_own(name));
    Handed {
        method: parts.method.clone(),
        at: asked_at(&parts.uri).to_owned(),
        headers: headers
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
        body,
    }
}

/// As whom a command's ask goes on.
enum May {
    AsThisComputer,
    /// By the key it signed with, as the same ask from anywhere else.
    AsItself,
}

impl Lending {
    async fn listed(&self, programs: &[ProgramId], request: Request) -> Response {
        let mut listed = BTreeMap::new();
        if request.headers().contains_key(READ_HEADER) {
            let its_own = self.attached.proxied(request).await;
            if its_own.status() != StatusCode::OK {
                return its_own;
            }
            let read = axum::body::to_bytes(its_own.into_body(), usize::MAX).await;
            let Ok(Ok(told)) = read.map(|read| abi::decode(&read)) else {
                return unanswered("its list of programs does not read");
            };
            listed = told;
        }
        match self.running(programs).await {
            Ok(running) => {
                listed.extend(running);
                abi::encode(&listed).into_response()
            }
            Err(error) => failed(error),
        }
    }

    /// The code each of `programs` runs, under the name it is given by, an earlier one of it too.
    async fn running(
        &self,
        programs: &[ProgramId],
    ) -> node_client::Result<BTreeMap<ProgramId, BlobId>> {
        let codes = self.own.programs().await?;
        let renames = renames(&self.own).await?;
        let code = |name: &ProgramId| (codes.get(name)).or_else(|| codes.get(renames.get(name)?));
        Ok((programs.iter())
            .filter_map(|name| Some((name.clone(), *code(name)?)))
            .collect())
    }

    fn may_ask(&self, says: Option<&Says>, parts: &Parts, handed: &Handed) -> Result<May, Refusal> {
        let asks = handed.asks()?;
        let is_a_blobs = ![route::PROGRAMS, route::HEALTH].contains(&parts.uri.path());
        let may = match &asks {
            Some(asked) => may_read(says, &asked.program),
            None => is_a_blobs || says.is_none_or(|says| says.reads == Reads::Everything),
        };
        if may {
            if let (Some(says), Some(asked)) = (says, &asks) {
                self.lender.read_by(says, &asked.program);
            }
            return Ok(May::AsThisComputer);
        }
        let signed = asks.as_ref().is_some_and(|asked| asked.is_signed);
        match signed || parts.headers.contains_key(READ_HEADER) {
            true => Ok(May::AsItself),
            false => Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!(
                    "this step was not let read {} of the network",
                    asks.map_or_else(|| parts.uri.path().to_owned(), |asked| asked.program)
                ),
            )),
        }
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
    let unbounded = WebSocketConfig {
        max_message_size: None,
        max_frame_size: None,
        ..WebSocketConfig::default()
    };
    relayed(upgrade, async move {
        let opened = source.websocket(url, pass.as_deref(), Some(unbounded));
        opened.await.ok()
    })
}

async fn socket_as_this_computer(
    State(lending): State<Arc<Lending>>,
    Extension(says): Told,
    Named(named): Named<HashMap<String, String>>,
    uri: Uri,
    headers: HeaderMap,
    upgrade: Upgrade,
) -> Response {
    let program = named.get("program").cloned().unwrap_or_default();
    if !may_read(says.as_deref(), &program) {
        return socket(State(lending.attached.clone()), uri, headers, upgrade).await;
    }
    if let Some(says) = says {
        lending.lender.read_by(&says, &program);
    }
    let at = asked_at(&uri).to_owned();
    let own = lending.own.clone();
    relayed(upgrade, async move { own.socket_at(&at).await.ok() })
}

fn relayed(
    upgrade: Upgrade,
    far: impl Future<Output = Option<node_client::Socket>> + Send + 'static,
) -> Response {
    upgrade
        .most(SESSION_MESSAGE_BYTES)
        .protocols([SOCKET_PROTOCOL])
        .on_upgrade(move |near| relayed_socket(near, far))
}

fn unreached(status: StatusCode, said: impl std::fmt::Display) -> Response {
    (status, said.to_string()).into_response()
}

fn unanswered(why: impl std::fmt::Display) -> Response {
    let said = format!("the halo node's source did not answer: {why}");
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
        let http = match self.source.http() {
            Ok(http) => http,
            Err(error) => return unanswered(with_causes(&error)),
        };
        let mut asked = http.request(parts.method, url).body(body);
        for (name, value) in parts.headers.iter().filter(|(name, _)| forwarded(name)) {
            asked = asked.header(name, value);
        }
        match self.source.send(asked).await {
            Ok(answer) => answered(answer),
            Err(error) => unanswered(with_causes(&error)),
        }
    }
}

async fn relayed_socket(
    mut socket: Socket,
    far: impl Future<Output = Option<node_client::Socket>>,
) {
    let Some(far) = far.await else {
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
