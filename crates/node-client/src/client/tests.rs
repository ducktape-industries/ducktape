use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::wire::Served;

async fn scripted(answers: Vec<(u16, Vec<u8>)>) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    tokio::spawn(async move {
        for (status, body) in answers {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut read = Vec::new();
            while !read.windows(4).any(|end| end == b"\r\n\r\n") {
                let mut chunk = [0; 1024];
                let n = stream.read(&mut chunk).await.unwrap();
                read.extend_from_slice(&chunk[..n]);
            }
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

fn ranges(lengths: &[u64], bytes: Vec<u8>) -> impl Stream<Item = Result<Served>> {
    let answer = Answer {
        layout: Layout::Ranges(lengths.iter().copied().collect()),
        ..Answer::default()
    };
    read_bytewise(answer, bytes)
}

fn framed(bytes: Vec<u8>) -> impl Stream<Item = Result<Served>> {
    read_bytewise(Answer::default(), bytes)
}

fn read_bytewise(answer: Answer, bytes: Vec<u8>) -> impl Stream<Item = Result<Served>> {
    let body: Chunks = Box::pin(futures::stream::iter(
        bytes
            .into_iter()
            .map(|byte| Ok(bytes::Bytes::from(vec![byte]))),
    ));
    futures::stream::unfold(Some(Reading { body, answer }), next_blob)
}

#[tokio::test]
async fn ranges_decode_split_bytes_missing_and_empty_records_in_order() {
    let mut wire = 3u32.to_le_bytes().to_vec();
    wire.extend_from_slice(&[1, b'a', b'b', b'c', 0, 1]);
    let read: Vec<_> = ranges(&[3, 5, 0], wire).try_collect().await.unwrap();
    assert_eq!(
        read,
        vec![
            Served::Held(b"abc".to_vec()),
            Served::Absent,
            Served::Held(Vec::new())
        ]
    );
}

#[tokio::test]
async fn a_cut_retains_completed_records_and_reports_the_unfinished_range() {
    let mut wire = 2u32.to_le_bytes().to_vec();
    wire.extend_from_slice(&[1, b'a', 1, b'b']);
    let read = ranges(&[1, 2], wire);
    futures::pin_mut!(read);
    assert_eq!(
        read.next().await.unwrap().unwrap(),
        Served::Held(b"a".to_vec())
    );
    assert!(matches!(read.next().await, Some(Err(Error::Short))));
    assert!(read.next().await.is_none());
}

#[tokio::test]
async fn a_range_answer_refuses_a_different_count_or_an_unknown_tag() {
    assert!(
        ranges(&[0], 0u32.to_le_bytes().to_vec())
            .try_collect::<Vec<_>>()
            .await
            .is_err()
    );
    let mut wire = 1u32.to_le_bytes().to_vec();
    wire.push(3);
    assert!(ranges(&[0], wire).try_collect::<Vec<_>>().await.is_err());
}

#[tokio::test]
async fn a_failed_record_carries_its_refusal_and_the_answer_goes_on_past_it() {
    let failed = Served::Failed(Refusal::new(reason::NOT_FOUND, "not held here"));
    let records = vec![
        Served::Held(b"blob 1\0a".to_vec()),
        failed.clone(),
        Served::Absent,
        Served::Held(Vec::new()),
    ];
    let read: Vec<_> = framed(abi::encode(&records)).try_collect().await.unwrap();
    assert_eq!(read, records);
    let mut wire = 2u32.to_le_bytes().to_vec();
    wire.extend(abi::encode(&failed));
    wire.extend_from_slice(&[1, b'x']);
    let read: Vec<_> = ranges(&[0, 1], wire).try_collect().await.unwrap();
    assert_eq!(read, vec![failed, Served::Held(b"x".to_vec())]);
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

fn status_at(height: u64) -> Status {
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
        .get(format!("http://{peer}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    let socket = client
        .websocket(format!("ws://{peer}/"), None)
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

fn landed_receipt(program: &str) -> Receipt {
    Receipt {
        program: program.into(),
        outcome: abi::Outcome::Applied { output: vec![1] },
        events: Vec::new(),
        nested: Vec::new(),
    }
}

#[test]
fn a_landing_answers_the_block_that_carries_the_frame_and_ages_out_past_its_window() {
    let last = 10;
    assert!(matches!(landing(4, last, None), Landing::Waiting));
    let Landing::Carried(carried) = landing(5, last, Some(landed_receipt("counter"))) else {
        panic!("the carrying block answers");
    };
    assert_eq!(carried.program, "counter");
    let at_the_edge = landing(last, last, Some(landed_receipt("counter")));
    assert!(
        matches!(at_the_edge, Landing::Carried(_)),
        "its window's last block"
    );
    assert!(matches!(landing(last, last, None), Landing::AgedOut));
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
