//! What a computer is told whose enrollment a network refuses: one whose valset takes in no member
//! without a halo address, and one that takes it but keeps its door closed; and what a join tells
//! before it waits for its seat.

use abi::carrier::{self, valset};
use abi::chain::Tip;
use abi::{Outcome, Receipt, Refusal, Root, reason};
use axum::Router;
use axum::body::Bytes;
use axum::extract::WebSocketUpgrade;
use axum::extract::ws::Message;
use axum::response::Response;
use axum::routing::{get, post};
use commonware_runtime::{Runner as _, tokio as runtime};
use node::{Frame, Steady};
use noded::wire::{Head, Located, Status, Submit, Submitted, Tx, TxFind, TxFound, route};
use noded::{Error, Joining, Source, Workspace};
use tokio::sync::watch;

type Answer = fn(&str) -> Refusal;

fn an_older_valset(halo: &str) -> Refusal {
    valset::registered_halo(halo).expect_err("a halo address that names a host")
}

fn a_closed_door(_halo: &str) -> Refusal {
    Refusal::new(reason::UNAUTHORIZED, "the door is closed")
}

async fn status() -> Vec<u8> {
    abi::encode(&Status {
        network: "enroll-test".into(),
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

async fn heads(upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(|mut socket| async move {
        let head = Head {
            height: 4,
            id: [4; 32],
            time: 1,
        };
        let head = abi::encode(&head);
        socket.send(Message::Binary(head.into())).await.unwrap();
        let _ = socket.recv().await;
    })
}

fn halo_of(submitted: &[u8]) -> String {
    let submit: Submit = abi::decode(submitted).unwrap();
    let frame = Frame::decode(&submit.frame).unwrap();
    let act: carrier::Act = abi::decode(&frame.body.payload).unwrap();
    let carrier::Act::Valset(valset::Act::Enroll { halo, .. }) = act else {
        panic!("{act:?} is no enrollment");
    };
    halo
}

fn refused(asked: &[u8], refusal: Refusal) -> Vec<u8> {
    let find: TxFind = abi::decode(asked).unwrap();
    let tx = Tx {
        hash: find.hash,
        signer: vec![],
        anchor: Tip {
            height: 3,
            id: [3; 32],
        },
        target: carrier::PROGRAM.into(),
        size: 0,
        payload: None,
        receipt: Some(Receipt {
            program: carrier::PROGRAM.into(),
            outcome: Outcome::Rejected(refusal),
            events: vec![],
            nested: vec![],
        }),
    };
    abi::encode(&TxFound {
        located: Some(Located {
            height: 4,
            position: 0,
            time: 1,
            tx,
        }),
        covers: None,
    })
}

async fn serving(answer: Answer) -> String {
    let (named, halo) = watch::channel(String::new());
    let submit = move |body: Bytes| async move {
        named.send_replace(halo_of(&body));
        abi::encode(&Submitted::Pooled)
    };
    let find = move |body: Bytes| async move { refused(&body, answer(&halo.borrow())) };
    let router = Router::new()
        .route(route::STATUS, get(status))
        .route(route::HEADS, get(heads))
        .route(route::SUBMIT, post(submit))
        .route(route::TX_FIND, post(find));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    base
}

#[test]
fn a_join_names_the_network_and_how_long_its_seat_may_take_before_it_waits_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let config = runtime::Config::new().with_storage_directory(dir.path().join("runtime"));
    let told = std::sync::Mutex::new(Vec::new());
    runtime::Runner::new(config).start(|context| async {
        let source = Source::read(&serving(a_closed_door).await).unwrap();
        let context = Steady::new(context);
        let hear = |stage| told.lock().unwrap().push(stage);
        let joining = noded::join(context, &workspace, vec![source], None, None, None, hear);
        joining.await.expect_err("the network refuses it");
    });
    let seating = Joining::Seating {
        network: "enroll-test".to_owned(),
        within: std::time::Duration::from_millis(1),
    };
    assert_eq!(told.into_inner().unwrap(), [seating]);
}

fn refusal_of_a_computer_without_an_address(answer: Answer) -> Error {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let config = runtime::Config::new().with_storage_directory(dir.path().join("runtime"));
    runtime::Runner::new(config).start(|context| async move {
        let source = Source::read(&serving(answer).await).unwrap();
        let enrolling = noded::enroll(Steady::new(context), &workspace, source, None, None);
        enrolling.await.expect_err("the network refuses it")
    })
}

#[test]
fn a_network_that_takes_no_computer_without_an_address_has_the_flag_that_gives_one_named() {
    let error = refusal_of_a_computer_without_an_address(an_older_valset);
    assert!(matches!(error, Error::NoHaloAddress), "{error}");
    let said = error.to_string();
    assert!(said.contains("--halo-address <host:port>"), "{said}");
}

#[test]
fn any_other_refusal_of_a_computer_without_an_address_is_said_as_the_network_gave_it() {
    let error = refusal_of_a_computer_without_an_address(a_closed_door);
    assert!(
        matches!(&error, Error::Refused(refusal) if *refusal == a_closed_door("")),
        "{error}"
    );
}
