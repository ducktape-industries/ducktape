//! What this computer's routes say: the address its packets to a place leave from, whether it still has
//! one, whether one is the internet's own, whether the system lets this process reach the devices beside
//! it, and each time the system says any of it changed, as when a phone goes from Wi-Fi to LTE. On Linux
//! a process says where a network of its own leads.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::pin::Pin;

use futures::Stream;

#[cfg(target_os = "linux")]
mod closing;
#[cfg(any(target_os = "linux", target_vendor = "apple"))]
mod told;

#[cfg(target_os = "linux")]
pub use closing::{Ways, close, lead};

pub const ELSEWHERE: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 9),
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)),
        9,
    ),
];

/// Every device on this computer's own networks that listens for others there.
const BESIDE: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 9);

/// Every address that begins with as many first bits of this one.
pub type Range = (Ipv4Addr, u8);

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

/// Every IPv4 address this computer holds, its loopback's too.
#[cfg(unix)]
pub fn held() -> io::Result<Vec<Ipv4Addr>> {
    let mut first = std::ptr::null_mut();
    // SAFETY: getifaddrs writes to first a list of its own, which is freed once below.
    let listed = unsafe { libc::getifaddrs(&raw mut first) };
    if listed != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: first begins the list getifaddrs wrote, which stands until it is freed next.
    let held = unsafe { v4_among(first) };
    // SAFETY: first is what getifaddrs wrote, and nothing read from the list borrows it.
    unsafe { libc::freeifaddrs(first) };
    Ok(held)
}

/// # Safety
/// `first` is null or begins a list as getifaddrs writes one, which stands meanwhile.
#[cfg(unix)]
unsafe fn v4_among(first: *const libc::ifaddrs) -> Vec<Ipv4Addr> {
    let mut held = Vec::new();
    let mut next = first;
    // SAFETY: the caller's word, for each entry of the list and the address it points to.
    while let Some(entry) = unsafe { next.as_ref() } {
        held.extend(unsafe { v4_at(entry.ifa_addr) });
        next = entry.ifa_next;
    }
    held
}

/// # Safety
/// `at` is null or points to an address of the length its family has.
#[cfg(unix)]
unsafe fn v4_at(at: *const libc::sockaddr) -> Option<Ipv4Addr> {
    // SAFETY: the caller's word, for the family every address begins with.
    let family = unsafe { at.as_ref() }?.sa_family;
    if i32::from(family) != libc::AF_INET {
        return None;
    }
    // SAFETY: an address of this family is a sockaddr_in, read where it stands however it is aligned.
    let at = unsafe { at.cast::<libc::sockaddr_in>().read_unaligned() };
    Some(Ipv4Addr::from(at.sin_addr.s_addr.to_ne_bytes()))
}

/// Whether the system keeps this process from every device on this computer's own networks but the router, as macOS does
/// until a person allows it. It breaks the connected socket that sends there then, which no device that is away does.
pub fn kept_from_beside() -> bool {
    let sends = || {
        let from = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        from.connect(BESIDE)?;
        from.send(&[0])
    };
    cfg!(target_os = "macos")
        && sends().is_err_and(|error: io::Error| error.kind() == io::ErrorKind::BrokenPipe)
}

/// Addresses that a provider or a private network shares out among its own, as Tailscale does.
fn shared(ip: Ipv4Addr) -> bool {
    ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64
}

/// Whether `ip` is an address on somebody's own network, which leads to this computer from every device
/// there and from nowhere else.
pub fn private(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_private() || shared(ip),
        IpAddr::V6(ip) => ip.is_unique_local(),
    }
}

pub fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let inside = ip.is_private() || ip.is_loopback() || ip.is_link_local();
            !(inside || shared(ip) || ip.is_unspecified())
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
            tracing::info!(target: "ducktape::halo", event = "routes_untold", %error, "this computer does not say when its routes change, so a link left behind by a move is found out only as its far end falls silent");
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
    fn an_address_is_private_where_only_the_devices_of_one_network_reach_it() {
        for (ip, is_private) in [
            ("192.168.75.90", true),
            ("10.8.0.2", true),
            ("172.17.0.1", true),
            ("100.92.85.92", true),
            ("::ffff:192.168.75.90", true),
            ("fd7a:115c:a1e0::1", true),
            ("127.0.0.1", false),
            ("169.254.7.7", false),
            ("0.0.0.0", false),
            ("203.0.113.7", false),
            ("100.128.0.1", false),
            ("::1", false),
            ("fe80::1", false),
            ("2001:db8::7", false),
        ] {
            assert_eq!(private(ip.parse().unwrap()), is_private, "{ip}");
        }
    }

    #[test]
    fn this_computer_holds_its_own_addresses_and_none_written_for_examples() {
        assert!(holds(Ipv4Addr::LOCALHOST.into()));
        assert!(!holds(ELSEWHERE[0].ip()));
    }

    #[cfg(unix)]
    #[test]
    fn the_addresses_held_are_every_ipv4_one_of_the_list_and_no_other() {
        let of = |family: libc::c_int, ip: Ipv4Addr| {
            // SAFETY: an address of zeros is one.
            let mut at: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            at.sin_family = libc::sa_family_t::try_from(family).unwrap();
            at.sin_addr.s_addr = u32::from_ne_bytes(ip.octets());
            at
        };
        let (own, router) = (Ipv4Addr::LOCALHOST, Ipv4Addr::new(5, 9, 0, 1));
        let mut at = [
            of(libc::AF_INET, own),
            of(libc::AF_INET6, Ipv4Addr::BROADCAST),
            of(libc::AF_INET, router),
        ];
        let mut next = std::ptr::null_mut();
        let [first, six, last] = &mut at;
        let addressed = [Some(last), None, Some(six), Some(first)];
        let mut entries = addressed.map(|at| {
            // SAFETY: an entry of zeros names nothing and ends its list.
            let mut entry: libc::ifaddrs = unsafe { std::mem::zeroed() };
            let at = at.map(|at| std::ptr::from_mut(at).cast());
            entry.ifa_addr = at.unwrap_or(std::ptr::null_mut());
            entry
        });
        for entry in &mut entries {
            entry.ifa_next = next;
            next = entry;
        }
        // SAFETY: each entry leads to the one before it, and all stand here with their addresses.
        assert_eq!(unsafe { v4_among(next) }, [own, router]);
        assert!(unsafe { v4_among(std::ptr::null()) }.is_empty());
    }
}
