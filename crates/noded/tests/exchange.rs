use std::sync::Arc;

use axum::http::StatusCode;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use noded::Client;
use statesync::{Exchange as _, Failure, Fault as _, Request, Response};
use tokio::net::TcpListener;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Runtime::new().unwrap()
}

fn refusing() -> (tokio::net::TcpSocket, String) {
    let unheard = tokio::net::TcpSocket::new_v4().unwrap();
    unheard.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let base = format!("http://{}", unheard.local_addr().unwrap());
    (unheard, base)
}

fn synced(base: String) -> noded::Synced {
    let workspace = noded::Workspace::at("no-workspace-yet");
    noded::Synced::at(Client::new(base), PrivateKey::from_seed(1), &workspace, 0)
}

async fn failure_of(base: String) -> Failure {
    let asked = synced(base).exchange(Request::Head).await;
    asked.expect_err("the source answered").failure()
}

async fn answering(status: StatusCode) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(move || async move { status });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

#[test]
fn a_server_error_is_asked_again() {
    runtime().block_on(async {
        let base = answering(StatusCode::BAD_GATEWAY).await;
        assert_eq!(failure_of(base).await, Failure::Transient("source_failed"));
    });
}

#[test]
fn a_busy_source_is_asked_again() {
    runtime().block_on(async {
        let base = answering(StatusCode::TOO_MANY_REQUESTS).await;
        assert_eq!(failure_of(base).await, Failure::Transient("source_busy"));
    });
}

#[test]
fn a_route_the_source_does_not_serve_is_definite() {
    runtime().block_on(async {
        let base = answering(StatusCode::NOT_FOUND).await;
        assert_eq!(failure_of(base).await, Failure::Definite);
    });
}

#[test]
fn a_request_an_older_source_does_not_know_is_answered_by_its_refusal() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let refusal = abi::Refusal::new(abi::reason::PROTOCOL, "the request does not decode");
        let body = abi::encode(&refusal);
        let router = axum::Router::new()
            .fallback(move || async move { (StatusCode::BAD_REQUEST, body.clone()) });
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let answered = synced(base).exchange(Request::Rules { at: 0 }).await;
        assert_eq!(answered.unwrap(), Response::Refused(refusal));
    });
}

#[test]
fn a_sync_asks_for_a_packed_answer_and_reads_a_plain_one_from_a_source_built_before_the_word() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (plain, packed) = (
            Response::Sync(b"operations".to_vec()),
            Response::SyncZstd(b"a frame of them".to_vec()),
        );
        let (older, newer) = (abi::encode(&plain), abi::encode(&packed));
        let answers = Arc::new(std::sync::Mutex::new([older, newer].into_iter()));
        let sync = axum::routing::post(move |uri: axum::http::Uri| async move {
            assert_eq!(uri.query(), Some("zstd"));
            answers.lock().unwrap().next().unwrap()
        });
        let router = axum::Router::new().route("/v1/sync", sync);
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let source = synced(base);
        let request = Request::Sync {
            program: "ping".into(),
            request: Vec::new(),
        };
        assert_eq!(source.exchange(request.clone()).await.unwrap(), plain);
        assert_eq!(source.exchange(request).await.unwrap(), packed);
    });
}

#[test]
fn a_refused_connection_is_asked_again() {
    runtime().block_on(async {
        let (_unheard, base) = refusing();
        let failure = failure_of(base).await;
        assert_eq!(failure, Failure::Transient("source_unreachable"));
    });
}

#[test]
fn a_connection_dropped_before_the_answer_is_asked_again() {
    runtime().block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                drop(stream);
            }
        });
        assert_eq!(failure_of(base).await, Failure::Transient("source_dropped"));
    });
}

#[test]
fn a_certificate_that_does_not_verify_is_definite() {
    runtime().block_on(async {
        let certified = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let key =
            rustls::pki_types::PrivatePkcs8KeyDer::from(certified.signing_key.serialize_der());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certified.cert.der().clone()], key.into())
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("https://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                drop(acceptor.accept(stream).await);
            }
        });
        assert_eq!(failure_of(base).await, Failure::Definite);
    });
}

async fn streaming(chunks: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(move || {
        let chunks = chunks.clone();
        async move {
            let parts = chunks.into_iter().map(Ok::<_, std::io::Error>);
            axum::body::Body::from_stream(futures::stream::iter(parts))
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

async fn streamed(base: String, asked: usize) -> Vec<Result<Option<Vec<u8>>, Failure>> {
    let ids = vec![abi::BlobId::Sha1([0; 20]); asked];
    synced(base)
        .stream_blobs(ids)
        .map(|read| read.map_err(|error| error.failure()))
        .collect()
        .await
}

#[test]
fn a_blob_answer_read_in_pieces_gives_each_blob_whole() {
    runtime().block_on(async {
        let page = vec![
            Some(b"first".to_vec()),
            None,
            Some(Vec::new()),
            Some(vec![7; 300]),
        ];
        let bytes = abi::encode(&page);
        let chunks = bytes.chunks(3).map(<[u8]>::to_vec).collect();
        let read = streamed(streaming(chunks).await, page.len()).await;
        let expected: Vec<_> = page.into_iter().map(Ok).collect();
        assert_eq!(read, expected);
    });
}

#[test]
fn a_blob_answer_that_ends_before_it_brings_a_blob_is_asked_again() {
    runtime().block_on(async {
        let page = vec![Some(b"first".to_vec())];
        let whole = abi::encode(&page);
        for ended in [0, 4, whole.len() - 3] {
            let answer = streaming(vec![whole[..ended].to_vec()]).await;
            let read = streamed(answer, page.len()).await;
            let cut = Err(Failure::Transient("source_dropped"));
            assert_eq!(read, vec![cut], "ended after {ended} bytes");
        }
    });
}

async fn hold_failure_of(base: String) -> Failure {
    match synced(base).hold(None).await {
        Ok(_) => panic!("the source held a head"),
        Err(error) => error.failure(),
    }
}

#[test]
fn a_hold_the_source_fails_is_asked_again() {
    runtime().block_on(async {
        let base = answering(StatusCode::BAD_GATEWAY).await;
        let failure = hold_failure_of(base).await;
        assert_eq!(failure, Failure::Transient("source_failed"));
    });
}

#[test]
fn a_hold_whose_connection_is_refused_is_asked_again() {
    runtime().block_on(async {
        let (_unheard, base) = refusing();
        let failure = hold_failure_of(base).await;
        assert_eq!(failure, Failure::Transient("source_unreachable"));
    });
}

#[test]
fn a_hold_on_a_route_the_source_does_not_serve_is_definite() {
    runtime().block_on(async {
        let base = answering(StatusCode::NOT_FOUND).await;
        assert_eq!(hold_failure_of(base).await, Failure::Definite);
    });
}

#[test]
fn a_hold_answered_without_a_whole_head_is_definite() {
    runtime().block_on(async {
        let page = b"<!DOCTYPE html><html><body>a proxy's page</body></html>".to_vec();
        for answer in [Vec::new(), page] {
            let base = streaming(vec![answer]).await;
            assert_eq!(hold_failure_of(base).await, Failure::Definite);
        }
    });
}

#[test]
fn a_hold_whose_head_arrives_in_pieces_takes_it_whole() {
    runtime().block_on(async {
        let refusal = abi::Refusal::new(abi::reason::NOT_FOUND, "a head sent in pieces");
        let encoded = abi::encode(&Response::Refused(refusal));
        let mut framed = (encoded.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&encoded);
        let chunks = framed.chunks(3).map(<[u8]>::to_vec).collect();
        let base = streaming(chunks).await;
        let held = synced(base).hold(None).await.unwrap();
        assert_eq!(abi::encode(&held.head), encoded);
        assert_eq!(
            held.hold, None,
            "an answer with no hold header names no hold"
        );
    });
}

#[test]
fn a_hold_reads_each_line_after_its_head_and_ends_when_its_answer_does() {
    runtime().block_on(async {
        let refusal = abi::Refusal::new(abi::reason::NOT_FOUND, "a head and its lines");
        let encoded = abi::encode(&Response::Refused(refusal));
        let mut framed = (encoded.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&encoded);
        let mut chunks = vec![framed];
        for height in [7u64, 8] {
            let mut line = 8u32.to_le_bytes().to_vec();
            line.extend_from_slice(&height.to_le_bytes());
            chunks.push(line);
        }
        let base = streaming(chunks).await;
        let held = synced(base).hold(None).await.unwrap();
        held.ending.await;
    });
}

#[test]
fn a_hold_takes_its_number_from_the_answer_header() {
    runtime().block_on(async {
        let refusal = abi::Refusal::new(abi::reason::NOT_FOUND, "a numbered head");
        let encoded = abi::encode(&Response::Refused(refusal));
        let mut framed = (encoded.len() as u32).to_le_bytes().to_vec();
        framed.extend_from_slice(&encoded);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new().fallback(move || {
            let framed = framed.clone();
            async move { ([("ducktape-hold", "42")], framed) }
        });
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let held = synced(base).hold(None).await.unwrap();
        assert_eq!(abi::encode(&held.head), encoded);
        assert_eq!(held.hold, Some(42));
    });
}

fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut framed = (bytes.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(bytes);
    framed
}

fn head_at(height: u64) -> Vec<u8> {
    let genesis = node::Block::genesis(b"net", 0);
    let head = statesync::Head {
        tip: host::Tip {
            height,
            id: [height as u8; 32],
        },
        anchor: statesync::Anchor::Genesis(genesis),
        targets: std::collections::BTreeMap::new(),
    };
    framed(&abi::encode(&Response::Head(head)))
}

async fn holding(answers: Vec<Vec<Vec<u8>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let answers = Arc::new(std::sync::Mutex::new(answers.into_iter()));
    let router = axum::Router::new().fallback(move || {
        let answer = answers.lock().unwrap().next();
        async move {
            let chunks = answer.expect("the source is asked no more often than it moves");
            let parts = futures::stream::iter(chunks.into_iter().map(Ok::<_, std::io::Error>));
            axum::body::Body::from_stream(parts.chain(futures::stream::pending()))
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

#[test]
fn a_hold_past_a_height_waits_for_the_sources_word_of_a_block_above_it() {
    runtime().block_on(async {
        let line = |height: u64| framed(&height.to_le_bytes());
        let behind = vec![head_at(5), line(6), line(7), line(8)];
        let base = holding(vec![behind, vec![head_at(8)]]).await;
        let held = synced(base).hold(Some(7)).await.unwrap();
        let Response::Head(head) = held.head else {
            panic!("the source answered no head");
        };
        assert_eq!(head.tip.height, 8);
    });
}

#[test]
fn a_hold_whose_answer_ends_before_the_block_it_waits_for_is_asked_again() {
    runtime().block_on(async {
        let base = streaming(vec![head_at(5)]).await;
        let waited = synced(base).hold(Some(5)).await;
        let Err(error) = waited else {
            panic!("the source held a head");
        };
        assert_eq!(error.failure(), Failure::Transient("source_dropped"));
    });
}
