use abi::Outcome;
use abi::Receipt;
use abi::Scheme;
use commonware_cryptography::{Signer as _, ed25519};
use host::{Submission, Tip};
use keyscheme::testkit::{eth_key, eth_proof, eth_pubkey};
use node::pool::Pool;
use node::{Body, Checked, FRAME_NAMESPACE, Frame, Signing as _, Source, Verified};

const NETWORK: &[u8] = b"net";
const ALICE: u64 = 1;
const BOB: u64 = 2;
const CAROL: u64 = 3;

fn tip(anchor: u64) -> Tip {
    Tip {
        height: anchor,
        id: [anchor as u8; 32],
    }
}

fn checked(signer: u64, anchor: u64, payload: &[u8]) -> Checked {
    let key = ed25519::PrivateKey::from_seed(signer);
    let frame = Frame::sign(&key, NETWORK, tip(anchor), None, "probe", payload.to_vec());
    node::admissible(frame.encode(), NETWORK).unwrap()
}

fn empty() -> (Pool, Verified) {
    let verified = Verified::new(NETWORK);
    (Pool::new(verified.clone()), verified)
}

fn applied() -> Receipt {
    Receipt {
        program: "probe".into(),
        outcome: Outcome::Applied { output: Vec::new() },
        events: Vec::new(),
        nested: Vec::new(),
    }
}

fn admit(pool: &mut Pool, signer: u64, anchor: u64, payload: &[u8]) -> Submission {
    let checked = checked(signer, anchor, payload);
    pool.admit(checked.clone(), Some(applied()), Source::Peer);
    checked.submission().clone()
}

fn ordered(pool: &Pool) -> Vec<Submission> {
    pool.order().map(|held| held.submission().clone()).collect()
}

fn two_proofs_of_one_body() -> (Checked, Checked) {
    let key = eth_key(9);
    let body = Body {
        scheme: Scheme::Secp256k1,
        signer: eth_pubkey(&key),
        network: NETWORK.to_vec(),
        anchor: tip(0),
        salt: None,
        target: "probe".into(),
        payload: b"a0".to_vec(),
        client: None,
    };
    let proof = eth_proof(&key, FRAME_NAMESPACE, &body.preimage());
    let mut raw_parity = proof.clone();
    raw_parity[64] -= 27;
    let first = Frame {
        body: body.clone(),
        proof,
    };
    let second = Frame {
        body,
        proof: raw_parity,
    };
    (
        node::admissible(first.encode(), NETWORK).unwrap(),
        node::admissible(second.encode(), NETWORK).unwrap(),
    )
}

#[test]
fn the_order_is_arrival() {
    let (mut pool, _) = empty();
    let alice_late = admit(&mut pool, ALICE, 3, b"a1");
    let bob = admit(&mut pool, BOB, 0, b"b0");
    let alice_early = admit(&mut pool, ALICE, 0, b"a0");

    assert_eq!(ordered(&pool), vec![alice_late, bob, alice_early]);
}

#[test]
fn one_body_is_held_once_whatever_bytes_carry_it_and_only_its_first_bytes_count_as_verified() {
    let (mut pool, verified) = empty();
    let (first, second) = two_proofs_of_one_body();
    assert_ne!(first.frame(), second.frame());
    let id = first.submission().id();
    assert_eq!(second.submission().id(), id);

    pool.admit(first.clone(), Some(applied()), Source::Peer);
    pool.admit(second, Some(applied()), Source::Peer);
    assert_eq!(pool.len(), 1);
    assert_eq!(
        verified.len(),
        1,
        "a second valid proof for a held id does not grow the map"
    );
    assert_eq!(pool.get(&id).unwrap().frame(), first.frame());

    pool.remove(&[id]);
    assert_eq!((pool.len(), verified.len()), (0, 0));
}

#[test]
fn removing_drops_the_named_frames_and_keeps_the_rest_in_order() {
    let (mut pool, verified) = empty();
    let first = admit(&mut pool, ALICE, 5, b"first");
    let carried = admit(&mut pool, ALICE, 0, b"carried");
    let last = admit(&mut pool, CAROL, 1, b"last");

    pool.remove(&[carried.id()]);
    assert_eq!(ordered(&pool), vec![first.clone(), last]);
    assert!(pool.get(&carried.id()).is_none());
    assert_eq!(verified.len(), 2);

    pool.remove(&[first.id(), carried.id()]);
    assert_eq!(pool.len(), 1);
    assert_eq!(verified.len(), 1);
}

#[test]
fn a_frame_checked_for_another_network_is_held_and_never_counts_as_verified() {
    let verified = Verified::new(b"another network");
    let mut pool = Pool::new(verified.clone());
    admit(&mut pool, ALICE, 0, b"a0");
    assert_eq!(pool.len(), 1);
    assert!(verified.is_empty());
}

#[test]
fn a_dropped_pool_leaves_nothing_counted_as_verified() {
    let (mut pool, verified) = empty();
    admit(&mut pool, ALICE, 0, b"a0");
    assert_eq!(verified.len(), 1);
    drop(pool);
    assert!(verified.is_empty());
}

#[test]
fn a_frame_a_client_gave_is_told_by_its_arrival_and_a_relayed_one_never_is() {
    let (mut pool, _) = empty();
    let first = checked(ALICE, 0, b"a0");
    let last = checked(CAROL, 0, b"c0");
    pool.admit(first.clone(), Some(applied()), Source::Client);
    admit(&mut pool, BOB, 0, b"b0");
    pool.admit(last.clone(), Some(applied()), Source::Client);

    let given = |pool: &Pool, from| pool.given_by_clients(from).collect::<Vec<_>>();
    assert_eq!(given(&pool, 0), [(0, first.shared()), (2, last.shared())]);
    assert_eq!(given(&pool, 1), [(2, last.shared())]);
    assert!(given(&pool, 3).is_empty());

    pool.remove(&[first.submission().id()]);
    assert_eq!(given(&pool, 0), [(2, last.shared())]);
}
