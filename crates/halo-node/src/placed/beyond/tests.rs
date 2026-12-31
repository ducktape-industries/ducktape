use super::*;

const OWN: Ipv4Addr = Ipv4Addr::new(5, 9, 0, 1);

pub(crate) fn seen_at(seen: &[&str]) -> Beyond {
    let seen: Vec<IpAddr> = seen.iter().map(|ip| ip.parse().unwrap()).collect();
    let held = || Ok(vec![Ipv4Addr::LOCALHOST, OWN]);
    Beyond::new(held, Arc::new(move || seen.clone()))
}

#[test]
fn only_routed_public_addresses_are_beyond_this_computer() {
    let beyond = seen_at(&[]);
    let closed = [
        "127.0.0.1",
        "10.1.2.3",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "0.0.0.0",
        "240.0.0.1",
        "::1",
        "fc00::1",
        "fe80::1",
        "::ffff:127.0.0.1",
        "::",
        "fec0::1",
        "64:ff9b:1::808:808",
    ];
    for ip in closed {
        assert!(!beyond.holds(ip.parse().unwrap()), "{ip} is not public");
    }
    for ip in [
        "8.8.8.8",
        "1.1.1.1",
        "2001:4860:4860::8888",
        "::ffff:8.8.8.8",
    ] {
        assert!(beyond.holds(ip.parse().unwrap()), "{ip} is public");
    }
}

#[test]
fn where_a_cloud_serves_its_own_machines_alone_is_not_beyond_this_computer() {
    let beyond = seen_at(&[]);
    for closed in [
        "168.63.129.16",
        "161.26.0.6",
        "161.26.255.255",
        "166.8.0.0",
        "166.11.255.255",
    ] {
        assert!(!beyond.holds(closed.parse().unwrap()), "{closed}");
    }
    for beside in [
        "168.63.129.15",
        "168.63.129.17",
        "161.25.255.255",
        "161.27.0.0",
        "166.7.255.255",
        "166.12.0.0",
    ] {
        assert!(beyond.holds(beside.parse().unwrap()), "{beside}");
    }
}

#[test]
fn google_apis_are_beyond_this_computer_at_the_unrouted_addresses_they_answer_at_too() {
    let beyond = seen_at(&[]);
    for googleapis in ["199.36.153.4", "199.36.153.8"] {
        assert!(beyond.holds(googleapis.parse().unwrap()), "{googleapis}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_name_server_at_a_closed_address_is_let_through_for_names_alone() {
    let (server, _) = AZURE_HOST;
    let ways = ways(Vec::new(), vec![server], vec![443], None);
    assert!(ways.closed.contains(&AZURE_HOST));
    assert_eq!(ways.let_through, [(server, NAMES)].into());
}

#[cfg(target_os = "linux")]
#[test]
fn an_approved_place_is_let_through_at_its_port_alone_and_its_network_stays_closed() {
    let place = "100.64.0.7:22".parse().unwrap();
    let led = ways(vec![OWN], Vec::new(), vec![443], Some(place));
    assert_eq!(led.let_through, [(*place.ip(), 22)].into());
    let without = ways(vec![OWN], Vec::new(), vec![443], None);
    assert_eq!((led.closed, led.ports), (without.closed, without.ports));
}

#[test]
fn an_address_that_carries_an_ipv4_one_is_judged_by_where_it_ends() {
    let beyond = seen_at(&["8.8.4.4"]);
    let carrying = |ip: &str| {
        let ip: Ipv4Addr = ip.parse().unwrap();
        let [a, b] = [ip.to_bits() >> 16, ip.to_bits() & 0xffff];
        let [not_a, not_b] = [a ^ 0xffff, b ^ 0xffff];
        [
            format!("::ffff:{a:x}:{b:x}"),
            format!("2002:{a:x}:{b:x}::1"),
            format!("64:ff9b::{a:x}:{b:x}"),
            format!("2001:0:808:808:0:0:{not_a:x}:{not_b:x}"),
        ]
    };
    for closed in [
        "127.0.0.1",
        "10.0.0.5",
        "169.254.169.254",
        "168.63.129.16",
        "8.8.4.4",
    ] {
        for ip in carrying(closed) {
            assert!(!beyond.holds(ip.parse().unwrap()), "{ip} ends at {closed}");
        }
    }
    for ip in carrying("1.1.1.1") {
        assert!(beyond.holds(ip.parse().unwrap()), "{ip} ends at 1.1.1.1");
    }
    for unrouted in ["::127.0.0.1", "::ffff:0:127.0.0.1", "::ffff:0:1.1.1.1"] {
        assert!(!beyond.holds(unrouted.parse().unwrap()), "{unrouted}");
    }
}

#[test]
fn an_address_this_computer_holds_or_is_seen_at_is_here_and_one_it_only_reaches_is_not() {
    let router = "8.8.4.4";
    let beyond = seen_at(&[router]);
    for here in ["127.0.0.1", router] {
        assert!(beyond.is_here(here.parse().unwrap()), "{here} is here");
    }
    assert!(!beyond.is_here("8.8.8.8".parse().unwrap()));
    assert!(!beyond.holds(router.parse().unwrap()));
}

#[test]
fn what_is_here_beside_the_unrouted_is_the_router_and_what_public_address_this_computer_holds() {
    let router = Ipv4Addr::new(8, 8, 4, 4);
    let seen = [
        "8.8.4.4",
        "::ffff:8.8.4.4",
        "192.168.1.1",
        "2001:4860:4860::8888",
    ];
    assert_eq!(seen_at(&seen).here().unwrap(), [OWN, router]);
}

#[test]
fn what_runs_led_beyond_is_not_left_untold_and_what_does_not_hears_of_no_failure() {
    let unknown = Err(io::Error::other("the addresses are not read"));
    let known = Ok(vec![Ipv4Addr::new(8, 8, 4, 4)]);
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(closed(folder.path(), &unknown), Ok(()));
    made(folder.path()).unwrap();
    assert_eq!(closed(folder.path(), &unknown), Ok(()));
    let _running = heard_while_running(folder.path()).unwrap().unwrap();
    assert_eq!(closed(folder.path(), &known), Ok(()));
    assert!(closed(folder.path(), &unknown).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_led_beyond_hears_no_more_once_its_keeper_is_gone() {
    let folder = tempfile::tempdir().unwrap();
    made(folder.path()).unwrap();
    let keeper = heard_while_running(folder.path()).unwrap().unwrap();
    let further = File::open(folder.path().join(FURTHER)).unwrap();
    drop(keeper);
    let error = closed_as_told(further);
    assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn an_ipv6_neighbour_shares_the_network_and_an_ipv4_one_is_told_by_nothing() {
    let one = |own: &str, ip: &str| one_network(own.parse().unwrap(), ip.parse().unwrap());
    assert!(one("2a01:4f8:1:2::10", "2a01:4f8:1:2:aaaa::1"));
    assert!(!one("2a01:4f8:1:2::10", "2a01:4f8:1:3::1"));
    assert!(one("5.9.0.1", "5.9.0.1"));
    assert!(!one("5.9.0.1", "5.9.0.2"));
}

#[test]
fn a_name_with_no_public_address_does_not_resolve() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    for name in ["localhost", "168.63.129.16"] {
        let resolved = runtime.block_on(seen_at(&[]).resolve(name.parse().unwrap()));
        let error = resolved.err().expect(name);
        assert_eq!(
            error.to_string(),
            format!("{name} has no public address outside this computer's own network")
        );
    }
}
