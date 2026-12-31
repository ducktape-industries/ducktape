use std::net::SocketAddr;

use abi::role::halo::Servers;

use super::*;
use crate::placed::beyond::tests::seen_at;
use crate::placed::counting::{Counting, Whose};
use crate::placed::outside::Outside;
use crate::placed::outside::tests::{MEGABYTE, always_with_left};

fn reach(powers: &[Capability], servers: Servers) -> Reach {
    Reach::of(Arc::new(Given {
        powers: powers.to_vec(),
        servers: Open::of(&servers),
        ..Given::default()
    }))
}

fn outside() -> Reach {
    reach(&[Capability::Http], Servers::Every)
}

fn loopback() -> Reach {
    reach(&[Capability::Loopback], Servers::Every)
}

fn asker() -> Asker {
    Counting::default().asker("model")
}

fn unbounded() -> Held {
    Arc::new(connections::Connections::default()).open(0)
}

fn unasked() -> Pool {
    Pool::new(seen_at(&[]), asker())
}

#[test]
fn an_address_this_computer_is_seen_at_is_refused_before_anything_is_sent() {
    let beyond = seen_at(&["8.8.4.4"]);
    let asked = url_within(&outside(), &beyond, "http://8.8.4.4:8080/admin").unwrap_err();
    assert_eq!(asked.reason, reason::INVALID_INPUT);
    assert_eq!(
        asked.sentence,
        "http://8.8.4.4:8080/admin is not a public address outside this computer's own network"
    );
}

#[test]
fn a_router_learned_after_the_client_was_built_is_refused_from_then_on() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let told = seen.clone();
    let seen_at = Arc::new(move || told.lock().unwrap().clone());
    let pool = Pool::new(Beyond::new(|| Ok(Vec::new()), seen_at), asker());
    let router: IpAddr = "8.8.4.4".parse().unwrap();
    let built = pool.beyond.clone();
    assert!(built.holds(router));
    seen.lock().unwrap().push(router);
    assert!(!built.holds(router));
}

#[test]
fn a_private_literal_is_refused_before_anything_is_sent() {
    let beyond = seen_at(&[]);
    for target in [
        "http://127.0.0.1:8200/v1/secret",
        "http://[::1]/",
        "https://10.0.0.5/",
        "http://168.63.129.16/machine?comp=goalstate",
    ] {
        let refusal = url_within(&outside(), &beyond, target).unwrap_err();
        assert_eq!(refusal.reason, reason::INVALID_INPUT, "{target}");
    }
    assert!(url_within(&outside(), &beyond, "https://api.example.com/v1").is_ok());
}

#[test]
fn a_server_on_loopback_is_reached_by_the_grant_that_names_it_and_nothing_else_is() {
    let beyond = seen_at(&[]);
    let on_loopback = [
        "http://127.0.0.1:8080/v1/models",
        "http://127.8.8.8:8080/",
        "http://[::1]:8080/",
        "http://[::ffff:127.0.0.1]:8080/",
    ];
    let elsewhere = [
        "http://192.168.1.5:8080/",
        "http://169.254.169.254/",
        "http://0.0.0.0:8080/",
        "http://[fe80::1]:8080/",
    ];
    let both = reach(&[Capability::Http, Capability::Loopback], Servers::Every);
    for target in on_loopback {
        for reach in [&loopback(), &both] {
            assert!(url_within(reach, &beyond, target).is_ok(), "{target}");
        }
        let every_other: Vec<Capability> = (Capability::ALL.into_iter())
            .filter(|grant| *grant != Capability::Loopback)
            .collect();
        let refused =
            url_within(&reach(&every_other, Servers::Every), &beyond, target).unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{target}");
    }
    for target in elsewhere {
        let refused = url_within(&loopback(), &beyond, target).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{target}");
        let refused = url_within(&both, &beyond, target).unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{target}");
    }
    for target in ["https://1.1.1.1/", "https://api.example.com/v1"] {
        let refused = url_within(&loopback(), &beyond, target).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{target}");
        assert!(url_within(&both, &beyond, target).is_ok(), "{target}");
    }
}

#[test]
fn a_program_calls_the_servers_its_owner_named_and_none_beside_them() {
    let beyond = seen_at(&[]);
    let one = Servers::These(vec!["127.0.0.1:26659".to_owned()]);
    let named = [Capability::Http, Capability::Loopback];
    for reach in [reach(&named, one.clone()), reach(&named[1..], one)] {
        for target in [
            "http://127.0.0.1:26659/health",
            "http://[::ffff:127.0.0.1]:26659/",
        ] {
            assert!(url_within(&reach, &beyond, target).is_ok(), "{target}");
        }
        for target in [
            "http://127.0.0.1:26657/",
            "http://127.0.0.2:26659/",
            "http://[::1]:26659/",
            "http://127.0.0.1/",
        ] {
            let refused = url_within(&reach, &beyond, target).unwrap_err();
            assert_eq!(refused.reason, reason::UNAUTHORIZED, "{target}");
        }
    }
}

#[tokio::test]
async fn a_server_on_loopback_answers_a_placement_granted_it() {
    use axum::{Router, routing::get};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route("/v1/models", get(|| async { "a model" }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let head = http::Head {
        method: http::Method::Get,
        target: format!("http://{address}/v1/models"),
        headers: Vec::new(),
    };
    let ask = abi::encode(&(head, Vec::<u8>::new()));
    let (pool, held) = (unasked(), unbounded());
    let answered = fetched(&pool, loopback(), &ask, &held).await.unwrap();
    let answer: http::Response = abi::decode(&answered).unwrap();
    assert_eq!((answer.status, answer.body), (200, b"a model".to_vec()));
    server.abort();
}

#[tokio::test]
async fn an_answer_read_whole_ends_its_run_once_it_is_more_than_this_computer_has_left() {
    use axum::{Router, body::Body, routing::get};

    const PIECE: &[u8] = &[b'a'; 64 << 10];
    let sent_in_all = 64 * MEGABYTE as usize;
    let much = move || async move {
        let pieces = (0..sent_in_all / PIECE.len()).map(|_| Ok::<_, std::io::Error>(PIECE));
        Body::from_stream(futures::stream::iter(pieces))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = Router::new().route("/", get(much));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let head = http::Head {
        method: http::Method::Get,
        target: format!("http://{address}/"),
        headers: Vec::new(),
    };
    let ask = abi::encode(&(head, Vec::<u8>::new()));
    let computer = always_with_left(4 * MEGABYTE);
    let (outside, pool) = (Outside::new(computer.clone(), "egress"), unasked());
    let run = async {
        let held = outside.asks();
        let read = fetched(&pool, loopback(), &ask, &held).await;
        read.map(drop).map_err(|refusal| refusal.sentence)
    };
    let why = outside.ended_for_room(run).await.unwrap_err();
    assert!(why.contains("no more room"), "{why}");
    assert_eq!(computer.held().0, 0);
    server.abort();
}

#[tokio::test]
async fn a_connection_is_counted_as_it_opens_and_not_for_each_request_it_carries() {
    use axum::{Router, routing::get};

    let connects = |counting: &Counting| {
        let asked = counting.asked(Whose::Everyones);
        let named: Vec<_> = asked.iter().map(|ask| ask.ask.as_str()).collect();
        assert_eq!(named, [HTTP_CONNECT]);
        (asked[0].answered, asked[0].refused, asked[0].waiting)
    };
    let asking = |address: SocketAddr| {
        let head = http::Head {
            method: http::Method::Get,
            target: format!("http://{address}/"),
            headers: Vec::new(),
        };
        abi::encode(&(head, Vec::<u8>::new()))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = asking(listener.local_addr().unwrap());
    let router = Router::new().route("/", get(|| async { "here" }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let counting = Counting::default();
    let pool = Pool::new(seen_at(&[]), counting.asker("model"));
    let held = unbounded();
    for _ in 0..2 {
        fetched(&pool, loopback(), &here, &held).await.unwrap();
    }
    assert_eq!(connects(&counting), (1, 0, 0));
    let unheard = tokio::net::TcpSocket::new_v4().unwrap();
    unheard.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let nowhere = asking(unheard.local_addr().unwrap());
    let refused = fetched(&pool, loopback(), &nowhere, &held).await;
    assert!(refused.is_err());
    assert_eq!(connects(&counting), (2, 1, 0));
    server.abort();
}

#[tokio::test]
async fn a_stream_tells_when_its_head_and_its_newest_chunk_came_for_as_long_as_it_is_open() {
    let streams = Streams::default();
    let talking = held(&streams, 0);
    let ask = abi::encode(&0u64);
    let told = || {
        let told: Open<http::Pace> = abi::decode(&pace(&ask, &streams).unwrap()).unwrap();
        told.read().unwrap()
    };
    assert_eq!(told().newest_us, None);
    let mut newest = told().head_us;
    for _ in 0..2 {
        tokio::time::sleep(Duration::from_millis(2)).await;
        let chunk = bytes::Bytes::from_static(b"hi");
        talking.unbounded_send(Ok(chunk)).unwrap();
        next_chunk(&ask, &streams).await.unwrap();
        let now = told().newest_us.unwrap();
        assert!(now > newest, "{now} after {newest}");
        newest = now;
    }
    drop(talking);
    let ended = next_chunk(&ask, &streams).await.unwrap();
    assert_eq!(ended, abi::encode(&None::<Vec<u8>>));
    let over = pace(&ask, &streams).unwrap_err();
    assert_eq!(over.reason, reason::NOT_FOUND);
}

#[tokio::test]
async fn what_an_open_stream_may_hold_unread_counts_until_it_ends() {
    let computer = always_with_left(100 * MEGABYTE);
    let outside = Outside::new(computer.clone(), "egress");
    let streams = Streams::default();
    let talking = held_by(&outside.asks(), &streams, 0);
    assert_eq!(computer.held().0, u64::from(MOST_UNREAD));
    drop(talking);
    next_chunk(&abi::encode(&0u64), &streams).await.unwrap();
    assert_eq!(computer.held().0, 0);
}

#[derive(Debug, thiserror::Error)]
#[error("error sending request for url (https://api.example.com/v1)")]
struct Sending(#[source] Closed);

#[derive(Debug, thiserror::Error)]
#[error("connection closed before message completed")]
struct Closed;

#[test]
fn a_refusal_keeps_every_cause_of_the_error_that_made_it() {
    let refusal = refused(&Sending(Closed));
    let told = "error sending request for url (https://api.example.com/v1): connection closed before message completed";
    assert_eq!(
        (refusal.reason.as_str(), refusal.sentence.as_str()),
        (reason::WRONG_STATE, told)
    );
}

type Talking = futures::channel::mpsc::UnboundedSender<std::io::Result<bytes::Bytes>>;

fn held(streams: &Streams, stream: u64) -> Talking {
    held_by(&unbounded(), streams, stream)
}

fn held_by(held: &Held, streams: &Streams, stream: u64) -> Talking {
    let (send, chunks) = futures::channel::mpsc::unbounded();
    let body = reqwest::Body::wrap_stream(chunks);
    let response = reqwest::Response::from(axum::http::Response::new(body));
    let kept = streams.keep(held, Instant::now(), response, None);
    let opened: http::Opened = abi::decode(&kept).unwrap();
    assert_eq!(opened.stream, stream);
    send
}

#[tokio::test]
async fn a_stream_is_let_go_once_its_computers_owner_lets_the_program_call_its_server_no_more() {
    use reqwest::ResponseBuilderExt as _;
    let streams = Streams::default();
    let (talking, chunks) = futures::channel::mpsc::unbounded::<std::io::Result<bytes::Bytes>>();
    let here = Url::parse("http://127.0.0.1:26659/events").unwrap();
    let answer = axum::http::Response::builder().url(here);
    let answer = answer.body(reqwest::Body::wrap_stream(chunks)).unwrap();
    streams.keep(&unbounded(), Instant::now(), answer.into(), None);
    let next = abi::encode(&0u64);
    let calls = |server: &str| {
        let named = Servers::These(vec![server.to_owned()]);
        reach(&[Capability::Http, Capability::Loopback], named)
    };
    talking
        .unbounded_send(Ok(bytes::Bytes::from_static(b"hi")))
        .unwrap();
    let hi = next_within(calls("127.0.0.1:26659"), &next, &streams).await;
    assert_eq!(hi.unwrap(), abi::encode(&Some(b"hi".to_vec())));
    let gone = next_within(calls("127.0.0.1:8080"), &next, &streams).await;
    let refusal = gone.unwrap_err().refusal();
    assert_eq!(refusal.reason, reason::UNAUTHORIZED);
    assert!(talking.is_closed(), "the request goes with its stream");
}

#[tokio::test]
async fn a_request_no_connection_opened_for_is_told_apart_from_one_cut_after_it_was_sent() {
    use tokio::io::AsyncReadExt;
    let asking = |address: SocketAddr| {
        let head = http::Head {
            method: http::Method::Get,
            target: format!("http://example.test:{}/", address.port()),
            headers: Vec::new(),
        };
        (resolving(address), abi::encode(&(head, Vec::<u8>::new())))
    };
    let streams = Streams::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (pool, ask) = asking(listener.local_addr().unwrap());
    let cut = async {
        let (mut server, _) = listener.accept().await.unwrap();
        server.read_u8().await.unwrap();
    };
    let held = unbounded();
    let (sent, ()) = tokio::join!(opened(&pool, outside(), &ask, &streams, &held), cut);
    assert_eq!(sent.unwrap_err().reason, reason::WRONG_STATE);
    let unheard = tokio::net::TcpSocket::new_v4().unwrap();
    unheard.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let (pool, ask) = asking(unheard.local_addr().unwrap());
    let refused = opened(&pool, outside(), &ask, &streams, &held)
        .await
        .unwrap_err();
    assert_eq!(refused.reason, reason::NOT_FOUND, "{}", refused.sentence);
}

#[tokio::test]
async fn a_stream_waiting_for_its_next_chunk_holds_up_no_other_stream() {
    let streams = Streams::default();
    let _quiet = held(&streams, 0);
    let talking = held(&streams, 1);
    talking
        .unbounded_send(Ok(bytes::Bytes::from_static(b"hi")))
        .unwrap();
    let (quiet, talked) = (abi::encode(&0u64), abi::encode(&1u64));
    let waiting = next_chunk(&quiet, &streams);
    futures::pin_mut!(waiting);
    let answered = tokio::select! {
        _ = &mut waiting => unreachable!("stream 0 has no chunk yet"),
        answered = next_chunk(&talked, &streams) => answered.unwrap(),
    };
    assert_eq!(answered, abi::encode(&Some(b"hi".to_vec())));
}

const GONE_AT: u64 = 7;

fn to(listener: &tokio::net::TcpListener) -> Request {
    let head = http::Head {
        method: http::Method::Get,
        target: format!("http://{}/", listener.local_addr().unwrap()),
        headers: Vec::new(),
    };
    (head, Vec::new())
}

async fn asked(listener: &tokio::net::TcpListener) -> tokio::net::TcpStream {
    use tokio::io::AsyncReadExt as _;

    let (mut server, _) = listener.accept().await.unwrap();
    let mut heard = Vec::new();
    while !heard.ends_with(b"\r\n\r\n") {
        heard.push(server.read_u8().await.unwrap());
    }
    server
}

async fn left(mut server: tokio::net::TcpStream) {
    use tokio::io::AsyncReadExt as _;

    let more = server.read(&mut [0; 1]).await;
    assert!(!more.is_ok_and(|read| read > 0));
}

/// A stream open for a row, whose server said "hi" and no more: its end of the connection, the ask for the
/// stream's next chunk, and what makes the row go.
struct ForARow {
    server: tokio::net::TcpStream,
    next: Vec<u8>,
    row: tokio::sync::oneshot::Sender<u64>,
}

async fn open_for_a_row(streams: &Streams) -> ForARow {
    use tokio::io::AsyncWriteExt as _;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (row, gone) = tokio::sync::oneshot::channel::<u64>();
    let (pool, held) = (unasked(), unbounded());
    let opening = opened_while(
        &pool,
        loopback(),
        to(&listener),
        streams,
        &held,
        gone.map(|gone| gone.unwrap()),
    );
    let serving = async {
        let mut server = asked(&listener).await;
        let head = b"HTTP/1.1 200 OK\r\ncontent-length: 9\r\n\r\nhi";
        server.write_all(head).await.unwrap();
        server
    };
    let (opened, server) = tokio::join!(opening, serving);
    let opened: http::Opened = abi::decode(&opened.unwrap()).unwrap();
    let next = abi::encode(&opened.stream);
    let hi = next_chunk(&next, streams).await.unwrap();
    assert_eq!(hi, abi::encode(&Some(b"hi".to_vec())));
    ForARow { server, next, row }
}

#[tokio::test]
async fn a_request_whose_server_never_answers_is_let_go_as_its_row_goes() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (row, gone) = tokio::sync::oneshot::channel::<u64>();
    let (pool, streams, held) = (unasked(), Streams::default(), unbounded());
    let opening = opened_while(
        &pool,
        loopback(),
        to(&listener),
        &streams,
        &held,
        gone.map(|gone| gone.unwrap()),
    );
    let serving = async {
        let server = asked(&listener).await;
        row.send(GONE_AT).unwrap();
        left(server).await;
    };
    let (opened, ()) = tokio::join!(opening, serving);
    assert!(matches!(opened, Err(Failed::LetGo(GONE_AT))));
}

#[tokio::test]
async fn a_stream_is_let_go_as_its_row_goes_and_the_others_of_its_run_go_on() {
    use tokio::io::AsyncWriteExt as _;

    let streams = Streams::default();
    let ForARow { server, next, row } = open_for_a_row(&streams).await;
    let mut standing = open_for_a_row(&streams).await;
    let going = async {
        row.send(GONE_AT).unwrap();
        left(server).await;
    };
    let (waited, ()) = tokio::join!(next_chunk(&next, &streams), going);
    assert!(matches!(waited, Err(Failed::LetGo(GONE_AT))));
    let after = next_chunk(&next, &streams).await;
    assert!(matches!(after, Err(Failed::LetGo(GONE_AT))));
    standing.server.write_all(b"there").await.unwrap();
    let more = next_chunk(&standing.next, &streams).await.unwrap();
    assert_eq!(more, abi::encode(&Some(b"there".to_vec())));
}

#[tokio::test]
async fn a_stream_no_run_waits_on_is_let_go_as_its_row_goes() {
    let streams = Streams::default();
    let open = open_for_a_row(&streams).await;
    open.row.send(GONE_AT).unwrap();
    left(open.server).await;
    let after = next_chunk(&open.next, &streams).await;
    assert!(matches!(after, Err(Failed::LetGo(GONE_AT))));
}

#[tokio::test]
async fn a_stream_whose_row_stands_ends_with_its_run() {
    let streams = Streams::default();
    let ForARow {
        server, row: _row, ..
    } = open_for_a_row(&streams).await;
    drop(streams);
    left(server).await;
}

#[cfg(target_os = "linux")]
fn probing_of_the_socket_at(local: SocketAddr) -> (bool, Duration, Duration, u32) {
    use std::os::fd::FromRawFd;
    for entry in std::fs::read_dir("/proc/self/fd").unwrap() {
        let Ok(raw) = entry.unwrap().file_name().to_string_lossy().parse::<i32>() else {
            continue;
        };
        // SAFETY: ManuallyDrop never closes the fd; it is only queried, and one closed meanwhile answers an error.
        let socket = std::mem::ManuallyDrop::new(unsafe { std::net::TcpStream::from_raw_fd(raw) });
        let is_the_socket = socket.local_addr().ok() == Some(local);
        if is_the_socket {
            let keepalive = rustix::net::sockopt::socket_keepalive(&*socket).unwrap();
            let idle = rustix::net::sockopt::tcp_keepidle(&*socket).unwrap();
            let interval = rustix::net::sockopt::tcp_keepintvl(&*socket).unwrap();
            let user_timeout = rustix::net::sockopt::tcp_user_timeout(&*socket).unwrap();
            return (keepalive, idle, interval, user_timeout);
        }
    }
    panic!("no socket of this process is bound at {local}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_request_waiting_for_its_answer_is_probed_by_keepalive_and_keeps_no_user_timeout() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let pool = unasked();
    let Ok(client) = pool.client().await else {
        panic!("the placed http client builds");
    };
    let asked = tokio::spawn(client.get(format!("http://{address}/")).send());
    let (mut server, peer) = listener.accept().await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(server.read_u8().await.unwrap());
    }
    assert_eq!(
        probing_of_the_socket_at(peer),
        (
            true,
            Keepalive::CHROMIUM.idle,
            Keepalive::CHROMIUM.interval,
            0
        )
    );
    let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n";
    server.write_all(answer).await.unwrap();
    assert_eq!(asked.await.unwrap().unwrap().status(), 200);
}

const HTTP2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
const HEADERS: u8 = 1;
const SETTINGS: u8 = 4;
const PING: u8 = 6;
const ACK: u8 = 1;
const WHOLE: u8 = 5;
const STATUS_200: &[u8] = &[0x88];
const A_MOMENT: Duration = Duration::from_millis(1);

/// A server that speaks HTTP/2 frame by frame, asked for one page, on a clock only the test moves.
struct Asked {
    server: tokio::net::TcpStream,
    page: tokio::task::JoinHandle<reqwest::Result<reqwest::Response>>,
    _clock_held: std::sync::mpsc::Sender<()>,
}

impl Asked {
    async fn over_http2() -> Asked {
        use tokio::io::AsyncReadExt as _;

        let (clock_held, holding) = std::sync::mpsc::channel::<()>();
        tokio::task::spawn_blocking(move || holding.recv());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = builder(seen_at(&[]), asker())
            .http2_prior_knowledge()
            .build()
            .unwrap();
        let page = tokio::spawn(client.get(format!("http://{address}/")).send());
        let (mut server, _) = listener.accept().await.unwrap();
        let mut preface = vec![0; HTTP2_PREFACE.len()];
        server.read_exact(&mut preface).await.unwrap();
        assert_eq!(preface, HTTP2_PREFACE);
        let mut asked = Asked {
            server,
            page,
            _clock_held: clock_held,
        };
        asked.say(SETTINGS, 0, 0, &[]).await;
        asked.heard(HEADERS, WHOLE).await;
        asked.settled().await;
        asked
    }

    async fn say(&mut self, kind: u8, flags: u8, stream: u8, body: &[u8]) {
        use tokio::io::AsyncWriteExt as _;

        let len = u8::try_from(body.len()).unwrap();
        let head = [0, 0, len, kind, flags, 0, 0, 0, stream];
        self.server
            .write_all(&[&head, body].concat())
            .await
            .unwrap();
    }

    async fn heard(&mut self, kind: u8, flags: u8) -> Vec<u8> {
        use tokio::io::AsyncReadExt as _;

        loop {
            let mut head = [0; 9];
            self.server.read_exact(&mut head).await.unwrap();
            let len = u32::from_be_bytes([0, head[0], head[1], head[2]]);
            let mut body = vec![0; len as usize];
            self.server.read_exact(&mut body).await.unwrap();
            if (head[3], head[4]) == (kind, flags) {
                return body;
            }
        }
    }

    async fn settled(&mut self) {
        self.say(PING, 0, 0, b"answered").await;
        assert_eq!(self.heard(PING, ACK).await, b"answered");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_whose_server_answers_pings_waits_on_however_long_it_says_nothing_else() {
    let mut asked = Asked::over_http2().await;
    for _ in 0..3 {
        tokio::time::advance(HTTP2_PING_AFTER_SILENCE + A_MOMENT).await;
        let ping = asked.heard(PING, 0).await;
        asked.say(PING, ACK, 0, &ping).await;
        asked.settled().await;
        assert!(!asked.page.is_finished());
    }
    asked.say(HEADERS, WHOLE, 1, STATUS_200).await;
    assert_eq!(asked.page.await.unwrap().unwrap().status(), 200);
}

#[tokio::test(start_paused = true)]
async fn a_request_whose_connection_answers_no_ping_fails() {
    let mut asked = Asked::over_http2().await;
    tokio::time::advance(HTTP2_PING_AFTER_SILENCE + A_MOMENT).await;
    asked.heard(PING, 0).await;
    assert!(!asked.page.is_finished());
    tokio::time::advance(HTTP2_PING_ANSWERED_WITHIN + A_MOMENT).await;
    assert!(asked.page.await.unwrap().is_err());
}

#[tokio::test]
async fn tls_offers_http2_and_http11() {
    use tokio_rustls::{LazyConfigAcceptor, rustls::server::Acceptor};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let pool = unasked();
    let client = pool.client().await.unwrap();
    let asked = tokio::spawn(client.get(format!("https://{address}/")).send());
    let (socket, _) = listener.accept().await.unwrap();
    let start = LazyConfigAcceptor::new(Acceptor::default(), socket)
        .await
        .unwrap();
    let offered: Vec<_> = start.client_hello().alpn().unwrap().collect();
    assert!(offered.contains(&b"h2".as_slice()));
    assert!(offered.contains(&b"http/1.1".as_slice()));
    drop(start);
    assert!(asked.await.unwrap().is_err());
}

fn resolving(address: SocketAddr) -> Pool {
    let pool = unasked();
    let client = builder(pool.beyond.clone(), asker()).resolve("example.test", address);
    pool.client.set(client.build().unwrap()).unwrap();
    pool
}

#[tokio::test]
async fn only_a_placement_shares_connections_and_only_a_run_can_read_its_response() {
    use axum::{Router, extract::ConnectInfo, routing::get};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let peer = |ConnectInfo(remote): ConnectInfo<SocketAddr>| async move { remote.to_string() };
    let router = Router::new().route("/", get(peer));
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let head = http::Head {
        method: http::Method::Get,
        target: format!("http://example.test:{}/", address.port()),
        headers: Vec::new(),
    };
    let ask = abi::encode(&(head, Vec::<u8>::new()));
    let pool = resolving(address);
    let held = unbounded();
    let once = fetched(&pool, outside(), &ask, &held).await.unwrap();
    let first: http::Response = abi::decode(&once).unwrap();
    let run = Streams::default();
    let again = opened(&pool, outside(), &ask, &run, &held).await.unwrap();
    let second: http::Opened = abi::decode(&again).unwrap();
    let id = abi::encode(&second.stream);
    assert!(next_chunk(&id, &Streams::default()).await.is_err());
    let mut body = Vec::new();
    while let Some(bytes) =
        abi::decode::<Option<Vec<u8>>>(&next_chunk(&id, &run).await.unwrap()).unwrap()
    {
        body.extend(bytes);
    }
    assert_eq!(first.body, body);
    let apart = fetched(&resolving(address), outside(), &ask, &held)
        .await
        .unwrap();
    let other: http::Response = abi::decode(&apart).unwrap();
    assert_ne!(first.body, other.body);
    server.abort();
}

#[tokio::test]
async fn both_http_calls_refuse_a_private_target_before_building_a_client() {
    let (pool, held) = (unasked(), unbounded());
    let head = http::Head {
        method: http::Method::Get,
        target: "https://127.0.0.1/".into(),
        headers: Vec::new(),
    };
    let ask = abi::encode(&(head, Vec::<u8>::new()));
    assert_eq!(
        fetched(&pool, outside(), &ask, &held)
            .await
            .unwrap_err()
            .reason,
        reason::INVALID_INPUT
    );
    assert_eq!(
        opened(&pool, outside(), &ask, &Streams::default(), &held)
            .await
            .unwrap_err()
            .reason,
        reason::INVALID_INPUT
    );
    assert!(!pool.client.initialized());
}
