use std::path::Path;

use futures::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message;

use crate::Client;
use crate::wire::{Head, SessionAsk, SessionTold, Told, capabilities};

/// Answers every ask that comes on one connection with the same words, and never ends it.
async fn answering(local: UnixStream, answer: Vec<u8>) {
    let mut asked = BufReader::new(local);
    loop {
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            let over = asked.read_line(&mut head).await.unwrap() == 0;
            if over {
                return;
            }
        }
        let length = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n",
            answer.len()
        );
        asked.write_all(length.as_bytes()).await.unwrap();
        asked.write_all(&answer).await.unwrap();
    }
}

/// The far end from now on. What it took before goes on answering as it did: the way it goes has
/// ended, and nothing has told it so yet.
fn bound(at: &Path) -> UnixListener {
    let _ = std::fs::remove_file(at);
    UnixListener::bind(at).unwrap()
}

fn named(at: &Path, name: &'static str) {
    let far = bound(at);
    tokio::spawn(async move {
        while let Ok((local, _)) = far.accept().await {
            tokio::spawn(answering(local, name.into()));
        }
    });
}

async fn told(client: &Client) -> String {
    let asked = client.http().unwrap().get(client.base());
    let answer = client.send(asked).await.unwrap();
    answer.text().await.unwrap()
}

#[tokio::test]
async fn an_ask_made_after_the_way_moved_goes_on_no_connection_from_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("node.sock");
    let moves = watch::Sender::new(0);
    named(&at, "first");
    let client = Client::over_ways(at.clone(), moves.subscribe()).unwrap();
    let shared = client.clone();
    assert_eq!(told(&client).await, "first");
    assert_eq!(told(&shared).await, "first");
    named(&at, "second");
    moves.send_modify(|moves| *moves += 1);
    assert_eq!(told(&shared).await, "second");
    assert_eq!(told(&client).await, "second");
}

fn at_height(at: &Path, height: u64) {
    let far = bound(at);
    let serves = vec![capabilities::SESSION_FOLLOWS.to_owned()];
    let head = Head {
        height,
        id: [1; 32],
        time: 3,
    };
    tokio::spawn(async move {
        let (local, _) = far.accept().await.unwrap();
        tokio::spawn(answering(local, abi::encode(&serves)));
        let (local, _) = far.accept().await.unwrap();
        let mut session = tokio_tungstenite::accept_async(local).await.unwrap();
        while let Some(Ok(Message::Binary(ask))) = session.next().await {
            let id = abi::decode::<SessionAsk>(&ask).unwrap().id;
            let told = Told::Body(abi::encode(&head));
            let told = abi::encode(&SessionTold { id, told });
            session.send(Message::Binary(told)).await.unwrap();
        }
    });
}

#[tokio::test]
async fn heads_asked_for_after_the_way_moved_come_on_no_session_from_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("node.sock");
    let moves = watch::Sender::new(0);
    at_height(&at, 7);
    let client = Client::over_ways(at.clone(), moves.subscribe()).unwrap();
    let mut before = client.heads().await.unwrap();
    assert_eq!(before.next().await.unwrap().unwrap().height, 7);
    at_height(&at, 9);
    moves.send_modify(|moves| *moves += 1);
    let mut after = client.heads().await.unwrap();
    assert_eq!(after.next().await.unwrap().unwrap().height, 9);
}
