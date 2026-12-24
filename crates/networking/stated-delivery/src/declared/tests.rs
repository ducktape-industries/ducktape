use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};

use super::*;

fn peer(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

#[test]
fn a_link_is_let_grant_once_its_peer_is_declared_and_keeps_what_it_was_let() {
    let (early, late) = (peer(1), peer(2));
    let declared = Declared::default();
    let now = |activation: &Activation| activation.wait().now_or_never();

    declared.declare([early.clone()]);
    assert_eq!(now(&declared.activation(&early)), Some(true));
    let waiting = declared.activation(&late);
    assert_eq!(now(&waiting), None);

    declared.declare([early.clone(), late.clone()]);
    assert_eq!(now(&waiting), Some(true));

    declared.declare([]);
    assert_eq!(now(&waiting), Some(true));
    assert_eq!(now(&declared.activation(&late)), None);
}

#[test]
fn a_withdrawn_peer_waits_until_it_is_declared_again() {
    let peer = peer(1);
    let declared = Declared::default();
    declared.declare([peer.clone()]);
    declared.withdraw(&peer);
    let waiting = declared.activation(&peer);
    assert_eq!(waiting.wait().now_or_never(), None);
    declared.declare([peer]);
    assert_eq!(waiting.wait().now_or_never(), Some(true));
}
