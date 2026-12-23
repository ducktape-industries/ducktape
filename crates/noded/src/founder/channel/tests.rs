use std::sync::Mutex;

use axum::body::to_bytes;
use axum::http::Request;
use node_seal::channel::Asking;
use tower::ServiceExt as _;

use super::*;
use crate::wire::{Said, Watching};

struct Heard {
    routes: Router,
    asks: Arc<Mutex<Vec<SetupAsk>>>,
}

fn node(code: &SetupCode) -> Heard {
    let asks: Arc<Mutex<Vec<SetupAsk>>> = Arc::default();
    let hearing = asks.clone();
    let routes = routes(code.clone(), move |ask| {
        let mut asks = hearing.lock().unwrap();
        asks.push(ask);
        let answer = SetupAnswer::Refused(format!("answer {}", asks.len()));
        async move { Some(answer) }
    });
    Heard { routes, asks }
}

fn restart(seen: u64) -> SetupAsk {
    SetupAsk::Say {
        at: Watching { founding: 1, seen },
        said: Said::Restart,
    }
}

async fn sent(node: &Heard, path: &str, body: &[u8]) -> (StatusCode, Vec<u8>) {
    let request = Request::post(path)
        .body(axum::body::Body::from(body.to_vec()))
        .unwrap();
    let response = node.routes.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, body.to_vec())
}

#[tokio::test]
async fn an_ask_recorded_on_the_way_is_heard_once_and_its_answer_answers_no_other() {
    let code = SetupCode::mint();
    let node = node(&code);
    let asking = Asking::new(code);
    let unmet = asking.ask(&abi::encode(&restart(1))).unwrap();
    let (status, run) = sent(&node, route::SETUP_ASK, unmet.closed()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    asking.heard_run(&run).unwrap();
    let asked = asking.ask(&abi::encode(&restart(1))).unwrap();
    let (status, answer) = sent(&node, route::SETUP_ASK, asked.closed()).await;
    assert_eq!(status, StatusCode::OK);
    let opened = asked.open(&answer).unwrap();
    assert_eq!(
        abi::decode::<SetupAnswer>(&opened).unwrap(),
        SetupAnswer::Refused("answer 1".to_owned())
    );
    let (status, _) = sent(&node, route::SETUP_ASK, asked.closed()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(*node.asks.lock().unwrap(), [restart(1)]);
    let next = asking.ask(&abi::encode(&restart(2))).unwrap();
    assert!(next.open(&answer).is_err());
}

#[tokio::test]
async fn an_ask_of_the_nodes_last_start_is_not_heard_in_this_one() {
    let code = SetupCode::mint();
    let (before, after) = (node(&code), node(&code));
    let asking = Asking::new(code);
    let first = asking.ask(b"").unwrap();
    let (_, run) = sent(&before, route::SETUP_ASK, first.closed()).await;
    asking.heard_run(&run).unwrap();
    let asked = asking.ask(&abi::encode(&restart(1))).unwrap();
    let (status, _) = sent(&before, route::SETUP_ASK, asked.closed()).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = sent(&after, route::SETUP_ASK, asked.closed()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(after.asks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_ask_this_node_does_not_know_is_refused_as_none_of_its_own_and_does_nothing() {
    let code = SetupCode::mint();
    let node = node(&code);
    let asking = Asking::new(code);
    let first = asking.ask(b"").unwrap();
    let (_, run) = sent(&node, route::SETUP_ASK, first.closed()).await;
    asking.heard_run(&run).unwrap();
    let newer = asking.ask(&[u8::MAX, 1]).unwrap();
    let (status, _) = sent(&node, route::SETUP_ASK, newer.closed()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(node.asks.lock().unwrap().is_empty());
    let known = asking.ask(&abi::encode(&restart(1))).unwrap();
    let (status, _) = sent(&node, route::SETUP_ASK, known.closed()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the app asks again in the form it knows"
    );
}

#[tokio::test]
async fn an_app_on_the_route_before_is_told_to_update_whatever_it_sends() {
    let node = node(&SetupCode::mint());
    let (status, said) = sent(&node, route::SETUP, b"an earlier app's ask").await;
    assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
    assert_eq!(said, EARLIER.as_bytes());
    assert!(node.asks.lock().unwrap().is_empty());
}
