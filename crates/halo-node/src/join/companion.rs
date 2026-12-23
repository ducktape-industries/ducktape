use super::*;

#[test]
fn a_network_naming_no_address_is_joined_only_beside_a_member_or_by_its_access_text() {
    let mut seat = halo::Seat {
        key: PrivateKey::from_seed(1).public_key(),
        validator: true,
        halo: None,
        https: None,
    };
    let peers = |seat: &halo::Seat, found| peers_of(std::slice::from_ref(seat), "test", found);
    assert!(matches!(peers(&seat, false), Err(Error::Setup(_))));
    assert!(peers(&seat, true).unwrap().is_empty());
    seat.halo = Some("member.example:9100".into());
    seat.https = Some("wss://member.example".into());
    for found in [false, true] {
        assert_eq!(
            peers(&seat, found).unwrap(),
            ["member.example:9100", "wss://member.example"]
        );
    }
}
