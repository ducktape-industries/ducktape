use super::*;
use crate::{HaloNode, LocalMember};
use commonware_cryptography::Signer as _;
use node_home::Place;

fn saved() -> HaloNode {
    HaloNode {
        chain_id: "local".into(),
        owner: 7,
        peers: Vec::new(),
        accepts: Some(Vec::new()),
        opens: Vec::new(),
        run_cpus: None,
        light: None,
        invited: None,
    }
}

#[test]
fn the_current_listener_wins_over_book_hints_and_survives_chain_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::from_seed(1).public_key();
    let other = PrivateKey::from_seed(2).public_key();
    let old = "127.0.0.1:50101";
    let public = "198.51.100.7:9100";
    let mut book = Book::open(dir.path());
    record_peer(&mut book, None, &key, old);
    record_peer(&mut book, None, &other, public);
    let mut book = Book::open(dir.path());
    let member = LocalMember {
        key: &key,
        network: "local",
        bound: "192.0.2.1:50104".parse().unwrap(),
    };
    let udp = Place::Usual("0.0.0.0:9100".parse().unwrap());
    let (service, _) = member.alongside(saved(), udp).unwrap();
    let local = service.local.as_ref();
    let now = "192.0.2.1:50104";
    record_peer(&mut book, local, &key, now);
    let dial = |seats: Option<&[Seat]>, route: Option<&LocalRoute>| {
        let seated = seats.map(|seats| Seated {
            seats: seats.to_vec(),
            keys_alone: false,
        });
        seats_dialed(seated.as_ref(), &book, route)
            .into_iter()
            .map(|seat| (seat.key, seat.halo))
            .collect::<HashMap<_, _>>()
    };
    assert_eq!(dial(None, None)[&key].as_deref(), Some(old));
    let read = [
        seat_answered_at(key.clone(), old),
        seat_at(other.clone(), public, true),
    ];
    assert!(read[0].halo.is_none());
    for seats in [None, Some(read.as_slice())] {
        let dialed = dial(seats, local);
        assert_eq!(dialed[&key].as_deref(), Some(now));
        assert_eq!(dialed[&other].as_deref(), Some(public));
    }
    assert!(!dial(Some(&read[1..]), local).contains_key(&key));
    assert_eq!(service.joined, saved());
    let kept = Book::open(dir.path());
    assert!(kept.seats().iter().all(|s| s.halo.as_deref() != Some(now)));
}

#[test]
fn a_companion_dials_the_bound_family_and_only_its_own_network() {
    let key = PrivateKey::from_seed(1).public_key();
    let member = |bound| LocalMember {
        key: &key,
        network: "local",
        bound,
    };
    let udp = Place::Usual("0.0.0.0:9100".parse().unwrap());
    for (bound, peer, bind) in [
        ("0.0.0.0:50101", "127.0.0.1:50101", "0.0.0.0:9100"),
        ("127.0.0.1:50102", "127.0.0.1:50102", "0.0.0.0:9100"),
        ("[::]:50103", "[::1]:50103", "[::]:9100"),
        ("192.0.2.1:50104", "192.0.2.1:50104", "0.0.0.0:9100"),
    ] {
        let member = member(bound.parse().unwrap());
        let (running, address) = member.alongside(saved(), udp).unwrap();
        assert_eq!(address, Place::Usual(bind.parse().unwrap()));
        let route = running.local.unwrap();
        assert_eq!(route.key, key);
        assert_eq!(route.address, peer);
        assert_eq!(running.joined, saved());
    }
    let mut separate = saved();
    separate.chain_id = "other".into();
    let bound = "[::]:50103".parse().unwrap();
    let (running, address) = member(bound).alongside(separate.clone(), udp).unwrap();
    assert_eq!(address, udp);
    assert!(running.local.is_none());
    assert_eq!(running.joined, separate);
}
