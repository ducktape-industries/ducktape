use std::sync::atomic::{AtomicU64, Ordering};

use axum::Router;
use axum::middleware::from_fn;
use axum::routing::{get, post};
use futures::{SinkExt as _, StreamExt as _};
use http_body_util::BodyExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tower::ServiceExt as _;

use super::*;
use crate::{Left, Owner, Sizes};

const SIZES: Sizes = Sizes {
    idle: 1 << 10,
    largest: 1 << 20,
};
/// More than the system keeps for a socket whose reader stopped.
const ANSWER: usize = 32 << 20;

#[derive(Default)]
struct Counted {
    polls: AtomicU64,
    sent: AtomicU64,
}

impl Counts for Counted {
    fn polls(
        self: Arc<Self>,
        serving: Pin<&mut (dyn Future<Output = ()> + Send)>,
        cx: &mut Context<'_>,
    ) -> Poll<()> {
        self.polls.fetch_add(1, Ordering::Relaxed);
        serving.poll(cx)
    }

    fn sends(&self, bytes: u64) {
        self.sent.fetch_add(bytes, Ordering::Relaxed);
    }
}

struct Served {
    connections: Arc<Connections>,
    /// What this computer says is in use.
    used: Arc<AtomicU64>,
    at: SocketAddr,
    /// How many asks were ever let in to a handler.
    asked: watch::Receiver<u64>,
    counted: Arc<Counted>,
}

async fn collected(caller: Caller, request: Request) -> String {
    let mut kept = caller.held().keeps(0);
    let mut body = request.into_body();
    while let Some(Ok(frame)) = body.frame().await {
        kept.more(frame.data_ref().map_or(0, Bytes::len) as u64);
    }
    kept.bytes().to_string()
}

fn echoing(upgrade: Upgrade) -> Response {
    upgrade.most(1 << 20).on_upgrade(|mut socket| async move {
        while let Some(Ok(message)) = socket.next().await {
            let echoed = socket.send(message).await;
            if echoed.is_err() {
                return;
            }
        }
    })
}

/// A server on a computer with this much left.
async fn served(whole_left: u64) -> Served {
    let used = Arc::new(AtomicU64::new(0));
    let reads = used.clone();
    let connections = Connections::measured(SIZES, move || Left {
        bytes: Some(whole_left.saturating_sub(reads.load(Ordering::Relaxed))),
        files: None,
    });
    let (count, asked) = watch::channel(0);
    let seen = move |request: Request, next: Next| {
        count.send_modify(|asked| *asked += 1);
        next.run(request)
    };
    let counted = Arc::new(Counted::default());
    let counts = CountedBy(counted.clone());
    let known = |caller: Caller| async move {
        caller.held().belongs(Owner::Account(7));
        "known"
    };
    let app = Router::new()
        .route("/collect", post(collected))
        .route("/refuse", post(|| async { "refused" }))
        .route("/answer", get(|| async { vec![b'a'; ANSWER] }))
        .route("/known", get(known))
        .route(
            "/socket",
            get(|upgrade: Upgrade| async { echoing(upgrade) }),
        )
        .layer(from_fn(whole))
        .layer(from_fn(seen))
        .layer(axum::Extension(counts))
        .layer(from_fn(carried));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let port = Port {
        listener,
        connections: connections.clone(),
    };
    let app = app.into_make_service_with_connect_info::<Caller>();
    tokio::spawn(async move { axum::serve(Listening(port), app).await });
    Served {
        connections,
        used,
        at,
        asked,
        counted,
    }
}

impl Served {
    async fn dialed(&self) -> TcpStream {
        TcpStream::connect(self.at).await.unwrap()
    }

    /// Runs the server until what its connections hold is as `held` says.
    async fn holding(&self, held: impl Fn(u64, u64) -> bool) {
        loop {
            let (bytes, files) = self.connections.held();
            if held(bytes, files) {
                return;
            }
            tokio::task::yield_now().await;
        }
    }
}

async fn asked(stream: &mut TcpStream, path: &str) {
    let ask = format!("GET {path} HTTP/1.1\r\nhost: x\r\n\r\n");
    stream.write_all(ask.as_bytes()).await.unwrap();
}

async fn posted(stream: &mut TcpStream, path: &str, whole: usize, sent: usize) {
    let head = format!("POST {path} HTTP/1.1\r\nhost: x\r\ncontent-length: {whole}\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&vec![b'a'; sent]).await.unwrap();
}

async fn until(stream: &mut TcpStream, end: &str) -> String {
    let mut read = Vec::new();
    while !read.ends_with(end.as_bytes()) {
        read.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(read).unwrap()
}

#[tokio::test]
async fn half_sent_bodies_hold_no_more_than_the_room_and_an_account_is_answered_meanwhile() {
    let whole_left = 16 << 20;
    let served = served(whole_left).await;
    let mut member = served.dialed().await;
    asked(&mut member, "/known").await;
    until(&mut member, "known").await;

    let mut stopped = Vec::new();
    for sent in 1..=100_u64 {
        let mut stream = served.dialed().await;
        posted(&mut stream, "/collect", 1 << 20, 900 << 10).await;
        let mut asked = served.asked.clone();
        asked.wait_for(|asked| *asked > sent).await.unwrap();
        stopped.push(stream);
        let (bytes, _) = served.connections.held();
        assert!(bytes <= whole_left / 2 + SIZES.largest, "{bytes} held");
        served.used.store(bytes, Ordering::Relaxed);
    }
    served.holding(|_, files| files < 20).await;

    asked(&mut member, "/known").await;
    until(&mut member, "known").await;
    let mut newcomer = served.dialed().await;
    posted(&mut newcomer, "/collect", 5, 5).await;
    until(&mut newcomer, "\r\n\r\n5").await;
}

#[tokio::test]
async fn an_answer_nobody_takes_is_its_connections_until_it_goes() {
    let served = served(1 << 40).await;
    let mut stream = served.dialed().await;
    asked(&mut stream, "/answer").await;
    until(&mut stream, "\r\n\r\n").await;
    served.holding(|bytes, _| bytes >= ANSWER as u64).await;
    let mut answer = vec![0; ANSWER];
    stream.read_exact(&mut answer).await.unwrap();
    served.holding(|bytes, _| bytes == SIZES.idle).await;
    drop(stream);
    served
        .holding(|bytes, files| (bytes, files) == (0, 0))
        .await;
}

#[tokio::test]
async fn a_head_that_never_ends_counts_as_it_comes() {
    let served = served(1 << 40).await;
    let mut stream = served.dialed().await;
    let half = format!("GET /known HTTP/1.1\r\nx: {}", "a".repeat(100 << 10));
    stream.write_all(half.as_bytes()).await.unwrap();
    served.holding(|bytes, _| bytes >= 100 << 10).await;
    stream.write_all(b"\r\nhost: x\r\n\r\n").await.unwrap();
    until(&mut stream, "known").await;
    served.holding(|bytes, _| bytes < 100 << 10).await;
}

#[tokio::test]
async fn a_socket_counts_the_largest_message_each_way_for_as_long_as_it_is_open() {
    let served = served(1 << 40).await;
    let url = format!("ws://{}/socket", served.at);
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let said = vec![7_u8; 200 << 10];
    let sizes = said.len() as u64;
    socket.send(said.into()).await.unwrap();
    socket.next().await.unwrap().unwrap();
    let kept = SIZES.idle + SOCKET_BUFFER + 2 * sizes;
    served.holding(|bytes, _| bytes >= kept).await;
    socket.send(vec![7_u8].into()).await.unwrap();
    socket.next().await.unwrap().unwrap();
    assert!(served.connections.held().0 >= kept);
    assert_eq!(served.counted.sent.load(Ordering::Relaxed), sizes + 1);
    assert!(served.counted.polls.load(Ordering::Relaxed) > 0);
    drop(socket);
    served.holding(|bytes, _| bytes == 0).await;
}

#[tokio::test]
async fn a_connection_let_go_ends_its_request_and_its_socket() {
    let served = served(4 << 20).await;
    let mut stopped = served.dialed().await;
    posted(&mut stopped, "/collect", 1 << 20, 900 << 10).await;
    served.holding(|bytes, _| bytes >= 900 << 10).await;
    let others = served.connections.open(0);
    let _kept = others.keeps(4 << 20);
    let mut rest = Vec::new();
    let _ = stopped.read_to_end(&mut rest).await;
    assert!(rest.is_empty());
    served.holding(|_, files| files == 0).await;
}

#[tokio::test]
async fn a_connection_sends_a_body_without_waiting_for_word_of_its_head() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let mut port = Port {
        listener,
        connections: Arc::default(),
    };
    let _asker = TcpStream::connect(at).await.unwrap();
    let (stream, _) = port.accept().await;
    assert!(stream.nodelay().unwrap());
}

#[tokio::test]
async fn an_answer_before_the_end_of_its_request_says_over_http1_that_the_connection_ends() {
    let app = Router::new()
        .route("/", post(|| async {}))
        .layer(from_fn(carried));
    let connections = Connections::measured(SIZES, Left::default);
    let said = async |version: Version, body: Body| {
        let caller = Caller::of(connections.open(0), None);
        let request = Request::post("/")
            .version(version)
            .extension(ConnectInfo(caller))
            .body(body);
        let answer = app.clone().oneshot(request.unwrap()).await.unwrap();
        answer.headers().get(CONNECTION).cloned()
    };
    let still_coming = || Body::from_stream(futures::stream::pending::<io::Result<Bytes>>());
    let close = Some(HeaderValue::from_static("close"));
    assert_eq!(said(Version::HTTP_10, still_coming()).await, close);
    assert_eq!(said(Version::HTTP_11, still_coming()).await, close);
    assert_eq!(said(Version::HTTP_2, still_coming()).await, None);
    assert_eq!(said(Version::HTTP_11, Body::from("here")).await, None);
    assert_eq!(said(Version::HTTP_11, Body::empty()).await, None);
}

#[tokio::test]
async fn whoever_is_refused_while_still_sending_sends_the_rest_before_the_connection_ends() {
    let served = served(1 << 40).await;
    let mut stream = served.dialed().await;
    posted(&mut stream, "/refuse", 900 << 10, 100 << 10).await;
    let answer = until(&mut stream, "refused").await;
    assert!(answer.contains("\r\nconnection: close\r\n"), "{answer}");
    stream.write_all(&vec![b'a'; 800 << 10]).await.unwrap();
    let mut after = Vec::new();
    stream.read_to_end(&mut after).await.unwrap();
    assert!(after.is_empty());
    served.holding(|_, files| files == 0).await;
}

#[tokio::test]
async fn what_comes_after_a_refusal_is_read_no_further_than_the_largest_ask() {
    let served = served(1 << 40).await;
    let mut stream = served.dialed().await;
    posted(&mut stream, "/refuse", 2 * ANSWER, 0).await;
    until(&mut stream, "refused").await;
    let sent = stream.write_all(&vec![b'a'; 2 * ANSWER]).await;
    assert!(sent.is_err());
}

#[tokio::test]
async fn a_request_that_came_whole_keeps_its_connection_though_nobody_read_it() {
    let served = served(1 << 40).await;
    let mut stream = served.dialed().await;
    let whole = "POST /refuse HTTP/1.1\r\nhost: x\r\ncontent-length: 4\r\n\r\nhere";
    stream.write_all(whole.as_bytes()).await.unwrap();
    until(&mut stream, "refused").await;
    let chunked = "GET /known HTTP/1.1\r\nhost: x\r\ntransfer-encoding: chunked\r\n\r\n0\r\n\r\n";
    stream.write_all(chunked.as_bytes()).await.unwrap();
    until(&mut stream, "known").await;
    asked(&mut stream, "/known").await;
    until(&mut stream, "known").await;
}
