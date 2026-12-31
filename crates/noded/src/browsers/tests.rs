use std::collections::BTreeMap;

use abi::BlobId;
use abi::kernel::validators::Member;
use axum::Router;
use axum::http::StatusCode;
use axum::routing::{get, post};
use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};
use bytes::Bytes;
use chain_frame::frame::Frame;
use commonware_cryptography::Signer as _;
use finding::Offer;
use finding::testkit::{FIRST, SECOND, founded_by};
use node_client::wire::{Ask, Query, Served, Status, route};

use super::*;

#[derive(BorshSchema)]
#[allow(dead_code)]
enum Op {
    Leave,
}

#[derive(BorshDeserialize, BorshSchema)]
enum Asked {
    Opens { key: Vec<u8> },
}

#[derive(BorshSerialize, BorshSchema)]
struct Shown {
    program: String,
}

#[derive(BorshSerialize, BorshSchema)]
enum Told {
    Opens(Option<Shown>),
}

#[derive(BorshSchema)]
#[allow(dead_code)]
struct Identity {
    op: Op,
    query: Asked,
    reply: Told,
}

/// A node whose network answers only what is signed, where `link` alone opens something.
fn answering_only_what_is_signed(link: Vec<u8>) -> Client {
    let roles = abi::Roles::declared([(role::IDENTITY, "identity")]).unwrap();
    let status = Status {
        network: "pond".to_owned(),
        time: 0,
        block_time_ms: 1,
        epoch_length: 64,
        height: 5,
        tip: [5; 32],
        root: abi::Root([0; 32]),
        epoch: 0,
        identity: Vec::new(),
        contract: 0,
        genesis: [0; 32],
        roles,
    };
    let programs = BTreeMap::from([("identity".to_owned(), BlobId::Sha256([1; 32]))]);
    let schema = abi::encode(&borsh::schema_container_of::<Identity>());
    let schemas = vec![Served::Held(abi::encode(&Some(schema)))];
    let answers = move |body: Bytes| async move {
        let query: Query = abi::decode(&body).unwrap();
        let Ask::Signed(frame) = query.ask else {
            let refusal = Refusal::new(reason::UNAUTHORIZED, "only signed queries");
            return (StatusCode::BAD_REQUEST, abi::encode(&refusal));
        };
        let asked = Frame::decode(&frame).unwrap().body;
        let Asked::Opens { key } = abi::decode(&asked.payload).unwrap();
        let shown = (key == link).then(|| Shown {
            program: "pages".to_owned(),
        });
        let answer = abi::encode(&Told::Opens(shown));
        (StatusCode::OK, abi::encode(&answer))
    };
    let routes = Router::new()
        .route(route::STATUS, get(|| async move { abi::encode(&status) }))
        .route(
            route::PROGRAMS,
            get(|| async move { abi::encode(&programs) }),
        )
        .route(
            route::BLOBS_SECTIONS,
            post(|| async move { abi::encode(&schemas) }),
        )
        .route(route::QUERY, post(answers));
    node_client::sim::client(routes)
}

#[tokio::test]
async fn a_network_that_answers_only_what_is_signed_says_too_what_a_link_opens() {
    let [link, another] = [1, 2].map(|seed| PrivateKey::from_seed(seed).public_key());
    let node = answering_only_what_is_signed(link.as_ref().to_vec());
    let client = as_a_stranger(node, &mut commonware_utils::test_rng());
    let dir = tempfile::tempdir().unwrap();
    assert!(opens(dir.path(), &client, link.as_ref()).await.unwrap());
    assert!(!opens(dir.path(), &client, another.as_ref()).await.unwrap());
}

fn offered(network: &str) -> Offered {
    let key = PrivateKey::from_seed(7);
    let offer = Offer {
        network: network.into(),
        sdp: "v=0".into(),
    };
    let offer = abi::open::Open::of(&offer);
    Offered {
        scheme: abi::Scheme::Ed25519,
        key: key.public_key().as_ref().to_vec(),
        signature: key.sign(OFFERING, offer.bytes()).as_ref().to_vec(),
        offer,
    }
}

fn id(founding: &Founding) -> String {
    founding.id().unwrap().authority()
}

#[test]
fn an_offer_counts_at_the_network_it_names_alone() {
    let this = founded_by(FIRST);
    let another = founded_by(SECOND);
    let offered = offered(&id(&this));
    assert_eq!(is_for(Some(&this), &offered), Ok(()));
    assert_eq!(is_for(Some(&another), &offered), Err(Turned::Unknown));
    assert_eq!(is_for(None, &offered), Err(Turned::Unknown));
}

#[test]
fn an_offer_counts_by_the_key_that_signed_it_alone() {
    let network = founded_by(FIRST);
    let offered = offered(&id(&network));
    let anothers = PrivateKey::from_seed(8).public_key();
    let taken = Offered {
        key: anothers.as_ref().to_vec(),
        ..offered.clone()
    };
    assert_eq!(is_for(Some(&network), &taken), Err(Turned::Unopened));
    let unsigned = Offered {
        signature: Vec::new(),
        ..offered
    };
    assert_eq!(is_for(Some(&network), &unsigned), Err(Turned::Unopened));
}

#[test]
fn a_network_with_a_web_address_meets_no_browser_and_the_same_one_without_it_does() {
    let at = |address: Option<&str>| {
        let member = |address: Option<&str>| Member {
            key: vec![7; 32],
            address: address.map(str::to_owned),
            halo: "198.51.100.7:9100".to_owned(),
        };
        let members = vec![member(None), member(address)];
        is_read_at_home(&Answer::Valset(valset::Answer::Members(members)))
    };
    assert_eq!(at(Some("wss://harbor.example.org")), Err(Turned::Addressed));
    assert_eq!(at(None), Ok(()));
    let no_page_asks_there = ["ws://192.168.0.7:8844", "tcp://harbor.example.org:9000"];
    for address in no_page_asks_there {
        assert_eq!(at(Some(address)), Ok(()));
    }
    let untold = is_read_at_home(&Answer::Valset(valset::Answer::Validators(Vec::new())));
    assert!(matches!(untold, Err(Turned::Unmet(_))));
}

#[test]
fn a_computer_whose_record_says_that_it_meets_no_browser_meets_none() {
    let (this, another) = (vec![7; 32], vec![8; 32]);
    let says = |key: &[u8]| (key.to_vec(), vec![BROWSERS_BY_ADDRESS.to_owned()]);
    let told = |speaking| {
        let told = Answer::Valset(valset::Answer::Speaking(speaking));
        keeps_its_word(Ok(told), &this)
    };
    assert_eq!(
        told(vec![says(&another), says(&this)]),
        Err(Turned::Addressed)
    );
    assert_eq!(
        told(vec![says(&another), (this.clone(), Vec::new())]),
        Ok(())
    );
    assert_eq!(told(Vec::new()), Ok(()));
    let unasked = Refusal::new(reason::INVALID_INPUT, "no such read");
    assert_eq!(keeps_its_word(Err(Error::Refused(unasked)), &this), Ok(()));
    let another_answer = Answer::Valset(valset::Answer::Validators(Vec::new()));
    let untold = keeps_its_word(Ok(another_answer), &this);
    assert!(matches!(untold, Err(Turned::Unmet(_))));
}

#[test]
fn a_page_hears_whether_a_network_is_unknown_or_away_or_its_link_opens_nothing() {
    let code = |turned| untaken(&Unasked::Turned(turned)).reason;
    assert_eq!(code(Turned::Unknown), reason::NOT_FOUND);
    assert_eq!(code(Turned::Away), reason::AWAY);
    assert_eq!(code(Turned::Unopened), reason::UNAUTHORIZED);
    assert_eq!(code(Turned::Addressed), reason::WRONG_STATE);
    let from_an_older_introducer = code(Turned::Unread);
    let from_an_older_computer = code(Turned::Unheard);
    assert_eq!(from_an_older_introducer, reason::UNSUPPORTED);
    assert_eq!(from_an_older_computer, reason::UNSUPPORTED);
}

#[test]
fn one_introducer_that_knows_a_network_is_away_tells_more_than_one_that_does_not_know_it() {
    let by = |seed| PrivateKey::from_seed(seed).public_key();
    let unfound = |turned| Unfound::Unasked(Unasked::Turned(turned));
    let unknown = (by(1), unfound(Turned::Unknown));
    let away = (by(2), unfound(Turned::Away));
    assert_eq!(nowhere(&[unknown, away]).reason, reason::AWAY);
    let unknown = (by(1), unfound(Turned::Unknown));
    assert_eq!(nowhere(&[unknown]).reason, reason::NOT_FOUND);
    assert_eq!(nowhere(&[]).reason, reason::UNSUPPORTED);
}
