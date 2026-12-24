//! What this computer's routes say: the address its packets to a place leave from, whether it still has
//! one, whether one is the internet's own, and each time the system says any of it changed, as when a
//! phone goes from Wi-Fi to LTE.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::pin::Pin;

use futures::Stream;

#[cfg(any(target_os = "linux", target_vendor = "apple"))]
mod told;

pub const ELSEWHERE: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 9),
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
        9,
    ),
];

pub type Moves = Pin<Box<dyn Stream<Item = ()> + Send>>;

pub fn leaves(bound: IpAddr, toward: SocketAddr) -> Option<IpAddr> {
    let from = match (bound, toward) {
        (IpAddr::V6(every), SocketAddr::V4(_)) if every.is_unspecified() => {
            Ipv4Addr::UNSPECIFIED.into()
        }
        _ if bound.is_ipv4() == toward.is_ipv4() => bound,
        _ => return None,
    };
    let routed = UdpSocket::bind((from, 0)).ok()?;
    routed.connect(toward).ok()?;
    let left = routed.local_addr().ok()?.ip();
    (!left.is_unspecified()).then_some(left)
}

pub fn holds(ip: IpAddr) -> bool {
    let bound = UdpSocket::bind((ip, 0));
    !bound.is_err_and(|error| error.kind() == io::ErrorKind::AddrNotAvailable)
}

pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let shared = ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64;
            let inside = ip.is_private() || ip.is_loopback() || ip.is_link_local();
            !(inside || shared || ip.is_unspecified())
        }
        IpAddr::V6(ip) => {
            let inside = ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local();
            !(inside || ip.is_unspecified())
        }
    }
}

pub fn moves() -> Moves {
    #[cfg(any(target_os = "linux", target_vendor = "apple"))]
    match told::moves() {
        Ok(moves) => return moves,
        Err(error) => {
            tracing::info!(target: "ducktape::halo", event = "routes_untold", %error, "this computer does not say when its routes change, so a link left behind by a move waits out QUIC's idle timeout");
        }
    }
    Box::pin(futures::stream::pending())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packet_leaves_from_the_address_the_routes_give_it_and_none_leaves_for_another_family() {
        let here = SocketAddr::from((Ipv4Addr::LOCALHOST, 9));
        let both = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
        for bound in [IpAddr::V4(Ipv4Addr::UNSPECIFIED), here.ip(), both] {
            assert_eq!(leaves(bound, here), Some(here.ip()), "{bound}");
        }
        let six = SocketAddr::from((Ipv6Addr::LOCALHOST, 9));
        assert_eq!(leaves(Ipv4Addr::UNSPECIFIED.into(), six), None);
    }

    #[test]
    fn this_computer_holds_its_own_addresses_and_none_written_for_examples() {
        assert!(holds(Ipv4Addr::LOCALHOST.into()));
        assert!(!holds(ELSEWHERE[0].ip()));
    }
}
