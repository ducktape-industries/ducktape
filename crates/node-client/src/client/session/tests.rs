use tokio::io::DuplexStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::*;
use crate::wire::{CatalogAsk, CatalogPage, Head, Pinned};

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
        open: tokio::sync::Mutex::new(Some(Open { asks, driving })),
        asked: AtomicU64::new(1),
        sockets: AtomicU64::new(1),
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

fn asking(id: u64) -> (Asking, mpsc::UnboundedReceiver<Told>) {
    let (telling, told) = mpsc::unbounded_channel();
    let asked = SessionAsked::Route {
        route: SessionRoute::Tx,
        body: Vec::new(),
    };
    let ask = SessionAsk {
        id,
        pass: None,
        asked,
    };
    (Asking::Ask(ask, telling), told)
}

async fn heard(node: &mut Node) -> SessionAsk {
    loop {
        let message = node.next().await.unwrap().unwrap();
        if let Message::Binary(bytes) = message {
            return abi::decode(&bytes).unwrap();
        }
    }
}

async fn tell(node: &mut Node, id: u64, told: Told) {
    let told = abi::encode(&SessionTold { id, told });
    node.send(Message::Binary(told)).await.unwrap();
}

#[tokio::test]
async fn each_ask_hears_what_the_node_tells_under_its_own_id() {
    let (asks, mut node) = linked().await;
    let (first, mut first_told) = asking(1);
    let (second, mut second_told) = asking(2);
    assert!(asks.send(first).is_ok());
    assert!(asks.send(second).is_ok());
    assert_eq!(heard(&mut node).await.id, 1);
    assert_eq!(heard(&mut node).await.id, 2);
    tell(&mut node, 2, Told::Status(200)).await;
    tell(&mut node, 1, Told::Status(400)).await;
    tell(&mut node, 2, Told::Body(vec![7])).await;
    tell(&mut node, 2, Told::Ended).await;
    tell(&mut node, 1, Told::Ended).await;
    assert_eq!(second_told.recv().await, Some(Told::Status(200)));
    assert_eq!(second_told.recv().await, Some(Told::Body(vec![7])));
    assert_eq!(second_told.recv().await, Some(Told::Ended));
    assert_eq!(second_told.recv().await, None);
    assert_eq!(first_told.recv().await, Some(Told::Status(400)));
    assert_eq!(first_told.recv().await, Some(Told::Ended));
}

#[tokio::test]
async fn the_socket_ending_fails_an_ask_still_waiting_and_closes_the_session() {
    let (asks, mut node) = linked().await;
    let (first, mut told) = asking(1);
    assert!(asks.send(first).is_ok());
    heard(&mut node).await;
    tell(&mut node, 1, Told::Status(200)).await;
    assert_eq!(told.recv().await, Some(Told::Status(200)));
    drop(node);
    let waiting = Heard {
        status: StatusCode::OK,
        told,
    };
    assert!(matches!(waiting.whole().await, Err(Error::Closed)));
    asks.closed().await;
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
    let pinning = session.pinned(&client, SessionRoute::Pin, None);
    let (held, pinned_by) = tokio::join!(pinning, node_tells);
    let held = held.unwrap();
    assert_eq!(held.pinned, PINNED);
    drop(held);
    let let_go = heard(&mut node).await;
    assert_eq!(let_go.asked, SessionAsked::Release(pinned_by));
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
async fn an_ask_the_socket_takes_no_more_of_stops_no_answer_being_heard() {
    let (node, mut taken) = futures::channel::mpsc::channel(0);
    let (tell, told) = futures::channel::mpsc::unbounded::<Result<Message>>();
    let (asks, asked) = mpsc::unbounded_channel();
    tokio::spawn(over(node, told, asked));
    let (first, mut first_told) = asking(1);
    assert!(asks.send(first).is_ok());
    assert!(matches!(taken.next().await, Some(Message::Binary(_))));
    for id in [2, 3] {
        assert!(asks.send(asking(id).0).is_ok());
    }
    let answer = abi::encode(&SessionTold {
        id: 1,
        told: Told::Status(200),
    });
    assert!(tell.unbounded_send(Ok(Message::Binary(answer))).is_ok());
    assert_eq!(first_told.recv().await, Some(Told::Status(200)));
}

#[tokio::test]
async fn a_cut_answer_ends_its_chunks_with_the_cut() {
    let (telling, told) = mpsc::unbounded_channel();
    assert!(telling.send(Told::Body(vec![1])).is_ok());
    assert!(telling.send(Told::Cut("gone".to_owned())).is_ok());
    let heard = Heard {
        status: StatusCode::OK,
        told,
    };
    let mut chunks = heard.chunks();
    let first = chunks.next().await.unwrap().unwrap();
    assert_eq!(first.as_ref(), [1]);
    assert!(matches!(chunks.next().await, Some(Err(Error::Cut))));
    assert!(chunks.next().await.is_none());
}
