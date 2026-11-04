use abi::HashKind;
use abi::role::egress::{Delivery, Request};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn row(id: u64, note: &[u8], node: u64) -> RequestRow {
    RequestRow {
        id,
        requester: "harness".into(),
        request: Request::Relay {
            note: note.to_vec(),
        },
        delivery: Delivery::Whole,
        node: key(node).as_ref().to_vec(),
        made: 1,
        expiry: 0,
    }
}

#[test]
fn a_relay_is_a_proven_validator_not_caught_lying() {
    let (seventy, other) = (key(75), key(4));
    let proven = vec![seventy.as_ref().to_vec()];
    assert!(relayable(None, &[], &other));
    assert!(relayable(Some(&proven), &[], &seventy));
    assert!(!relayable(Some(&proven), &[], &other));
    assert!(!relayable(
        Some(&proven),
        std::slice::from_ref(&seventy),
        &seventy
    ));
    assert!(!relayable(None, std::slice::from_ref(&other), &other));
}

fn part(bytes: &[u8]) -> (BlobId, Vec<u8>) {
    let framed = blob::frame("part", bytes).unwrap();
    (blob::id_of(HashKind::Sha256, &framed).unwrap(), framed)
}

#[test]
fn a_body_joins_only_parts_that_hash_to_their_ids() {
    let (first, first_framed) = part(b"hello ");
    let (second, second_framed) = part(b"world");
    let parts = [first, second];
    let whole = vec![Some(first_framed.clone()), Some(second_framed.clone())];
    assert_eq!(joined(&parts, whole).unwrap(), b"hello world");
    assert_eq!(joined(&[], Vec::new()).unwrap(), b"");
    assert!(joined(&parts, vec![Some(first_framed.clone())]).is_err());
    assert!(joined(&parts, vec![Some(first_framed.clone()), None]).is_err());
    let (_, swapped) = part(b"w0rld");
    assert!(joined(&parts, vec![Some(first_framed), Some(swapped)]).is_err());
}

#[test]
fn the_request_the_chain_wrote_holds_whatever_follows_it_and_whichever_node_has_it() {
    let relayed = row(9, b"ask", 75);
    let stored = [abi::encode(&relayed), abi::encode(&(3u64, 64u64))].concat();
    assert_eq!(proven(Ok(Sought::Written(stored)), &relayed), Proven::Held);
    let handed = abi::encode(&row(9, b"ask", 4));
    assert_eq!(proven(Ok(Sought::Written(handed)), &relayed), Proven::Held);
}

#[test]
fn another_request_under_the_id_is_forged() {
    let relayed = row(9, b"ask", 75);
    let other = abi::encode(&row(9, b"another ask", 75));
    assert_eq!(proven(Ok(Sought::Written(other)), &relayed), Proven::Forged);
}

#[test]
fn what_proves_nothing_against_the_relay_is_unproven() {
    let relayed = row(9, b"ask", 75);
    for sought in [
        Ok(Sought::Missing),
        Ok(Sought::Written(vec![9, 0, 0, 0, 0, 0, 0, 0])),
        Err("no source answered".to_owned()),
    ] {
        let proven = proven(sought, &relayed);
        assert!(matches!(proven, Proven::Unproven(_)), "{proven:?}");
    }
}

#[test]
fn calls_are_proven_under_the_program_the_proven_roles_bind_to_egress() {
    let roles = Roles::declared([("egress", "egress-two"), ("chat", "chat")]).unwrap();
    assert_eq!(bound(&abi::encode(&roles), "egress").unwrap(), "egress-two");
    let unbound = Roles::declared([("chat", "chat")]).unwrap();
    assert!(bound(&abi::encode(&unbound), "egress").is_err());
    assert!(bound(b"\xff", "egress").is_err());
}

#[test]
fn a_member_row_is_its_key_nul_escaped_and_ended_under_the_members_prefix() {
    assert_eq!(
        member_row(&[1, 0, 2]),
        b"m/\x01\x00\xff\x02\x00\x00".to_vec()
    );
}
