use std::collections::BTreeMap;
use std::future::IntoFuture as _;
use std::sync::Arc;

use abi::open::Open;
use abi::{BlobId, Refusal, reason};
use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use futures::FutureExt as _;
use node_client::wire::{Ask, Query, Served, Status, route};
use node_seal::reach::{Access, Coordinator, Proof, Signed};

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
fn signed(coordinators: Vec<Coordinator>) -> Signed {
    let access = Access {
        node: bytes(&key(1).public_key()),
        chain: NETWORK.to_owned(),
        coordinators,
        sequence: 1,
    };
    access.sign(&key(1))
}

fn access(coordinators: Vec<Coordinator>) -> String {
    let signed = signed(coordinators);
    let invite = None;
    Pass { signed, invite }.write()
}

async fn serving(routes: Router) -> Client {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0));
    let listener = listener.await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, routes).into_future());
    Client::new(base)
}

/// A client of a node that tells `access`.
async fn telling(access: String) -> Client {
    let told = get(move || std::future::ready(access.clone()));
    serving(Router::new().route(route::ACCESS, told)).await
}

#[derive(borsh::BorshSchema)]
#[allow(dead_code)]
struct Identity {
    op: u8,
    query: Asks,
    reply: Tells,
}

#[derive(borsh::BorshSchema)]
#[allow(dead_code)]
enum Asks {
    Invite { key: Vec<u8> },
    NodeInvite { key: Vec<u8> },
}

#[derive(borsh::BorshSchema, borsh::BorshSerialize)]
#[allow(dead_code)]
enum Tells {
    Number(Option<u64>),
    NodeInvite(Option<Open<NodeInvite>>),
}

#[derive(borsh::BorshSchema, borsh::BorshSerialize)]
struct NodeInvite {
    owner: u64,
    asks: bool,
}

/// An identity program from before an invite was made for a computer.
#[derive(borsh::BorshSchema)]
#[allow(dead_code)]
struct OlderIdentity {
    op: u8,
    query: OlderAsks,
    reply: OlderTells,
}

#[derive(borsh::BorshSchema)]
#[allow(dead_code)]
enum OlderAsks {
    Invite { key: Vec<u8> },
}

#[derive(borsh::BorshSchema, borsh::BorshSerialize)]
enum OlderTells {
    Number(Option<u64>),
}

/// A client of a node whose identity program is `I` and answers `tells` to whoever signs.
async fn answering_only_who_signs<I: borsh::BorshSchema>(
    tells: &impl borsh::BorshSerialize,
) -> Client {
    let tells = abi::encode(tells);
    let identity = "identity";
    let status = Status {
        network: NETWORK.to_owned(),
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
        roles: abi::Roles::declared([(role::IDENTITY, identity)]).unwrap(),
    };
    let programs = BTreeMap::from([(identity.to_owned(), BlobId::Sha256([1; 32]))]);
    let schema = borsh::schema::BorshSchemaContainer::for_type::<I>();
    let section = Served::Held(abi::encode(&Some(abi::encode(&schema))));
    let sections = abi::encode(&Vec::from([section]));
    let answering = move |asked: bytes::Bytes| async move {
        let asked: Query = abi::decode(&asked).unwrap();
        match asked.ask {
            Ask::Signed(_) => (StatusCode::OK, abi::encode(&tells)),
            Ask::Unsigned { .. } => {
                let why = "this network answers those who sign";
                let refusal = Refusal::new(reason::UNAUTHORIZED, why);
                (StatusCode::BAD_REQUEST, abi::encode(&refusal))
            }
        }
    };
    let routes = Router::new()
        .route(route::STATUS, get(|| async move { abi::encode(&status) }))
        .route(
            route::PROGRAMS,
            get(|| async move { abi::encode(&programs) }),
        )
        .route(route::BLOBS_SECTIONS, post(|| async move { sections }))
        .route(route::QUERY, post(answering));
    serving(routes).await
}

async fn whose(node: Client) -> Result<u64> {
    let invited = Pass {
        signed: signed(Vec::new()),
        invite: Some([9; 32]),
    };
    let dir = tempfile::tempdir().unwrap();
    inviter(dir.path(), &node, &key(2), &invited).await
}

#[tokio::test]
async fn whose_the_invite_makes_it_is_asked_in_the_name_of_the_computer_that_joins() {
    let for_seven = NodeInvite {
        owner: 7,
        asks: true,
    };
    let stands = Tells::NodeInvite(Some(Open::of(&for_seven)));
    let node = answering_only_who_signs::<Identity>(&stands).await;
    assert_eq!(whose(node).await.unwrap(), 7);
    let older = answering_only_who_signs::<OlderIdentity>(&OlderTells::Number(Some(7))).await;
    assert_eq!(whose(older).await.unwrap(), 7);
}

#[tokio::test]
async fn an_invite_that_brings_in_no_computer_any_more_is_said_to_be_spent() {
    let nodes = [
        answering_only_who_signs::<Identity>(&Tells::NodeInvite(None)).await,
        answering_only_who_signs::<OlderIdentity>(&OlderTells::Number(None)).await,
    ];
    for node in nodes {
        let Err(why) = whose(node).await else {
            panic!("an invite the network does not hold names nobody");
        };
        assert_eq!(why.to_string(), reach::SPENT);
    }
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
    let at = "wss://node.example:443";
    for (way, peers) in [
        (Unaddressed::Introduced(None), Vec::new()),
        (Unaddressed::Introduced(Some(at)), vec![at.to_owned()]),
        (Unaddressed::Beside(&member), Vec::new()),
    ] {
        let found = way.peers(dir.path(), &joining, &client, NETWORK).await;
        assert_eq!(found.unwrap(), peers);
    }
    let elsewhere = Unaddressed::Beside(&member);
    let found = elsewhere.peers(dir.path(), &joining, &client, "another");
    let Err(why) = found.await else {
        panic!("a halo joined a network it finds no way back to");
    };
    assert!(why.to_string().contains("access text"), "{why}");
}

async fn joined_at(
    base: &str,
    vouch: Option<&Vouch>,
    coordinators: Vec<Coordinator>,
) -> (Vec<String>, Book) {
    let client = telling(access(coordinators)).await;
    let dir = tempfile::tempdir().unwrap();
    let way = Unaddressed::At { base, vouch };
    let peers = way.peers(dir.path(), &key(2), &client, NETWORK).await;
    (peers.unwrap(), Book::open(dir.path()))
}

#[tokio::test]
async fn a_join_by_an_address_keeps_the_member_there_and_its_accounts_word_where_none_is_named() {
    let coordinator = Coordinator {
        key: bytes(&key(3).public_key()),
        at: "meet.example:9100".to_owned(),
    };
    let word = word();
    let (peers, book) = joined_at("https://node.example/", Some(&word), vec![coordinator]).await;
    assert_eq!(peers, ["wss://node.example:443"]);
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
async fn a_join_by_an_address_nobody_vouches_for_goes_back_there_and_takes_the_member_it_met() {
    let (peers, book) = joined_at("http://192.168.0.7:8844", None, Vec::new()).await;
    assert_eq!(peers, ["ws://192.168.0.7:8844"]);
    let entry = book.entry().unwrap();
    assert_eq!(entry.key, key(1).public_key());
    assert_eq!(entry.proof, None);
}
