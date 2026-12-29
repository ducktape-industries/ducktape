use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use commonware_cryptography::ed25519::PrivateKey;

async fn request(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut read = Vec::new();
    while !read.windows(4).any(|end| end == b"\r\n\r\n") {
        let mut chunk = [0; 1024];
        let n = stream.read(&mut chunk).await.unwrap();
        read.extend_from_slice(&chunk[..n]);
    }
    read
}

async fn scripted(answers: Vec<(u16, Vec<u8>)>) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    tokio::spawn(async move {
        for (status, body) in answers {
            let (mut stream, _) = listener.accept().await.unwrap();
            request(&mut stream).await;
            counted.fetch_add(1, Ordering::SeqCst);
            let head = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&body).await.unwrap();
        }
    });
    (base, asked)
}

fn logs() -> Vec<u8> {
    abi::encode(&vec!["up".to_owned()])
}

#[tokio::test]
async fn a_client_answers_a_busy_node_and_a_refusal_to_its_caller_after_one_ask() {
    let (base, asked) = scripted(vec![(502, b"bad gateway".to_vec()), (200, logs())]).await;
    let failed = Client::new(base).logs().await.unwrap_err();
    assert!(
        matches!(failed, Error::Failed { status: 502, .. }),
        "{failed}"
    );
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    let refusal = abi::encode(&Refusal::new(reason::WRONG_STATE, "no"));
    let (base, asked) = scripted(vec![(400, refusal), (200, logs())]).await;
    let refused = Client::new(base).logs().await.unwrap_err();
    assert!(matches!(refused, Error::Refused(_)), "{refused}");
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[test]
fn a_frame_the_node_already_holds_goes_on_to_land_and_any_other_refusal_does_not() {
    let refused = |why: &str| Err::<(), _>(Error::Refused(Refusal::new(why, "seen")));
    assert!(known(refused(reason::DUPLICATE)).is_ok());
    assert!(matches!(
        known(refused(reason::WRONG_STATE)),
        Err(Error::Refused(_))
    ));
    assert!(known(Ok(3)).is_ok());
}

fn handshake(status: u16, body: Option<Vec<u8>>) -> tokio_tungstenite::tungstenite::Error {
    let response = tokio_tungstenite::tungstenite::http::Response::builder()
        .status(status)
        .body(body)
        .unwrap();
    tokio_tungstenite::tungstenite::Error::Http(response)
}

#[test]
fn a_refused_pass_takes_the_held_tip_with_it_only_while_no_other_request_renewed_them() {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
    let client = Client::new("http://127.0.0.1:1").asking_as(PrivateKey::from_seed(1));
    *client.held_pass() = Some("aged".to_owned());
    client.heard_status(&status_at(5));
    let anchor = abi::encode(&Refusal::new(reason::ANCHOR, "aged out"));
    let refused = handshake_refused(handshake(400, Some(anchor)));
    assert!(
        matches!(&refused, Error::Refused(refusal) if refusal.reason == reason::ANCHOR),
        "{refused}"
    );
    assert!(client.stale(&refused, sent_pass("aged")));
    assert!(
        client.held_pass().is_none(),
        "the first refused drops the pass it sent"
    );
    assert!(
        client.held_anchor().is_none(),
        "and the tip held beside it, whatever its height"
    );
    client.heard_status(&status_at(300));
    *client.held_pass() = Some("fresh".to_owned());
    assert!(
        client.stale(&refused, sent_pass("aged")),
        "the second, in flight on the same pass, tries again too"
    );
    assert!(
        client.held_pass().as_deref() == Some("fresh") && client.held_anchor().is_some(),
        "and keeps the pass and the tip the first one renewed"
    );
    let other = handshake_refused(handshake(
        400,
        Some(abi::encode(&Refusal::new(reason::WRONG_STATE, "no"))),
    ));
    assert!(!client.stale(&other, sent_pass("fresh")));
    assert!(
        !client.stale(&refused, Sent::default()),
        "a request that sent no pass and no anchor is not stale"
    );
}

fn sent_pass(frame: &str) -> Sent {
    Sent {
        pass: Some(frame.to_owned()),
        anchor: None,
    }
}

fn tip(height: u64) -> Tip {
    Tip {
        height,
        id: [height as u8; 32],
    }
}

pub(super) fn status_at(height: u64) -> Status {
    Status {
        network: "n".to_owned(),
        time: 0,
        block_time_ms: 1000,
        epoch_length: 64,
        height,
        tip: tip(height).id,
        root: abi::Root([0; 32]),
        epoch: 0,
        identity: Vec::new(),
        contract: 0,
        genesis: [0; 32],
        roles: abi::Roles::default(),
    }
}

#[tokio::test]
async fn a_signed_client_reads_status_once_and_anchors_every_later_read_at_the_tip_it_holds() {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
    let none: Vec<Entry> = Vec::new();
    let (base, asked) = scripted(vec![
        (200, abi::encode(&status_at(5))),
        (200, abi::encode(&none)),
        (200, abi::encode(&none)),
        (200, abi::encode(&none)),
    ])
    .await;
    let client = Client::new(base).asking_as(PrivateKey::from_seed(1));
    let scan = Scan {
        lo: Vec::new(),
        hi: None,
        reverse: false,
        limit: Some(1),
    };
    for _ in 0..3 {
        let read = client.scan(Layer::Confirmed, "p", &scan).await.unwrap();
        assert!(read.is_empty());
    }
    assert_eq!(
        asked.load(Ordering::SeqCst),
        4,
        "one status for the first read, then each read is one request"
    );
    assert!(
        client
            .held_anchor()
            .as_ref()
            .is_some_and(|anchor| anchor.tip == tip(5))
    );
}

#[tokio::test]
async fn a_held_pass_that_aged_out_is_signed_again_at_the_tip_the_node_is_at_now() {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
    let heard_before_the_refusal = [None, Some(20)];
    for heard in heard_before_the_refusal {
        let (base, asked) = scripted(vec![
            (200, abi::encode(&status_at(5))),
            (200, logs()),
            (400, abi::encode(&Refusal::new(reason::ANCHOR, "aged out"))),
            (200, abi::encode(&status_at(300))),
            (200, logs()),
        ])
        .await;
        let client = Client::new(base).asking_as(PrivateKey::from_seed(1));
        client.logs().await.unwrap();
        if let Some(height) = heard {
            let head = Head {
                height,
                id: tip(height).id,
                time: 0,
            };
            heard_head(&client.anchor, &head);
        }
        client.logs().await.unwrap();
        assert_eq!(asked.load(Ordering::SeqCst), 5, "heard {heard:?}");
        let held = client.held_anchor().clone().unwrap();
        assert_eq!(held.tip, tip(300), "heard {heard:?}");
    }
}

#[test]
fn a_head_moves_the_held_anchor_forward_only_once_a_status_named_the_network() {
    let client = Client::new("http://127.0.0.1:1");
    let head = |height: u64| Head {
        height,
        id: tip(height).id,
        time: 0,
    };
    heard_head(&client.anchor, &head(7));
    assert!(
        client.held_anchor().is_none(),
        "a head alone names no network to sign under"
    );
    client.heard_status(&status_at(5));
    heard_head(&client.anchor, &head(7));
    heard_head(&client.anchor, &head(6));
    let held = client.held_anchor().clone().unwrap();
    assert_eq!(held.tip, tip(7), "an older head leaves the newer tip held");
    assert_eq!(held.network, "n");
    client.heard_status(&status_at(6));
    assert_eq!(client.held_anchor().as_ref().unwrap().tip, tip(7));
}

#[test]
fn a_read_refused_for_its_anchor_drops_the_tip_it_was_signed_at_and_no_other() {
    let client = Client::new("http://127.0.0.1:1");
    client.heard_status(&status_at(5));
    let anchor = abi::encode(&Refusal::new(reason::ANCHOR, "aged out"));
    let refused = handshake_refused(handshake(400, Some(anchor)));
    let at = |height: u64| Sent {
        pass: None,
        anchor: Some(tip(height)),
    };
    assert!(
        client.stale(&refused, at(4)),
        "a read signed at an older tip asks again"
    );
    assert!(
        client.held_anchor().is_some(),
        "and leaves the newer tip held"
    );
    assert!(client.stale(&refused, at(5)));
    assert!(
        client.held_anchor().is_none(),
        "the tip it was signed at is dropped"
    );
}

#[test]
fn a_socket_answered_busy_or_without_a_refusal_stays_a_socket_error() {
    for (status, body) in [(503, None), (400, None), (502, Some(b"x".to_vec()))] {
        let error = handshake_refused(handshake(status, body));
        assert!(matches!(error, Error::Ws(_)), "{status}: {error}");
    }
}

#[test]
fn a_stream_the_node_ended_or_dropped_is_asked_again_and_one_it_does_not_serve_is_not() {
    use tokio_tungstenite::tungstenite::Error as Ws;
    let untrusted = rustls::Error::General("unknown issuer".to_owned());
    let untrusted = std::io::Error::new(std::io::ErrorKind::InvalidData, untrusted);
    let gone = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    let session = crate::wire::follows::Ended::Lost("the node closed the session".to_owned());
    for (error, transient) in [
        (follows::ended(session), Some("source_dropped")),
        (Error::Closed, Some("source_dropped")),
        (Ws::ConnectionClosed.into(), Some("source_dropped")),
        (Ws::Io(gone).into(), Some("source_dropped")),
        (handshake(503, None).into(), Some("source_failed")),
        (handshake(404, None).into(), None),
        (Ws::Io(untrusted).into(), None),
    ] {
        assert_eq!(error.transient(), transient, "{error}");
    }
}

#[tokio::test]
async fn a_health_names_the_block_it_counts_from_and_the_lists_it_wants() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(format!("http://{}", listener.local_addr().unwrap()));
    let lists = ["runs", "stored"].map(str::to_owned);
    let answered = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        let asked = String::from_utf8(request(&mut stream).await).unwrap();
        let answer = b"HTTP/1.1 200 X\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}";
        stream.write_all(answer).await.unwrap();
        asked.lines().next().unwrap().to_owned()
    };
    let (health, asked) = tokio::join!(client.health(Some(9), &lists), answered);
    assert_eq!(health.unwrap(), (StatusCode::OK, b"{}".to_vec()));
    assert_eq!(
        asked,
        "GET /v1/health?since=9&counted=runs%2Cstored HTTP/1.1"
    );
}

#[tokio::test]
async fn a_health_is_the_nodes_own_answer_and_a_refused_reader_is_told_apart_from_it() {
    let no_such_block = br#"{"error":"block 9 is not kept"}"#.to_vec();
    let refused = Refusal::new(reason::UNAUTHORIZED, "only people here read");
    let (base, asked) = scripted(vec![
        (200, b"{}".to_vec()),
        (400, no_such_block.clone()),
        (400, abi::encode(&refused)),
    ])
    .await;
    let client = Client::new(base);
    assert_eq!(
        client.health(None, &[]).await.unwrap(),
        (StatusCode::OK, b"{}".to_vec())
    );
    assert_eq!(
        client.health(Some(9), &[]).await.unwrap(),
        (StatusCode::BAD_REQUEST, no_such_block)
    );
    let outside = client.health(None, &[]).await;
    assert!(matches!(outside, Err(Error::Refused(why)) if why == refused));
    assert_eq!(asked.load(Ordering::SeqCst), 3);
}

#[test]
fn a_health_answer_names_its_build_and_anything_else_names_none() {
    let answer = |commit: Option<&str>| {
        let mut health = crate::wire::health::Health::default();
        health.build.commit = commit.map(str::to_owned);
        serde_json::to_vec(&health).unwrap()
    };
    assert_eq!(
        built(&answer(Some("141006b4"))),
        Some("141006b4".to_string())
    );
    assert_eq!(built(&answer(None)), None);
    assert_eq!(built(b"not json"), None);
}

#[test]
fn a_part_ends_at_the_last_entry_it_holds_whole_or_at_the_slice_when_an_entry_outgrows_it() {
    let slice = PUT_SLICE_BYTES;
    let total = 3 * slice;
    let entry_ends = [slice / 2, slice + 10, total];
    assert_eq!(part_end(&entry_ends, 0, total), slice / 2);
    assert_eq!(part_end(&entry_ends, slice / 2, total), slice + 10);
    assert_eq!(part_end(&entry_ends, slice + 10, total), 2 * slice + 10);
    assert_eq!(part_end(&entry_ends, 2 * slice + 10, total), total);
    assert_eq!(part_end(&entry_ends, slice / 4, total), slice + 10);
}

#[tokio::test]
async fn a_put_reads_its_file_a_piece_at_a_time() {
    use futures::TryStreamExt as _;
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("sent");
    let piece = blob::PIECE_BYTES as usize;
    let bytes: Vec<u8> = (0..2 * piece + 9).map(|n| (n % 251) as u8).collect();
    std::fs::write(&path, &bytes).unwrap();
    let span = file_span(path, 5, bytes.len() as u64).await.unwrap();
    let read: Vec<bytes::Bytes> = span.try_collect().await.unwrap();
    let sizes: Vec<usize> = read.iter().map(bytes::Bytes::len).collect();
    assert_eq!(sizes, [piece, piece, 4]);
    assert_eq!(read.concat(), bytes[5..]);
}

#[tokio::test]
async fn a_socket_carries_its_read_pass_in_its_handshake_header_and_never_in_its_url() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    let (asked, handshake) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        while !read.windows(4).any(|end| end == b"\r\n\r\n") {
            let mut chunk = [0; 1024];
            let n = socket.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
        }
        asked.send(String::from_utf8(read).unwrap()).unwrap();
    });
    let client = Client::new(format!("http://{peer}"));
    *client.held_pass() = Some("abcd".to_owned());
    let key = <PrivateKey as commonware_cryptography::Signer>::from_seed(1);
    let client = client.asking_as(key);
    let refused = client.changes("chat").await;
    assert!(refused.is_err());
    let handshake = handshake.await.unwrap();
    let (line, headers) = handshake.split_once("\r\n").unwrap();
    assert_eq!(line, "GET /v1/changes/chat HTTP/1.1");
    assert!(headers.contains("ducktape-read: abcd\r\n"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_kept_alive_client_has_the_os_probe_both_its_http_and_its_websocket_sockets() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut http, _) = listener.accept().await.unwrap();
        let mut read = Vec::new();
        while !read.windows(4).any(|end| end == b"\r\n\r\n") {
            let mut chunk = [0; 1024];
            let n = http.read(&mut chunk).await.unwrap();
            read.extend_from_slice(&chunk[..n]);
        }
        http.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
            .await
            .unwrap();
        let (socket, _) = listener.accept().await.unwrap();
        let socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let _held = (http, socket);
        std::future::pending::<()>().await
    });
    let keepalive = Keepalive {
        idle: Duration::from_secs(41),
        interval: Duration::from_secs(43),
    };
    let client = Client::using(
        reqwest::Client::builder(),
        format!("http://{peer}"),
        keepalive,
    )
    .unwrap();
    let answered = client
        .http()
        .unwrap()
        .get(format!("http://{peer}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    let socket = client
        .websocket(format!("ws://{peer}/"), None, None)
        .await
        .unwrap();
    let probed = (true, keepalive.idle, keepalive.interval);
    assert_eq!(keepalives_to(peer), vec![probed, probed]);
    drop(socket);
}

#[cfg(target_os = "linux")]
fn keepalives_to(peer: std::net::SocketAddr) -> Vec<(bool, Duration, Duration)> {
    use std::os::fd::{BorrowedFd, RawFd};
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<RawFd>().ok())
        .filter_map(|fd| {
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            let socket = socket2::SockRef::from(&fd);
            let reaches = socket.peer_addr().ok()?.as_socket() == Some(peer);
            reaches.then(|| {
                (
                    socket.keepalive().unwrap(),
                    socket.tcp_keepalive_time().unwrap(),
                    socket.tcp_keepalive_interval().unwrap(),
                )
            })
        })
        .collect()
}

fn found_at(height: u64, program: &str) -> TxFound {
    let receipt = Receipt {
        program: program.into(),
        outcome: abi::Outcome::Applied { output: vec![1] },
        events: Vec::new(),
        nested: Vec::new(),
    };
    TxFound {
        located: Some(Located {
            height,
            position: 0,
            time: 0,
            tx: wire::Tx {
                hash: [0; 32],
                signer: Vec::new(),
                anchor: abi::chain::Tip {
                    height: 0,
                    id: [0; 32],
                },
                target: String::new(),
                size: 0,
                payload: None,
                receipt: Some(receipt),
            },
        }),
        covers: None,
    }
}

fn found_nowhere(through: Option<u64>) -> TxFound {
    TxFound {
        located: None,
        covers: through.map(|through| wire::Covers { from: 1, through }),
    }
}

#[test]
fn a_landing_answers_the_block_that_carries_the_frame_and_ages_out_past_its_window() {
    let last = 10;
    let waits = |head, through| {
        matches!(
            landing(head, last, found_nowhere(through)),
            Landing::Waiting
        )
    };
    assert!(waits(4, Some(4)));
    let Landing::Carried(height, carried) = landing(7, last, found_at(5, "counter")) else {
        panic!("the carrying block answers");
    };
    assert_eq!((height, carried.program.as_str()), (5, "counter"));
    let at_the_edge = landing(last, last, found_at(last, "counter"));
    assert!(
        matches!(at_the_edge, Landing::Carried(..)),
        "its window's last block"
    );
    assert!(
        waits(last, Some(last - 1)),
        "the head is told before its block was looked through"
    );
    for through in [Some(last), None] {
        let past = landing(last, last, found_nowhere(through));
        assert!(matches!(past, Landing::AgedOut));
    }
}

#[tokio::test]
async fn what_a_node_pushes_waits_in_the_socket_while_its_reader_does_not_read() {
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    const PUSHES: usize = 64;
    let (near, far) = tokio::io::duplex(1 << 10);
    let socket = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    let mut node = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
    let mut heard = pushes::<Vec<u8>>(Box::new(socket));
    let push = vec![7; 1 << 10];
    let pushing = async {
        for _ in 0..PUSHES {
            let push = Message::Binary(abi::encode(&push));
            futures::SinkExt::send(&mut node, push).await.unwrap();
        }
    };
    let mut pushing = Box::pin(pushing);
    for _ in 0..4 * PUSHES {
        assert!(futures::poll!(&mut pushing).is_pending(), "nothing reads");
        tokio::task::yield_now().await;
    }
    let reading = async {
        for _ in 0..PUSHES {
            assert_eq!(heard.next().await.unwrap().unwrap(), push);
        }
    };
    futures::join!(pushing, reading);
}

#[tokio::test]
async fn a_nodes_ping_is_answered_while_the_reader_of_its_pushes_awaits_something_else() {
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::protocol::Role;

    let (near, far) = tokio::io::duplex(1 << 10);
    let socket = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    let mut node = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
    let _unread = pushes::<Vec<u8>>(Box::new(socket));
    let height = b"height".to_vec();
    let ping = Message::Ping(height.clone());
    futures::SinkExt::send(&mut node, ping).await.unwrap();
    let answered = node.next().await.unwrap().unwrap();
    assert_eq!(answered, Message::Pong(height));
}

#[tokio::test]
async fn a_nodes_heads_are_heard_over_a_stream_already_open_to_it() {
    let (near, far) = tokio::io::duplex(1 << 10);
    let head = Head {
        height: 7,
        id: [1; 32],
        time: 3,
    };
    let node = async {
        let mut node = tokio_tungstenite::accept_async(far).await.unwrap();
        let told = Message::Binary(abi::encode(&head));
        futures::SinkExt::send(&mut node, told).await.unwrap();
    };
    let hearing = async {
        let mut heads = heads_over(near).await.unwrap();
        assert_eq!(heads.next().await.unwrap().unwrap(), head);
        assert!(!matches!(heads.next().await, Some(Ok(_))));
    };
    futures::join!(node, hearing);
}
