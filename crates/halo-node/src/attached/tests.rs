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
async fn whoever_asks_a_node_that_is_not_reached_is_told_the_cause_whole() {
    let unreached = Client::new("ftp://node".to_owned());
    let asked = Request::get(route::STATUS).body(Body::empty()).unwrap();
    let Ok(answer) = routes(unreached, lender()).oneshot(asked).await;
    assert_eq!(answer.status(), StatusCode::BAD_GATEWAY);
    let said = axum::body::to_bytes(answer.into_body(), usize::MAX).await;
    let said = String::from_utf8(said.unwrap().to_vec()).unwrap();
    assert!(said.contains("URL scheme is not allowed"), "{said}");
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

/// A node that answers its own alone, which moved its forge from `forge` to `a/forge`: this computer reads all it
/// runs, and the key of `run` the one program `a/open`.
fn of_members_alone(run: &PrivateKey) -> Router {
    use abi::kernel::programs::Reply;
    let code = |named: &str| (named.to_owned(), code_of(named));
    let all: Codes = ["a/chat", "a/forge", "a/open", "programs"].map(code).into();
    let to_run: Codes = [code("a/open")].into();
    let run = public(run);
    let listed = move |headers: HeaderMap| {
        let codes = match asker(&headers) {
            Some(by) if by == public(&key()) => Ok(abi::encode(&all)),
            Some(by) if by == run => Ok(abi::encode(&to_run)),
            _ => Err(refused(&Refusal::new(
                reason::ANCHOR,
                "its pass is too old",
            ))),
        };
        async { codes }
    };
    let asked = |body: axum::body::Bytes| async move {
        let Ask::Signed(frame) = abi::decode::<Query>(&body).unwrap().ask else {
            panic!("a node that answers its own alone is asked by a key");
        };
        let asked = Frame::decode(&frame).unwrap().body;
        assert_eq!(asked.signer, public(&key()));
        let renames = vec![("forge".to_owned(), "a/forge".to_owned())];
        let answer = match asked.target.as_str() {
            "programs" => abi::encode(&Reply::Renames(renames)),
            "forge" => b"refs".to_vec(),
            target => panic!("{target} is asked nothing"),
        };
        abi::encode(&answer)
    };
    let status = node_client::wire::Status {
        roles: abi::Roles::declared([(abi::role::PROGRAMS, "programs")]).unwrap(),
        ..status()
    };
    Router::new()
        .route(route::STATUS, get(|| async move { abi::encode(&status) }))
        .route(route::PROGRAMS, get(listed))
        .route(route::QUERY, axum::routing::post(asked))
}

type Codes = BTreeMap<ProgramId, BlobId>;

fn code_of(named: &str) -> BlobId {
    BlobId::Sha256([named.bytes().fold(0, u8::wrapping_add); 32])
}

#[tokio::test]
async fn a_step_is_listed_what_it_was_let_read_by_every_name_and_what_its_own_key_reads() {
    let running = running();
    let run = PrivateKey::from_seed(7);
    let node = sim::client(of_members_alone(&run));
    let door = sim::way(routes(node, running.lender.clone()));
    let forge = Reads::These(vec!["forge".to_owned(), "a/forge".to_owned()]);
    let forge = Client::by(door.clone(), running.lent(forge));
    let listed = async |client: &Client| -> Vec<(ProgramId, BlobId)> {
        client.programs().await.unwrap().into_iter().collect()
    };
    let named = |names: &[(&str, &str)]| -> Vec<(ProgramId, BlobId)> {
        (names.iter())
            .map(|(name, runs)| ((*name).to_owned(), code_of(runs)))
            .collect()
    };
    let let_read = [("a/forge", "a/forge"), ("forge", "a/forge")];
    assert_eq!(listed(&forge).await, named(&let_read));
    let [now, earlier] = let_read;
    let git = forge.asking_as(run.clone());
    assert_eq!(
        listed(&git).await,
        named(&[now, ("a/open", "a/open"), earlier])
    );
    let schemas = tempfile::tempdir().unwrap();
    let signer = || Ok(run.clone());
    let found = program_client::running(schemas.path(), &git, "git", signer, "forge").await;
    assert_eq!(found.unwrap(), code_of("a/forge"));
    let refs = git.ask(Layer::Confirmed, "forge", b"refs".to_vec()).await;
    assert_eq!(refs.unwrap(), b"refs");
    let late = Client::by(door.clone(), git.base()).asking_as(PrivateKey::from_seed(8));
    let Err(Error::Refused(refusal)) = late.programs().await else {
        panic!("whoever asks with a pass the node refuses hears so, to sign it anew");
    };
    assert_eq!(refusal.reason, reason::ANCHOR);
    let everything = Client::by(door, running.lent(Reads::Everything)).asking_as(run);
    assert_eq!(listed(&everything).await.len(), 4);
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
