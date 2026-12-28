use super::*;

use abi::HashKind;
use axum::Router;
use axum::body::Bytes;
use axum::http::StatusCode;
use axum::routing::{get, post};
use keyscheme::KeyScheme;
use node_client::wire::route;

fn module(customs: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    for (name, payload) in customs {
        let mut body = vec![name.len() as u8];
        body.extend(name.as_bytes());
        body.extend(*payload);
        out.push(0);
        out.push(body.len() as u8);
        out.extend(body);
    }
    out
}

#[test]
fn a_renamed_program_is_found_under_its_new_name_while_that_one_runs() {
    let code = BlobId::Sha256([1; 32]);
    let programs = BTreeMap::from([("ducktape-industries/arcade".to_owned(), code)]);
    let renames = vec![
        ("arcade".to_owned(), "ducktape-industries/arcade".to_owned()),
        ("board".to_owned(), "ducktape-industries/board".to_owned()),
    ];
    assert!(successor(&programs, &renames, "arcade") == Some(&code));
    assert!(successor(&programs, &renames, "board").is_none());
    assert!(successor(&programs, &renames, "chat").is_none());
    assert!(successor(&programs, &[], "arcade").is_none());
    let later = BlobId::Sha256([2; 32]);
    let both = BTreeMap::from([("b".to_owned(), code), ("c".to_owned(), later)]);
    let reused = [
        ("a".to_owned(), "b".to_owned()),
        ("a".to_owned(), "c".to_owned()),
    ];
    assert!(successor(&both, &reused, "a") == Some(&later));
}

#[test]
fn a_kept_schema_reads_back_under_its_own_code_id_alone() {
    let dir = tempfile::tempdir().unwrap();
    let folder = schemas(dir.path());
    let code = BlobId::Sha256([1; 32]);
    let other = BlobId::Sha256([2; 32]);
    assert_eq!(kept(&folder, &code), None);
    keep(&folder, &code, b"schema").unwrap();
    assert_eq!(kept(&folder, &code), Some(b"schema".to_vec()));
    assert_eq!(kept(&folder, &other), None);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
}

const GUIDE: &str = abi::section::tools::GUIDE_SECTION;
const TOOLS: &str = abi::section::tools::SECTION;

async fn node(routes: Router) -> Client {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    Client::new(format!("http://{at}"))
}

fn framed(body: &[u8]) -> (BlobId, Vec<u8>) {
    let framed = blob::frame("program", body).unwrap();
    let id = blob::id_of(HashKind::Sha256, &framed).unwrap();
    (id, framed)
}

fn held(carried: Option<&[u8]>) -> Served {
    Served::Held(abi::encode(&carried.map(<[u8]>::to_vec)))
}

#[tokio::test]
async fn a_node_is_asked_for_the_sections_alone_and_never_for_the_code() {
    let code = BlobId::Sha256([1; 32]);
    let sections = post(move |body: Bytes| async move {
        let asked: Vec<(BlobId, String)> = abi::decode(&body).unwrap();
        let served = asked.iter().map(|(asked, name)| match name.as_str() {
            _ if *asked != code => Served::Absent,
            borsh_json::SECTION => held(Some(b"schema")),
            GUIDE => Served::Failed(Refusal::new(reason::CORRUPT, "unread")),
            _ => held(None),
        });
        abi::encode(&served.collect::<Vec<Served>>())
    });
    let client = node(Router::new().route(route::BLOBS_SECTIONS, sections)).await;
    let elsewhere = BlobId::Sha256([2; 32]);
    let asked = [
        (code, TOOLS),
        (code, borsh_json::SECTION),
        (elsewhere, borsh_json::SECTION),
        (code, GUIDE),
    ];
    let read = sections_read(&client, &asked).await;
    let failed = Section::Failed(Refusal::new(reason::CORRUPT, "unread"));
    let schema = Section::Held(b"schema".to_vec());
    assert_eq!(read, [Section::NoSection, schema, Section::NoBlob, failed]);
    assert_eq!(fetched(&client, "chat", &code).await.unwrap(), b"schema");
    let unheld = fetched(&client, "chat", &elsewhere).await.unwrap_err();
    assert_eq!(unheld.to_string(), absent("chat", &elsewhere));
}

async fn sections_read(client: &Client, asked: &[(BlobId, &str)]) -> Vec<Section> {
    sections(client, asked).await.unwrap()
}

#[tokio::test]
async fn an_older_node_is_asked_for_each_code_once_and_its_sections_are_cut_here() {
    let (code, whole) = framed(&module(&[
        ("ducktape.view", b"view"),
        (borsh_json::SECTION, b"schema"),
        (GUIDE, b"guide"),
    ]));
    let (page, text) = framed(b"a page of text");
    let missing = BlobId::Sha256([2; 32]);
    let kept = BTreeMap::from([(code, whole), (page, text)]);
    let blobs = post(move |body: Bytes| async move {
        let asked: Vec<BlobId> = abi::decode(&body).unwrap();
        let each_once: BTreeSet<&BlobId> = asked.iter().collect();
        assert_eq!(each_once.len(), asked.len());
        let served = |id| kept.get(id).cloned().map_or(Served::Absent, Served::Held);
        abi::encode(&asked.iter().map(served).collect::<Vec<Served>>())
    });
    let client = node(Router::new().route(route::BLOBS, blobs)).await;
    let asked = [
        (code, borsh_json::SECTION),
        (missing, GUIDE),
        (code, TOOLS),
        (code, GUIDE),
        (page, GUIDE),
    ];
    let read = sections_read(&client, &asked).await;
    let [schema, no_blob, no_tools, guide, no_module] = read.as_slice() else {
        panic!("a section for each asked, not {read:?}");
    };
    assert_eq!(schema, &Section::Held(b"schema".to_vec()));
    assert_eq!(no_blob, &Section::NoBlob);
    assert_eq!(no_tools, &Section::NoSection);
    assert_eq!(guide, &Section::Held(b"guide".to_vec()));
    assert!(matches!(no_module, Section::Failed(_)), "{no_module:?}");
}

#[tokio::test]
async fn a_code_carries_no_schema_only_where_the_node_read_it() {
    let bare = BlobId::Sha256([1; 32]);
    let sections = post(move |body: Bytes| async move {
        let asked: Vec<(BlobId, String)> = abi::decode(&body).unwrap();
        let served = asked.iter().map(|(code, _)| match *code == bare {
            true => held(None),
            false => Served::Absent,
        });
        abi::encode(&served.collect::<Vec<Served>>())
    });
    let client = node(Router::new().route(route::BLOBS_SECTIONS, sections)).await;
    let read = fetched(&client, "chat", &bare).await;
    assert!(matches!(read, Err(Error::NoSchema(_))), "{read:?}");
    let unheld = fetched(&client, "chat", &BlobId::Sha256([2; 32])).await;
    assert!(matches!(unheld, Err(Error::Said(_))), "{unheld:?}");
}

#[tokio::test]
async fn an_answer_short_of_a_section_is_refused() {
    let sections = post(|| async { abi::encode(&Vec::<Served>::new()) });
    let client = node(Router::new().route(route::BLOBS_SECTIONS, sections)).await;
    let read = fetched(&client, "chat", &BlobId::Sha256([1; 32])).await;
    assert!(read.is_err_and(|short| short.to_string().contains("0 sections of the 1 asked")));
}

struct Stranger;

impl Signer for Stranger {
    fn scheme(&self) -> KeyScheme {
        KeyScheme::Ed25519
    }

    fn public_key(&self) -> Vec<u8> {
        vec![7; 32]
    }

    fn sign(&self, _: &[u8], _: &[u8]) -> Vec<u8> {
        vec![0; 64]
    }
}

/// A node that lists no program, and answers every query with `refusal`.
async fn refusing(refusal: Refusal) -> Client {
    let programs = [(role::PROGRAMS, "programs")];
    let status = Status {
        network: "home".to_owned(),
        time: 0,
        block_time_ms: 1000,
        epoch_length: 64,
        height: 5,
        tip: [5; 32],
        root: abi::Root([0; 32]),
        epoch: 0,
        identity: Vec::new(),
        contract: 0,
        genesis: [0; 32],
        roles: abi::Roles::declared(programs).unwrap(),
    };
    let none = BTreeMap::<String, BlobId>::new();
    let routes = Router::new()
        .route(route::STATUS, get(|| async move { abi::encode(&status) }))
        .route(route::PROGRAMS, get(|| async move { abi::encode(&none) }))
        .route(
            route::QUERY,
            post(|| async move { (StatusCode::BAD_REQUEST, abi::encode(&refusal)) }),
        );
    node(routes).await
}

#[tokio::test]
async fn a_reader_the_node_answers_nothing_hears_why_and_not_that_the_program_does_not_run() {
    let dir = tempfile::tempdir().unwrap();
    let outside = Refusal::new(reason::UNAUTHORIZED, "this network answers its own alone");
    let client = refusing(outside).await;
    let found = running(dir.path(), &client, "test", || Ok(Stranger), "halo").await;
    assert_eq!(
        found.unwrap_err().to_string(),
        "refused: unauthorized: this network answers its own alone"
    );
    let read = interface(dir.path(), &client, "halo").await;
    assert!(matches!(read, Err(Error::Unlisted(_))));
}
