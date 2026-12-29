use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::routing::post;
use axum::serve::ListenerExt as _;
use futures::channel::mpsc;
use futures::executor::LocalPool;
use futures::task::LocalSpawnExt as _;
use node::{BLOCK_BYTES, Preconfirm};
use tokio::io::{AsyncWriteExt as _, DuplexStream};
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite;

use super::super::Capped;
use super::*;
use crate::changes::{Changes, Follows, Published, Subscription, Wrote, fan};
use crate::wire::Submitted;

type Asked = Result<Message, Infallible>;

#[derive(Clone)]
struct Unfollowed;

impl Followed for Unfollowed {
    fn heads(&self, _: Arc<Writing>) -> Newest {
        unreachable!("no test here asks for the heads")
    }

    fn follow(&self, _: Arc<Writing>, _: super::Asked) -> Telling {
        unreachable!("no test here follows a program")
    }

    fn lane(&self, _: Arc<Writing>, _: Listened) -> Telling {
        unreachable!("no test here listens on a lane")
    }
}

fn ask(id: u64, pass: Option<&str>, route: SessionRoute, body: &[u8]) -> Asked {
    let asked = SessionAsked::Route {
        route,
        body: body.to_vec(),
    };
    let ask = SessionAsk {
        id,
        pass: pass.map(str::to_owned),
        asked,
    };
    Ok(Message::Binary(abi::encode(&ask).into()))
}

fn release(pinned: u64) -> Asked {
    let ask = SessionAsk {
        id: 0,
        pass: None,
        asked: SessionAsked::Release(pinned),
    };
    Ok(Message::Binary(abi::encode(&ask).into()))
}

async fn answer(answers: &mut mpsc::UnboundedReceiver<Message>) -> SessionTold {
    let Some(Message::Binary(bytes)) = answers.next().await else {
        panic!("the session answers in binary messages");
    };
    abi::decode(&bytes).unwrap()
}

async fn told(answers: &mut mpsc::UnboundedReceiver<Message>) -> Told {
    answer(answers).await.told
}

fn pinning(kept: oneshot::Sender<()>) -> Router {
    let kept = Arc::new(Mutex::new(Some(kept)));
    let pin = move || {
        let kept = kept.lock().unwrap().take();
        let first = Bytes::from_static(b"pinned");
        async move {
            let first = futures::stream::once(async move { Ok(first) });
            let held = futures::stream::once(async move {
                let _kept = kept;
                std::future::pending::<Result<Bytes, Infallible>>().await
            });
            Body::from_stream(first.chain(held))
        }
    };
    Router::new().route(route::PIN, post(pin))
}

#[tokio::test]
async fn an_ask_is_answered_by_the_route_it_names_under_its_id_with_its_pass_as_the_read_header() {
    let echo = |headers: HeaderMap, body: Bytes| async move {
        let pass = headers
            .get(READ_HEADER)
            .map(|pass| pass.as_bytes().to_vec());
        let mut heard = pass.unwrap_or_default();
        heard.extend_from_slice(&body);
        (StatusCode::BAD_REQUEST, heard)
    };
    let routes = Router::new().route(route::TX, post(echo));
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::unbounded();
    let serving = tokio::spawn(served(Caller::default(), client, asked, routes, Unfollowed));
    asks.unbounded_send(ask(7, Some("ab"), SessionRoute::Tx, b"cd"))
        .unwrap();
    let first = answer(&mut answers).await;
    assert_eq!((first.id, first.told), (7, Told::Status(400)));
    assert_eq!(told(&mut answers).await, Told::Body(b"abcd".to_vec()));
    assert_eq!(told(&mut answers).await, Told::Ended);
    drop(asks);
    serving.await.unwrap();
}

#[tokio::test]
async fn a_head_an_ask_pins_stays_pinned_until_the_session_lets_it_go() {
    let (kept, mut let_go) = oneshot::channel();
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::unbounded();
    let serving = tokio::spawn(served(
        Caller::default(),
        client,
        asked,
        pinning(kept),
        Unfollowed,
    ));
    asks.unbounded_send(ask(3, None, SessionRoute::Pin, &[]))
        .unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    assert_eq!(told(&mut answers).await, Told::Body(b"pinned".to_vec()));
    assert_eq!(told(&mut answers).await, Told::Ended);
    assert_eq!(let_go.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    asks.unbounded_send(release(3)).unwrap();
    assert!(let_go.await.is_err());
    drop(asks);
    serving.await.unwrap();
}

#[tokio::test]
async fn a_session_whose_socket_ends_lets_every_head_it_pinned_go() {
    let (kept, let_go) = oneshot::channel();
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::unbounded();
    let serving = tokio::spawn(served(
        Caller::default(),
        client,
        asked,
        pinning(kept),
        Unfollowed,
    ));
    asks.unbounded_send(ask(3, None, SessionRoute::Pin, &[]))
        .unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    assert_eq!(told(&mut answers).await, Told::Body(b"pinned".to_vec()));
    assert_eq!(told(&mut answers).await, Told::Ended);
    drop(asks);
    serving.await.unwrap();
    assert!(let_go.await.is_err());
}

#[tokio::test]
async fn a_status_ask_is_a_get_and_a_blobs_ask_asks_for_each_blobs_outcome() {
    let outcomes = |headers: HeaderMap| async move {
        let asked = headers
            .get(OUTCOMES_HEADER)
            .map(|asked| asked.as_bytes().to_vec());
        asked.unwrap_or_default()
    };
    let routes = Router::new()
        .route(route::STATUS, get(|| async { "status" }))
        .route(route::BLOBS, post(outcomes));
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::unbounded();
    let serving = tokio::spawn(served(Caller::default(), client, asked, routes, Unfollowed));
    let status = ask(1, None, SessionRoute::Status, &[]);
    asks.unbounded_send(status).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    assert_eq!(told(&mut answers).await, Told::Body(b"status".to_vec()));
    assert_eq!(told(&mut answers).await, Told::Ended);
    let blobs = ask(2, None, SessionRoute::Blobs, &[]);
    asks.unbounded_send(blobs).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    assert_eq!(told(&mut answers).await, Told::Body(b"1".to_vec()));
    assert_eq!(told(&mut answers).await, Told::Ended);
    drop(asks);
    serving.await.unwrap();
}

#[tokio::test]
async fn a_catalog_ask_is_a_post_to_the_catalog_route_with_its_body() {
    let echo = |body: Bytes| async move { body };
    let routes = Router::new().route(route::CATALOG, post(echo));
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::unbounded();
    let serving = tokio::spawn(served(Caller::default(), client, asked, routes, Unfollowed));
    let catalog = ask(1, None, SessionRoute::Catalog, b"page");
    asks.unbounded_send(catalog).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    assert_eq!(told(&mut answers).await, Told::Body(b"page".to_vec()));
    assert_eq!(told(&mut answers).await, Told::Ended);
    drop(asks);
    serving.await.unwrap();
}

#[tokio::test]
async fn an_answer_the_socket_takes_no_more_of_stops_no_ask_being_read() {
    let (kept, let_go) = oneshot::channel();
    let (called, mut calls) = mpsc::unbounded();
    let echo = move |body: Bytes| {
        let called = called.clone();
        async move {
            let _ = called.unbounded_send(());
            body
        }
    };
    let routes = pinning(kept).route(route::TX, post(echo));
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::channel(0);
    let serving = tokio::spawn(served(Caller::default(), client, asked, routes, Unfollowed));
    let pin = ask(3, None, SessionRoute::Pin, &[]);
    asks.unbounded_send(pin).unwrap();
    for _ in 0..3 {
        assert!(answers.next().await.is_some());
    }
    let unread = ask(4, None, SessionRoute::Tx, b"unread");
    asks.unbounded_send(unread).unwrap();
    assert_eq!(calls.next().await, Some(()));
    asks.unbounded_send(release(3)).unwrap();
    assert!(let_go.await.is_err());
    drop(asks);
    serving.await.unwrap();
}

/// A node with no block to tell, which cuts nothing.
#[derive(Clone)]
struct Still {
    uncut: Arc<Mutex<Vec<futures::channel::oneshot::Sender<()>>>>,
    head: watch::Sender<Option<Head>>,
}

impl Default for Still {
    fn default() -> Still {
        Still {
            uncut: Arc::default(),
            head: watch::channel(None).0,
        }
    }
}

impl Followed for Still {
    fn heads(&self, _: Arc<Writing>) -> Newest {
        let (uncut, cut) = futures::channel::oneshot::channel();
        self.uncut.lock().unwrap().push(uncut);
        let head = self.head.subscribe();
        Newest { head, cut }
    }

    fn follow(&self, _: Arc<Writing>, asked: super::Asked) -> Telling {
        if asked.follow.program == "spent" {
            return futures::stream::empty().boxed();
        }
        let untaken = async move {
            let _asks = asked.asks;
            std::future::pending::<Told>().await
        };
        futures::stream::once(untaken).boxed()
    }

    fn lane(&self, writing: Arc<Writing>, asked: Listened) -> Telling {
        match asked.call.lane.as_str() {
            "said" => listened(&b"one two"[..], self.heads(writing), || async { Ok(()) }),
            _ => futures::stream::pending().boxed(),
        }
    }
}

fn session_over(routes: Router) -> impl FnMut(Asked) -> Vec<Told> {
    let (asks, asked) = mpsc::unbounded();
    let (client, mut answers) = mpsc::unbounded();
    let mut pool = LocalPool::new();
    pool.spawner()
        .spawn_local(served(
            Caller::default(),
            client,
            asked,
            routes,
            Still::default(),
        ))
        .unwrap();
    move |ask| {
        asks.unbounded_send(ask).unwrap();
        pool.run_until_stalled();
        std::iter::from_fn(|| told(&mut answers).now_or_never()).collect()
    }
}

fn read_while_nothing_is_taken(asks: impl Iterator<Item = Asked>) -> usize {
    let read = std::rc::Rc::new(std::cell::Cell::new(0));
    let reads = read.clone();
    let asks: Vec<Asked> = asks.collect();
    let asked = futures::stream::iter(asks)
        .inspect(move |_| reads.set(reads.get() + 1))
        .chain(futures::stream::pending());
    let stalls = || std::future::pending::<StatusCode>();
    let routes = Router::new().route(route::TX, post(stalls));
    let (client, _untaken) = mpsc::channel(0);
    let mut pool = LocalPool::new();
    pool.spawner()
        .spawn_local(served(
            Caller::default(),
            client,
            asked,
            routes,
            Still::default(),
        ))
        .unwrap();
    pool.run_until_stalled();
    read.get()
}

#[test]
fn a_session_whose_client_takes_nothing_reads_so_many_asks_and_no_more_whatever_they_ask() {
    let more = 2..3 * AT_ONCE as u64;
    let routed = more.clone().map(|id| ask(id, None, SessionRoute::Tx, &[]));
    assert_eq!(read_while_nothing_is_taken(routed), AT_ONCE);
    let heads = || std::iter::once(asked(0, SessionAsked::Heads));
    let refused = more.clone().map(|id| asked(id, SessionAsked::Heads));
    let refused = heads().chain(refused);
    assert_eq!(read_while_nothing_is_taken(refused), 1 + AT_ONCE);
    let watched = more.map(|id| {
        let watch = Watch::Drop { id: 0 };
        asked(id, SessionAsked::Watch { follow: 1, watch })
    });
    let watched = heads().chain([follow(1, "still")]).chain(watched);
    assert_eq!(read_while_nothing_is_taken(watched), 2 + AT_ONCE);
}

#[test]
fn asks_nobody_took_yet_are_counted_for_the_sessions_connection() {
    let connections = Arc::new(connections::Connections::default());
    let caller = Caller::of(connections.open(0), None);
    let stalls = |request: Request| async move {
        let _untaken = request;
        std::future::pending::<StatusCode>().await
    };
    let routes = Router::new().route(route::TX, post(stalls));
    let (asks, asked) = mpsc::unbounded();
    let (client, _untaken) = mpsc::channel(0);
    let mut pool = LocalPool::new();
    pool.spawner()
        .spawn_local(served(caller, client, asked, routes, Unfollowed))
        .unwrap();
    for id in 0..10 {
        asks.unbounded_send(ask(id, None, SessionRoute::Tx, &[7; 1_000]))
            .unwrap();
    }
    pool.run_until_stalled();
    assert!(connections.held().0 >= 10 * 1_000);
    drop(asks);
    pool.run_until_stalled();
    assert_eq!(connections.held(), (0, 0));
}

#[test]
fn the_next_ask_is_answered_once_those_unanswered_end_together_though_one_of_them_stays() {
    for first in [&b"ends"[..], &b"stays"[..]] {
        let (end, ended) = oneshot::channel::<()>();
        let ended = ended.shared();
        let ends_or_stays = move |body: Bytes| {
            let ended = ended.clone();
            async move {
                let _ = ended.await;
                if body[..] == b"stays"[..] {
                    std::future::pending::<()>().await;
                }
            }
        };
        let routes = Router::new().route(route::TX, post(ends_or_stays));
        let (asks, asked) = mpsc::unbounded();
        let (client, mut answers) = mpsc::unbounded();
        asks.unbounded_send(ask(0, None, SessionRoute::Tx, first))
            .unwrap();
        let next = AT_ONCE as u64;
        for id in 1..=next {
            asks.unbounded_send(ask(id, None, SessionRoute::Tx, b"ends"))
                .unwrap();
        }
        let mut pool = LocalPool::new();
        pool.spawner()
            .spawn_local(served(Caller::default(), client, asked, routes, Unfollowed))
            .unwrap();
        pool.run_until_stalled();
        end.send(()).unwrap();
        pool.run_until_stalled();
        let mut told = std::iter::from_fn(|| answer(&mut answers).now_or_never());
        assert!(told.any(|told| told.id == next && told.told == Told::Ended));
    }
}

#[test]
fn a_pin_let_go_before_it_is_answered_is_never_held() {
    let (kept, mut let_go) = oneshot::channel();
    let (open, opened) = oneshot::channel::<()>();
    let opened = opened.shared();
    let once_opened = move |request: Request, next: axum::middleware::Next| {
        let opened = opened.clone();
        async move {
            let _ = opened.await;
            next.run(request).await
        }
    };
    let routes = pinning(kept).layer(axum::middleware::from_fn(once_opened));
    let mut says = session_over(routes);
    assert!(says(ask(3, None, SessionRoute::Pin, &[])).is_empty());
    assert!(says(release(3)).is_empty());
    open.send(()).unwrap();
    assert!(says(release(4)).contains(&Told::Ended));
    assert_eq!(let_go.try_recv(), Err(oneshot::error::TryRecvError::Closed));
}

#[test]
fn pins_and_follows_fill_a_session_together_and_one_let_go_leaves_room_for_the_next() {
    let held_open = || async {
        let pinned = async { Ok::<_, Infallible>(Bytes::from_static(b"pinned")) };
        let held = futures::stream::pending();
        Body::from_stream(futures::stream::once(pinned).chain(held))
    };
    let mut says = session_over(Router::new().route(route::PIN, post(held_open)));
    let pin = |id| ask(id, None, SessionRoute::Pin, &[]);
    let refusal = abi::encode(&Refusal::new(reason::CAPACITY, FULL));
    let full = [Told::Status(400), Told::Body(refusal), Told::Ended];
    assert_eq!(says(asked(0, SessionAsked::Heads)), [Told::Status(200)]);
    let last = AT_ONCE as u64;
    for id in 1..last {
        assert_eq!(says(pin(id))[0], Told::Status(200));
    }
    assert!(says(follow(last, "still")).is_empty());
    assert_eq!(says(pin(last + 1)), full);
    assert_eq!(says(follow(last + 1, "still")), full);
    assert!(says(release(1)).is_empty());
    assert!(says(follow(last + 1, "still")).is_empty());
    assert_eq!(says(pin(last + 2)), full);
    assert!(says(release(last)).is_empty());
    assert_eq!(says(pin(last + 2))[0], Told::Status(200));
    assert_eq!(says(pin(last + 3)), full);
}

#[test]
fn a_follow_that_ends_alone_leaves_its_room() {
    let mut says = session_over(Router::new());
    assert_eq!(says(asked(0, SessionAsked::Heads)), [Told::Status(200)]);
    for id in 1..=2 * AT_ONCE as u64 {
        assert!(says(follow(id, "spent")).is_empty());
    }
}

fn lane(id: u64, lane: &str) -> Asked {
    let call = LaneCall {
        node: Vec::new(),
        lane: lane.to_owned(),
        meta: Vec::new(),
        body: Vec::new(),
    };
    asked(id, SessionAsked::Lane(call))
}

#[test]
fn a_lane_is_told_as_its_far_end_writes_and_leaves_its_room_once_it_finished() {
    let mut says = session_over(Router::new());
    let refusal = abi::encode(&Refusal::new(reason::WRONG_STATE, UNHEARD));
    let unheard = [Told::Status(400), Told::Body(refusal), Told::Ended];
    assert_eq!(says(lane(1, "said")), unheard);
    assert_eq!(says(asked(0, SessionAsked::Heads)), [Told::Status(200)]);
    let words = Told::Body(b"one two".to_vec());
    let whole = [Told::Status(200), words, Told::Ended];
    for id in 1..=2 * AT_ONCE as u64 {
        assert_eq!(says(lane(id, "said")), whole);
    }
}

#[test]
fn quiet_lanes_fill_a_session_and_one_let_go_leaves_room_for_the_next() {
    let mut says = session_over(Router::new());
    assert_eq!(says(asked(0, SessionAsked::Heads)), [Told::Status(200)]);
    let last = AT_ONCE as u64;
    for id in 1..=last {
        assert!(says(lane(id, "quiet")).is_empty());
    }
    let refusal = abi::encode(&Refusal::new(reason::CAPACITY, FULL));
    let full = [Told::Status(400), Told::Body(refusal), Told::Ended];
    assert_eq!(says(lane(last + 1, "said")), full);
    assert!(says(release(1)).is_empty());
    assert_eq!(says(lane(last + 1, "said"))[0], Told::Status(200));
}

#[test]
fn a_watch_sent_to_a_lane_is_let_go_and_the_next_ask_is_answered() {
    let mut says = session_over(Router::new());
    assert_eq!(says(asked(0, SessionAsked::Heads)), [Told::Status(200)]);
    assert!(says(lane(1, "quiet")).is_empty());
    for id in 2..2 * AT_ONCE as u64 {
        let watch = Watch::Drop { id: 1 };
        let sent = asked(id, SessionAsked::Watch { follow: 1, watch });
        assert!(says(sent).is_empty());
    }
    assert_eq!(says(lane(2, "said"))[0], Told::Status(200));
}

async fn first_told(at: std::net::SocketAddr, message: Vec<u8>) -> Option<Told> {
    let url = format!("ws://{at}{}", route::SESSION);
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let _ = socket.send(tungstenite::Message::Binary(message)).await;
    loop {
        match socket.next().await {
            Some(Ok(tungstenite::Message::Binary(told))) => {
                return Some(abi::decode::<SessionTold>(&told).unwrap().told);
            }
            Some(Ok(tungstenite::Message::Close(_)) | Err(_)) | None => return None,
            Some(Ok(_)) => {}
        }
    }
}

#[tokio::test]
async fn a_message_as_long_as_a_request_is_answered_and_a_longer_one_ends_the_session() {
    let routes = sessioned(Router::new(), Unfollowed, Arc::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    let message = |body: usize| {
        let (route, body) = (SessionRoute::Submit, vec![0; body]);
        abi::encode(&SessionAsk {
            id: 1,
            pass: None,
            asked: SessionAsked::Route { route, body },
        })
    };
    let room = SESSION_MESSAGE_BYTES - message(0).len();
    let longest = first_told(at, message(room)).await;
    assert_eq!(longest, Some(Told::Status(404)));
    assert_eq!(first_told(at, message(room + 1)).await, None);
}

#[tokio::test]
async fn a_submit_too_long_is_refused_alone_and_its_session_answers_the_next() {
    let pooled = |_: Capped| async { Reply::Answered(Submitted::Pooled) };
    let routes = Router::new().route(route::SUBMIT, post(pooled));
    let spending = Arc::<Spending>::default();
    let routes = sessioned(routes, Unfollowed, spending.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let sessions = Arc::new(AtomicUsize::new(0));
    let opened = sessions.clone();
    let listener = listener.tap_io(move |_| {
        opened.fetch_add(1, Ordering::SeqCst);
    });
    tokio::spawn(async move { axum::serve(listener, routes).await });
    let client = node_client::Client::new(format!("http://{at}")).sessioned();
    let submit = |frame: usize| client.submit(vec![0; frame], Preconfirm::Off);
    assert!(submit(BLOCK_BYTES).await.is_ok());
    for past in [1, BLOCK_BYTES] {
        let sent = submit(BLOCK_BYTES + past).await;
        let Err(node_client::Error::Refused(refusal)) = sent else {
            panic!("a submit longer than its route takes is refused");
        };
        assert_eq!(refusal.reason, reason::CAPACITY);
    }
    assert!(submit(0).await.is_ok());
    assert_eq!(sessions.load(Ordering::SeqCst), 1);
    let told = spending.told();
    let session = told.iter().find(|row| row.answers > 0).unwrap();
    assert_eq!((session.answers, session.bytes > 0), (1, true));
}

type E = node::Steady<commonware_runtime::tokio::Context>;

/// A node whose heads are its fan-out's, and whose follow of `loud` says each height its test tells it,
/// of `spent` ends, and of any other program says nothing. A lane's far end is its test's.
#[derive(Clone)]
struct Node {
    changes: Changes<E>,
    loud: Arc<Mutex<Option<futures::channel::mpsc::UnboundedReceiver<Vec<u8>>>>>,
    followed: mpsc::UnboundedSender<oneshot::Receiver<()>>,
    listened: mpsc::UnboundedSender<DuplexStream>,
    outside: Arc<AtomicBool>,
}

impl Followed for Node {
    fn heads(&self, writing: Arc<Writing>) -> Newest {
        self.changes.newest_on(writing)
    }

    fn follow(&self, _: Arc<Writing>, asked: super::Asked) -> Telling {
        let (mut left, gone) = oneshot::channel::<()>();
        let _ = self.followed.unbounded_send(gone);
        let _ = &mut left;
        let loud = match asked.follow.program.as_str() {
            "loud" => self.loud.lock().unwrap().take(),
            _ => None,
        };
        let spent = asked.follow.program == "spent";
        followed(asked.caller.held(), move |mut line| async move {
            let _left = left;
            if spent {
                return no_longer();
            }
            let mut loud = loud;
            while let Some(pushed) = match &mut loud {
                Some(loud) => loud.next().await,
                None => std::future::pending().await,
            } {
                let _ = line.line.send(pushed).await;
            }
            Over::Stopped
        })
    }

    fn lane(&self, writing: Arc<Writing>, _: Listened) -> Telling {
        let (stream, far) = tokio::io::duplex(LANE_PIECE);
        let _ = self.listened.unbounded_send(far);
        let outside = self.outside.clone();
        listened(stream, self.changes.newest_on(writing), move || {
            let outside = outside.load(Ordering::SeqCst);
            async move {
                match outside {
                    false => Ok(()),
                    true => Err(no_longer()),
                }
            }
        })
    }
}

fn no_longer() -> Over {
    Over::Refused(Refusal::new(reason::UNAUTHORIZED, "read no longer"))
}

fn network(epoch_length: u64) -> consensus::Network {
    consensus::Network { epoch_length }
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [height as u8; 32],
        time: height,
    }
}

fn wrote(height: u64) -> Wrote<E> {
    Wrote {
        head: head(height),
        root: abi::Root([0; 32]),
        writes: Arc::default(),
        changed: Arc::default(),
        places: Arc::default(),
        view: None,
    }
}

fn asked(id: u64, asked: SessionAsked) -> Asked {
    let ask = SessionAsk {
        id,
        pass: None,
        asked,
    };
    Ok(Message::Binary(abi::encode(&ask).into()))
}

fn follow(id: u64, program: &str) -> Asked {
    asked(id, SessionAsked::Follow(Follow::keys(program)))
}

struct Sessioned {
    changes: Changes<E>,
    asks: mpsc::UnboundedSender<Asked>,
    loud: mpsc::UnboundedSender<Vec<u8>>,
    follows: mpsc::UnboundedReceiver<oneshot::Receiver<()>>,
    lanes: mpsc::UnboundedReceiver<DuplexStream>,
    outside: Arc<AtomicBool>,
    serving: tokio::task::JoinHandle<()>,
}

fn sessioned_on<C>(client: C, epoch_length: u64) -> Sessioned
where
    C: Sink<Message> + Unpin + Send + 'static,
    C::Error: Send,
{
    let (changes, fanout) = Changes::<E>::new(network(epoch_length));
    tokio::spawn(fan(fanout));
    let (loud, louder) = mpsc::unbounded();
    let (followed, follows) = mpsc::unbounded();
    let (listened, lanes) = mpsc::unbounded();
    let outside = Arc::<AtomicBool>::default();
    let node = Node {
        changes: changes.clone(),
        loud: Arc::new(Mutex::new(Some(louder))),
        followed,
        listened,
        outside: outside.clone(),
    };
    let (asks, asking) = mpsc::unbounded();
    let serving = tokio::spawn(served(
        Caller::default(),
        client,
        asking,
        Router::new(),
        node,
    ));
    Sessioned {
        changes,
        asks,
        loud,
        follows,
        lanes,
        outside,
        serving,
    }
}

#[tokio::test]
async fn a_quiet_block_is_one_message_on_a_session_however_many_programs_it_follows() {
    let (client, mut answers) = mpsc::unbounded();
    let session = sessioned_on(client, 4);
    session
        .asks
        .unbounded_send(asked(1, SessionAsked::Heads))
        .unwrap();
    assert_eq!(answer(&mut answers).await.told, Told::Status(200));
    for id in 2..14 {
        let program = format!("quiet{id}");
        session.asks.unbounded_send(follow(id, &program)).unwrap();
        let stands = answer(&mut answers).await;
        assert_eq!((stands.id, stands.told), (id, Told::Status(200)));
    }
    for height in 1..=51 {
        session.changes.wrote(wrote(height));
        let SessionTold { id, told } = answer(&mut answers).await;
        let head = Told::Body(abi::encode(&head(height)));
        assert_eq!((id, told), (1, head), "nothing but the head");
    }
}

#[tokio::test]
async fn a_follow_on_a_session_that_did_not_ask_for_the_heads_is_refused_and_one_that_ends_ends_alone()
 {
    let (client, mut answers) = mpsc::unbounded();
    let session = sessioned_on(client, 4);
    session.asks.unbounded_send(follow(1, "loud")).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(400));
    let Told::Body(refusal) = told(&mut answers).await else {
        panic!("a refusal follows its status");
    };
    let refusal = abi::decode::<Refusal>(&refusal).unwrap();
    assert_eq!(refusal.reason, reason::WRONG_STATE);
    assert_eq!(told(&mut answers).await, Told::Ended);
    session
        .asks
        .unbounded_send(asked(2, SessionAsked::Heads))
        .unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    session.asks.unbounded_send(follow(3, "loud")).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    session.asks.unbounded_send(follow(4, "spent")).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    let ended = answer(&mut answers).await;
    let cut = Told::Cut("read no longer".to_owned());
    assert_eq!((ended.id, ended.told), (4, cut));
    session.loud.unbounded_send(b"moved".to_vec()).unwrap();
    let moved = answer(&mut answers).await;
    assert_eq!((moved.id, moved.told), (3, Told::Body(b"moved".to_vec())));
}

#[tokio::test]
async fn a_quiet_lane_whose_reader_may_read_no_more_is_cut_at_the_next_head_and_a_follow_stands() {
    let (client, mut answers) = mpsc::unbounded();
    let mut session = sessioned_on(client, 4);
    let asks = [
        asked(1, SessionAsked::Heads),
        follow(2, "loud"),
        lane(3, "quiet"),
    ];
    for ask in asks {
        session.asks.unbounded_send(ask).unwrap();
        assert_eq!(told(&mut answers).await, Told::Status(200));
    }
    let mut far = session.lanes.next().await.unwrap();
    let mut both = async |height| {
        session.changes.wrote(wrote(height));
        let first = answer(&mut answers).await;
        let second = answer(&mut answers).await;
        let mut both = [(first.id, first.told), (second.id, second.told)];
        both.sort_by_key(|(id, _)| *id);
        both
    };
    let head = |height| (1, Told::Body(abi::encode(&head(height))));
    far.write_all(b"said").await.unwrap();
    let said = (3, Told::Body(b"said".to_vec()));
    assert_eq!(both(1).await, [head(1), said]);
    session.outside.store(true, Ordering::SeqCst);
    let cut = (3, Told::Cut("read no longer".to_owned()));
    assert_eq!(both(2).await, [head(2), cut]);
    assert_eq!(
        far.read(&mut [0; 1]).await.unwrap(),
        0,
        "its stream is let go"
    );
    session.loud.unbounded_send(b"moved".to_vec()).unwrap();
    let moved = answer(&mut answers).await;
    assert_eq!((moved.id, moved.told), (2, Told::Body(b"moved".to_vec())));
}

#[tokio::test]
async fn a_follow_the_session_releases_is_let_go_and_the_others_stand() {
    let (client, mut answers) = mpsc::unbounded();
    let mut session = sessioned_on(client, 4);
    session
        .asks
        .unbounded_send(asked(1, SessionAsked::Heads))
        .unwrap();
    session.asks.unbounded_send(follow(2, "quiet")).unwrap();
    session.asks.unbounded_send(follow(3, "loud")).unwrap();
    let quiet = session.follows.next().await.unwrap();
    let mut loud = session.follows.next().await.unwrap();
    session.asks.unbounded_send(release(2)).unwrap();
    assert!(quiet.await.is_err(), "the released follow is dropped");
    for _ in 0..3 {
        assert_eq!(told(&mut answers).await, Told::Status(200));
    }
    assert_eq!(loud.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    drop(session.asks);
    session.serving.await.unwrap();
    assert!(
        loud.await.is_err(),
        "a session's end drops every follow on it"
    );
}

#[tokio::test]
async fn a_session_whose_client_stops_reading_ends_at_the_epoch_close_past_its_stall() {
    let (client, mut answers) = mpsc::channel(0);
    let session = sessioned_on(client, 4);
    session
        .asks
        .unbounded_send(asked(1, SessionAsked::Heads))
        .unwrap();
    assert!(answers.next().await.is_some());
    session.changes.wrote(wrote(1));
    assert!(answers.next().await.is_some());
    for height in 2..=4 {
        session.changes.wrote(wrote(height));
    }
    tokio::select! {
        _ = session.serving => {}
        () = written_past(&session.changes) => {}
    }
}

/// A client that takes one message at a time, each once its test is done with the last.
fn one_at_a_time() -> (
    impl Sink<Message, Error = ()> + Unpin + Send,
    mpsc::UnboundedReceiver<(Message, oneshot::Sender<()>)>,
) {
    let (taking, taken) = mpsc::unbounded();
    let client = futures::sink::unfold(taking, |taking, message| async move {
        let (reading, read) = oneshot::channel();
        taking.unbounded_send((message, reading)).map_err(|_| ())?;
        let _ = read.await;
        Ok::<_, ()>(taking)
    });
    (Box::pin(client), taken)
}

async fn block(changes: &Changes<E>, heard: &mut Subscription, height: u64) {
    changes.wrote(wrote(height));
    while let Some(word) = heard.changes.next().await {
        if matches!(word, Published::Head(head) if head.height == height) {
            return;
        }
    }
}

#[tokio::test]
async fn a_session_whose_client_reads_slowly_stands_and_is_told_the_newest_head_next() {
    let (client, mut taken) = one_at_a_time();
    let session = sessioned_on(client, 4);
    let mut heard = session.changes.subscribe(Follows::Heads);
    session
        .asks
        .unbounded_send(asked(1, SessionAsked::Heads))
        .unwrap();
    session.asks.unbounded_send(follow(2, "loud")).unwrap();
    let (_, mut reading) = taken.next().await.unwrap();
    let mut heads = 0;
    for height in 1..=60 {
        session.loud.unbounded_send(b"moved".to_vec()).unwrap();
        block(&session.changes, &mut heard, height).await;
        let still_reading = height % 3 != 0;
        if still_reading {
            continue;
        }
        drop(reading);
        let (Message::Binary(told), next) = taken.next().await.expect("the session stands") else {
            panic!("the session says nothing but what it was asked");
        };
        reading = next;
        let SessionTold { id, told } = abi::decode(&told).unwrap();
        let Told::Body(body) = told else {
            continue;
        };
        if id == 1 {
            assert_eq!(body, abi::encode(&head(height)), "the newest head");
            heads += 1;
        }
    }
    assert!(heads > 1, "the heads take their turn beside a loud follow");
}

#[tokio::test]
async fn a_second_ask_for_the_heads_is_refused_and_the_first_goes_on_as_long_as_the_session() {
    let (client, mut answers) = mpsc::unbounded();
    let session = sessioned_on(client, 4);
    let heads = |id| session.asks.unbounded_send(asked(id, SessionAsked::Heads));
    heads(1).unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    heads(2).unwrap();
    let second = answer(&mut answers).await;
    assert_eq!((second.id, second.told), (2, Told::Status(400)));
    let Told::Body(refusal) = told(&mut answers).await else {
        panic!("a refusal follows its status");
    };
    let refusal = abi::decode::<Refusal>(&refusal).unwrap();
    assert_eq!(refusal.reason, reason::WRONG_STATE);
    assert_eq!(told(&mut answers).await, Told::Ended);
    session.asks.unbounded_send(release(1)).unwrap();
    session.asks.unbounded_send(follow(3, "quiet")).unwrap();
    assert_eq!(answer(&mut answers).await.id, 3, "the release was read");
    session.changes.wrote(wrote(5));
    let first = answer(&mut answers).await;
    let newest = Told::Body(abi::encode(&head(5)));
    assert_eq!((first.id, first.told), (1, newest));
}

/// Blocks on and on, each once the fan-out took the last.
async fn written_past(changes: &Changes<E>) {
    for height in 5.. {
        changes.wrote(wrote(height));
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_node_that_stops_says_so_to_a_session_that_hears_its_heads() {
    let (client, mut answers) = mpsc::unbounded();
    let session = sessioned_on(client, 4);
    session
        .asks
        .unbounded_send(asked(1, SessionAsked::Heads))
        .unwrap();
    assert_eq!(told(&mut answers).await, Told::Status(200));
    session.changes.hang_up().await;
    let Some(Message::Close(Some(close))) = answers.next().await else {
        panic!("a stopping node closes the session with its reason");
    };
    assert_eq!(close.reason.as_str(), "the node stopped");
    session.serving.await.unwrap();
}
