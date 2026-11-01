//! A link's configuration through the kernel's socket ioctls: bringing it up, its IPv4 address
//! and netmask, and the default route.

use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::{AsRawFd, OwnedFd};

use crate::system;

fn control_socket() -> io::Result<OwnedFd> {
    // SAFETY: socket only returns a new descriptor or -1.
    system::owned(unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) })
}

fn request_for(name: &str) -> io::Result<libc::ifreq> {
    let fits = name.len() < libc::IFNAMSIZ;
    if !fits {
        let refused = format!("link name {name} is longer than the kernel takes");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, refused));
    }
    // SAFETY: ifreq is plain data, valid when zeroed.
    let mut request: libc::ifreq = unsafe { std::mem::zeroed() };
    for (slot, byte) in request.ifr_name.iter_mut().zip(name.bytes()) {
        *slot = byte as libc::c_char;
    }
    Ok(request)
}

fn control(socket: &OwnedFd, code: libc::c_ulong, request: *mut libc::c_void) -> io::Result<()> {
    // SAFETY: request points to the structure code names, alive for the call.
    system::check(unsafe { libc::ioctl(socket.as_raw_fd(), code, request) }).map(drop)
}

pub fn up(name: &str) -> io::Result<()> {
    let socket = control_socket()?;
    let mut request = request_for(name)?;
    control(&socket, libc::SIOCGIFFLAGS, (&raw mut request).cast())?;
    // SAFETY: SIOCGIFFLAGS filled ifru_flags.
    unsafe { request.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short };
    control(&socket, libc::SIOCSIFFLAGS, (&raw mut request).cast())
}

pub fn hardware_address(name: &str) -> io::Result<[u8; 6]> {
    let text = fs::read_to_string(format!("/sys/class/net/{name}/address"))?;
    parse_hardware_address(text.trim()).ok_or_else(|| {
        let refused = format!("link {name} has no ethernet address");
        io::Error::new(io::ErrorKind::InvalidData, refused)
    })
}

fn parse_hardware_address(text: &str) -> Option<[u8; 6]> {
    let mut address = [0u8; 6];
    let mut parts = text.split(':');
    for slot in &mut address {
        *slot = u8::from_str_radix(parts.next()?, 16).ok()?;
    }
    let is_whole = parts.next().is_none();
    is_whole.then_some(address)
}

pub fn configure(
    name: &str,
    address: Ipv4Addr,
    netmask: Ipv4Addr,
    router: Option<Ipv4Addr>,
) -> io::Result<()> {
    let socket = control_socket()?;
    let mut request = request_for(name)?;
    request.ifr_ifru.ifru_addr = socket_address(address);
    control(&socket, libc::SIOCSIFADDR, (&raw mut request).cast())?;
    request.ifr_ifru.ifru_netmask = socket_address(netmask);
    control(&socket, libc::SIOCSIFNETMASK, (&raw mut request).cast())?;
    let Some(router) = router else {
        return Ok(());
    };
    let router_is_off_link = !within(router, address, netmask);
    if router_is_off_link {
        add_host_route(&socket, name, router)?;
    }
    add_default_route(&socket, router)
}

pub fn unconfigure(name: &str) -> io::Result<()> {
    let socket = control_socket()?;
    let mut request = request_for(name)?;
    request.ifr_ifru.ifru_addr = socket_address(Ipv4Addr::UNSPECIFIED);
    control(&socket, libc::SIOCSIFADDR, (&raw mut request).cast())
}

fn within(address: Ipv4Addr, network: Ipv4Addr, netmask: Ipv4Addr) -> bool {
    let mask = u32::from(netmask);
    u32::from(address) & mask == u32::from(network) & mask
}

fn add_host_route(socket: &OwnedFd, name: &str, host: Ipv4Addr) -> io::Result<()> {
    let mut device = std::ffi::CString::new(name)
        .map_err(io::Error::other)?
        .into_bytes_with_nul();
    // SAFETY: rtentry is plain data, valid when zeroed.
    let mut route: libc::rtentry = unsafe { std::mem::zeroed() };
    route.rt_dst = socket_address(host);
    route.rt_genmask = socket_address(Ipv4Addr::BROADCAST);
    route.rt_flags = libc::RTF_UP | libc::RTF_HOST;
    route.rt_dev = device.as_mut_ptr().cast();
    added_unless_there(control(socket, libc::SIOCADDRT, (&raw mut route).cast()))
}

fn add_default_route(socket: &OwnedFd, gateway: Ipv4Addr) -> io::Result<()> {
    // SAFETY: rtentry is plain data, valid when zeroed.
    let mut route: libc::rtentry = unsafe { std::mem::zeroed() };
    route.rt_dst = socket_address(Ipv4Addr::UNSPECIFIED);
    route.rt_genmask = socket_address(Ipv4Addr::UNSPECIFIED);
    route.rt_gateway = socket_address(gateway);
    route.rt_flags = libc::RTF_UP | libc::RTF_GATEWAY;
    added_unless_there(control(socket, libc::SIOCADDRT, (&raw mut route).cast()))
}

fn added_unless_there(added: io::Result<()>) -> io::Result<()> {
    let Err(error) = added else {
        return Ok(());
    };
    let already_routed = error.raw_os_error() == Some(libc::EEXIST);
    match already_routed {
        true => Ok(()),
        false => Err(error),
    }
}

fn socket_address(address: Ipv4Addr) -> libc::sockaddr {
    let inet = libc::sockaddr_in {
        sin_family: libc::AF_INET as libc::sa_family_t,
        sin_port: 0,
        sin_addr: libc::in_addr {
            s_addr: u32::from_ne_bytes(address.octets()),
        },
        sin_zero: [0; 8],
    };
    // SAFETY: sockaddr_in and sockaddr are both 16 bytes, and the kernel reads an AF_INET
    // sockaddr as a sockaddr_in.
    unsafe { std::mem::transmute::<libc::sockaddr_in, libc::sockaddr>(inet) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ethernet_address_reads_as_six_bytes() {
        let address = parse_hardware_address("52:54:00:12:34:56");
        assert_eq!(address, Some([0x52, 0x54, 0x00, 0x12, 0x34, 0x56]));
    }

    #[test]
    fn a_router_outside_a_single_address_lease_is_off_link() {
        let address = Ipv4Addr::new(203, 0, 113, 7);
        let single = Ipv4Addr::BROADCAST;
        assert!(!within(Ipv4Addr::new(172, 31, 1, 1), address, single));
        let on_link = Ipv4Addr::new(255, 255, 255, 0);
        assert!(within(Ipv4Addr::new(203, 0, 113, 1), address, on_link));
    }

    #[test]
    fn a_longer_address_is_not_ethernet() {
        assert_eq!(parse_hardware_address("52:54:00:12:34:56:78"), None);
    }
}
