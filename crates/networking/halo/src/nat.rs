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

type Arrived = mpsc::UnboundedSender<(SocketAddr, Bytes)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Open,
    Cone,
    Symmetric,
    Firewalled,
}

#[derive(Clone, Default)]
pub struct Internet {
    ports: Arc<Mutex<HashMap<SocketAddr, Port>>>,
}

#[derive(Clone)]
struct Port {
    filter: Filter,
    arrived: Arrived,
    dropped: Arc<watch::Sender<u64>>,
}

#[derive(Clone)]
enum Filter {
    Everything,
    Nothing,
    Only(SocketAddr),
    SentTo(Arc<Mutex<HashSet<SocketAddr>>>),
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

    fn send(&self, from: SocketAddr, to: SocketAddr, packet: Bytes) {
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
        };
        if !passes {
            port.dropped.send_modify(|dropped| *dropped += 1);
            return;
        }
        let _ = port.arrived.send((from, packet));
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
        Arc::new(Router {
            kind,
            public,
            six,
            internet: internet.clone(),
            opened: Mutex::default(),
            dropped: Arc::new(watch::channel(0).0),
        })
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
            router: Mutex::new(self.clone()),
            bound,
            mappings: Mutex::default(),
            sent: Arc::default(),
            arrived,
            inbound: Mutex::new(inbound),
            moved: watch::channel(()).0,
        });
        host.settle()?;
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

pub struct Host {
    router: Mutex<Arc<Router>>,
    bound: SocketAddr,
    mappings: Mutex<HashMap<Flow, SocketAddr>>,
    sent: Arc<Mutex<HashSet<SocketAddr>>>,
    arrived: Arrived,
    inbound: Mutex<mpsc::UnboundedReceiver<(SocketAddr, Bytes)>>,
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
        let left = std::mem::replace(&mut *self.routed(), router.clone());
        let mut mappings = self.mappings.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, mapped) in mappings.drain() {
            left.internet.ports().remove(&mapped);
        }
        drop(mappings);
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.settle()?;
        self.moved.send_replace(());
        Ok(())
    }

    /// Its socket fails from here on, as one a system took back does.
    pub fn taken_back(&self) {
        let _ = self.arrived.send((self.bound, Bytes::new()));
        let mut inbound = self.inbound.lock().unwrap_or_else(PoisonError::into_inner);
        inbound.close();
    }

    fn settle(&self) -> io::Result<()> {
        self.mapping(Flow::Every)?;
        let six = self.bound.is_ipv6() && self.routed().six.is_some();
        if six {
            self.mapping(Flow::Six)?;
        }
        Ok(())
    }

    fn routed(&self) -> MutexGuard<'_, Arc<Router>> {
        self.router.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn mapping(&self, flow: Flow) -> io::Result<SocketAddr> {
        let router = self.routed().clone();
        let mut mappings = self.mappings.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mapped) = mappings.get(&flow) {
            return Ok(*mapped);
        }
        let (sent, port) = (Filter::SentTo(self.sent.clone()), self.bound.port());
        let kept = match router.kind {
            _ if router.opened(port) => Filter::Everything,
            Kind::Open => Filter::Everything,
            Kind::Cone => sent.clone(),
            Kind::Symmetric | Kind::Firewalled => Filter::Nothing,
        };
        let six = router.six.map(IpAddr::V6);
        let (ip, wanted, filter) = match flow {
            Flow::Every => (router.public(), port, kept),
            Flow::To(remote) => (router.public(), 0, Filter::Only(remote)),
            Flow::Six => (six.ok_or(io::ErrorKind::NetworkUnreachable)?, port, sent),
        };
        let bound = Port {
            filter,
            arrived: self.arrived.clone(),
            dropped: router.dropped.clone(),
        };
        let mapped = router.internet.bind(ip, wanted, bound)?;
        mappings.insert(flow, mapped);
        Ok(mapped)
    }

    fn seen(&self, to: SocketAddr) -> io::Result<SocketAddr> {
        let router = self.routed().clone();
        match (router.kind, to) {
            (Kind::Firewalled, _) => Err(io::ErrorKind::PermissionDenied.into()),
            (_, SocketAddr::V6(_)) => self.mapping(Flow::Six),
            (Kind::Symmetric, _) if !router.opened(self.bound.port()) => self.mapping(Flow::To(to)),
            (Kind::Open | Kind::Cone | Kind::Symmetric, _) => self.mapping(Flow::Every),
        }
    }
}

impl Routes for Host {
    fn leaves(&self, _bound: IpAddr, toward: SocketAddr) -> Option<IpAddr> {
        let router = self.routed().clone();
        let [_, network, subnet, host] = router.public.octets();
        match toward {
            SocketAddr::V4(_) => Some(Ipv4Addr::new(10, network, subnet, host).into()),
            SocketAddr::V6(_) => router.six.map(IpAddr::V6),
        }
    }

    fn holds(&self, ip: IpAddr) -> bool {
        let toward = routes::ELSEWHERE.into_iter();
        toward
            .filter_map(|there| self.leaves(ip, there))
            .any(|own| own == ip)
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
        let seen = self.seen(to)?;
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(to);
        let packet = Bytes::copy_from_slice(transmit.contents);
        let internet = self.routed().internet.clone();
        internet.send(seen, to, packet);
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
        let Some((from, packet)) = arrived else {
            return Poll::Ready(Err(io::ErrorKind::ConnectionAborted.into()));
        };
        let (Some(buf), Some(slot)) = (bufs.first_mut(), meta.first_mut()) else {
            return Poll::Ready(Ok(0));
        };
        let len = packet.len().min(buf.len());
        buf[..len].copy_from_slice(&packet[..len]);
        let from_ip = match (self.bound, from.ip()) {
            (SocketAddr::V6(_), IpAddr::V4(ip)) => ip.to_ipv6_mapped().into(),
            (_, ip) => ip,
        };
        *slot = RecvMeta {
            addr: SocketAddr::new(from_ip, from.port()),
            len,
            stride: len,
            ecn: None,
            dst_ip: None,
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
