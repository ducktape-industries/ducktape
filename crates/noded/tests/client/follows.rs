use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::ws::WebSocket;
use noded::wire::{Head, Pushed, SessionAsk, SessionAsked, SessionTold, Told, capabilities};
use tokio::sync::Notify;

const PROGRAMS: [&str; 3] = ["programs", "valset", "halo"];

#[derive(Default)]
struct Opened {
    sessions: AtomicUsize,
    sockets: AtomicUsize,
    stops: Notify,
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [height as u8; 32],
        time: height,
    }
}

fn wrote(program: &str) -> Pushed {
    Pushed::Block {
        height: 1,
        root: Root([1; 32]),
        writes: vec![(program.as_bytes().to_vec(), None)],
        answers: Vec::new(),
    }
}

async fn session(State(opened): State<Arc<Opened>>, upgrade: WebSocketUpgrade) -> Response {
    opened.sessions.fetch_add(1, Ordering::SeqCst);
    upgrade.on_upgrade(move |mut socket| async move {
        loop {
            let message = tokio::select! {
                message = socket.recv() => message,
                () = opened.stops.notified() => return,
            };
            let Some(Ok(Message::Binary(ask))) = message else {
                return;
            };
            let SessionAsk { id, asked, .. } = abi::decode(&ask).unwrap();
            let body = match asked {
                SessionAsked::Heads => abi::encode(&head(1)),
                SessionAsked::Follow(follow) => abi::encode(&wrote(&follow.program)),
                _ => continue,
            };
            tell(&mut socket, id, Told::Status(200)).await;
            tell(&mut socket, id, Told::Body(body)).await;
        }
    })
}

async fn tell(socket: &mut WebSocket, id: u64, told: Told) {
    let told = abi::encode(&SessionTold { id, told });
    socket.send(Message::Binary(told.into())).await.unwrap();
}

async fn alone(State(opened): State<Arc<Opened>>, upgrade: WebSocketUpgrade) -> Response {
    opened.sockets.fetch_add(1, Ordering::SeqCst);
    upgrade.on_upgrade(|mut socket| async move {
        let _ = socket.recv().await;
    })
}

async fn serving(served: Option<Vec<String>>) -> (Client, Arc<Opened>) {
    let opened = Arc::new(Opened::default());
    let mut router = Router::new()
        .route(route::SESSION, get(session))
        .route(&format!("{}/{{program}}", route::WATCH), get(alone))
        .route(route::HEADS, get(alone));
    if let Some(served) = served {
        let served = abi::encode(&served);
        router = router.route(route::CAPABILITIES, get(move || async move { served }));
    }
    let router = router.with_state(opened.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (Client::new(format!("http://{address}")), opened)
}

#[tokio::test]
async fn every_follow_and_the_heads_of_a_client_share_one_socket_and_its_loss_ends_them_all() {
    let (client, opened) = serving(Some(capabilities::served())).await;
    let mut heads = client.heads().await.unwrap();
    let mut other = client.clone().heads().await.unwrap();
    let mut written = Vec::new();
    for program in PROGRAMS {
        written.push(client.written(program).await.unwrap());
    }
    assert_eq!(heads.next().await.unwrap().unwrap(), head(1));
    assert_eq!(other.next().await.unwrap().unwrap(), head(1));
    for (program, written) in PROGRAMS.iter().zip(&mut written) {
        assert_eq!(written.next().await.unwrap().unwrap(), wrote(program));
    }
    assert_eq!(opened.sessions.load(Ordering::SeqCst), 1);
    assert_eq!(opened.sockets.load(Ordering::SeqCst), 0);
    opened.stops.notify_one();
    for written in &mut written {
        assert!(written.next().await.unwrap().is_err());
        assert!(written.next().await.is_none());
    }
    assert!(heads.next().await.unwrap().is_err());
    let mut again = client.heads().await.unwrap();
    assert_eq!(again.next().await.unwrap().unwrap(), head(1));
    assert_eq!(opened.sessions.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_node_that_names_no_follows_on_a_session_serves_each_on_a_socket_of_its_own() {
    for served in [None, Some(vec![capabilities::SESSION.to_owned()])] {
        let (client, opened) = serving(served).await;
        let _heads = client.heads().await.unwrap();
        let _written = client.written("halo").await.unwrap();
        assert_eq!(opened.sessions.load(Ordering::SeqCst), 0);
        assert_eq!(opened.sockets.load(Ordering::SeqCst), 2);
    }
}
