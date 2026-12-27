use async_compression::tokio::bufread::{BrotliDecoder, GzipDecoder};
use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures::FutureExt as _;
use futures::channel::mpsc;
use tokio::io::AsyncReadExt as _;
use tokio_util::io::StreamReader;
use tower::ServiceExt as _;

use super::*;
use crate::server::{HttpLog, outward};

const ANSWER: [u8; 4096] = [7; 4096];

async fn asked(answer: impl IntoResponse, accept: Option<&str>, log: &HttpLog) -> Response {
    let answer = std::sync::Arc::new(std::sync::Mutex::new(Some(answer.into_response())));
    let routes = Router::new().route(
        "/",
        get(move || std::future::ready(answer.lock().unwrap().take().unwrap())),
    );
    let request = Request::builder().uri("/");
    let request = match accept {
        Some(accept) => request.header(header::ACCEPT_ENCODING, accept),
        None => request,
    };
    let request = request.body(Body::empty()).unwrap();
    let routes = outward(routes, log.clone(), Default::default());
    routes.oneshot(request).await.unwrap()
}

fn coding(headers: &HeaderMap) -> Option<&str> {
    let coding = headers.get(header::CONTENT_ENCODING)?;
    Some(coding.to_str().unwrap())
}

async fn whole(body: Body) -> Bytes {
    axum::body::to_bytes(body, ANSWER.len()).await.unwrap()
}

#[tokio::test]
async fn an_answer_travels_in_the_coding_its_request_takes_and_decodes_to_the_same_bytes() {
    let log = HttpLog::default();
    let br = asked(ANSWER, Some("gzip, br"), &log).await;
    assert_eq!(coding(br.headers()), Some("br"));
    let sent = whole(br.into_body()).await;
    assert!(sent.len() < ANSWER.len());
    let mut read = Vec::new();
    let mut decoder = BrotliDecoder::new(&sent[..]);
    decoder.read_to_end(&mut read).await.unwrap();
    assert_eq!(read, ANSWER);
    let gzip = asked(ANSWER, Some("gzip, deflate"), &log).await;
    assert_eq!(coding(gzip.headers()), Some("gzip"));
    let sent = whole(gzip.into_body()).await;
    let mut read = Vec::new();
    let mut decoder = GzipDecoder::new(&sent[..]);
    decoder.read_to_end(&mut read).await.unwrap();
    assert_eq!(read, ANSWER);
    let counted = log.read();
    assert_eq!((counted.requests, counted.completed), (2, 2));
}

#[tokio::test]
async fn a_request_that_names_no_coding_this_node_speaks_reads_the_answers_own_bytes() {
    let log = HttpLog::default();
    for accept in [None, Some("identity"), Some("zstd"), Some("br;q=0")] {
        let plain = asked(ANSWER, accept, &log).await;
        assert_eq!(coding(plain.headers()), None, "{accept:?}");
        assert_eq!(plain.headers()[header::CONTENT_LENGTH], "4096");
        assert_eq!(whole(plain.into_body()).await, ANSWER[..]);
    }
}

#[tokio::test]
async fn a_streamed_answers_piece_leaves_before_its_next_one_is_made() {
    let (send, receive) = mpsc::unbounded::<Result<Bytes, std::io::Error>>();
    let answer = Body::from_stream(receive);
    let answer = asked(answer, Some("br"), &HttpLog::default()).await;
    let pieces = answer.into_body().into_data_stream();
    let pieces = futures::TryStreamExt::map_err(pieces, std::io::Error::other);
    let mut read = BrotliDecoder::new(StreamReader::new(pieces));
    for piece in [b"first", b"later"] {
        send.unbounded_send(Ok(Bytes::from_static(piece))).unwrap();
        let mut heard = [0; 5];
        let came = read.read_exact(&mut heard).now_or_never();
        came.expect("the piece waits for the next one").unwrap();
        assert_eq!(&heard, piece);
    }
}

#[tokio::test]
async fn an_answer_said_to_stay_as_it_is_leaves_so_and_tells_a_proxy_the_same() {
    let log = HttpLog::default();
    let kept = asked(as_it_is(ANSWER), Some("gzip, br"), &log).await;
    assert_eq!(coding(kept.headers()), None);
    assert_eq!(kept.headers()[header::CACHE_CONTROL], "no-transform");
    assert_eq!(whole(kept.into_body()).await, ANSWER[..]);
    let fresh = ([(header::CACHE_CONTROL, "no-cache")], ANSWER);
    let fresh = asked(fresh, Some("br"), &log).await;
    assert_eq!(coding(fresh.headers()), Some("br"));
}

#[tokio::test]
async fn an_answer_that_would_not_shrink_or_is_settled_already_leaves_as_it_is() {
    let log = HttpLog::default();
    let small = asked([7; 511], Some("br"), &log).await;
    assert_eq!(coding(small.headers()), None);
    assert_eq!(small.headers()[header::CONTENT_LENGTH], "511");
    let part = ([(header::CONTENT_RANGE, "bytes 0-4095/8192")], ANSWER);
    let part = asked(part, Some("br"), &log).await;
    assert_eq!(coding(part.headers()), None);
    let page = ([(header::CONTENT_ENCODING, "gzip")], ANSWER);
    let page = asked(page, Some("gzip, br"), &log).await;
    assert_eq!(coding(page.headers()), Some("gzip"));
    assert_eq!(whole(page.into_body()).await, ANSWER[..]);
    let upgrade = asked(StatusCode::SWITCHING_PROTOCOLS, Some("br"), &log).await;
    assert_eq!(upgrade.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(coding(upgrade.headers()), None);
}
