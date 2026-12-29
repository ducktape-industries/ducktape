use abi::{BlobId, Refusal, reason};
use commonware_cryptography::{Signer as _, ed25519::PrivateKey};
use tokio::io::DuplexStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::*;
use crate::client::tests::status_at;
use crate::client::way::{Duplex, Opening, Way};
use crate::wire::{CatalogAsk, CatalogPage, Head, PinClose, Pinned, SESSION_MESSAGE_BYTES, Served};

type Node = WebSocketStream<DuplexStream>;

const PINNED: Pinned = Pinned {
    pin: 4,
    head: Head {
        height: 9,
        id: [1; 32],
        time: 2,
    },
};

fn framed(pinned: &Pinned) -> Vec<u8> {
    let pinned = abi::encode(pinned);
    let mut framed = (pinned.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(&pinned);
    framed
}

async fn opened() -> (Arc<Session>, Node) {
    let (near, far) = tokio::io::duplex(1 << 16);
    let socket = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    let node = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
    let (asks, asking) = mpsc::unbounded_channel();
    let driving = tokio::spawn(driven(Box::new(socket), asking)).abort_handle();
    let session = Session {
        open: Mutex::new(Some(Open { asks, driving })),
        asked: AtomicU64::new(1),
    };
    (Arc::new(session), node)
}

async fn linked() -> (mpsc::UnboundedSender<Asking>, Node) {
    let (near, far) = tokio::io::duplex(1 << 16);
    let socket = WebSocketStream::from_raw_socket(near, Role::Client, None).await;
    let node = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
    let (asks, asking) = mpsc::unbounded_channel();
    tokio::spawn(driven(Box::new(socket), asking));
    (asks, node)
}

fn asking(id: u64) -> (Asking, oneshot::Receiver<Result<Heard>>) {
    let (asker, answer) = oneshot::channel();
    let asked = SessionAsked::Route {
        route: SessionRoute::Tx,
        body: Vec::new(),
    };
    let ask = SessionAsk {
        id,
        pass: None,
        asked,
    };
    (Asking::Ask((id, asker), ask.message().unwrap()), answer)
}

async fn heard(node: &mut Node) -> SessionAsk {
    loop {
        let message = node.next().await.unwrap().unwrap();
        if let Message::Binary(bytes) = message {
            return abi::decode(&bytes).unwrap();
        }
    }
}

async fn heard_route(node: &mut Node) -> SessionAsk {
    loop {
        let sent = heard(node).await;
        if matches!(sent.asked, SessionAsked::Route { .. }) {
            return sent;
        }
    }
}

async fn tell(node: &mut Node, id: u64, told: Told) {
    let told = abi::encode(&SessionTold { id, told });
    node.send(Message::Binary(told)).await.unwrap();
}

#[tokio::test]
async fn each_ask_hears_what_the_node_tells_under_its_own_id_once_it_is_whole() {
    let (asks, mut node) = linked().await;
    let (first, first_answer) = asking(1);
    let (second, second_answer) = asking(2);
    assert!(asks.send(first).is_ok());
    assert!(asks.send(second).is_ok());
    assert_eq!(heard(&mut node).await.id, 1);
    assert_eq!(heard(&mut node).await.id, 2);
    tell(&mut node, 2, Told::Status(200)).await;
    tell(&mut node, 1, Told::Status(400)).await;
    tell(&mut node, 2, Told::Body(vec![7])).await;
    tell(&mut node, 2, Told::Body(vec![8])).await;
    tell(&mut node, 2, Told::Ended).await;
    tell(&mut node, 1, Told::Ended).await;
    let second = second_answer.await.unwrap().unwrap();
    assert_eq!((second.status, second.body), (StatusCode::OK, vec![7, 8]));
    let first = first_answer.await.unwrap().unwrap();
    let refused = (StatusCode::BAD_REQUEST, Vec::new());
    assert_eq!((first.status, first.body), refused);
}

#[tokio::test]
async fn the_socket_ending_fails_an_ask_still_waiting_and_closes_the_session() {
    let (asks, mut node) = linked().await;
    let (first, answer) = asking(1);
    assert!(asks.send(first).is_ok());
    heard(&mut node).await;
    tell(&mut node, 1, Told::Status(200)).await;
    drop(node);
    assert!(answer.await.is_err());
    asks.closed().await;
}

#[test]
fn an_answer_is_held_while_its_asker_waits_and_let_go_once_it_left() {
    let (asker, answer) = oneshot::channel();
    let answering = Answering::of(asker).told(Told::Status(200)).unwrap();
    let answering = answering.told(Told::Body(vec![1, 2])).unwrap();
    assert_eq!(answering.body, [1, 2]);
    drop(answer);
    assert!(answering.told(Told::Body(vec![3])).is_none());
}

#[tokio::test]
async fn a_dropped_pin_tells_the_node_to_let_it_go() {
    let (asks, mut node) = linked().await;
    let pinned_by = 5;
    drop(Released { asks, pinned_by });
    let released = heard(&mut node).await;
    assert_eq!(released.asked, SessionAsked::Release(5));
}

#[tokio::test]
async fn a_pin_is_read_from_the_session_and_let_go_when_its_handle_drops() {
    let (session, mut node) = opened().await;
    let client = Client::new("http://unasked".to_owned());
    let node_tells = async {
        let ask = heard(&mut node).await;
        tell(&mut node, ask.id, Told::Status(200)).await;
        tell(&mut node, ask.id, Told::Body(framed(&PINNED))).await;
        tell(&mut node, ask.id, Told::Ended).await;
        ask.id
    };
    let pinning = session.pinned(&client, SessionRoute::Pin, None, Vec::new());
    let (held, pinned_by) = tokio::join!(pinning, node_tells);
    let held = held.unwrap();
    assert_eq!(held.pinned, PINNED);
    drop(held);
    let let_go = heard(&mut node).await;
    assert_eq!(let_go.asked, SessionAsked::Release(pinned_by));
}

#[tokio::test]
async fn a_close_pin_carries_its_floor_and_a_node_that_reads_no_body_answers_its_newest() {
    let (session, mut node) = opened().await;
    let client = Client {
        session: Some(session),
        ..Client::new("http://unasked".to_owned())
    };
    let older_node = async {
        let ask = heard(&mut node).await;
        tell(&mut node, ask.id, Told::Status(200)).await;
        tell(&mut node, ask.id, Told::Body(framed(&PINNED))).await;
        tell(&mut node, ask.id, Told::Ended).await;
        ask.asked
    };
    let (held, asked) = tokio::join!(client.pin_close(Some(12)), older_node);
    let carried = SessionAsked::Route {
        route: SessionRoute::PinClose,
        body: abi::encode(&PinClose { floor: 12 }),
    };
    assert_eq!(asked, carried);
    assert_eq!(held.unwrap().pinned, PINNED);
}

#[tokio::test]
async fn an_ask_no_session_takes_is_refused_alone_and_never_sent() {
    let (session, mut node) = opened().await;
    let client = Client::new("http://unasked");
    let asked = |body: Vec<u8>| session.asked::<()>(&client, SessionRoute::Submit, None, body);
    let Err(Error::Refused(refusal)) = asked(vec![0; SESSION_MESSAGE_BYTES]).await else {
        panic!("an ask no session takes is refused");
    };
    assert_eq!(refusal.reason, reason::CAPACITY);
    let node_tells = async {
        let sent = heard(&mut node).await;
        tell(&mut node, sent.id, Told::Status(200)).await;
        tell(&mut node, sent.id, Told::Ended).await;
        sent.asked
    };
    let (answer, first_sent) = tokio::join!(asked(vec![7]), node_tells);
    answer.unwrap();
    let carried = SessionAsked::Route {
        route: SessionRoute::Submit,
        body: vec![7],
    };
    assert_eq!(first_sent, carried);
}

#[tokio::test]
async fn a_sessioned_client_reads_the_catalog_on_its_session() {
    let (session, mut node) = opened().await;
    let client = Client {
        session: Some(session),
        ..Client::new("http://unasked")
    };
    let ask = CatalogAsk {
        after: None,
        limit: 1,
    };
    let page = CatalogPage {
        offered: Vec::new(),
        next: Some("editor".into()),
    };
    let node_tells = async {
        let sent = heard(&mut node).await;
        tell(&mut node, sent.id, Told::Status(200)).await;
        tell(&mut node, sent.id, Told::Body(abi::encode(&page))).await;
        tell(&mut node, sent.id, Told::Ended).await;
        sent.asked
    };
    let reading = client.post::<_, CatalogPage>(route::CATALOG, &ask);
    let (read, asked) = tokio::join!(reading, node_tells);
    assert_eq!(read.unwrap(), page);
    let carried = SessionAsked::Route {
        route: SessionRoute::Catalog,
        body: abi::encode(&ask),
    };
    assert_eq!(asked, carried);
}

#[tokio::test]
async fn an_ask_refused_for_its_aged_pass_is_sent_again_with_another() {
    let (session, mut node) = opened().await;
    let client = Client {
        session: Some(session),
        ..Client::new("http://unasked")
    }
    .asking_as(PrivateKey::from_seed(1));
    *client.held_pass() = Some("aged".to_owned());
    let ids = vec![BlobId::Sha256([2; 32])];
    let blobs = SessionAsked::Route {
        route: SessionRoute::Blobs,
        body: abi::encode(&ids),
    };
    let status = SessionAsked::Route {
        route: SessionRoute::Status,
        body: Vec::new(),
    };
    let held = vec![Served::Held(vec![7])];
    let answers = [
        (400, abi::encode(&Refusal::new(reason::ANCHOR, "aged out"))),
        (200, abi::encode(&status_at(5))),
        (200, abi::encode(&held)),
    ];
    let node_tells = async {
        let mut asks = Vec::new();
        for (status, body) in answers {
            let sent = heard_route(&mut node).await;
            tell(&mut node, sent.id, Told::Status(status)).await;
            tell(&mut node, sent.id, Told::Body(body)).await;
            tell(&mut node, sent.id, Told::Ended).await;
            asks.push((sent.asked, sent.pass));
        }
        asks
    };
    let reading = async move { client.blobs(&ids).await };
    let (read, asks) = tokio::join!(reading, node_tells);
    assert_eq!(read.unwrap(), held);
    let [(first, aged), (between, _), (again, renewed)] = &asks[..] else {
        panic!("the node heard {asks:?}");
    };
    assert_eq!((first, between, again), (&blobs, &status, &blobs));
    assert_eq!(aged.as_deref(), Some("aged"));
    assert!(renewed.is_some() && renewed != aged, "{renewed:?}");
}

#[tokio::test]
async fn an_ask_the_socket_takes_no_more_of_stops_no_answer_being_heard() {
    let (node, mut taken) = futures::channel::mpsc::channel(0);
    let (tell, told) = futures::channel::mpsc::unbounded::<Result<Message>>();
    let (asks, asked) = mpsc::unbounded_channel();
    tokio::spawn(over(node, told, asked));
    let (first, first_answer) = asking(1);
    assert!(asks.send(first).is_ok());
    assert!(matches!(taken.next().await, Some(Message::Binary(_))));
    for id in [2, 3] {
        assert!(asks.send(asking(id).0).is_ok());
    }
    for told in [Told::Status(200), Told::Ended] {
        let answer = abi::encode(&SessionTold { id: 1, told });
        assert!(tell.unbounded_send(Ok(Message::Binary(answer))).is_ok());
    }
    let answer = first_answer.await.unwrap().unwrap();
    assert_eq!(answer.status, StatusCode::OK);
}

#[tokio::test]
async fn a_cut_answer_fails_its_ask_with_the_cut() {
    let (asks, mut node) = linked().await;
    let (first, answer) = asking(1);
    assert!(asks.send(first).is_ok());
    heard(&mut node).await;
    tell(&mut node, 1, Told::Status(200)).await;
    tell(&mut node, 1, Told::Body(vec![1])).await;
    tell(&mut node, 1, Told::Cut("gone".to_owned())).await;
    assert!(matches!(answer.await.unwrap(), Err(Error::Cut)));
}

/// The far end of every socket a client opens, for the test to take up as its node.
type Opened = mpsc::UnboundedReceiver<DuplexStream>;

#[derive(Debug)]
struct Handing(mpsc::UnboundedSender<DuplexStream>);

impl Way for Handing {
    fn open<'a>(&'a self, _: &'a Uri) -> Opening<'a> {
        let (near, far) = tokio::io::duplex(1 << 16);
        self.0.send(far).unwrap();
        Box::pin(async move { Ok(Box::new(near) as Box<dyn Duplex>) })
    }
}

fn listening() -> (Opened, Client) {
    let (handing, opened) = mpsc::unbounded_channel();
    let client = Client::by(Arc::new(Handing(handing)), "http://node");
    (opened, client.sessioned())
}

async fn pin_told(node: &mut Node) {
    let Some(Ok(Message::Binary(ask))) = node.next().await else {
        panic!("the session asks its node");
    };
    let id = abi::decode::<SessionAsk>(&ask).unwrap().id;
    for told in [Told::Status(200), Told::Body(framed(&PINNED)), Told::Ended] {
        let told = abi::encode(&SessionTold { id, told });
        node.send(Message::Binary(told)).await.unwrap();
    }
}

#[tokio::test]
async fn an_asker_that_stands_still_as_the_session_opens_holds_no_other_up() {
    let (mut opened, client) = listening();
    let mut standing_still = Box::pin(client.pin());
    assert!(futures::poll!(&mut standing_still).is_pending());
    let node = async {
        let socket = opened.recv().await.unwrap();
        let mut node = tokio_tungstenite::accept_async(socket).await.unwrap();
        pin_told(&mut node).await;
        pin_told(&mut node).await;
        node
    };
    let (pinned, _node) = tokio::join!(client.pin(), node);
    assert_eq!(pinned.unwrap().pinned, PINNED);
    assert_eq!(standing_still.await.unwrap().pinned, PINNED);
}

#[tokio::test]
async fn a_socket_that_does_not_open_fails_the_asks_that_wait_and_the_next_opens_another() {
    let (mut opened, client) = listening();
    let refused = async {
        drop(opened.recv().await.unwrap());
    };
    let (first, second, ()) = tokio::join!(client.pin(), client.pin(), refused);
    assert!(first.is_err());
    assert!(second.is_err());
    let node = async {
        let socket = opened.recv().await.unwrap();
        let mut node = tokio_tungstenite::accept_async(socket).await.unwrap();
        pin_told(&mut node).await;
        node
    };
    let (pinned, _node) = tokio::join!(client.pin(), node);
    assert_eq!(pinned.unwrap().pinned, PINNED);
}

#[tokio::test]
async fn a_pin_stands_until_the_socket_it_was_made_on_ends() {
    let (mut opened, client) = listening();
    let node = async {
        let socket = opened.recv().await.unwrap();
        let mut node = tokio_tungstenite::accept_async(socket).await.unwrap();
        pin_told(&mut node).await;
        node
    };
    let (pinned, node) = tokio::join!(client.pin(), node);
    let pinned = pinned.unwrap();
    assert!(pinned.stands());
    let (_, answered) = tokio::join!(async { drop(node) }, client.pin());
    assert!(answered.is_err());
    assert!(!pinned.stands());
}
