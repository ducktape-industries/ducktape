use super::*;
use commonware_cryptography::Signer as _;

#[test]
fn only_the_local_validator_can_supply_the_missing_dial_address() {
    let local = PrivateKey::from_seed(1).public_key();
    let other = PrivateKey::from_seed(2).public_key();
    let mut seat = halo::Seat {
        key: local.clone(),
        validator: true,
        halo: None,
        https: None,
    };
    let peers = |seat: &halo::Seat, member: Option<&PublicKey>| {
        peers_of(std::slice::from_ref(seat), "test", member)
    };
    assert!(matches!(peers(&seat, None), Err(Error::Setup(_))));
    assert!(matches!(peers(&seat, Some(&other)), Err(Error::Setup(_))));
    assert!(peers(&seat, Some(&local)).unwrap().is_empty());
    seat.validator = false;
    assert!(matches!(peers(&seat, Some(&local)), Err(Error::Setup(_))));
    seat.validator = true;
    seat.halo = Some("member.example:9100".into());
    seat.https = Some("wss://member.example".into());
    for member in [None, Some(&local)] {
        assert_eq!(
            peers(&seat, member).unwrap(),
            ["member.example:9100", "wss://member.example"]
        );
    }
}
