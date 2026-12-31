use std::sync::atomic::{AtomicUsize, Ordering};

use abi::chain::{Frame, Layer, Preconfirm};
use axum::extract::OriginalUri;
use axum::extract::ws::WebSocketUpgrade;
use axum::http::Request;
use axum::http::header::CONTENT_TYPE;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_client::wire::{
    Ask, Query, SessionAsk, SessionAsked, SessionRoute, SessionTold, Submit, Submitted, Told,
};
use node_client::{Way, sim};
use tower::ServiceExt as _;

use super::*;
use crate::placed::keeper;

const DOOR: &str = "http://node";

fn key() -> PrivateKey {
    PrivateKey::from_seed(1)
}

fn lender() -> Arc<Lender> {
    Arc::new(Lender::new(key(), "/halo".into()))
}

/// What the halo runs in a folder of its home, for as long as this is held.
struct Running {
    lender: Arc<Lender>,
    folder: std::path::PathBuf,
    _home: tempfile::TempDir,
    _keeper: keeper::Handed,
}

fn running() -> Running {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join("placed/compute/runs/9-1");
    std::fs::create_dir_all(&folder).unwrap();
    Running {
        lender: Arc::new(Lender::new(key(), home.path().to_owned())),
        _keeper: keeper::handed(&folder).unwrap(),
        folder,
        _home: home,
    }
}

impl Running {
    /// The address of its first step, which goes on now.
    fn lent(&self, reads: Reads) -> String {
        let began = self.lender.began(&self.folder).unwrap();
        std::fs::write(self.folder.join("step"), "0").unwrap();
        let lent = self.lender.lends(&began, Some(0), reads);
        format!("{DOOR}{}", lent.path())
    }
}

async fn answered(path: &str) -> StatusCode {
    let source = Client::new("http://source.invalid".to_owned());
    let asked = Request::builder().uri(path).body(Body::empty()).unwrap();
    let Ok(answer) = routes(source, lender()).oneshot(asked).await;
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
    let source = Router::new().route("/v1/watch/chat", get(watched));
    let door = sim::way(routes(sim::client(source), lender()));
    let client = Client::by(door.clone(), DOOR);
    let near = format!("{}/v1/watch/chat?keys", DOOR.replacen("http", "ws", 1));
    let headed = client.websocket(near.clone(), Some("ab"), None).await;
    headed.unwrap();
    let mut request = tungstenite::client::IntoClientRequest::into_client_request(near).unwrap();
    let offered = node_client::wire::socket_protocols("cd").join(", ");
    request
        .headers_mut()
        .insert(SEC_WEBSOCKET_PROTOCOL.as_str(), offered.parse().unwrap());
    let stream = door.open(request.uri()).await.unwrap();
    let (_browser, answer) = tokio_tungstenite::client_async(request, stream)
        .await
        .unwrap();
    let taken = &answer.headers()[SEC_WEBSOCKET_PROTOCOL.as_str()];
    assert_eq!(taken, SOCKET_PROTOCOL);
    for pass in ["ab", "cd"] {
        let (uri, carried) = passes.recv().await.unwrap();
        assert_eq!(uri, "/v1/watch/chat?keys");
        assert_eq!(carried.unwrap(), pass);
    }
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

fn door() -> (Client, Arc<AtomicUsize>) {
    let sessions = Arc::new(AtomicUsize::new(0));
    let opened = sessions.clone();
    let session = move |upgrade: WebSocketUpgrade| {
        opened.fetch_add(1, Ordering::SeqCst);
        pools_an_ask_of_any_length(upgrade)
    };
    let node = Router::new().route(route::SESSION, get(session));
    (sim::client(routes(sim::client(node), lender())), sessions)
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

fn hearing(lender: &Arc<Lender>) -> (Arc<dyn Way>, Heard) {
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
    (sim::way(routes(sim::client(node), lender.clone())), heard)
}

fn public(key: &PrivateKey) -> Vec<u8> {
    key.public_key().as_ref().to_vec()
}

#[tokio::test]
async fn a_command_reads_programs_blobs_and_health_as_this_computer_and_the_rest_as_itself() {
    let running = running();
    let (door, heard) = hearing(&running.lender);
    let run = PrivateKey::from_seed(7);
    let lent = Client::by(door, running.lent(Reads::Everything)).asking_as(run.clone());
    let answer = lent.ask(Layer::Confirmed, "forge", b"refs".to_vec()).await;
    assert_eq!(answer.unwrap(), b"read");
    for route in [route::BLOBS, route::BLOBS_SECTIONS, route::BLOCK] {
        let asked = lent.http().unwrap().post(format!("{}{route}", lent.base()));
        let asked = asked.header(READ_HEADER, hex::encode(frame_of(&run)));
        lent.send(asked.body("asked")).await.unwrap();
    }
    let unsigned = lent
        .http()
        .unwrap()
        .get(format!("{}{}", lent.base(), route::HEALTH));
    assert_eq!(lent.send(unsigned).await.unwrap().status(), StatusCode::OK);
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
    let running = running();
    let door = sim::way(routes(sim::client(node), running.lender.clone()));
    let (computer, run) = (key(), PrivateKey::from_seed(7));
    let asked_at = [
        (Some("blobs"), &computer),
        (Some("forge"), &run),
        (None, &run),
    ];
    for (lets_read, by) in asked_at {
        let its_own = lets_read.map(|program| running.lent(Reads::These(vec![program.to_owned()])));
        let path = its_own.unwrap_or_else(|| DOOR.to_owned());
        let client = Client::by(door.clone(), &path).asking_as(run.clone());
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
    let running = running();
    let door = sim::client(routes(sim::client(node), running.lender.clone()));
    let lent = running.lent(Reads::Everything);
    let at = format!("{lent}{}?since=900", route::HEALTH);
    let asked = door.http().unwrap().get(at);
    let answer = door.send(asked).await.unwrap();
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    assert_eq!(answer.headers()[CONTENT_TYPE], "application/json");
    assert_eq!(answer.text().await.unwrap(), SAID);
}

#[tokio::test]
async fn nothing_that_was_not_told_the_path_asks_as_this_computer() {
    let running = running();
    let (door, heard) = hearing(&running.lender);
    let run = PrivateKey::from_seed(7);
    let plain = Client::by(door, DOOR).asking_as(run.clone());
    plain
        .ask(Layer::Confirmed, "forge", Vec::new())
        .await
        .unwrap();
    let folder = running.folder.parent().unwrap().parent().unwrap();
    let elsewhere = Lender::new(PrivateKey::from_seed(2), folder.to_owned());
    let began = elsewhere.began(&running.folder).unwrap();
    let elsewhere = elsewhere.lends(&began, Some(0), Reads::Everything);
    let nothing_from_before_runs = running.lender.told_to_all();
    for path in [elsewhere.path(), &nothing_from_before_runs] {
        let at = format!("{DOOR}{path}{}", route::PROGRAMS);
        let asked = plain.http().unwrap().get(at);
        assert_eq!(
            plain.send(asked).await.unwrap().status(),
            StatusCode::NOT_FOUND
        );
    }
    let heard = heard.lock().unwrap();
    let by: Vec<_> = heard.iter().map(|(_, by, _)| by.clone()).collect();
    assert_eq!(by, [Some(public(&run))]);
}

#[tokio::test]
async fn a_step_reads_what_it_was_let_as_this_computer_and_past_it_only_what_it_signs_itself() {
    let running = running();
    let (door, heard) = hearing(&running.lender);
    let let_read_forge = running.lent(Reads::These(vec!["forge".to_owned()]));
    let step = Client::by(door.clone(), &let_read_forge);
    let read = |program: &'static str| step.ask(Layer::Confirmed, program, Vec::new());
    assert_eq!(read("forge").await.unwrap(), b"read");
    let Err(Error::Refused(refusal)) = read("ducktape-industries/chat").await else {
        panic!("a step does not read past what its run was let");
    };
    assert_eq!(refusal.reason, reason::UNAUTHORIZED);
    assert!(
        refusal.sentence.contains("ducktape-industries/chat"),
        "{refusal}"
    );
    let run = PrivateKey::from_seed(7);
    let signing = Client::by(door, &let_read_forge).asking_as(run.clone());
    let own = signing.ask(Layer::Confirmed, "ducktape-industries/chat", Vec::new());
    assert_eq!(own.await.unwrap(), b"read");
    let signers = |heard: &Heard| -> Vec<Vec<u8>> {
        let asked = std::mem::take(&mut *heard.lock().unwrap());
        let signer = |body: &[u8]| {
            let Ask::Signed(frame) = abi::decode::<Query>(body).unwrap().ask else {
                panic!("a query of a network that answers its own alone is signed");
            };
            Frame::decode(&frame).unwrap().body.signer
        };
        asked.iter().map(|(_, _, body)| signer(body)).collect()
    };
    assert_eq!(signers(&heard), [public(&key()), public(&run)]);
    let read = running.lender.told_read(&running.folder);
    assert_eq!(read, ["forge".to_owned()].into());
    assert!(running.lender.told_read(&running.folder).is_empty());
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
    let (door, sessions) = door();
    let client = door.sessioned();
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
    let (door, _) = door();
    let url = format!("{}{}", DOOR.replacen("http", "ws", 1), route::SESSION);
    let mut socket = door.websocket(url, None, None).await.unwrap();
    let message = tungstenite::Message::Binary(submitting(longest_frame() + 1));
    let _ = socket.send(message).await;
    while let Some(Ok(told)) = socket.next().await {
        assert!(!told.is_binary(), "the door carried a longer message");
    }
}
