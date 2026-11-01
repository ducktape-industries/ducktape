//! DHCP for one IPv4 lease (RFC 2131, options from RFC 2132): the messages a client sends, the
//! replies it reads, their retransmission and the exchanges that acquire and renew a lease.

use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::{Duration, Instant};

use crate::system;

const CLIENT_PORT: u16 = 68;
const SERVER_PORT: u16 = 67;
const BOOT_REQUEST: u8 = 1;
const BOOT_REPLY: u8 = 2;
const ETHERNET: u8 = 1;
const ETHERNET_ADDRESS_LENGTH: u8 = 6;
const BROADCAST_FLAG: u16 = 0x8000;
const TRANSACTION_AT: usize = 4;
const FLAGS_AT: usize = 10;
const CLIENT_ADDRESS_AT: usize = 12;
const YOUR_ADDRESS_AT: usize = 16;
const CLIENT_HARDWARE_AT: usize = 28;
const FIXED_FIELDS: usize = 236;
const MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
const MINIMUM_MESSAGE: usize = 548;
const LARGEST_REPLY: usize = 1500;
const FIRST_RETRANSMISSION: Duration = Duration::from_secs(4);
const LAST_RETRANSMISSION: Duration = Duration::from_secs(64);
const LEAST_RENEWAL_RETRANSMISSION: Duration = Duration::from_secs(60);
const RESTART_PAUSE: Duration = Duration::from_secs(10);
const INFINITE_LEASE: u32 = u32::MAX;

const PAD: u8 = 0;
const SUBNET_MASK: u8 = 1;
const ROUTER: u8 = 3;
const DOMAIN_NAME_SERVER: u8 = 6;
const REQUESTED_ADDRESS: u8 = 50;
const LEASE_TIME: u8 = 51;
const MESSAGE_TYPE: u8 = 53;
const SERVER_IDENTIFIER: u8 = 54;
const PARAMETER_REQUEST_LIST: u8 = 55;
const END: u8 = 255;

/// A DHCP message's type (option 53).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageType {
    /// A client looking for servers.
    Discover,
    /// A server offering an address.
    Offer,
    /// A client asking for an address, or to extend its lease.
    Request,
    /// A server granting the lease.
    Ack,
    /// A server refusing the request.
    Nak,
}

impl MessageType {
    fn code(self) -> u8 {
        match self {
            Self::Discover => 1,
            Self::Offer => 2,
            Self::Request => 3,
            Self::Ack => 5,
            Self::Nak => 6,
        }
    }

    fn of_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Discover),
            2 => Some(Self::Offer),
            3 => Some(Self::Request),
            5 => Some(Self::Ack),
            6 => Some(Self::Nak),
            _ => None,
        }
    }
}

/// The options of a reply this client reads.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub kind: Option<MessageType>,
    pub subnet_mask: Option<Ipv4Addr>,
    pub router: Option<Ipv4Addr>,
    pub name_servers: Vec<Ipv4Addr>,
    pub lease_seconds: Option<u32>,
    pub server_identifier: Option<Ipv4Addr>,
}

/// A server's reply to this client's transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub your_address: Ipv4Addr,
    pub options: Options,
}

/// An address a server granted at granted_at, with what the link needs to use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub address: Ipv4Addr,
    pub netmask: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub name_servers: Vec<Ipv4Addr>,
    pub server: Ipv4Addr,
    pub lasts: Option<Duration>,
    pub granted_at: Instant,
}

/// When a lease is renewed (T1), rebound (T2) and ends, by RFC 2131 §4.4.5's defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseTimes {
    pub renew_at: Instant,
    pub rebind_at: Instant,
    pub expires_at: Instant,
}

impl Lease {
    fn granted_by(reply: &Reply, granted_at: Instant) -> Option<Self> {
        let is_ack = reply.options.kind == Some(MessageType::Ack);
        if !is_ack {
            return None;
        }
        let seconds = reply.options.lease_seconds?;
        let is_infinite = seconds == INFINITE_LEASE;
        let lasts = match is_infinite {
            true => None,
            false => Some(Duration::from_secs(u64::from(seconds))),
        };
        Some(Self {
            address: reply.your_address,
            netmask: reply.options.subnet_mask?,
            router: reply.options.router,
            name_servers: reply.options.name_servers.clone(),
            server: reply.options.server_identifier?,
            lasts,
            granted_at,
        })
    }

    pub fn times(&self) -> Option<LeaseTimes> {
        let lasts = self.lasts?;
        Some(LeaseTimes {
            renew_at: self.granted_at + lasts / 2,
            rebind_at: self.granted_at + lasts * 7 / 8,
            expires_at: self.granted_at + lasts,
        })
    }

    pub fn prefix(&self) -> u32 {
        u32::from(self.netmask).count_ones()
    }

    pub fn configures_like(&self, other: &Lease) -> bool {
        let same_address = self.address == other.address;
        let same_netmask = self.netmask == other.netmask;
        let same_router = self.router == other.router;
        same_address && same_netmask && same_router
    }
}

/// How a renewal ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Renewal {
    /// The server extended the lease.
    Renewed(Lease),
    /// A server refused it, or answered with no usable lease.
    Refused,
    /// No server answered before the deadline.
    Unanswered,
}

/// Whom a renewal asks: the server that granted the lease (RENEWING), or every server (REBINDING).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// The granting server, by unicast.
    Server,
    /// Every server, by broadcast.
    Everyone,
}

/// When to send a message again (RFC 2131 §4.1 and §4.4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retransmission {
    /// Wait this long, then twice as long, up to the last retransmission.
    Doubling(Duration),
    /// Wait half the time left before this deadline, at least a minute, and stop at it.
    Halving(Instant),
}

impl Retransmission {
    fn wait(self, now: Instant) -> Option<Duration> {
        match self {
            Self::Doubling(wait) => {
                let is_within = wait <= LAST_RETRANSMISSION;
                is_within.then_some(wait)
            }
            Self::Halving(deadline) => {
                let left = deadline.saturating_duration_since(now);
                let has_time = !left.is_zero();
                has_time.then(|| (left / 2).max(LEAST_RENEWAL_RETRANSMISSION).min(left))
            }
        }
    }

    fn after(self) -> Self {
        match self {
            Self::Doubling(wait) => Self::Doubling(wait * 2),
            Self::Halving(deadline) => Self::Halving(deadline),
        }
    }
}

pub struct Client {
    socket: UdpSocket,
    hardware: [u8; 6],
}

impl Client {
    pub fn open(link: &str, hardware: [u8; 6]) -> io::Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, CLIENT_PORT))?;
        socket.set_broadcast(true)?;
        bind_to_device(&socket, link)?;
        Ok(Self { socket, hardware })
    }

    pub fn acquire(&self) -> io::Result<Lease> {
        loop {
            if let Some(lease) = self.try_acquire()? {
                return Ok(lease);
            }
        }
    }

    fn try_acquire(&self) -> io::Result<Option<Lease>> {
        let transaction = transaction_id()?;
        let discover = Message::new(MessageType::Discover, transaction, self.hardware);
        let offered = [MessageType::Offer];
        let Some(offer) = self.exchange(
            &discover.encode(),
            transaction,
            &offered,
            Ipv4Addr::BROADCAST,
            Retransmission::Doubling(FIRST_RETRANSMISSION),
        )?
        else {
            return Ok(None);
        };
        let Some(server) = offer.options.server_identifier else {
            thread::sleep(RESTART_PAUSE);
            return Ok(None);
        };
        let request = Message {
            asked: vec![
                (REQUESTED_ADDRESS, offer.your_address),
                (SERVER_IDENTIFIER, server),
            ],
            ..Message::new(MessageType::Request, transaction, self.hardware)
        };
        let answered = [MessageType::Ack, MessageType::Nak];
        let Some(answer) = self.exchange(
            &request.encode(),
            transaction,
            &answered,
            Ipv4Addr::BROADCAST,
            Retransmission::Doubling(FIRST_RETRANSMISSION),
        )?
        else {
            return Ok(None);
        };
        let lease = Lease::granted_by(&answer, Instant::now());
        if lease.is_none() {
            thread::sleep(RESTART_PAUSE);
        }
        Ok(lease)
    }

    pub fn renew(&self, lease: &Lease, asked: Asked, until: Instant) -> io::Result<Renewal> {
        let transaction = transaction_id()?;
        let destination = match asked {
            Asked::Server => lease.server,
            Asked::Everyone => Ipv4Addr::BROADCAST,
        };
        let request = Message {
            client_address: lease.address,
            broadcast: false,
            ..Message::new(MessageType::Request, transaction, self.hardware)
        };
        let answered = [MessageType::Ack, MessageType::Nak];
        let answer = self.exchange(
            &request.encode(),
            transaction,
            &answered,
            destination,
            Retransmission::Halving(until),
        )?;
        let Some(answer) = answer else {
            return Ok(Renewal::Unanswered);
        };
        match Lease::granted_by(&answer, Instant::now()) {
            Some(renewed) => Ok(Renewal::Renewed(renewed)),
            None => Ok(Renewal::Refused),
        }
    }

    fn exchange(
        &self,
        packet: &[u8],
        transaction: u32,
        wanted: &[MessageType],
        destination: Ipv4Addr,
        retransmission: Retransmission,
    ) -> io::Result<Option<Reply>> {
        let mut retransmission = retransmission;
        loop {
            let Some(wait) = retransmission.wait(Instant::now()) else {
                return Ok(None);
            };
            self.socket.send_to(packet, (destination, SERVER_PORT))?;
            let deadline = Instant::now() + wait;
            if let Some(reply) = self.receive(transaction, wanted, deadline)? {
                return Ok(Some(reply));
            }
            retransmission = retransmission.after();
        }
    }

    fn receive(
        &self,
        transaction: u32,
        wanted: &[MessageType],
        deadline: Instant,
    ) -> io::Result<Option<Reply>> {
        let mut buffer = [0u8; LARGEST_REPLY];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.socket.set_read_timeout(Some(left))?;
            let received = match self.socket.recv(&mut buffer) {
                Ok(received) => received,
                Err(error) => return nothing_unless_failed(error),
            };
            let reply = parse(&buffer[..received], transaction, self.hardware);
            let is_wanted = reply
                .as_ref()
                .and_then(|reply| reply.options.kind)
                .is_some_and(|kind| wanted.contains(&kind));
            if is_wanted {
                return Ok(reply);
            }
        }
    }
}

fn nothing_unless_failed(error: io::Error) -> io::Result<Option<Reply>> {
    let timed_out = matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    );
    match timed_out {
        true => Ok(None),
        false => Err(error),
    }
}

fn bind_to_device(socket: &UdpSocket, link: &str) -> io::Result<()> {
    let length = link.len() as libc::socklen_t;
    // SAFETY: the name is length readable bytes, which the kernel copies.
    system::check(unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_BINDTODEVICE,
            link.as_ptr().cast(),
            length,
        )
    })
    .map(drop)
}

fn transaction_id() -> io::Result<u32> {
    let mut bytes = [0u8; 4];
    // SAFETY: bytes is writable for its whole length.
    let filled = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
    let whole = usize::try_from(filled).is_ok_and(|filled| filled == bytes.len());
    if !whole {
        return Err(io::Error::last_os_error());
    }
    Ok(u32::from_ne_bytes(bytes))
}

/// A message this client sends.
struct Message {
    kind: MessageType,
    transaction: u32,
    hardware: [u8; 6],
    client_address: Ipv4Addr,
    broadcast: bool,
    asked: Vec<(u8, Ipv4Addr)>,
}

impl Message {
    fn new(kind: MessageType, transaction: u32, hardware: [u8; 6]) -> Self {
        Self {
            kind,
            transaction,
            hardware,
            client_address: Ipv4Addr::UNSPECIFIED,
            broadcast: true,
            asked: Vec::new(),
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut packet = vec![0u8; FIXED_FIELDS];
        packet[0] = BOOT_REQUEST;
        packet[1] = ETHERNET;
        packet[2] = ETHERNET_ADDRESS_LENGTH;
        packet[TRANSACTION_AT..TRANSACTION_AT + 4].copy_from_slice(&self.transaction.to_be_bytes());
        if self.broadcast {
            packet[FLAGS_AT..FLAGS_AT + 2].copy_from_slice(&BROADCAST_FLAG.to_be_bytes());
        }
        packet[CLIENT_ADDRESS_AT..CLIENT_ADDRESS_AT + 4]
            .copy_from_slice(&self.client_address.octets());
        packet[CLIENT_HARDWARE_AT..CLIENT_HARDWARE_AT + 6].copy_from_slice(&self.hardware);
        packet.extend_from_slice(&MAGIC_COOKIE);
        packet.extend_from_slice(&[MESSAGE_TYPE, 1, self.kind.code()]);
        for (code, address) in &self.asked {
            packet.extend_from_slice(&[*code, 4]);
            packet.extend_from_slice(&address.octets());
        }
        let parameters = [SUBNET_MASK, ROUTER, DOMAIN_NAME_SERVER, LEASE_TIME];
        packet.extend_from_slice(&[PARAMETER_REQUEST_LIST, parameters.len() as u8]);
        packet.extend_from_slice(&parameters);
        packet.push(END);
        packet.resize(MINIMUM_MESSAGE.max(packet.len()), PAD);
        packet
    }
}

fn parse(packet: &[u8], transaction: u32, hardware: [u8; 6]) -> Option<Reply> {
    let options_at = FIXED_FIELDS + MAGIC_COOKIE.len();
    let header = packet.get(..options_at)?;
    let is_reply = header[0] == BOOT_REPLY;
    let is_our_transaction =
        header[TRANSACTION_AT..TRANSACTION_AT + 4] == transaction.to_be_bytes();
    let is_our_hardware = header[CLIENT_HARDWARE_AT..CLIENT_HARDWARE_AT + 6] == hardware;
    let has_cookie = header[FIXED_FIELDS..] == MAGIC_COOKIE;
    let answers_us = is_reply && is_our_transaction && is_our_hardware && has_cookie;
    if !answers_us {
        return None;
    }
    let your_address = address_in(&header[YOUR_ADDRESS_AT..])?;
    let options = options_in(&packet[options_at..])?;
    Some(Reply {
        your_address,
        options,
    })
}

fn address_in(bytes: &[u8]) -> Option<Ipv4Addr> {
    let octets: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    Some(Ipv4Addr::from(octets))
}

fn options_in(mut rest: &[u8]) -> Option<Options> {
    let mut options = Options::default();
    loop {
        match rest {
            [] | [END, ..] => return Some(options),
            [PAD, tail @ ..] => rest = tail,
            [_] => return None,
            [code, length, tail @ ..] => {
                let length = usize::from(*length);
                let value = tail.get(..length)?;
                record(&mut options, *code, value);
                rest = &tail[length..];
            }
        }
    }
}

fn record(options: &mut Options, code: u8, value: &[u8]) {
    match code {
        SUBNET_MASK => options.subnet_mask = address_in(value),
        ROUTER => options.router = address_in(value),
        DOMAIN_NAME_SERVER => {
            options.name_servers = value.chunks_exact(4).filter_map(address_in).collect();
        }
        LEASE_TIME => {
            let seconds = value.get(..4).and_then(|bytes| bytes.try_into().ok());
            options.lease_seconds = seconds.map(u32::from_be_bytes);
        }
        MESSAGE_TYPE => options.kind = value.first().copied().and_then(MessageType::of_code),
        SERVER_IDENTIFIER => options.server_identifier = address_in(value),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HARDWARE: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    const TRANSACTION: u32 = 0x1234_5678;

    fn server_reply(kind: MessageType, your_address: Ipv4Addr, options: &[(u8, &[u8])]) -> Vec<u8> {
        let mut packet = Message::new(kind, TRANSACTION, HARDWARE).encode();
        packet.truncate(FIXED_FIELDS + MAGIC_COOKIE.len());
        packet[0] = BOOT_REPLY;
        packet[YOUR_ADDRESS_AT..YOUR_ADDRESS_AT + 4].copy_from_slice(&your_address.octets());
        packet.extend_from_slice(&[MESSAGE_TYPE, 1, kind.code()]);
        for (code, value) in options {
            packet.extend_from_slice(&[*code, value.len() as u8]);
            packet.extend_from_slice(value);
        }
        packet.push(END);
        packet
    }

    fn ack(lease_seconds: u32) -> Vec<u8> {
        server_reply(
            MessageType::Ack,
            Ipv4Addr::new(10, 0, 2, 15),
            &[
                (SUBNET_MASK, &[255, 255, 255, 0]),
                (ROUTER, &[10, 0, 2, 2]),
                (DOMAIN_NAME_SERVER, &[10, 0, 2, 3, 1, 1, 1, 1]),
                (LEASE_TIME, &lease_seconds.to_be_bytes()),
                (SERVER_IDENTIFIER, &[10, 0, 2, 2]),
            ],
        )
    }

    #[test]
    fn a_request_names_the_offer_and_its_server_and_fills_the_minimum_message() {
        let request = Message {
            asked: vec![
                (REQUESTED_ADDRESS, Ipv4Addr::new(10, 0, 2, 15)),
                (SERVER_IDENTIFIER, Ipv4Addr::new(10, 0, 2, 2)),
            ],
            ..Message::new(MessageType::Request, TRANSACTION, HARDWARE)
        };
        let packet = request.encode();
        assert_eq!(packet.len(), MINIMUM_MESSAGE);
        assert_eq!(packet[0], BOOT_REQUEST);
        assert_eq!(packet[FLAGS_AT..FLAGS_AT + 2], BROADCAST_FLAG.to_be_bytes());
        let options = &packet[FIXED_FIELDS + MAGIC_COOKIE.len()..];
        assert_eq!(options[..3], [MESSAGE_TYPE, 1, 3]);
        assert_eq!(options[3..9], [REQUESTED_ADDRESS, 4, 10, 0, 2, 15]);
        assert_eq!(options[9..15], [SERVER_IDENTIFIER, 4, 10, 0, 2, 2]);
    }

    #[test]
    fn a_renewal_carries_the_leased_address_and_names_no_server() {
        let renewal = Message {
            client_address: Ipv4Addr::new(10, 0, 2, 15),
            broadcast: false,
            ..Message::new(MessageType::Request, TRANSACTION, HARDWARE)
        };
        let packet = renewal.encode();
        assert_eq!(
            packet[CLIENT_ADDRESS_AT..CLIENT_ADDRESS_AT + 4],
            [10, 0, 2, 15]
        );
        assert_eq!(packet[FLAGS_AT..FLAGS_AT + 2], [0, 0]);
        let options = &packet[FIXED_FIELDS + MAGIC_COOKIE.len()..];
        assert_eq!(options[3], PARAMETER_REQUEST_LIST);
    }

    #[test]
    fn an_ack_is_a_lease_renewed_at_half_and_rebound_at_seven_eighths() {
        let granted_at = Instant::now();
        let reply = parse(&ack(86_400), TRANSACTION, HARDWARE).expect("the reply answers us");
        let lease = Lease::granted_by(&reply, granted_at).expect("an ack is a lease");
        assert_eq!(lease.address, Ipv4Addr::new(10, 0, 2, 15));
        assert_eq!(lease.prefix(), 24);
        assert_eq!(lease.server, Ipv4Addr::new(10, 0, 2, 2));
        assert_eq!(
            lease.name_servers,
            vec![Ipv4Addr::new(10, 0, 2, 3), Ipv4Addr::new(1, 1, 1, 1)]
        );
        let times = lease.times().expect("the lease ends");
        assert_eq!(times.renew_at, granted_at + Duration::from_secs(43_200));
        assert_eq!(times.rebind_at, granted_at + Duration::from_secs(75_600));
        assert_eq!(times.expires_at, granted_at + Duration::from_secs(86_400));
    }

    #[test]
    fn an_infinite_lease_never_renews() {
        let reply = parse(&ack(INFINITE_LEASE), TRANSACTION, HARDWARE).expect("ours");
        let lease = Lease::granted_by(&reply, Instant::now()).expect("a lease");
        assert_eq!(lease.times(), None);
    }

    #[test]
    fn an_ack_without_a_lease_time_is_no_lease() {
        let packet = server_reply(
            MessageType::Ack,
            Ipv4Addr::new(10, 0, 2, 15),
            &[
                (SUBNET_MASK, &[255, 255, 255, 0]),
                (SERVER_IDENTIFIER, &[10, 0, 2, 2]),
            ],
        );
        let reply = parse(&packet, TRANSACTION, HARDWARE).expect("ours");
        assert_eq!(Lease::granted_by(&reply, Instant::now()), None);
    }

    #[test]
    fn a_nak_is_no_lease() {
        let packet = server_reply(MessageType::Nak, Ipv4Addr::UNSPECIFIED, &[]);
        let reply = parse(&packet, TRANSACTION, HARDWARE).expect("the reply answers us");
        assert_eq!(Lease::granted_by(&reply, Instant::now()), None);
    }

    #[test]
    fn a_reply_to_another_transaction_is_not_ours() {
        let packet = server_reply(MessageType::Offer, Ipv4Addr::new(10, 0, 2, 15), &[]);
        assert_eq!(parse(&packet, TRANSACTION + 1, HARDWARE), None);
    }

    #[test]
    fn an_option_cut_short_is_refused() {
        let mut packet = server_reply(MessageType::Offer, Ipv4Addr::new(10, 0, 2, 15), &[]);
        packet.pop();
        packet.extend_from_slice(&[SUBNET_MASK, 4, 255]);
        assert_eq!(parse(&packet, TRANSACTION, HARDWARE), None);
    }

    #[test]
    fn acquiring_retransmits_doubling_and_gives_up_past_the_last_wait() {
        let now = Instant::now();
        let first = Retransmission::Doubling(FIRST_RETRANSMISSION);
        let waits: Vec<_> = std::iter::successors(Some(first), |next| Some(next.after()))
            .map_while(|retransmission| retransmission.wait(now))
            .collect();
        let seconds: Vec<u64> = waits.iter().map(Duration::as_secs).collect();
        assert_eq!(seconds, vec![4, 8, 16, 32, 64]);
    }

    #[test]
    fn renewing_waits_half_the_time_left_at_least_a_minute_and_stops_at_the_deadline() {
        let now = Instant::now();
        let far = Retransmission::Halving(now + Duration::from_secs(1_000));
        assert_eq!(far.wait(now), Some(Duration::from_secs(500)));
        let near = Retransmission::Halving(now + Duration::from_secs(90));
        assert_eq!(near.wait(now), Some(Duration::from_secs(60)));
        let closer = Retransmission::Halving(now + Duration::from_secs(30));
        assert_eq!(closer.wait(now), Some(Duration::from_secs(30)));
        let past = Retransmission::Halving(now);
        assert_eq!(past.wait(now), None);
    }
}
