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

#[test]
fn a_member_row_is_its_key_nul_escaped_and_ended_under_the_members_prefix() {
    assert_eq!(
        member_row(&[1, 0, 2]),
        b"m/\x01\x00\xff\x02\x00\x00".to_vec()
    );
}
