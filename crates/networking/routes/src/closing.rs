//! Where the network of its own a process is in, and may set, leads out: over TCP at the ports named,
//! and to none of the addresses closed but the places let through. Said in rtnetlink's rules, which are
//! read in their order after the network's own addresses and before its routes.
use std::collections::BTreeSet;
use std::io;
use std::net::Ipv4Addr;
use std::os::fd::OwnedFd;

use rustix::net::{AddressFamily, SocketFlags, SocketType};

use crate::Range;

#[derive(Clone, Debug, Default)]
pub struct Ways {
    pub closed: BTreeSet<Range>,
    pub let_through: BTreeSet<(Ipv4Addr, u16)>,
    pub ports: BTreeSet<u16>,
}

const HEADER: usize = size_of::<libc::nlmsghdr>();
const ANSWER: usize = 1024;
const CLOSED: u8 = 100;
const ADDRESS_BITS: u8 = 32;

/// `linux/fib_rules.h`, which libc names no word of.
mod rule {
    pub(super) const DST: u16 = 1;
    pub(super) const PRIORITY: u16 = 6;
    pub(super) const IP_PROTO: u16 = 22;
    pub(super) const DPORT_RANGE: u16 = 24;
    pub(super) const TO_TABLE: u8 = 1;
    pub(super) const UNREACHABLE: u8 = 7;
}

/// The rules in the order they are read.
#[derive(Clone, Copy)]
#[repr(u32)]
enum Order {
    LetThrough = 1,
    Closed = 2,
    Out = 3,
    NowhereElse = 4,
}

struct Rule {
    order: Order,
    to: Option<Ipv4Addr>,
    port: Option<u16>,
    table: Option<u8>,
}

pub fn lead(ways: &Ways) -> io::Result<()> {
    let socket = routing()?;
    for asked in asked(ways) {
        ask(&socket, &asked)?;
    }
    Ok(())
}

/// Closes one more address to the network `lead` led, open connections to it too.
pub fn close(ip: Ipv4Addr) -> io::Result<()> {
    let closed = ask(&routing()?, &unreachable(&(ip, ADDRESS_BITS)));
    match closed {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        closed => closed,
    }
}

fn routing() -> io::Result<OwnedFd> {
    let flags = SocketFlags::CLOEXEC;
    let socket = rustix::net::socket_with(AddressFamily::NETLINK, SocketType::RAW, flags, None)?;
    Ok(socket)
}

fn asked(ways: &Ways) -> Vec<Vec<u8>> {
    let rule = |order, to, port, table| Rule {
        order,
        to,
        port,
        table,
    };
    let main = Some(libc::RT_TABLE_MAIN);
    let let_through = (ways.let_through.iter())
        .map(|(to, port)| rule(Order::LetThrough, Some(*to), Some(*port), main));
    let closed = rule(Order::Closed, None, None, Some(CLOSED));
    let out = (ways.ports.iter()).map(|port| rule(Order::Out, None, Some(*port), main));
    let nowhere_else = rule(Order::NowhereElse, None, None, None);
    let rules = let_through.chain([closed]).chain(out).chain([nowhere_else]);
    let routes = ways.closed.iter().map(unreachable);
    routes.chain(rules.map(|rule| ruled(&rule))).collect()
}

fn unreachable((first, bits): &Range) -> Vec<u8> {
    let by = [libc::RTPROT_STATIC, libc::RT_SCOPE_UNIVERSE];
    let head = head(*bits, CLOSED, by, libc::RTN_UNREACHABLE);
    message(
        libc::RTM_NEWROUTE,
        head,
        &[(libc::RTA_DST, &first.octets())],
    )
}

fn ruled(rule: &Rule) -> Vec<u8> {
    let Rule {
        order,
        to,
        port,
        table,
    } = rule;
    let bits = to.map_or(0, |_| ADDRESS_BITS);
    let then = table.map_or(rule::UNREACHABLE, |_| rule::TO_TABLE);
    let head = head(bits, table.unwrap_or(libc::RT_TABLE_UNSPEC), [0; 2], then);
    let order = (*order as u32).to_ne_bytes();
    let to = to.map(|to| to.octets());
    let port = port.map(|port| [port.to_ne_bytes(); 2].concat());
    let mut attributes: Vec<(u16, &[u8])> = vec![(rule::PRIORITY, &order)];
    if let Some(to) = &to {
        attributes.push((rule::DST, to));
    }
    if let Some(port) = &port {
        attributes.push((rule::IP_PROTO, &[libc::IPPROTO_TCP as u8]));
        attributes.push((rule::DPORT_RANGE, port));
    }
    message(libc::RTM_NEWRULE, head, &attributes)
}

/// `rtmsg`, and `fib_rule_hdr`, which is laid out as it is: `then` is a route's type or a rule's action.
fn head(bits: u8, table: u8, by: [u8; 2], then: u8) -> [u8; 12] {
    let [no_source, no_service] = [0; 2];
    let family = libc::AF_INET as u8;
    let [protocol, scope] = by;
    let flags = [0; 4];
    let [first, second, third, fourth] = flags;
    [
        family, bits, no_source, no_service, table, protocol, scope, then, first, second, third,
        fourth,
    ]
}

fn message(kind: u16, head: [u8; 12], attributes: &[(u16, &[u8])]) -> Vec<u8> {
    let mut body = head.to_vec();
    for (name, value) in attributes {
        let len = 4 + value.len() as u16;
        body.extend(len.to_ne_bytes());
        body.extend(name.to_ne_bytes());
        body.extend(*value);
        body.resize(body.len().next_multiple_of(4), 0);
    }
    let flags = libc::NLM_F_REQUEST | libc::NLM_F_ACK | libc::NLM_F_CREATE | libc::NLM_F_EXCL;
    let len = (HEADER + body.len()) as u32;
    let mut message = Vec::with_capacity(HEADER + body.len());
    message.extend(len.to_ne_bytes());
    message.extend(kind.to_ne_bytes());
    message.extend((flags as u16).to_ne_bytes());
    message.resize(HEADER, 0);
    message.extend(body);
    message
}

fn ask(socket: &OwnedFd, asked: &[u8]) -> io::Result<()> {
    rustix::io::write(socket, asked)?;
    let mut said = [0; ANSWER];
    let len = rustix::io::read(socket, &mut said)?;
    answered(&said[..len])
}

fn answered(said: &[u8]) -> io::Result<()> {
    let error = (said.get(HEADER..HEADER + 4)).and_then(|error| error.try_into().ok());
    match error.map(i32::from_ne_bytes) {
        Some(0) => Ok(()),
        Some(error) => Err(io::Error::from_raw_os_error(-error)),
        None => Err(io::ErrorKind::UnexpectedEof.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_endian = "little")]
    #[test]
    fn a_network_is_closed_first_then_let_through_led_out_and_led_nowhere_else() {
        let ways = Ways {
            closed: [(Ipv4Addr::new(100, 64, 0, 0), 10); 2].into(),
            let_through: [(Ipv4Addr::new(192, 168, 1, 1), 53); 2].into(),
            ports: [443; 2].into(),
        };
        let header = |len: u8, kind: u8| {
            let flags = [5, 6];
            [&[len, 0, 0, 0, kind, 0][..], &flags, &[0; 8]].concat()
        };
        let order = |order: u8| [8, 0, 6, 0, order, 0, 0, 0];
        let tcp = [5, 0, 22, 0, 6, 0, 0, 0];
        let closed = [
            &header(36, 24)[..],
            &[2, 10, 0, 0, 100, 4, 0, 7, 0, 0, 0, 0],
            &[8, 0, 1, 0, 100, 64, 0, 0],
        ];
        let let_through = [
            &header(60, 32)[..],
            &[2, 32, 0, 0, 254, 0, 0, 1, 0, 0, 0, 0],
            &order(1),
            &[8, 0, 1, 0, 192, 168, 1, 1],
            &tcp,
            &[8, 0, 24, 0, 53, 0, 53, 0],
        ];
        let read_closed = [
            &header(36, 32)[..],
            &[2, 0, 0, 0, 100, 0, 0, 1, 0, 0, 0, 0],
            &order(2),
        ];
        let out = [
            &header(52, 32)[..],
            &[2, 0, 0, 0, 254, 0, 0, 1, 0, 0, 0, 0],
            &order(3),
            &tcp,
            &[8, 0, 24, 0, 187, 1, 187, 1],
        ];
        let nowhere_else = [
            &header(36, 32)[..],
            &[2, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0, 0],
            &order(4),
        ];
        let expected = [
            closed.concat(),
            let_through.concat(),
            read_closed.concat(),
            out.concat(),
            nowhere_else.concat(),
        ];
        assert_eq!(asked(&ways), expected);
    }

    #[test]
    fn an_answer_that_names_an_error_is_that_error_and_a_cut_one_is_no_yes() {
        let said = |error: i32| [&[0; HEADER][..], &error.to_ne_bytes()].concat();
        assert!(answered(&said(0)).is_ok());
        let refused = answered(&said(-libc::EPERM)).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(libc::EPERM));
        assert!(answered(&said(0)[..HEADER + 2]).is_err());
    }
}
