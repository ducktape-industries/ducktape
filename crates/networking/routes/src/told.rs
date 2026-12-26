//! The system's own word that its addresses or routes changed: rtnetlink on Linux, the routing socket
//! on macOS and iOS, which also passes on every program's looks at the routes, this one's too, so those
//! are no change. Only that something changed is taken from it, never what it changed to.

use std::io;
use std::os::fd::OwnedFd;

use futures::stream;
use rustix::io::Errno;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

use crate::Moves;

pub(crate) fn moves() -> io::Result<Moves> {
    let listening = listening()?;
    // SAFETY: an OwnedFd names one open descriptor for as long as the AsyncFd holds it.
    let socket = unsafe { AsyncFd::register_with_interest(listening, Interest::READABLE) }?;
    let moves = stream::unfold(socket, |socket| async move {
        loop {
            let mut ready = socket.readable().await.ok()?;
            match ready.try_io(|socket| drained(socket.get_ref())) {
                Ok(Ok(())) => {
                    drop(ready);
                    return Some(((), socket));
                }
                Ok(Err(_)) => return None,
                Err(_would_block) => {}
            }
        }
    });
    Ok(Box::pin(moves))
}

fn drained(socket: &OwnedFd) -> io::Result<()> {
    let mut said = [0u8; 4096];
    let mut moved = false;
    loop {
        match rustix::io::read(socket, &mut said) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(len) => moved |= changes(&said[..len]),
            Err(Errno::NOBUFS) => moved = true,
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) if moved => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
}

#[cfg(target_os = "linux")]
fn changes(_: &[u8]) -> bool {
    true
}

#[cfg(target_vendor = "apple")]
fn changes(said: &[u8]) -> bool {
    of_the_routing_socket(said)
}

#[cfg(any(target_vendor = "apple", test))]
fn of_the_routing_socket(said: &[u8]) -> bool {
    const CHANGED: [u8; 6] = [0x1, 0x2, 0x3, 0xc, 0xd, 0xe];
    said.get(3).is_some_and(|kind| CHANGED.contains(kind))
}

#[cfg(target_os = "linux")]
fn listening() -> io::Result<OwnedFd> {
    use rustix::net::netlink::SocketAddrNetlink;
    use rustix::net::{AddressFamily, SocketFlags, SocketType};

    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    let socket = rustix::net::socket_with(AddressFamily::NETLINK, SocketType::RAW, flags, None)?;
    let told = [
        libc::RTMGRP_IPV4_IFADDR,
        libc::RTMGRP_IPV4_ROUTE,
        libc::RTMGRP_IPV6_IFADDR,
        libc::RTMGRP_IPV6_ROUTE,
    ];
    let groups = told
        .into_iter()
        .fold(0, |all, group| all | group.cast_unsigned());
    rustix::net::bind(&socket, &SocketAddrNetlink::new(0, groups))?;
    Ok(socket)
}

#[cfg(target_vendor = "apple")]
fn listening() -> io::Result<OwnedFd> {
    use rustix::net::{AddressFamily, SocketFlags, SocketType};

    let socket = rustix::net::socket_with(
        AddressFamily::ROUTE,
        SocketType::RAW,
        SocketFlags::empty(),
        None,
    )?;
    rustix::io::ioctl_fioclex(&socket)?;
    rustix::io::ioctl_fionbio(&socket, true)?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_look_at_the_routes_is_no_change_of_them() {
        let said = |kind: u8| [92, 0, 5, kind, 0, 0, 0, 0];
        let [added, address_gone, interface] = [0x1, 0xd, 0xe].map(said);
        let [asked, none_found] = [0x4, 0x7].map(said);
        for change in [added, address_gone, interface] {
            assert!(of_the_routing_socket(&change));
        }
        for look in [asked, none_found] {
            assert!(!of_the_routing_socket(&look));
        }
        assert!(!of_the_routing_socket(&[]));
    }
}
