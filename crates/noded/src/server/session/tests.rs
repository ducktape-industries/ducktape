use std::convert::Infallible;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::HeaderMap;
use axum::routing::post;
use futures::channel::mpsc;
use tokio::sync::oneshot;

use super::*;

type Asked = Result<Message, Infallible>;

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
    let serving = tokio::spawn(served(client, asked, routes));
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
    let serving = tokio::spawn(served(client, asked, pinning(kept)));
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
    let serving = tokio::spawn(served(client, asked, pinning(kept)));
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
    let serving = tokio::spawn(served(client, asked, routes));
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
    let serving = tokio::spawn(served(client, asked, routes));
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
    let serving = tokio::spawn(served(client, asked, routes));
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
