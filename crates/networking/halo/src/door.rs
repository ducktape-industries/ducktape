//! The door: a second socket, which IPv6 and a port the router opened come in by. It takes only a key
//! this node keeps a link to, or one a coordinator introduced and the host let in; the main socket
//! takes any key, as whoever joins needs, so nothing sends the internet there.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use socket2::{Domain, Protocol, Socket, Type};
use tokio::sync::watch;

use crate::quic::Udp;

pub struct Door {
    pub udp: Udp,
    pub opened: Option<watch::Receiver<Option<SocketAddr>>>,
}

impl From<UdpSocket> for Door {
    fn from(udp: UdpSocket) -> Door {
        Door {
            udp: udp.into(),
            opened: None,
        }
    }
}

const DYNAMIC: u16 = 49152;
const DYNAMICS: u16 = 16384;

pub fn beside(main: SocketAddr) -> io::Result<Option<UdpSocket>> {
    if !main.ip().is_unspecified() {
        return Ok(None);
    }
    let own = own(main.port());
    let (six, four) = (Ipv6Addr::UNSPECIFIED.into(), Ipv4Addr::UNSPECIFIED.into());
    bound(six, own)
        .or_else(|_| bound(six, 0))
        .or_else(|_| bound(four, own))
        .or_else(|_| bound(four, 0))
        .map(Some)
}

fn own(main: u16) -> u16 {
    DYNAMIC + (main % DYNAMICS + DYNAMICS / 2) % DYNAMICS
}

fn bound(ip: IpAddr, port: u16) -> io::Result<UdpSocket> {
    let at = SocketAddr::new(ip, port);
    let socket = Socket::new(Domain::for_address(at), Type::DGRAM, Some(Protocol::UDP))?;
    if at.is_ipv6() {
        socket.set_only_v6(false)?;
    }
    socket.bind(&at.into())?;
    Ok(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_door_is_at_a_port_no_service_is_given() {
        let owns = [0, 9100, 9101, DYNAMIC, 57344, u16::MAX].map(own);
        assert_eq!(owns, [57344, 50060, 50061, 57344, DYNAMIC, 57343]);
    }

    #[test]
    fn a_door_whose_port_is_taken_is_elsewhere_and_none_is_beside_a_socket_kept_to_one_address() {
        let main = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 9100));
        let first = beside(main).unwrap().unwrap();
        let second = beside(main).unwrap().unwrap();
        let (first, second) = (first.local_addr().unwrap(), second.local_addr().unwrap());
        assert!(first.ip().is_unspecified() && second.ip().is_unspecified());
        assert_ne!(first.port(), second.port());
        let kept = SocketAddr::from((Ipv4Addr::LOCALHOST, main.port()));
        assert!(beside(kept).unwrap().is_none());
    }
}
