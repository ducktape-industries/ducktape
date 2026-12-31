use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use commonware_cryptography::Signer as _;

use super::*;
use crate::attached::lent::Lender;

const NAMED: [&str; 1] = ["wss://pond.example:443"];
const PORTS: [&[u16]; 4] = [&[], &[4873], &[443], &[443, 53]];

fn api(bound: &str, path: Option<Path>) -> OwnApi {
    OwnApi::new(bound.parse().unwrap(), lender(), move || path)
}

fn lender() -> Arc<Lender> {
    Arc::new(Lender::new(PrivateKey::from_seed(1), "/halo".into()))
}

fn here() -> Way {
    told::own("127.0.0.1:9180")
}

fn pond() -> Way {
    told::public("https://pond.example:443")
}

#[test]
fn a_network_whose_members_name_no_web_address_answers_through_the_halos_own_door() {
    for members in [&[][..], &["tcp://10.0.0.2:4000", "tls://pond.example:443"]] {
        let network = told::network(members, false);
        for path in [Some(Path::Direct), Some(Path::Relayed), None] {
            for bound in ["127.0.0.1:9180", "0.0.0.0:9180"] {
                for connect in PORTS {
                    let way = api(bound, path).way(&network, connect);
                    assert_eq!(way, here(), "{members:?} {path:?} {connect:?}");
                }
            }
        }
    }
}

#[test]
fn a_member_at_a_port_the_command_connects_to_takes_it_off_a_relayed_link() {
    let network = told::network(&NAMED, false);
    for connect in PORTS {
        let direct = api("127.0.0.1:9180", Some(Path::Direct));
        assert_eq!(direct.way(&network, connect), here(), "{connect:?}");
        for path in [Some(Path::Relayed), None] {
            let relayed = api("127.0.0.1:9180", path).way(&network, connect);
            match connect.contains(&443) {
                true => assert_eq!(relayed, pond(), "{path:?} {connect:?}"),
                false => assert_eq!(relayed, here(), "{path:?} {connect:?}"),
            }
        }
    }
}

#[test]
fn only_a_door_elsewhere_and_no_member_in_reach_leave_no_way() {
    let unnamed = told::network(&[], false);
    let named = told::network(&NAMED, false);
    for bound in ["192.168.75.48:9180", "127.0.0.2:9180", "[::1]:9180"] {
        let elsewhere = api(bound, Some(Path::Direct));
        assert_eq!(elsewhere.way(&unnamed, &[443]), Way::NOWHERE, "{bound}");
        assert_eq!(elsewhere.way(&named, &[4873]), Way::NOWHERE, "{bound}");
        assert_eq!(elsewhere.way(&named, &[443]), pond(), "{bound}");
    }
}

#[test]
fn a_network_that_answers_its_own_alone_is_asked_as_this_computer() {
    let network = told::network(&NAMED, true);
    for path in [Path::Direct, Path::Relayed] {
        let way = api("127.0.0.1:9180", Some(path)).way(&network, &[443]);
        let url = way.url(&Lent::told("/command/ab"));
        assert_eq!(url.unwrap(), "http://127.0.0.1:9180/command/ab");
        assert_eq!(way.loopback_port(), Some(9180));
    }
}

#[test]
fn the_link_in_is_asked_each_time_so_a_command_follows_how_it_stands_now() {
    let direct = Arc::new(AtomicBool::new(false));
    let now = direct.clone();
    let own = OwnApi::new("127.0.0.1:9180".parse().unwrap(), lender(), move || {
        Some(match now.load(Ordering::Relaxed) {
            true => Path::Direct,
            false => Path::Relayed,
        })
    });
    let network = told::network(&NAMED, false);
    assert_eq!(own.way(&network, &[443]), pond());
    direct.store(true, Ordering::Relaxed);
    assert_eq!(own.way(&network, &[443]), here());
}
