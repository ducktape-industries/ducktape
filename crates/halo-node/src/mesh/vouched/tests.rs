use abi::HashKind;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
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
fn a_member_row_is_its_key_nul_escaped_and_ended_under_the_members_prefix() {
    assert_eq!(
        member_row(&[1, 0, 2]),
        b"m/\x01\x00\xff\x02\x00\x00".to_vec()
    );
}
