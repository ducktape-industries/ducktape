use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::routing::post;
use futures::channel::mpsc;
use tokio::sync::oneshot;

use super::*;
use crate::changes::{Changes, Follows, Published, Subscription, Wrote, fan};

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
    let serving = tokio::spawn(served(client, asked, routes, Unfollowed));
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
    let serving = tokio::spawn(served(client, asked, pinning(kept), Unfollowed));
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
    let serving = tokio::spawn(served(client, asked, pinning(kept), Unfollowed));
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
    let serving = tokio::spawn(served(client, asked, routes, Unfollowed));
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
    let serving = tokio::spawn(served(client, asked, routes, Unfollowed));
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
    let serving = tokio::spawn(served(client, asked, routes, Unfollowed));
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

type E = commonware_runtime::tokio::Context;

/// A node whose heads are its fan-out's, and whose follow of `loud` says each height its test tells it,
/// of `spent` ends, and of any other program says nothing.
#[derive(Clone)]
struct Node {
    changes: Changes<E>,
    loud: Arc<Mutex<Option<futures::channel::mpsc::UnboundedReceiver<Vec<u8>>>>>,
    followed: mpsc::UnboundedSender<oneshot::Receiver<()>>,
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
        followed(move |mut line| async move {
            let _left = left;
            if spent {
                return Over::Refused(Refusal::new(reason::UNAUTHORIZED, "read no longer"));
            }
            let mut loud = loud;
            while let Some(pushed) = match &mut loud {
                Some(loud) => loud.next().await,
                None => std::future::pending().await,
            } {
                let _ = line.0.send(pushed).await;
            }
            Over::Stopped
        })
    }
}

fn network(epoch_length: u64) -> consensus::Network {
    let timeouts = consensus::Timeouts::default();
    consensus::Network {
        epoch_length,
        cadence: consensus::Cadence::new(std::time::Duration::from_secs(1), timeouts).unwrap(),
    }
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
    let node = Node {
        changes: changes.clone(),
        loud: Arc::new(Mutex::new(Some(louder))),
        followed,
    };
    let (asks, asking) = mpsc::unbounded();
    let serving = tokio::spawn(served(client, asking, Router::new(), node));
    Sessioned {
        changes,
        asks,
        loud,
        follows,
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
