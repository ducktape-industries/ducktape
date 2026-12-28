use std::sync::atomic::{AtomicUsize, Ordering};

use abi::chain::{Frame, Layer, Preconfirm};
use abi::reason;
use axum::extract::OriginalUri;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::Request;
use axum::http::header::CONTENT_TYPE;
use axum::serve::ListenerExt as _;
use node_client::wire::{
    Ask, Query, SessionAsk, SessionAsked, SessionRoute, SessionTold, Submit, Submitted, Told,
};
use tower::ServiceExt as _;

use super::*;

fn key() -> PrivateKey {
    PrivateKey::from_seed(1)
}

async fn served(routes: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    format!("http://{at}")
}

async fn answered(path: &str) -> StatusCode {
    let source = Client::new("http://source.invalid".to_owned());
    let asked = Request::builder().uri(path).body(Body::empty()).unwrap();
    let Ok(answer) = routes(source, &key()).oneshot(asked).await;
    answer.status()
}

#[tokio::test]
async fn the_session_is_relayed_as_a_socket_like_the_heads_and_never_proxied_as_plain_http() {
    let heads = answered(route::HEADS).await;
    assert_ne!(heads, StatusCode::BAD_GATEWAY);
    assert_eq!(answered(route::SESSION).await, heads);
}

#[tokio::test]
async fn a_relayed_socket_reaches_the_source_with_the_pass_its_reader_carried() {
    let (heard, mut passes) = tokio::sync::mpsc::unbounded_channel();
    let watched = move |OriginalUri(uri): OriginalUri, headers: HeaderMap, up: WebSocketUpgrade| {
        let pass = headers.get(READ_HEADER).cloned();
        heard.send((uri.to_string(), pass)).unwrap();
        async move { up.on_upgrade(|_| async {}) }
    };
    let source = served(Router::new().route("/v1/watch/chat", get(watched))).await;
    let near = served(routes(Client::new(source), &key())).await;
    let near = format!("{}/v1/watch/chat?keys", near.replacen("http", "ws", 1));
    let client = Client::new(String::new());
    let headed = client.websocket(near.clone(), Some("ab"), None).await;
    headed.unwrap();
    let mut request = tungstenite::client::IntoClientRequest::into_client_request(near).unwrap();
    let offered = node_client::wire::socket_protocols("cd").join(", ");
    request
        .headers_mut()
        .insert(SEC_WEBSOCKET_PROTOCOL.as_str(), offered.parse().unwrap());
    let (_browser, answer) = tokio_tungstenite::connect_async(request).await.unwrap();
    let taken = &answer.headers()[SEC_WEBSOCKET_PROTOCOL.as_str()];
    assert_eq!(taken, SOCKET_PROTOCOL);
    for pass in ["ab", "cd"] {
        let (uri, carried) = passes.recv().await.unwrap();
        assert_eq!(uri, "/v1/watch/chat?keys");
        assert_eq!(carried.unwrap(), pass);
    }
}

async fn listening(routes: Router) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let connections = Arc::new(AtomicUsize::new(0));
    let opened = connections.clone();
    let listener = listener.tap_io(move |_| {
        opened.fetch_add(1, Ordering::SeqCst);
    });
    tokio::spawn(async move { axum::serve(listener, routes).await });
    (at.to_string(), connections)
}

async fn pools_an_ask_of_any_length(upgrade: WebSocketUpgrade) -> Response {
    let upgrade = upgrade
        .max_message_size(usize::MAX)
        .max_frame_size(usize::MAX);
    upgrade.on_upgrade(|mut socket| async move {
        while let Some(Ok(Message::Binary(ask))) = socket.recv().await {
            let ask: SessionAsk = abi::decode(&ask).unwrap();
            let pooled = abi::encode(&Submitted::Pooled);
            for told in [Told::Status(200), Told::Body(pooled), Told::Ended] {
                let told = abi::encode(&SessionTold { id: ask.id, told });
                let _ = socket.send(Message::Binary(told.into())).await;
            }
        }
    })
}

async fn door() -> (String, Arc<AtomicUsize>) {
    let node = Router::new().route(route::SESSION, get(pools_an_ask_of_any_length));
    let (node, _) = listening(node).await;
    listening(routes(Client::new(format!("http://{node}")), &key())).await
}

type Heard = Arc<std::sync::Mutex<Vec<(String, Option<Vec<u8>>, Vec<u8>)>>>;

fn status() -> node_client::wire::Status {
    node_client::wire::Status {
        network: "pond".into(),
        time: 0,
        block_time_ms: 1000,
        epoch_length: 64,
        height: 9,
        tip: [9; 32],
        root: abi::Root([0; 32]),
        epoch: 0,
        identity: Vec::new(),
        contract: 0,
        genesis: [0; 32],
        roles: abi::Roles::default(),
    }
}

fn asker(headers: &HeaderMap) -> Option<Vec<u8>> {
    let pass = headers.get(READ_HEADER)?;
    let frame = Frame::decode(&hex::decode(pass).unwrap()).unwrap();
    Some(frame.body.signer)
}

async fn hearing() -> (String, Heard) {
    let heard = Heard::default();
    let kept = heard.clone();
    let answered = move |uri: Uri, headers: HeaderMap, body: axum::body::Bytes| {
        let asked = (uri.path().to_owned(), asker(&headers), body.to_vec());
        kept.lock().unwrap().push(asked);
        async { abi::encode(&b"read".to_vec()) }
    };
    let node = Router::new()
        .route(route::STATUS, get(|| async { abi::encode(&status()) }))
        .route("/v1/{*rest}", any(answered));
    let door = routes(Client::new(served(node).await), &key());
    (served(door).await, heard)
}

fn public(key: &PrivateKey) -> Vec<u8> {
    key.public_key().as_ref().to_vec()
}

#[tokio::test]
async fn a_command_reads_programs_blobs_and_health_as_this_computer_and_the_rest_as_itself() {
    let (door, heard) = hearing().await;
    let run = PrivateKey::from_seed(7);
    let lent = Client::new(format!("{door}{}", lent(&key()))).asking_as(run.clone());
    let answer = lent.ask(Layer::Confirmed, "forge", b"refs".to_vec()).await;
    assert_eq!(answer.unwrap(), b"read");
    for route in [route::BLOBS, route::BLOBS_SECTIONS, route::BLOCK] {
        let asked = lent.http().unwrap().post(format!("{}{route}", lent.base()));
        let asked = asked.header(READ_HEADER, hex::encode(frame_of(&run)));
        asked.body("asked").send().await.unwrap();
    }
    let unsigned = lent
        .http()
        .unwrap()
        .get(format!("{}{}", lent.base(), route::HEALTH));
    assert_eq!(unsigned.send().await.unwrap().status(), StatusCode::OK);
    let heard = std::mem::take(&mut *heard.lock().unwrap());
    let [(query, by, body), blobs, sections, block, health] = heard.as_slice() else {
        panic!("five asks, not {}", heard.len());
    };
    assert_eq!((query.as_str(), by), (route::QUERY, &Some(public(&key()))));
    let Query { ask, .. } = abi::decode(body).unwrap();
    let Ask::Signed(frame) = ask else {
        panic!("this computer signs what it asks");
    };
    let signed = Frame::decode(&frame).unwrap().body;
    assert_eq!(signed.signer, public(&key()));
    assert_eq!(
        (signed.target.as_str(), signed.payload.as_slice()),
        ("forge", &b"refs"[..])
    );
    let as_heard = |route: &str, by: &PrivateKey| {
        let body = b"asked".to_vec();
        (route.to_owned(), Some(public(by)), body)
    };
    assert_eq!(blobs, &as_heard(route::BLOBS, &key()));
    assert_eq!(sections, &as_heard(route::BLOBS_SECTIONS, &key()));
    assert_eq!(block, &as_heard(route::BLOCK, &run));
    let by_this_computer = Some(public(&key()));
    assert_eq!(
        health,
        &(route::HEALTH.to_owned(), by_this_computer, Vec::new())
    );
}

#[tokio::test]
async fn a_command_follows_a_programs_changes_as_this_computer_and_any_other_asker_as_itself() {
    let (heard, mut askers) = tokio::sync::mpsc::unbounded_channel();
    let followed = move |headers: HeaderMap, up: WebSocketUpgrade| {
        heard.send(asker(&headers)).unwrap();
        async move { up.on_upgrade(|_| async {}) }
    };
    let node = Router::new()
        .route(route::STATUS, get(|| async { abi::encode(&status()) }))
        .route("/v1/changes/{*program}", get(followed));
    let door = served(routes(Client::new(served(node).await), &key())).await;
    let (computer, run) = (key(), PrivateKey::from_seed(7));
    for (path, by) in [(lent(&computer), &computer), (String::new(), &run)] {
        let client = Client::new(format!("{door}{path}")).asking_as(run.clone());
        let _changes = client.changes("blobs").await.unwrap();
        assert_eq!(askers.recv().await.unwrap(), Some(public(by)), "{path:?}");
    }
}

#[tokio::test]
async fn a_question_health_can_not_answer_is_told_why_as_the_node_said_it() {
    const SAID: &str = r#"{"error":"since 900 is past the tip 9"}"#;
    let json = || [(CONTENT_TYPE, "application/json")];
    let no = move || async move { (StatusCode::BAD_REQUEST, json(), SAID) };
    let node = Router::new()
        .route(route::STATUS, get(|| async { abi::encode(&status()) }))
        .route(route::HEALTH, get(no));
    let door = served(routes(Client::new(served(node).await), &key())).await;
    let at = format!("{door}{}{}?since=900", lent(&key()), route::HEALTH);
    let answer = reqwest::get(at).await.unwrap();
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    assert_eq!(answer.headers()[CONTENT_TYPE], "application/json");
    assert_eq!(answer.text().await.unwrap(), SAID);
}

#[tokio::test]
async fn nothing_that_was_not_told_the_path_asks_as_this_computer() {
    let (door, heard) = hearing().await;
    let run = PrivateKey::from_seed(7);
    let plain = Client::new(door.clone()).asking_as(run.clone());
    plain
        .ask(Layer::Confirmed, "forge", Vec::new())
        .await
        .unwrap();
    let elsewhere = lent(&PrivateKey::from_seed(2));
    let asked = plain
        .http()
        .unwrap()
        .get(format!("{door}{elsewhere}{}", route::PROGRAMS));
    assert_eq!(asked.send().await.unwrap().status(), StatusCode::NOT_FOUND);
    let heard = heard.lock().unwrap();
    let by: Vec<_> = heard.iter().map(|(_, by, _)| by.clone()).collect();
    assert_eq!(by, [Some(public(&run))]);
}

fn frame_of(key: &PrivateKey) -> Vec<u8> {
    use chain_frame::frame::Signing as _;
    Frame::sign_read(key, b"pond", status().anchor()).encode()
}

fn submitting(frame: usize) -> Vec<u8> {
    let submit = Submit {
        frame: vec![0; frame],
        preconfirm: Preconfirm::Off,
    };
    abi::encode(&SessionAsk {
        id: 1,
        pass: None,
        asked: SessionAsked::Route {
            route: SessionRoute::Submit,
            body: abi::encode(&submit),
        },
    })
}

fn longest_frame() -> usize {
    SESSION_MESSAGE_BYTES - submitting(0).len()
}

#[tokio::test]
async fn the_door_carries_the_longest_ask_and_one_past_it_is_refused_alone() {
    let (door, sessions) = door().await;
    let client = Client::new(format!("http://{door}")).sessioned();
    let submit = |frame: usize| client.submit(vec![0; frame], Preconfirm::Off);
    assert!(submit(longest_frame()).await.is_ok());
    let Err(Error::Refused(refusal)) = submit(longest_frame() + 1).await else {
        panic!("an ask no session takes is refused");
    };
    assert_eq!(refusal.reason, reason::CAPACITY);
    assert!(submit(0).await.is_ok());
    assert_eq!(sessions.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_message_past_the_longest_ask_ends_its_session_at_the_door() {
    let (door, _) = door().await;
    let url = format!("ws://{door}{}", route::SESSION);
    let (mut socket, _) = tokio_tungstenite::connect_async(url).await.unwrap();
    let message = tungstenite::Message::Binary(submitting(longest_frame() + 1));
    let _ = socket.send(message).await;
    while let Some(Ok(told)) = socket.next().await {
        assert!(!told.is_binary(), "the door carried a longer message");
    }
}
