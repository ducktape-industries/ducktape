//! A lane's HTTP door, at the halo's own address and at that of the node that runs it: a plain
//! request to `/v1/lane/<lane>/http/...` is handed to the placement on this halo that binds `<lane>`,
//! and what it writes streams back; a lane none here binds is refused, never forwarded.
#[cfg(test)]
mod tests;

use abi::role::halo::{HttpAnswer, HttpAsked};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::routing::any;
use bytes::Bytes;
use futures::StreamExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::mpsc::error::TrySendError;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::lane::{Doors, Knock, READ_CHUNK, Whole};

const LANES: &str = "/v1/lane/";

/// What a run writes for a client, and the client's hold on that run.
struct Answering {
    answer: ReadHalf<DuplexStream>,
    whole: Whole,
    _held: DropGuard,
}

pub fn routes<S: Clone + Send + Sync + 'static>(doors: Doors) -> Router<S> {
    Router::new()
        .route(&format!("{LANES}{{*rest}}"), any(entered))
        .with_state(doors)
}

async fn entered(State(doors): State<Doors>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let rest = parts.uri.path().strip_prefix(LANES).unwrap_or_default();
    let Some((knocks, path)) = doors.entered(rest) else {
        return refused(
            StatusCode::NOT_FOUND,
            "no placement on this halo binds a lane this path names",
        );
    };
    let asked = HttpAsked {
        method: parts.method.as_str().to_owned(),
        path,
        query: parts.uri.query().unwrap_or_default().to_owned(),
        headers: parts
            .headers
            .iter()
            .map(|(name, value)| (name.as_str().to_owned(), value.as_bytes().to_vec()))
            .collect(),
    };
    let (door, stream) = tokio::io::duplex(READ_CHUNK);
    let gone = CancellationToken::new();
    let held = gone.clone().drop_guard();
    let whole = Whole::default();
    let knock = Knock {
        asked,
        stream,
        gone: gone.clone(),
        whole: whole.clone(),
    };
    if let Err(unheard) = knocks.try_send(knock) {
        let why = match unheard {
            TrySendError::Full(_) => "the placement that binds the lane holds all it can",
            TrySendError::Closed(_) => "the placement that binds the lane stopped",
        };
        return refused(StatusCode::SERVICE_UNAVAILABLE, why);
    }
    let (mut answer, asking) = tokio::io::split(door);
    tokio::spawn(sent(body, asking, gone));
    let head = answered(&mut answer).await;
    let answering = Answering {
        answer,
        whole,
        _held: held,
    };
    match head {
        Ok(head) => streamed(head, answering),
        Err(why) => refused(StatusCode::BAD_GATEWAY, &why),
    }
}

/// A body that breaks off is a client that left, and nothing else says so: hyper then waits for the
/// answer and never reads the client again.
async fn sent(body: Body, mut asking: WriteHalf<DuplexStream>, gone: CancellationToken) {
    let mut chunks = body.into_data_stream();
    while let Some(chunk) = chunks.next().await {
        let Ok(chunk) = chunk else {
            gone.cancel();
            return;
        };
        if asking.write_all(&chunk).await.is_err() {
            return;
        }
    }
    let _ = asking.shutdown().await;
}

async fn answered(answer: &mut ReadHalf<DuplexStream>) -> Result<HttpAnswer, String> {
    let length = answer
        .read_u32_le()
        .await
        .map_err(|_| "the placement finished without answering".to_owned())?;
    let length = usize::try_from(length).map_err(|error| error.to_string())?;
    let mut head = vec![0; length];
    answer
        .read_exact(&mut head)
        .await
        .map_err(|error| format!("the placement's answer head broke off: {error}"))?;
    abi::decode(&head)
        .map_err(|refusal| format!("the placement's answer head does not read: {refusal}"))
}

fn streamed(head: HttpAnswer, answering: Answering) -> Response {
    let Ok(status) = StatusCode::from_u16(head.status) else {
        let why = format!(
            "the placement answered status {}, which HTTP has not",
            head.status
        );
        return refused(StatusCode::BAD_GATEWAY, &why);
    };
    let mut response = axum::http::Response::builder().status(status);
    for (name, value) in head.headers {
        let name = HeaderName::from_bytes(name.as_bytes());
        let value = HeaderValue::from_bytes(&value);
        let (Ok(name), Ok(value)) = (name, value) else {
            return refused(
                StatusCode::BAD_GATEWAY,
                "the placement answered a header HTTP cannot carry",
            );
        };
        response = response.header(name, value);
    }
    let body = futures::stream::unfold(Some(answering), read_on);
    response
        .body(Body::from_stream(body))
        .unwrap_or_else(|error| refused(StatusCode::BAD_GATEWAY, &error.to_string()))
}

/// The next of an answer. One whose run was dropped in the middle breaks off at its client as well.
async fn read_on(
    answering: Option<Answering>,
) -> Option<(std::io::Result<Bytes>, Option<Answering>)> {
    let mut answering = answering?;
    let mut chunk = vec![0; READ_CHUNK];
    match answering.answer.read(&mut chunk).await {
        Ok(0) if answering.whole.said() => None,
        Ok(0) => Some((Err(std::io::ErrorKind::UnexpectedEof.into()), None)),
        Ok(count) => {
            chunk.truncate(count);
            Some((Ok(Bytes::from(chunk)), Some(answering)))
        }
        Err(error) => Some((Err(error), None)),
    }
}

fn refused(status: StatusCode, why: &str) -> Response {
    (status, why.to_owned()).into_response()
}
