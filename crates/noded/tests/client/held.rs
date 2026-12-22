use super::*;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::routing::post;
use blob::contract::{Bundle, Custody, Query as BlobQuery, Reply as BlobReply};
use commonware_cryptography::{Signer as _, ed25519};
use host::Layer;
use node::Frame;
use noded::wire::{Ask, Query, Status};
use tokio::sync::Notify;

#[derive(Clone, Copy)]
enum Scenario {
    Held,
    Changed,
    WrongReply,
    Closed,
}

struct Reading {
    scenario: Scenario,
    queries: AtomicUsize,
    queried: Notify,
}

async fn status() -> Vec<u8> {
    abi::encode(&Status {
        network: "hold-test".into(),
        time: 0,
        block_time_ms: 1,
        epoch_length: 1,
        height: 3,
        tip: [3; 32],
        root: Root([3; 32]),
        epoch: 0,
        identity: vec![],
        contract: noded::NODE_CONTRACT,
        genesis: [0; 32],
        roles: Default::default(),
    })
}

async fn query(State(reading): State<Arc<Reading>>, body: axum::body::Bytes) -> Vec<u8> {
    let ask: Query = abi::decode(&body).unwrap();
    assert_eq!(ask.layer, Layer::Confirmed);
    let Ask::Signed(bytes) = ask.ask else {
        panic!("a bundle read is signed")
    };
    let frame = Frame::decode(&bytes).unwrap();
    node::verify_query(&bytes, b"hold-test").unwrap();
    assert_eq!(frame.body.target, "custody");
    assert_eq!(
        abi::decode::<BlobQuery>(&frame.body.payload).unwrap(),
        BlobQuery::Bundle { n: 9 }
    );
    let n = reading.queries.fetch_add(1, Ordering::SeqCst);
    reading.queried.notify_one();
    let held = matches!(reading.scenario, Scenario::Held) || n > 0;
    let reply = match reading.scenario {
        Scenario::WrongReply => BlobReply::Held(None),
        _ => BlobReply::Bundle(Some(Bundle {
            putter: 1,
            height: 2,
            blobs: vec![],
            custody: if held {
                Custody::Held { since: 7 }
            } else {
                Custody::Receipted(vec![])
            },
        })),
    };
    abi::encode(&abi::encode(&reply))
}

async fn changes(State(reading): State<Arc<Reading>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        reading.queried.notified().await;
        if matches!(reading.scenario, Scenario::Changed) {
            let change = Change {
                height: 8,
                root: Root([8; 32]),
                writes: vec![],
            };
            socket
                .send(Message::Binary(abi::encode(&change).into()))
                .await
                .unwrap();
            let _ = socket.recv().await;
        }
    })
}

async fn run(scenario: Scenario) -> (node_client::Result<u64>, usize) {
    let reading = Arc::new(Reading {
        scenario,
        queries: AtomicUsize::new(0),
        queried: Notify::new(),
    });
    let router = Router::new()
        .route(route::STATUS, get(status))
        .route(route::QUERY, post(query))
        .route(&format!("{}/{{program}}", route::CHANGES), get(changes))
        .with_state(reading.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = Client::new(format!("http://{address}"));
    let result = client
        .held("custody", 9, &ed25519::PrivateKey::from_seed(1))
        .await;
    server.abort();
    (result, reading.queries.load(Ordering::SeqCst))
}

#[tokio::test]
async fn an_already_held_bundle_reads_through_its_signed_program_query() {
    let (result, queries) = run(Scenario::Held).await;
    assert_eq!(result.unwrap(), 7);
    assert_eq!(queries, 1);
}

#[tokio::test]
async fn a_change_event_reasks_the_bundle_without_reading_raw_writes() {
    let (result, queries) = run(Scenario::Changed).await;
    assert_eq!(result.unwrap(), 7);
    assert_eq!(queries, 2);
}

#[tokio::test]
async fn a_different_reply_is_not_treated_as_a_pending_bundle() {
    let (result, _) = run(Scenario::WrongReply).await;
    assert!(matches!(result, Err(node_client::Error::Decode(_))));
}

#[tokio::test]
async fn a_closed_stream_ends_a_pending_bundle_wait() {
    let (result, queries) = run(Scenario::Closed).await;
    assert!(result.is_err());
    assert_eq!(queries, 1);
}
