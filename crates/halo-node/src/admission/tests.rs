use std::future::IntoFuture as _;
use std::net::Ipv4Addr;

use abi::carrier::identity::{Answer, Read};
use abi::carrier::{Answer as Answers, Read as Asks};
use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use chain_frame::frame::Frame;
use halo::Admission as _;
use node_client::wire::{Ask, Query, Status, route};
use node_seal::reach::{Proof, VOUCHED};

use super::*;

fn key(seed: u64) -> PrivateKey {
    PrivateKey::from_seed(seed)
}

fn held(key: &PrivateKey) -> Vec<u8> {
    key.public_key().as_ref().to_vec()
}

/// Whom the computer of seed 1 knows, through a node whose identity holds the keys of seeds 4 and 6
/// and the invite of seed 5, and which refuses to say anything of the key of seed 8.
async fn knowing() -> Known {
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
        roles: abi::Roles::default(),
    };
    let answering = |body: bytes::Bytes| async move {
        let query: Query = abi::decode(&body).unwrap();
        let Ask::Signed(frame) = query.ask else {
            panic!("a halo asks its node as its own key");
        };
        let asked = Frame::decode(&frame).unwrap().body;
        assert_eq!(asked.signer, held(&key(1)));
        let answer = match abi::decode(&asked.payload).unwrap() {
            Asks::Identity(Read::Account(asked)) if asked == held(&key(8)) => {
                let refusal = abi::Refusal::new(abi::reason::UNAUTHORIZED, "none of theirs");
                return (StatusCode::BAD_REQUEST, abi::encode(&refusal));
            }
            Asks::Identity(Read::Account(asked)) => {
                let holds = [held(&key(4)), held(&key(6))].contains(&asked);
                Answer::Account(holds.then_some(7))
            }
            Asks::Identity(Read::Invite(asked)) => {
                Answer::Invited((asked == held(&key(5))).then_some(7))
            }
            read => panic!("{read:?} says nothing of whom a key is"),
        };
        let answer = abi::encode(&Answers::Identity(answer));
        (StatusCode::OK, abi::encode(&answer))
    };
    let routes = Router::new()
        .route(route::STATUS, get(|| async move { abi::encode(&status) }))
        .route(route::QUERY, post(answering));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
    let listener = listener.unwrap();
    let node = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, routes).into_future());
    Known::to(Client::new(node).asking_as(key(1)), key(1))
}

fn vouch(account: &PrivateKey, device: &PublicKey) -> Vec<u8> {
    let message = Proof::vouched(&held(&key(1)), device.as_ref());
    let proof = Proof::Account {
        scheme: abi::Scheme::Ed25519,
        key: held(account),
        signature: account.sign(VOUCHED, &message).as_ref().to_vec(),
    };
    proof.write()
}

#[tokio::test]
async fn a_halo_lets_in_whom_identity_holds_vouches_for_or_invited_and_no_one_else() {
    let known = knowing().await;
    assert!(known.strangers(), "any key may link, as to a node");
    let device = key(2).public_key();
    let invited = |invite: &PrivateKey| {
        let proof = Proof::invited(invite, &held(&key(1)), device.as_ref());
        Some(proof.write())
    };
    for (device, proof, verdict) in [
        (key(6).public_key(), None, Verdict::Admitted),
        (device.clone(), None, Verdict::Refused),
        (
            device.clone(),
            Some(vouch(&key(4), &device)),
            Verdict::Admitted,
        ),
        (
            device.clone(),
            Some(vouch(&key(9), &device)),
            Verdict::Refused,
        ),
        (device.clone(), invited(&key(5)), Verdict::Admitted),
        (device.clone(), invited(&key(9)), Verdict::Refused),
        (device.clone(), Some(b"no proof".to_vec()), Verdict::Refused),
    ] {
        assert_eq!(known.admits(device, proof).await, verdict);
    }
}

#[tokio::test]
async fn a_halo_whose_node_does_not_answer_lets_no_one_in() {
    let known = knowing().await;
    let unread = known.admits(key(8).public_key(), None).await;
    assert_eq!(unread, Verdict::Unread);
}
