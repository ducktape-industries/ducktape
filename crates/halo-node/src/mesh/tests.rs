use std::collections::HashMap;

use abi::role::halo::Class;
use commonware_cryptography::Signer as _;

use super::*;

fn lane(name: &str, id: halo::LaneId, cap: Class, enabled: bool) -> halo::Lane {
    halo::Lane {
        name: name.into(),
        id,
        cap,
        enabled,
        pinned: false,
        since: 1,
    }
}

fn told(lanes: &[(&str, halo::LaneId)]) -> HashMap<String, halo::LaneId> {
    lanes
        .iter()
        .map(|(name, id)| ((*name).to_owned(), *id))
        .collect()
}

#[test]
fn the_chains_rows_are_served_while_the_relay_tells_the_same_enabled_lanes() {
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("ducktape/halo", 2, Class::Member, true),
        lane("paused", 3, Class::Member, false),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("ducktape/halo", 2)]);
    assert_eq!(serving(&relay, Some(chain.as_slice())), chain);
}

#[test]
fn a_chain_table_the_relay_disagrees_with_gives_way_to_the_relays_every_time() {
    let chain = vec![
        lane("ducktape/blobs", 1, Class::Critical, true),
        lane("ducktape/halo", 2, Class::Member, true),
    ];
    let relay = told(&[("ducktape/blobs", 1), ("ducktape/halo", 5)]);
    let first = serving(&relay, Some(chain.as_slice()));
    assert_eq!(first, lanes_of(&relay));
    assert_eq!(serving(&relay, Some(chain.as_slice())), first);
    assert_eq!(serving(&relay, Some(first.as_slice())), first);
}

#[test]
fn with_no_chain_table_the_relays_is_served() {
    let relay = told(&[("ducktape/halo", 2)]);
    assert_eq!(serving(&relay, None), lanes_of(&relay));
}

fn key(seed: u64) -> PublicKey {
    PrivateKey::from_seed(seed).public_key()
}

fn seat(seed: u64, halo: Option<&str>, https: Option<&str>) -> Seat {
    Seat {
        key: key(seed),
        halo: halo.map(str::to_owned),
        https: https.map(str::to_owned),
        validator: true,
    }
}

#[test]
fn a_member_on_this_host_is_dialed_at_the_loopback_peer_that_answered_for_it() {
    let on_this_host = HashMap::from([(key(1), "127.0.0.1:50206".to_owned())]);
    let seats = vec![
        seat(1, Some("192.168.0.7:50206"), Some("wss://mac.example.org")),
        seat(2, Some("198.51.100.7:9100"), None),
    ];
    let dialed = seats_dialed_from_this_host(seats, &on_this_host);
    assert_eq!(dialed[0].halo.as_deref(), Some("127.0.0.1:50206"));
    assert_eq!(dialed[0].https.as_deref(), Some("wss://mac.example.org"));
    assert_eq!(dialed[1].halo.as_deref(), Some("198.51.100.7:9100"));
}

#[test]
fn a_loopback_peer_names_its_key_and_leaves_the_chains_address_in_the_book() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::open(dir.path());
    book.add([seat(1, Some("192.168.0.7:50206"), None)]);
    book.add([seat_answered_at(key(1), "127.0.0.1:50206")]);
    book.add([seat_answered_at(key(2), "198.51.100.7:9100")]);
    book.add([seat_answered_at(key(3), "wss://a.example.org")]);
    let seats = book.seats();
    let of = |seed: u64| seats.iter().find(|seat| seat.key == key(seed)).cloned();
    let halo_of = |seed: u64| of(seed).and_then(|seat| seat.halo);
    assert_eq!(halo_of(1).as_deref(), Some("192.168.0.7:50206"));
    assert_eq!(halo_of(2).as_deref(), Some("198.51.100.7:9100"));
    assert_eq!(halo_of(3), None);
    let https_of_3 = of(3).and_then(|seat| seat.https);
    assert_eq!(https_of_3.as_deref(), Some("wss://a.example.org"));
    assert!(is_loopback("127.0.0.1:50206"));
    assert!(is_loopback("[::1]:50206"));
    assert!(!is_loopback("192.168.0.7:50206"));
    assert!(!is_loopback("ws://127.0.0.1:9000"));
}

#[test]
fn a_linked_peer_at_a_web_address_is_relayed_and_at_any_other_is_dialed() {
    let web = seat_at(key(1), "wss://linked.example.org", false);
    assert_eq!(web.halo, None);
    assert_eq!(web.https.as_deref(), Some("wss://linked.example.org"));
    assert!(!web.validator);
    let plain = seat_at(key(2), "ws://127.0.0.1:9000", false);
    assert_eq!(plain.halo, None);
    assert_eq!(plain.https.as_deref(), Some("ws://127.0.0.1:9000"));
    let udp = seat_at(key(3), "198.51.100.7:9002", false);
    assert_eq!(udp.halo.as_deref(), Some("198.51.100.7:9002"));
    assert_eq!(udp.https, None);
}
