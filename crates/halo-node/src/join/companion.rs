use std::future::IntoFuture as _;
use std::sync::Arc;

use futures::FutureExt as _;
use node_seal::reach::{Access, Coordinator, Proof};

use super::*;
use crate::mesh::book::Book;

const NETWORK: &str = "home";

fn key(seed: u64) -> PrivateKey {
    PrivateKey::from_seed(seed)
}

fn bytes(key: &PublicKey) -> [u8; 32] {
    key.as_ref().try_into().unwrap()
}

/// What the node of seed 1 tells of itself, naming `coordinators`.
fn access(coordinators: Vec<Coordinator>) -> String {
    let access = Access {
        node: bytes(&key(1).public_key()),
        chain: NETWORK.to_owned(),
        coordinators,
        sequence: 1,
    };
    let signed = access.sign(&key(1));
    let invite = None;
    Pass { signed, invite }.write()
}

/// A client of a node that tells `access`.
async fn telling(access: String) -> Client {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
    let listener = listener.await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let told = axum::routing::get(move || std::future::ready(access.clone()));
    let router = axum::Router::new().route(node_client::wire::route::ACCESS, told);
    tokio::spawn(axum::serve(listener, router).into_future());
    Client::new(base)
}

fn word() -> Vouch {
    Arc::new(|node, halo| {
        let proof = Proof::Account {
            scheme: abi::Scheme::Ed25519,
            key: node.to_vec(),
            signature: halo.to_vec(),
        };
        futures::future::ready(Ok(proof)).boxed()
    })
}

#[test]
fn a_validator_is_dialed_at_each_address_it_names() {
    let mut seat = halo::Seat {
        key: key(1).public_key(),
        validator: true,
        halo: None,
        https: None,
    };
    let peers = |seat: &halo::Seat| peers_of(std::slice::from_ref(seat));
    assert!(peers(&seat).is_empty());
    seat.halo = Some("member.example:9100".into());
    seat.https = Some("wss://member.example".into());
    assert_eq!(
        peers(&seat),
        ["member.example:9100", "wss://member.example"]
    );
}

#[tokio::test]
async fn a_network_naming_no_address_is_joined_only_by_a_way_it_is_found_again() {
    let dir = tempfile::tempdir().unwrap();
    let client = Client::new("http://127.0.0.1:1");
    let (node, joining) = (key(1).public_key(), key(2));
    let member = LocalMember {
        key: &node,
        network: NETWORK,
        bound: (Ipv4Addr::LOCALHOST, 9100).into(),
    };
    for way in [Unaddressed::Introduced, Unaddressed::Beside(&member)] {
        let found = way.finds(dir.path(), &joining, &client, NETWORK).await;
        found.unwrap();
    }
    for (way, network) in [
        (Unaddressed::No, NETWORK),
        (Unaddressed::Beside(&member), "another"),
    ] {
        let Err(why) = way.finds(dir.path(), &joining, &client, network).await else {
            panic!("a halo joined a network it finds no way back to");
        };
        assert!(why.to_string().contains("access text"), "{why}");
    }
}

#[tokio::test]
async fn a_join_by_an_address_keeps_the_member_there_and_its_accounts_word_where_none_is_named() {
    let coordinator = Coordinator {
        key: bytes(&key(3).public_key()),
        at: "meet.example:9100".to_owned(),
    };
    let client = telling(access(vec![coordinator])).await;
    let dir = tempfile::tempdir().unwrap();
    let word = word();
    let way = Unaddressed::Vouched(&word);
    way.finds(dir.path(), &key(2), &client, NETWORK)
        .await
        .unwrap();
    let book = Book::open(dir.path());
    let entry = book.entry().unwrap();
    assert_eq!(entry.key, key(1).public_key());
    let vouched = Proof::Account {
        scheme: abi::Scheme::Ed25519,
        key: entry.key.as_ref().to_vec(),
        signature: key(2).public_key().as_ref().to_vec(),
    };
    assert_eq!(entry.proof, Some(vouched.write()));
    let met: Vec<_> = (book.coordinators().into_iter())
        .map(|seat| (seat.key, seat.halo))
        .collect();
    let at = Some("meet.example:9100".to_owned());
    assert_eq!(met, [(key(3).public_key(), at)]);
}

#[tokio::test]
async fn a_join_by_an_address_says_so_where_no_coordinator_is_listed_either() {
    let client = telling(access(Vec::new())).await;
    let dir = tempfile::tempdir().unwrap();
    let word = word();
    let way = Unaddressed::Vouched(&word);
    let Err(why) = way.finds(dir.path(), &key(2), &client, NETWORK).await else {
        panic!("a halo joined a network it finds no way back to");
    };
    assert!(why.to_string().contains("list no coordinator"), "{why}");
    assert!(Book::open(dir.path()).entry().is_none());
}
