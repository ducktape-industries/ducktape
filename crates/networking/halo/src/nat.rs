//! Routers for tests on an internet held in memory. Each `Kind` maps its hosts' ports and lets in what a
//! real one does; one with IPv6 gives a host bound to both families an address of its own and lets in
//! only what the host sent to; any may open a port.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::sync::{mpsc, watch};

use crate::quic::{Routes, Udp};

type Arrived = mpsc::UnboundedSender<Packet>;
type Sent = Arc<Mutex<HashSet<SocketAddr>>>;

struct Packet {
    from: SocketAddr,
    to: IpAddr,
    contents: Bytes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Open,
    Cone,
    Symmetric,
    /// Keeps a host at one port and lets anyone in there, as a phone's carrier does, but loses what the host
    /// sends wherever a packet came to it from before it sent one there.
    Carrier,
    Firewalled,
}

/// Which end of a flow through a carrier sent its first packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Host,
    Remote,
}

type Began = Arc<Mutex<HashMap<SocketAddr, End>>>;

fn first_to_send(began: &Began, remote: SocketAddr, sends: End) -> End {
    let mut began = began.lock().unwrap_or_else(PoisonError::into_inner);
    *began.entry(remote).or_insert(sends)
}

#[derive(Clone, Default)]
pub struct Internet {
    ports: Arc<Mutex<HashMap<SocketAddr, Port>>>,
}

#[derive(Clone)]
struct Port {
    filter: Filter,
    inside: IpAddr,
    arrived: Arrived,
    dropped: Arc<watch::Sender<u64>>,
}

#[derive(Clone)]
enum Filter {
    Everything,
    Nothing,
    Only(SocketAddr),
    SentTo(Sent),
    Noted(Began),
}

impl Internet {
    fn ports(&self) -> MutexGuard<'_, HashMap<SocketAddr, Port>> {
        self.ports.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bind(&self, ip: IpAddr, wanted: u16, port: Port) -> io::Result<SocketAddr> {
        let mut ports = self.ports();
        let at = free(&ports, ip, wanted)?;
        ports.insert(at, port);
        Ok(at)
    }

    fn send(&self, from: SocketAddr, to: SocketAddr, contents: Bytes) {
        let Some(port) = self.ports().get(&to).cloned() else {
            return;
        };
        let passes = match &port.filter {
            Filter::Everything => true,
            Filter::Nothing => false,
            Filter::Only(remote) => from == *remote,
            Filter::SentTo(sent) => sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&from),
            Filter::Noted(began) => {
                first_to_send(began, from, End::Remote);
                true
            }
        };
        if !passes {
            port.dropped.send_modify(|dropped| *dropped += 1);
            return;
        }
        let to = port.inside;
        let _ = port.arrived.send(Packet { from, to, contents });
    }
}

fn free(ports: &HashMap<SocketAddr, Port>, ip: IpAddr, wanted: u16) -> io::Result<SocketAddr> {
    let at = |port: u16| SocketAddr::new(ip, port);
    let open = |port: &u16| *port != 0 && !ports.contains_key(&at(*port));
    std::iter::once(wanted)
        .chain(1..=u16::MAX)
        .find(open)
        .map(at)
        .ok_or_else(|| io::ErrorKind::AddrInUse.into())
}

pub struct Router {
    kind: Kind,
    public: Ipv4Addr,
    inside: Ipv4Addr,
    six: Option<Ipv6Addr>,
    internet: Internet,
    opened: Mutex<HashSet<u16>>,
    dropped: Arc<watch::Sender<u64>>,
}

impl Router {
    pub fn new(kind: Kind, public: Ipv4Addr, internet: &Internet) -> Arc<Router> {
        Router::routing(kind, public, None, internet)
    }

    pub fn with_six(
        kind: Kind,
        public: Ipv4Addr,
        six: Ipv6Addr,
        internet: &Internet,
    ) -> Arc<Router> {
        Router::routing(kind, public, Some(six), internet)
    }

    fn routing(
        kind: Kind,
        public: Ipv4Addr,
        six: Option<Ipv6Addr>,
        internet: &Internet,
    ) -> Arc<Router> {
        let [_, network, subnet, host] = public.octets();
        Arc::new(Router {
            kind,
            public,
            inside: Ipv4Addr::new(10, network, subnet, host),
            six,
            internet: internet.clone(),
            opened: Mutex::default(),
            dropped: Arc::new(watch::channel(0).0),
        })
    }

    /// This router once it started again and was given `public`: it maps nothing yet, and a host behind it has
    /// the address it had.
    pub fn started_again(&self, public: Ipv4Addr) -> Arc<Router> {
        Arc::new(Router {
            kind: self.kind,
            public,
            inside: self.inside,
            six: self.six,
            internet: self.internet.clone(),
            opened: Mutex::default(),
            dropped: Arc::new(watch::channel(0).0),
        })
    }

    fn inside(&self) -> IpAddr {
        self.inside.into()
    }

    pub fn public(&self) -> IpAddr {
        self.public.into()
    }

    pub fn dropped(&self) -> watch::Receiver<u64> {
        self.dropped.subscribe()
    }

    pub fn free_port(&self) -> io::Result<u16> {
        free(&self.internet.ports(), self.public(), 0).map(|at| at.port())
    }

    pub fn opens(&self, port: u16) {
        self.opened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(port);
        let at = SocketAddr::new(self.public(), port);
        if let Some(port) = self.internet.ports().get_mut(&at) {
            port.filter = Filter::Everything;
        }
    }

    fn opened(&self, port: u16) -> bool {
        let opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
        opened.contains(&port)
    }

    pub fn behind(self: &Arc<Self>, port: u16) -> io::Result<Arc<Host>> {
        self.host(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
    }

    pub fn behind_both(self: &Arc<Self>, port: u16) -> io::Result<Arc<Host>> {
        self.host(SocketAddr::from((Ipv6Addr::UNSPECIFIED, port)))
    }

    fn host(self: &Arc<Self>, bound: SocketAddr) -> io::Result<Arc<Host>> {
        let (arrived, inbound) = mpsc::unbounded_channel();
        let host = Arc::new(Host {
            bound,
            place: Mutex::new(Place::behind(self)),
            arrived,
            inbound: Mutex::new(inbound),
            moved: watch::channel(()).0,
        });
        host.settle(&mut host.place())?;
        Ok(host)
    }
}

/// What of a host a router maps to one address of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Flow {
    Every,
    To(SocketAddr),
    Six,
}

/// The router a host is behind, what it maps the host to and whom the host sent to from there: one
/// whole, since a packet sent as the host moves leaves from one place or the other.
struct Place {
    router: Arc<Router>,
    mappings: HashMap<Flow, SocketAddr>,
    sent: Sent,
    began: Began,
}

impl Place {
    fn behind(router: &Arc<Router>) -> Place {
        Place {
            router: router.clone(),
            mappings: HashMap::new(),
            sent: Arc::default(),
            began: Arc::default(),
        }
    }

    fn loses(&self, to: SocketAddr) -> bool {
        let is_carried = self.router.kind == Kind::Carrier;
        is_carried && first_to_send(&self.began, to, End::Host) == End::Remote
    }
}

pub struct Host {
    bound: SocketAddr,
    place: Mutex<Place>,
    arrived: Arrived,
    inbound: Mutex<mpsc::UnboundedReceiver<Packet>>,
    moved: watch::Sender<()>,
}

impl fmt::Debug for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host").field("bound", &self.bound).finish()
    }
}

impl From<Arc<Host>> for Udp {
    fn from(host: Arc<Host>) -> Udp {
        Udp::Abstract(host.clone(), host)
    }
}

impl Host {
    pub fn moves_behind(&self, router: &Arc<Router>) -> io::Result<()> {
        self.moves_untold(router)?;
        self.moved.send_replace(());
        Ok(())
    }

    /// Moves it with no word of it to the host, as where its router alone changed.
    pub fn moves_untold(&self, router: &Arc<Router>) -> io::Result<()> {
        let mut place = self.place();
        let left = std::mem::replace(&mut *place, Place::behind(router));
        for mapped in left.mappings.values() {
            left.router.internet.ports().remove(mapped);
        }
        self.settle(&mut place)
    }

    /// Its socket fails from here on, as one a system took back does.
    pub fn taken_back(&self) {
        let _ = self.arrived.send(Packet {
            from: self.bound,
            to: self.bound.ip(),
            contents: Bytes::new(),
        });
        let mut inbound = self.inbound.lock().unwrap_or_else(PoisonError::into_inner);
        inbound.close();
    }

    fn settle(&self, place: &mut Place) -> io::Result<()> {
        self.mapping(place, Flow::Every)?;
        let six = self.bound.is_ipv6() && place.router.six.is_some();
        if six {
            self.mapping(place, Flow::Six)?;
        }
        Ok(())
    }

    fn place(&self) -> MutexGuard<'_, Place> {
        self.place.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mapping(&self, place: &mut Place, flow: Flow) -> io::Result<SocketAddr> {
        if let Some(mapped) = place.mappings.get(&flow) {
            return Ok(*mapped);
        }
        let router = &place.router;
        let (sent, port) = (Filter::SentTo(place.sent.clone()), self.bound.port());
        let kept = match router.kind {
            _ if router.opened(port) => Filter::Everything,
            Kind::Open => Filter::Everything,
            Kind::Cone => sent.clone(),
            Kind::Carrier => Filter::Noted(place.began.clone()),
            Kind::Symmetric | Kind::Firewalled => Filter::Nothing,
        };
        let six = router.six.map(IpAddr::V6);
        let (ip, wanted, filter) = match flow {
            Flow::Every => (router.public(), port, kept),
            Flow::To(remote) => (router.public(), 0, Filter::Only(remote)),
            Flow::Six => (six.ok_or(io::ErrorKind::NetworkUnreachable)?, port, sent),
        };
        let inside = match flow {
            Flow::Every | Flow::To(_) => router.inside(),
            Flow::Six => ip,
        };
        let bound = Port {
            filter,
            inside,
            arrived: self.arrived.clone(),
            dropped: router.dropped.clone(),
        };
        let mapped = router.internet.bind(ip, wanted, bound)?;
        place.mappings.insert(flow, mapped);
        Ok(mapped)
    }

    fn seen(&self, place: &mut Place, to: SocketAddr) -> io::Result<SocketAddr> {
        let opened = place.router.opened(self.bound.port());
        let flow = match (place.router.kind, to) {
            (Kind::Firewalled, _) => return Err(io::ErrorKind::PermissionDenied.into()),
            (_, SocketAddr::V6(_)) => Flow::Six,
            (Kind::Symmetric, _) if !opened => Flow::To(to),
            (Kind::Open | Kind::Cone | Kind::Symmetric | Kind::Carrier, _) => Flow::Every,
        };
        self.mapping(place, flow)
    }
}

impl Routes for Host {
    fn leaves(&self, _bound: IpAddr, toward: SocketAddr) -> Option<IpAddr> {
        let router = self.place().router.clone();
        match toward {
            SocketAddr::V4(_) => Some(router.inside()),
            SocketAddr::V6(_) => router.six.map(IpAddr::V6),
        }
    }

    fn holds(&self, ip: IpAddr) -> bool {
        let toward = routes::ELSEWHERE.into_iter();
        toward
            .filter_map(|there| self.leaves(ip, there))
            .any(|own| own == ip)
    }

    fn held(&self) -> Vec<IpAddr> {
        vec![self.place().router.inside()]
    }

    fn moves(&self) -> routes::Moves {
        let moves = futures::stream::unfold(self.moved.subscribe(), |mut moved| async move {
            moved.changed().await.ok()?;
            Some(((), moved))
        });
        Box::pin(moves)
    }
}

#[derive(Debug)]
struct Ready;

impl UdpPoller for Ready {
    fn poll_writable(self: Pin<&mut Self>, _: &mut Context) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncUdpSocket for Host {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Ready)
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let to = transmit.destination;
        let to = SocketAddr::new(to.ip().to_canonical(), to.port());
        let mut place = self.place();
        let seen = self.seen(&mut place, to)?;
        if place.loses(to) {
            place.router.dropped.send_modify(|dropped| *dropped += 1);
            return Ok(());
        }
        place
            .sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(to);
        let internet = place.router.internet.clone();
        drop(place);
        let contents = Bytes::copy_from_slice(transmit.contents);
        internet.send(seen, to, contents);
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut inbound = self.inbound.lock().unwrap_or_else(PoisonError::into_inner);
        let Poll::Ready(arrived) = inbound.poll_recv(cx) else {
            return Poll::Pending;
        };
        let Some(Packet { from, to, contents }) = arrived else {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        };
        let (Some(buf), Some(slot)) = (bufs.first_mut(), meta.first_mut()) else {
            return Poll::Ready(Ok(0));
        };
        let len = contents.len().min(buf.len());
        buf[..len].copy_from_slice(&contents[..len]);
        let from_ip = match (self.bound, from.ip()) {
            (SocketAddr::V6(_), IpAddr::V4(ip)) => ip.to_ipv6_mapped().into(),
            (_, ip) => ip,
        };
        *slot = RecvMeta {
            addr: SocketAddr::new(from_ip, from.port()),
            len,
            stride: len,
            ecn: None,
            dst_ip: Some(to),
        };
        Poll::Ready(Ok(1))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.bound)
    }

    fn may_fragment(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[test]
    fn a_carrier_loses_what_a_host_sends_only_to_whoever_sent_to_it_first() {
        let internet = Internet::default();
        let behind = |kind, public: SocketAddr| {
            let IpAddr::V4(ip) = public.ip() else {
                unreachable!()
            };
            Router::new(kind, ip, &internet)
                .behind(public.port())
                .unwrap()
        };
        let places = ["203.0.113.1:9100", "198.51.100.1:9100", "198.51.100.2:9100"];
        let [phones, first, seconds] = places.map(|at| at.parse::<SocketAddr>().unwrap());
        let phone = behind(Kind::Carrier, phones);
        let came_first = behind(Kind::Open, first);
        let came_second = behind(Kind::Open, seconds);
        let sends = |from: &Host, destination| {
            let packet = Transmit {
                destination,
                ecn: None,
                contents: b"sent",
                segment_size: None,
                src_ip: None,
            };
            from.try_send(&packet).unwrap();
        };
        let arrived = |host: &Host| {
            let mut inbound = host.inbound.lock().unwrap();
            std::iter::from_fn(|| inbound.try_recv().ok()).count()
        };
        sends(&came_first, phones);
        sends(&phone, first);
        sends(&phone, seconds);
        sends(&came_second, phones);
        assert_eq!(arrived(&phone), 2);
        assert_eq!(arrived(&came_first), 0);
        assert_eq!(arrived(&came_second), 1);
    }

    #[test]
    fn a_host_that_sends_as_it_moves_is_at_the_router_it_moved_behind_and_nowhere_else() {
        let internet = Internet::default();
        let behind = |last| {
            let public = Ipv4Addr::new(203, 0, 113, last);
            Router::new(Kind::Cone, public, &internet)
        };
        let routers = [behind(1), behind(2)];
        let host = routers[0].behind(9100).unwrap();
        let packet = Transmit {
            destination: "198.51.100.2:9100".parse().unwrap(),
            ecn: None,
            contents: b"sent",
            segment_size: None,
            src_ip: None,
        };
        let moves = AtomicBool::new(true);
        let strayed = std::thread::scope(|scope| {
            scope.spawn(|| {
                while moves.load(Ordering::Relaxed) {
                    let _ = host.try_send(&packet);
                }
            });
            let strayed = routers.iter().cycle().take(10_000).find_map(|router| {
                let moved = host.moves_behind(router);
                let mapped: Vec<SocketAddr> = internet.ports().keys().copied().collect();
                let there = SocketAddr::new(router.public(), 9100);
                (moved.is_err() || mapped != [there]).then_some((there, mapped))
            });
            moves.store(false, Ordering::Relaxed);
            strayed
        });
        assert_eq!(strayed, None);
    }
}
