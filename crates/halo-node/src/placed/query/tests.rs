use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use abi::chain::Tip;
use abi::{Blob, BlobId};
use axum::http::StatusCode;
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use wasm_encoder::Module;

use crate::placed::tenancy::Tenancy;

#[test]
fn a_placement_asks_a_query_as_the_signer_of_the_frames_its_halo_signs() {
    let key = PrivateKey::from_seed(7);
    let anchor = Tip {
        height: 1,
        id: [0; 32],
    };
    let frame = Frame::sign(&key, b"network", anchor, None, "files", Vec::new());
    assert_eq!(super::asker(&key), abi::Origin::External(frame.body.signer));
}

fn blob(body: &[u8]) -> Blob {
    Blob {
        kind: "chunk".into(),
        body: body.to_vec(),
    }
}

#[test]
fn a_query_stats_a_blob_as_its_kind_and_body_length() {
    let header = super::header(&blob(b"sealed chunk"));
    assert_eq!((header.kind.as_str(), header.len), ("chunk", 12));
}

#[test]
fn a_query_reads_a_blobs_slice_cut_at_its_end() {
    let read = |offset, len| super::sliced(&blob(b"0123456789"), offset, len);
    assert_eq!(read(2, 3), b"234");
    assert_eq!(read(8, 64), b"89");
    assert_eq!(read(12, 4), b"");
    assert_eq!(read(0, u64::MAX), b"0123456789");
}

#[tokio::test]
async fn a_blob_a_query_reads_in_pieces_is_fetched_once() {
    let last = super::LastBlob::default();
    let fetches = AtomicUsize::new(0);
    let fetched = |held: Option<Blob>| {
        fetches.fetch_add(1, Ordering::SeqCst);
        async { Ok(held) }
    };
    let (first, second) = (BlobId::Sha256([1; 32]), BlobId::Sha256([2; 32]));
    let len = |blob: &Blob| blob.body.len();
    let sized = last.read(&first, || fetched(Some(blob(b"0123"))), len);
    assert_eq!(sized.await.unwrap(), Some(4));
    for offset in 0..4 {
        let piece = |blob: &Blob| super::sliced(blob, offset, 1);
        let read = last.read(&first, || fetched(None), piece).await.unwrap();
        assert_eq!(read, Some(vec![b'0' + offset as u8]));
    }
    assert_eq!(fetches.load(Ordering::SeqCst), 1);
    let absent = last.read(&second, || fetched(None), len);
    assert_eq!(absent.await.unwrap(), None);
    let held_since = last.read(&second, || fetched(Some(blob(b"01"))), len);
    assert_eq!(held_since.await.unwrap(), Some(2));
    assert_eq!(fetches.into_inner(), 3);
}

#[test]
fn a_halo_keeps_the_code_a_program_runs_and_none_it_ran_before() {
    let tenancy = Tenancy::new(&[], &[]);
    let code = || tenancy.runtime.load(&Module::new().finish()).unwrap();
    let (before, now) = (BlobId::Sha256([1; 32]), BlobId::Sha256([2; 32]));
    let compiled = &tenancy.compiled;
    compiled.keep("files", before, code());
    compiled.keep("chat", before, code());
    assert!(compiled.running("files", &before).is_some());
    compiled.keep("files", now, code());
    assert!(compiled.running("files", &before).is_none());
    assert!(compiled.running("files", &now).is_some());
    compiled.forget("files");
    assert_eq!(compiled.held().keys().collect::<Vec<_>>(), ["chat"]);
}

fn head(height: u64) -> Option<node_client::wire::Head> {
    Some(node_client::wire::Head {
        height,
        id: [0; 32],
        time: height * 10,
    })
}

#[tokio::test]
async fn a_query_at_a_height_its_first_pin_reaches_reads_at_that_pin() {
    let (_told, mut newest) = tokio::sync::watch::channel(head(9));
    let pinning = super::reaching(&mut newest, 7, || async { Ok(9u64) }, |at: &u64| *at);
    assert_eq!(pinning.await.unwrap(), 9);
}

#[tokio::test]
async fn a_query_at_a_later_height_pins_again_at_each_head_until_a_pin_reaches_it() {
    let (told, mut newest) = tokio::sync::watch::channel(head(5));
    let pins = std::sync::atomic::AtomicUsize::new(0);
    let pin = || {
        let asked = pins.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { Ok([5u64, 7][asked]) }
    };
    let mut reaching = Box::pin(super::reaching(&mut newest, 7, pin, |at: &u64| *at));
    assert!(futures::poll!(&mut reaching).is_pending());
    told.send_replace(head(7));
    assert_eq!(reaching.await.unwrap(), 7);
    assert_eq!(pins.into_inner(), 2);
}

#[tokio::test]
async fn a_query_at_a_height_no_pin_reaches_is_refused_once_heads_stop() {
    let (told, mut newest) = tokio::sync::watch::channel(head(5));
    let pinning = super::reaching(&mut newest, 7, || async { Ok(5u64) }, |at: &u64| *at);
    let mut reaching = Box::pin(pinning);
    assert!(futures::poll!(&mut reaching).is_pending());
    drop(told);
    let refused = reaching.await.unwrap_err();
    assert_eq!(refused.reason, abi::reason::WRONG_STATE);
}

#[tokio::test]
async fn a_verified_step_pins_a_close_at_or_past_the_head_it_pinned_past_its_floor() {
    let (told, mut newest) = tokio::sync::watch::channel(head(12));
    let closes = std::sync::atomic::AtomicUsize::new(0);
    let close = |floor: u64| {
        assert_eq!(
            floor, 12,
            "the close is asked for at the head the step pinned"
        );
        let asked = closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async move { Ok([10u64, 12][asked]) }
    };
    let at = |at: &u64| *at;
    let pinning = super::floored(&mut newest, 9, || async { Ok(12u64) }, Some(close), at);
    let mut pinning = Box::pin(pinning);
    assert!(futures::poll!(&mut pinning).is_pending());
    told.send_replace(head(13));
    assert_eq!(pinning.await.unwrap(), 12);
    assert_eq!(closes.into_inner(), 2);
}

type Unasked = std::future::Ready<Result<u64, abi::Refusal>>;

#[tokio::test]
async fn an_unverified_step_reads_at_the_head_it_pinned_past_its_floor() {
    let (_told, mut newest) = tokio::sync::watch::channel(head(12));
    let unasked: Option<fn(u64) -> Unasked> = None;
    let at = |at: &u64| *at;
    let pinning = super::floored(&mut newest, 9, || async { Ok(12u64) }, unasked, at);
    assert_eq!(pinning.await.unwrap(), 12);
}

#[test]
fn an_id_renamed_away_is_asked_under_the_id_it_runs_under_now() {
    let renames = vec![
        ("files".to_owned(), "x/files".to_owned()),
        ("compute".to_owned(), "o/compute".to_owned()),
        ("files".to_owned(), "o/files".to_owned()),
    ];
    assert_eq!(
        super::now_of(renames.clone(), "files"),
        Some("o/files".to_owned())
    );
    assert_eq!(super::now_of(renames.clone(), "o/files"), None);
    assert_eq!(super::now_of(renames, "chat"), None);
}

pub(in crate::placed) type Heard = Arc<Mutex<Vec<Vec<u8>>>>;

pub(in crate::placed) async fn node(
    status: StatusCode,
    answer: Vec<u8>,
) -> (node_client::Client, Heard) {
    let at = abi::encode(&node_client::wire::Status {
        network: "duckpond".into(),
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
    });
    let heard = Heard::default();
    let kept = heard.clone();
    let queried = move |body: axum::body::Bytes| {
        kept.lock().unwrap().push(body.to_vec());
        std::future::ready((status, answer.clone()))
    };
    let status = move || std::future::ready(at.clone());
    let routes = axum::Router::new()
        .route("/v1/status", axum::routing::get(status))
        .route("/v1/query", axum::routing::post(queried));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (node_client::Client::new(base), heard)
}

fn asking(key: &PrivateKey) -> super::Asking<'_> {
    super::Asking {
        floor: 9,
        key,
        program: "files".to_owned(),
        query: b"head".to_vec(),
    }
}

#[tokio::test]
async fn a_query_asked_whole_is_one_ask_of_the_node_signed_by_the_key_it_is_asked_as() {
    let (node, heard) = node(StatusCode::OK, abi::encode(&b"reply".to_vec())).await;
    let node = node.asking_as(PrivateKey::from_seed(1));
    let key = PrivateKey::from_seed(7);
    let answer = super::whole(&node, &asking(&key)).await.unwrap();
    assert_eq!(answer, b"reply");
    let heard = heard.lock().unwrap();
    let [asked] = heard.as_slice() else {
        panic!("one ask, not {}", heard.len());
    };
    let asked: node_client::wire::Query = abi::decode(asked).unwrap();
    let node_client::wire::Ask::Signed(frame) = asked.ask else {
        panic!("a query is asked as a key");
    };
    let body = Frame::decode(&frame).unwrap().body;
    assert_eq!(body.signer, key.public_key().as_ref());
    let asked = body.into_submission();
    assert_eq!(
        (asked.target.as_str(), asked.payload.as_slice()),
        ("files", &b"head"[..])
    );
}

#[tokio::test]
async fn a_query_its_node_refuses_is_refused_in_the_programs_own_words() {
    let refusal = abi::Refusal::new(abi::reason::NOT_FOUND, "nothing is at /a");
    let (node, _) = node(StatusCode::BAD_REQUEST, abi::encode(&refusal)).await;
    let key = PrivateKey::from_seed(7);
    let error = super::whole(&node, &asking(&key)).await.unwrap_err();
    assert_eq!(super::unanswered(error), refusal);
}
