//! The real medium: QUIC on UDP at a member's halo address or where it told a link it is reached,
//! else QUIC in a WebSocket on its HTTPS address. A dial stays in flight to each member with no
//! direct link; a peer is dialed when a lane opens to it, and told and tells lane ids.

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context as TaskContext, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use commonware_codec::DecodeExt as _;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::Metrics;
use commonware_runtime::telemetry::metrics::Registered;
use commonware_runtime::telemetry::metrics::raw::Counter;
use futures::future::Either;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::Instant;

use crate::LaneId;
use crate::control::{self, Said};
use crate::members::Members;
use crate::quic::{self, Quic, Udp};
use crate::reach::Reach;
use crate::relay::{self, Pipe, Session};
use crate::transport::{Error, Transport};

const YIELD: Duration = Duration::from_secs(1);
const INBOUND: NonZeroUsize = NonZeroUsize::new(256).expect("nonzero");
const DATAGRAMS: NonZeroUsize = NonZeroUsize::new(1024).expect("nonzero");

#[derive(Debug, thiserror::Error)]
pub enum Unintroduced {
    #[error("unresolved")]
    Unresolved,
    #[error("undialed: {0}")]
    Undialed(#[from] quic::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Queues {
    pub inbound: NonZeroUsize,
    pub datagrams: NonZeroUsize,
}

impl Default for Queues {
    fn default() -> Queues {
        Queues {
            inbound: INBOUND,
            datagrams: DATAGRAMS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Path {
    Direct,
    Relayed,
}

/// A key this node holds an open link to: whether it is a seated member, the path its best link
/// takes, and since when (unix ms) its oldest open link has been up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub key: PublicKey,
    pub member: bool,
    pub path: Path,
    pub since_ms: u64,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

pub struct Carried {
    send: quinn::SendStream,
    recv: quinn::RecvStream,
}

impl AsyncRead for Carried {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().recv).poll_read(cx, buf)
    }
}

impl AsyncWrite for Carried {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().send)
            .poll_write(cx, buf)
            .map_err(io::Error::from)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().send).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().send).poll_shutdown(cx)
    }
}

impl Carried {
    /// Abandons the stream, so the peer reads a reset rather than a clean end.
    pub fn reset(mut self) {
        let _ = self.send.reset(0u32.into());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Side {
    Dialed,
    Accepted,
}

fn preferred(me: &PublicKey, peer: &PublicKey, side: Side) -> bool {
    match side {
        Side::Dialed => me < peer,
        Side::Accepted => peer < me,
    }
}

struct Piped {
    _endpoint: quinn::Endpoint,
    session: Arc<Session>,
}

struct Link {
    connection: quinn::Connection,
    preferred: bool,
    path: Path,
    since_ms: u64,
    _piped: Option<Piped>,
}

impl Link {
    fn open(&self) -> bool {
        self.connection.close_reason().is_none()
    }
}

#[derive(Default)]
struct Outbox {
    introduce: HashMap<PublicKey, (Vec<SocketAddr>, bool)>,
    introduced: HashMap<PublicKey, (Vec<SocketAddr>, bool)>,
}

impl Outbox {
    fn said(&self) -> Vec<Said> {
        let introduce = self
            .introduce
            .iter()
            .map(|(to, (addrs, reply))| Said::Introduce {
                to: to.as_ref().to_vec(),
                addrs: control::written(addrs),
                reply: *reply,
            });
        let introduced = self
            .introduced
            .iter()
            .map(|(from, (addrs, reply))| Said::Introduced {
                from: from.as_ref().to_vec(),
                addrs: control::written(addrs),
                reply: *reply,
            });
        introduce.chain(introduced).collect()
    }

    fn forget(&mut self, key: &PublicKey) {
        self.introduce.remove(key);
        self.introduced.remove(key);
    }
}

struct Peer {
    dialing: tokio::sync::Mutex<()>,
    links: Mutex<Vec<Link>>,
    changed: watch::Sender<()>,
    kept: AtomicBool,
    told: watch::Sender<Vec<SocketAddr>>,
    outbox: Mutex<Outbox>,
    posted: watch::Sender<()>,
    theirs: watch::Sender<Option<HashMap<String, LaneId>>>,
}

impl Default for Peer {
    fn default() -> Peer {
        Peer {
            dialing: tokio::sync::Mutex::default(),
            links: Mutex::default(),
            changed: watch::channel(()).0,
            kept: AtomicBool::new(false),
            told: watch::channel(Vec::new()).0,
            outbox: Mutex::default(),
            posted: watch::channel(()).0,
            theirs: watch::channel(None).0,
        }
    }
}

impl Peer {
    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Link>> {
        self.links.lock().expect("the links lock is never poisoned")
    }

    fn best(held: &[Link]) -> Option<&Link> {
        held.iter()
            .filter(|link| link.open())
            .max_by_key(|link| (link.path == Path::Direct, link.preferred))
    }

    fn live(&self) -> Option<quinn::Connection> {
        Peer::best(&self.held()).map(|link| link.connection.clone())
    }

    fn path(&self) -> Option<Path> {
        Peer::best(&self.held()).map(|link| link.path)
    }

    fn paths(&self) -> Vec<Path> {
        self.held()
            .iter()
            .filter(|link| link.open())
            .map(|link| link.path)
            .collect()
    }

    fn direct(&self) -> bool {
        self.path() == Some(Path::Direct)
    }

    fn adopt(&self, link: Link) {
        let mut held = self.held();
        held.retain(Link::open);
        held.push(link);
        let direct = held.iter().any(|link| link.path == Path::Direct);
        if direct {
            for relayed in held.iter().filter(|link| link.path == Path::Relayed) {
                relayed.connection.close(0u32.into(), b"direct");
            }
        }
        drop(held);
        self.changed.send_replace(());
    }

    fn forget(&self, connection: &quinn::Connection) {
        let mut held = self.held();
        held.retain(|kept| kept.connection.stable_id() != connection.stable_id());
        drop(held);
        self.changed.send_replace(());
    }

    fn unseat(&self) {
        let gone = std::mem::take(&mut *self.held());
        for link in gone {
            link.connection.close(0u32.into(), b"unseated");
        }
        self.told.send_replace(Vec::new());
        self.post(|outbox| *outbox = Outbox::default());
        self.changed.send_replace(());
    }

    fn told(&self, addrs: Vec<SocketAddr>) -> bool {
        let fresh = self.told.send_if_modified(|held| {
            let fresh = *held != addrs;
            if fresh {
                *held = addrs;
            }
            fresh
        });
        if fresh {
            self.changed.send_replace(());
        }
        fresh
    }

    fn post(&self, write: impl FnOnce(&mut Outbox)) {
        write(
            &mut self
                .outbox
                .lock()
                .expect("the outbox lock is never poisoned"),
        );
        self.posted.send_replace(());
    }

    fn said(&self) -> Vec<Said> {
        self.outbox
            .lock()
            .expect("the outbox lock is never poisoned")
            .said()
    }

    async fn arrival(&self, changed: &mut watch::Receiver<()>) -> Option<quinn::Connection> {
        loop {
            changed.changed().await.ok()?;
            if let Some(connection) = self.live() {
                return Some(connection);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempt {
    Linked,
    Unreached,
    Told,
    Refused,
}

impl Attempt {
    fn next(self, began: Instant, hears: bool) -> Next {
        match self {
            Attempt::Linked => Next::Wait,
            Attempt::Refused if hears => Next::Wait,
            Attempt::Told => Next::Again,
            Attempt::Unreached | Attempt::Refused => Next::Until(began + quic::IDLE),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Again,
    Until(Instant),
    Wait,
}

pub struct Links {
    me: PublicKey,
    members: Arc<Members>,
    quic: Quic,
    reach: Arc<dyn Reach>,
    peers: Mutex<HashMap<PublicKey, Arc<Peer>>>,
    mine: watch::Sender<Vec<SocketAddr>>,
    lanes: watch::Sender<Vec<(String, LaneId)>>,
    relearn: Arc<Notify>,
    inbound: mpsc::Sender<(PublicKey, Carried)>,
    accepted: tokio::sync::Mutex<mpsc::Receiver<(PublicKey, Carried)>>,
    received: mpsc::Sender<(PublicKey, Bytes)>,
    datagrams: tokio::sync::Mutex<mpsc::Receiver<(PublicKey, Bytes)>>,
    opened: Registered<Counter>,
    lost: watch::Sender<bool>,
}

impl Links {
    pub fn start<E: Metrics>(
        context: &E,
        identity: PrivateKey,
        members: Arc<Members>,
        udp: Udp,
        queues: Queues,
        reach: Arc<dyn Reach>,
        chain: &str,
    ) -> Result<Arc<Links>, quic::Error> {
        let quic = Quic::bind(udp, &identity, members.clone(), chain)?;
        let (inbound, accepted) = mpsc::channel(queues.inbound.get());
        let (received, datagrams) = mpsc::channel(queues.datagrams.get());
        let opened = context.register(
            "halo_streams_opened",
            "streams this node opened to a member over QUIC",
            Counter::default(),
        );
        let links = Arc::new(Links {
            me: identity.public_key(),
            members,
            quic,
            reach,
            peers: Mutex::default(),
            mine: watch::channel(Vec::new()).0,
            lanes: watch::channel(Vec::new()).0,
            relearn: Arc::new(Notify::new()),
            inbound,
            accepted: tokio::sync::Mutex::new(accepted),
            received,
            datagrams: tokio::sync::Mutex::new(datagrams),
            opened,
            lost: watch::channel(false).0,
        });
        tokio::spawn(accepting(
            Arc::downgrade(&links),
            links.quic.endpoint().clone(),
        ));
        tokio::spawn(learning(Arc::downgrade(&links)));
        Ok(links)
    }

    pub fn udp(&self) -> io::Result<SocketAddr> {
        self.quic.local()
    }

    pub fn endpoint_lost(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut lost = self.lost.subscribe();
        async move {
            let _ = lost.wait_for(|lost| *lost).await;
        }
    }

    pub fn unlink(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        for link in peer.held().iter() {
            link.connection.close(0u32.into(), b"let go");
        }
    }

    pub fn reached_at(&self) -> watch::Receiver<Vec<SocketAddr>> {
        self.mine.subscribe()
    }

    pub async fn dial_self(&self, halo: &str) -> Result<(), &'static str> {
        let Some(at) = resolved(&self.quic, halo).await else {
            return Err("unresolved");
        };
        let connection = self.quic.dial(&self.me, at).await;
        let connection = connection.map_err(|_| "undialed")?;
        connection.close(0u32.into(), b"reached itself");
        Ok(())
    }

    pub async fn key_at(&self, peer: &str) -> Result<PublicKey, Unintroduced> {
        let web = peer.starts_with("wss://") || peer.starts_with("ws://");
        if web {
            let pipe = self.reach.relay(peer).await.map_err(quic::Error::Io)?;
            let session = Session::over(pipe);
            let quic = self.quic.beside(session.clone())?;
            let introduced = quic.introduce(relay::THERE).await;
            return Ok(introduced.map_err(|error| over_relay(&session, error))?);
        }
        let Some(at) = resolved(&self.quic, peer).await else {
            return Err(Unintroduced::Unresolved);
        };
        Ok(self.quic.introduce(at).await?)
    }

    pub fn seated(self: &Arc<Self>, changed: Vec<PublicKey>) {
        let moved = !changed.is_empty();
        self.keeps(changed);
        if moved {
            self.relearn.notify_one();
        }
    }

    pub fn peered(self: &Arc<Self>, changed: Vec<PublicKey>) {
        self.keeps(changed);
    }

    pub fn unpeered(&self, gone: Vec<PublicKey>) {
        for key in gone {
            if !self.members.dialable(&key) {
                self.let_go(&key);
                continue;
            }
            if let Some(peer) = self.known(&key) {
                peer.changed.send_replace(());
            }
        }
    }

    fn keeps(self: &Arc<Self>, changed: Vec<PublicKey>) {
        for key in changed {
            if key == self.me {
                continue;
            }
            if !self.members.dialable(&key) {
                self.let_go(&key);
                continue;
            }
            let peer = self.peer(&key);
            let unkept = !peer.kept.swap(true, Ordering::AcqRel);
            if unkept {
                tokio::spawn(keeping(Arc::downgrade(self), key, peer.changed.subscribe()));
            }
            peer.changed.send_replace(());
            peer.posted.send_replace(());
        }
    }

    pub async fn linked(&self, key: &PublicKey) {
        self.reached(key, |peer| peer.live().is_some()).await;
    }

    /// Every key but this node's own that it holds an open link to now, in key order.
    pub fn connected(&self) -> Vec<Linked> {
        let mut connected: Vec<Linked> = self
            .all()
            .into_iter()
            .filter(|(key, _)| *key != self.me)
            .filter_map(|(key, peer)| {
                let held = peer.held();
                let path = Peer::best(&held)?.path;
                let since_ms = held
                    .iter()
                    .filter(|link| link.open())
                    .map(|link| link.since_ms)
                    .min()?;
                drop(held);
                Some(Linked {
                    member: self.members.seated(&key),
                    path,
                    since_ms,
                    key,
                })
            })
            .collect();
        connected.sort_by(|a, b| a.key.as_ref().cmp(b.key.as_ref()));
        connected
    }

    pub async fn direct(&self, key: &PublicKey) {
        self.reached(key, Peer::direct).await;
    }

    async fn reached(&self, key: &PublicKey, done: impl Fn(&Peer) -> bool) {
        let peer = self.peer(key);
        let mut changed = peer.changed.subscribe();
        loop {
            if done(&peer) {
                return;
            }
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    pub async fn unlinked(&self, key: &PublicKey) {
        let Some(peer) = self.known(key) else {
            return;
        };
        let mut changed = peer.changed.subscribe();
        while peer.live().is_some() {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }

    pub fn path(&self, key: &PublicKey) -> Option<Path> {
        self.known(key)?.path()
    }

    pub fn paths(&self, key: &PublicKey) -> Vec<Path> {
        self.known(key).map(|peer| peer.paths()).unwrap_or_default()
    }

    pub fn link_changes(&self, key: &PublicKey) -> watch::Receiver<()> {
        self.peer(key).changed.subscribe()
    }

    pub fn told_lanes(&self, key: &PublicKey) -> watch::Receiver<Option<HashMap<String, LaneId>>> {
        self.peer(key).theirs.subscribe()
    }

    pub async fn relayed(self: &Arc<Self>, pipe: Pipe) -> Result<PublicKey, quic::Error> {
        let session = Session::over(pipe);
        let quic = self.quic.beside(session.clone())?;
        let piped = Piped {
            _endpoint: quic.endpoint().clone(),
            session: session.clone(),
        };
        let accepted = quic.endpoint().accept();
        let ended = session.ended();
        futures::pin_mut!(accepted, ended);
        let incoming = match futures::future::select(accepted, ended).await {
            Either::Left((Some(incoming), _)) => incoming,
            Either::Left((None, ended)) => return Err(quic::Error::Relay(ended.await)),
            Either::Right((ended, _)) => return Err(quic::Error::Relay(ended)),
        };
        let connection = incoming.await?;
        let Some(peer) = quic::peer_of(&connection) else {
            connection.close(0u32.into(), b"no node key");
            return Err(quic::Error::Io(io::ErrorKind::InvalidData.into()));
        };
        self.carry(
            &peer,
            connection,
            Side::Accepted,
            Path::Relayed,
            Some(piped),
        );
        Ok(peer)
    }

    fn peer(&self, key: &PublicKey) -> Arc<Peer> {
        self.peers
            .lock()
            .expect("the peers lock is never poisoned")
            .entry(key.clone())
            .or_default()
            .clone()
    }

    fn known(&self, key: &PublicKey) -> Option<Arc<Peer>> {
        self.peers
            .lock()
            .expect("the peers lock is never poisoned")
            .get(key)
            .cloned()
    }

    fn all(&self) -> Vec<(PublicKey, Arc<Peer>)> {
        self.peers
            .lock()
            .expect("the peers lock is never poisoned")
            .iter()
            .map(|(key, peer)| (key.clone(), peer.clone()))
            .collect()
    }

    fn hears(&self) -> bool {
        self.all().iter().any(|(_, peer)| peer.live().is_some())
    }

    fn stir(&self) {
        for (key, peer) in self.all() {
            if key != self.me {
                self.introduce(&key, &peer);
            }
            peer.changed.send_replace(());
        }
    }

    async fn connection(self: &Arc<Self>, to: &PublicKey) -> Result<quinn::Connection, Error> {
        let peer = self.peer(to);
        let mut changed = peer.changed.subscribe();
        if let Some(connection) = peer.live() {
            return Ok(connection);
        }
        let dialed = async {
            let mut told = peer.told.subscribe();
            let targets = self.targets(to, &peer).await;
            match self.dial(to, &peer, targets, &mut told).await {
                Attempt::Linked => peer.live().ok_or_else(|| Error::Unreachable(to.clone())),
                Attempt::Unreached | Attempt::Told | Attempt::Refused => {
                    Err(Error::Unreachable(to.clone()))
                }
            }
        };
        let arrived = peer.arrival(&mut changed);
        futures::pin_mut!(dialed, arrived);
        match futures::future::select(dialed, arrived).await {
            Either::Left((dialed, _)) => dialed,
            Either::Right((Some(connection), _)) => Ok(connection),
            Either::Right((None, dialed)) => dialed.await,
        }
    }

    async fn targets(&self, key: &PublicKey, peer: &Peer) -> Vec<SocketAddr> {
        let mut targets = Vec::new();
        if let Some(halo) = self.members.halo(key)
            && let Some(at) = resolved(&self.quic, &halo).await
        {
            targets.push(at);
        }
        let told: Vec<SocketAddr> = peer.told.borrow().clone();
        for at in told {
            let fresh = !targets.contains(&at);
            if fresh && self.quic.reaches(&at) {
                targets.push(at);
            }
        }
        targets
    }

    async fn dial(
        self: &Arc<Self>,
        to: &PublicKey,
        peer: &Peer,
        targets: Vec<SocketAddr>,
        told: &mut watch::Receiver<Vec<SocketAddr>>,
    ) -> Attempt {
        let _dialing = peer.dialing.lock().await;
        if peer.direct() {
            return Attempt::Linked;
        }
        let mut attempts: FuturesUnordered<_> = targets
            .into_iter()
            .map(|at| {
                async move {
                    let connection = self.quic.dial(to, at).await?;
                    tracing::debug!(target: "ducktape::halo", peer = %to, "halo dialed a member directly");
                    self.carry(to, connection, Side::Dialed, Path::Direct, None);
                    Ok(())
                }
                .boxed()
            })
            .collect();
        let https = self.members.https(to).filter(|_| peer.live().is_none());
        if let Some(https) = https {
            attempts.push(async move { self.relay(to, &https).await }.boxed());
        }
        if attempts.is_empty() {
            return Attempt::Refused;
        }
        let mut unreached = false;
        loop {
            let heard = told.changed();
            futures::pin_mut!(heard);
            match futures::future::select(attempts.next(), heard).await {
                Either::Left((None, _)) => break,
                Either::Left((Some(Ok(())), _)) => return Attempt::Linked,
                Either::Left((Some(Err(error)), _)) => {
                    tracing::debug!(target: "ducktape::halo", peer = %to, %error, reason = "undialed", "one of halo's dials to a member failed");
                    unreached |= error.unreached();
                }
                Either::Right(_) => return Attempt::Told,
            }
        }
        match unreached {
            true => Attempt::Unreached,
            false => Attempt::Refused,
        }
    }

    async fn relay(self: &Arc<Self>, key: &PublicKey, https: &str) -> Result<(), quic::Error> {
        let pipe = self.reach.relay(https).await?;
        let session = Session::over(pipe);
        let quic = self.quic.beside(session.clone())?;
        let dialed = quic.dial(key, relay::THERE).await;
        let connection = dialed.map_err(|error| over_relay(&session, error))?;
        let piped = Piped {
            _endpoint: quic.endpoint().clone(),
            session,
        };
        self.carry(key, connection, Side::Dialed, Path::Relayed, Some(piped));
        Ok(())
    }

    fn introduce(&self, key: &PublicKey, peer: &Peer) {
        let seated = self.members.seated(key);
        if !seated {
            return;
        }
        let unlinked = peer.live().is_none() && self.members.https(key).is_none();
        let mine = self.mine.borrow().clone();
        if !unlinked || mine.is_empty() {
            return;
        }
        let introduction = (mine, true);
        for (carrier, carrying) in self.all() {
            let unfit =
                carrier == *key || carrying.live().is_none() || !self.members.seated(&carrier);
            if unfit {
                continue;
            }
            let held = carrying
                .outbox
                .lock()
                .expect("the outbox lock is never poisoned")
                .introduce
                .get(key)
                == Some(&introduction);
            if held {
                continue;
            }
            carrying.post(|outbox| {
                outbox.introduce.insert(key.clone(), introduction.clone());
            });
        }
    }

    fn heard(&self, from: &PublicKey, said: Said) {
        match said {
            Said::Mine { addrs } => {
                let seated = self.members.seated(from);
                if seated {
                    self.peer(from).told(control::read_addrs(&addrs));
                }
            }
            Said::Introduce { to, addrs, reply } => {
                let Ok(to) = PublicKey::decode(to.as_slice()) else {
                    return;
                };
                let seated = to != self.me && self.members.seated(from) && self.members.seated(&to);
                if seated {
                    self.peer(&to).post(|outbox| {
                        outbox
                            .introduced
                            .insert(from.clone(), (control::read_addrs(&addrs), reply));
                    });
                }
            }
            Said::Introduced {
                from: who,
                addrs,
                reply,
            } => {
                let Ok(who) = PublicKey::decode(who.as_slice()) else {
                    return;
                };
                let known =
                    who != self.me && self.members.seated(from) && self.members.seated(&who);
                if !known {
                    return;
                }
                let introduced = self.peer(&who);
                introduced.told(control::read_addrs(&addrs));
                let mine = self.mine.borrow().clone();
                if reply && !mine.is_empty() && !introduced.direct() {
                    self.peer(from).post(|outbox| {
                        let held = outbox.introduce.entry(who).or_insert((mine.clone(), false));
                        if held.0 != mine {
                            *held = (mine, false);
                        }
                    });
                }
            }
            Said::Lanes { lanes } => {
                if let Some(peer) = self.known(from) {
                    peer.theirs.send_replace(Some(lanes.into_iter().collect()));
                }
            }
        }
    }

    async fn learn(&self) {
        let Ok(udp) = self.quic.local() else {
            return;
        };
        for https in self.members.https_asked(&self.me) {
            match self.reach.seen(&https, udp).await {
                Ok(ip) => {
                    let at = SocketAddr::new(ip, udp.port());
                    let moved = self.mine.send_if_modified(|mine| {
                        let moved = *mine != [at];
                        if moved {
                            *mine = vec![at];
                        }
                        moved
                    });
                    if moved {
                        tracing::info!(target: "ducktape::halo", event = "halo_learned", "halo learned the address it is reached at directly");
                        self.stir();
                    }
                    return;
                }
                Err(error) => {
                    tracing::debug!(target: "ducktape::halo", %https, %error, reason = "unseen", "halo could not learn its address from a member's https address");
                }
            }
        }
    }

    fn carry(
        self: &Arc<Self>,
        key: &PublicKey,
        connection: quinn::Connection,
        side: Side,
        path: Path,
        piped: Option<Piped>,
    ) {
        let session = piped.as_ref().map(|piped| piped.session.clone());
        let link = Link {
            connection: connection.clone(),
            preferred: preferred(&self.me, key, side),
            path,
            since_ms: unix_ms(),
            _piped: piped,
        };
        let mut peers = self.peers.lock().expect("the peers lock is never poisoned");
        let undialed = side == Side::Dialed && !self.members.dialable(key);
        if undialed {
            drop(peers);
            connection.close(0u32.into(), b"unseated");
            return;
        }
        peers.entry(key.clone()).or_default().adopt(link);
        drop(peers);
        tokio::spawn(carried(
            Arc::downgrade(self),
            key.clone(),
            connection.clone(),
            session,
        ));
        tokio::spawn(telling(Arc::downgrade(self), key.clone(), connection));
        let unlearned = self.mine.borrow().is_empty();
        if path == Path::Relayed && unlearned {
            self.relearn.notify_one();
        }
        self.stir();
    }

    fn release(&self, key: &PublicKey, connection: Option<&quinn::Connection>) {
        let mut peers = self.peers.lock().expect("the peers lock is never poisoned");
        let Some(peer) = peers.get(key) else {
            return;
        };
        if let Some(connection) = connection {
            peer.forget(connection);
        }
        let gone = !self.members.dialable(key) && peer.live().is_none();
        if gone {
            peers.remove(key);
        }
    }

    fn let_go(&self, key: &PublicKey) {
        if let Some(peer) = self.known(key) {
            peer.unseat();
        }
        for (_, carrying) in self.all() {
            carrying.post(|outbox| outbox.forget(key));
        }
        self.release(key, None);
    }

    fn lost(&self, key: &PublicKey, connection: &quinn::Connection) {
        self.release(key, Some(connection));
        if !self.hears() {
            self.relearn.notify_one();
            self.stir();
        }
    }

    async fn keep(
        self: &Arc<Self>,
        key: &PublicKey,
        tries: &mut u32,
        changed: &mut watch::Receiver<()>,
    ) -> Next {
        changed.borrow_and_update();
        let Some(peer) = self.known(key) else {
            return Next::Wait;
        };
        let dialable = self.members.dialable(key);
        if !dialable {
            self.let_go(key);
            return Next::Wait;
        }
        let halo = self.members.halo(key);
        if peer.direct() {
            *tries = 0;
            return Next::Wait;
        }
        self.introduce(key, &peer);
        let mut told = peer.told.subscribe();
        let targets = self.targets(key, &peer).await;
        let unaddressed = targets.is_empty() && self.members.https(key).is_none();
        if unaddressed {
            return Next::Wait;
        }
        let dials_first = preferred(&self.me, key, Side::Dialed);
        let yields = !dials_first && *tries == 0 && peer.live().is_none();
        if yields {
            *tries = 1;
            return Next::Until(Instant::now() + YIELD);
        }
        let began = Instant::now();
        let attempt = self.dial(key, &peer, targets, &mut told).await;
        match attempt {
            Attempt::Linked => *tries = 0,
            Attempt::Told => {}
            Attempt::Unreached => {
                *tries += 1;
                let worth_a_line = *tries == 2 || tries.is_multiple_of(10);
                if worth_a_line {
                    tracing::debug!(target: "ducktape::halo", peer = %key, at = ?halo, attempts = *tries, reason = "undialed", "halo did not reach a member; it dials again once QUIC's idle timeout has passed since this dial began");
                }
            }
            Attempt::Refused => {
                tracing::debug!(target: "ducktape::halo", peer = %key, at = ?halo, reason = "refused", "the member refused halo's dials; it dials again when the member or its address moves, or once QUIC's idle timeout has passed while halo holds no link to hear that");
            }
        }
        attempt.next(began, self.hears())
    }
}

impl Drop for Links {
    fn drop(&mut self) {
        self.quic.endpoint().close(0u32.into(), b"halo stopped");
    }
}

fn over_relay(session: &Session, error: quic::Error) -> quic::Error {
    session.end().map_or(error, quic::Error::Relay)
}

async fn resolved(quic: &Quic, halo: &str) -> Option<SocketAddr> {
    let mut found = tokio::net::lookup_host(halo).await.ok()?;
    found.find(|at| quic.reaches(at))
}

async fn keeping(links: Weak<Links>, key: PublicKey, mut changed: watch::Receiver<()>) {
    let mut tries = 0;
    loop {
        let Some(strong) = links.upgrade() else {
            return;
        };
        let next = strong.keep(&key, &mut tries, &mut changed).await;
        drop(strong);
        let woken = match next {
            Next::Again => true,
            Next::Wait => changed.changed().await.is_ok(),
            Next::Until(due) => {
                let woken = changed.changed();
                let paused = tokio::time::sleep_until(due);
                futures::pin_mut!(woken, paused);
                match futures::future::select(woken, paused).await {
                    Either::Left((woken, _)) => woken.is_ok(),
                    Either::Right(((), _)) => true,
                }
            }
        };
        if !woken {
            return;
        }
    }
}

async fn learning(links: Weak<Links>) {
    loop {
        let Some(strong) = links.upgrade() else {
            return;
        };
        let relearn = strong.relearn.clone();
        drop(strong);
        relearn.notified().await;
        let Some(strong) = links.upgrade() else {
            return;
        };
        strong.learn().await;
    }
}

async fn accepting(links: Weak<Links>, endpoint: quinn::Endpoint) {
    while let Some(incoming) = endpoint.accept().await {
        let links = links.clone();
        tokio::spawn(async move {
            let Ok(connection) = incoming.await else {
                return;
            };
            let Some(links) = links.upgrade() else {
                return;
            };
            let Some(peer) = quic::peer_of(&connection) else {
                connection.close(0u32.into(), b"no node key");
                return;
            };
            if peer == links.me {
                connection.close(0u32.into(), b"reached itself");
                return;
            }
            links.carry(&peer, connection, Side::Accepted, Path::Direct, None);
        });
    }
    if let Some(links) = links.upgrade() {
        links.lost.send_replace(true);
    }
}

async fn carried(
    links: Weak<Links>,
    peer: PublicKey,
    connection: quinn::Connection,
    session: Option<Arc<Session>>,
) {
    let streams = async {
        while let Ok((send, recv)) = connection.accept_bi().await {
            let Some(links) = links.upgrade() else {
                return;
            };
            let _ = links
                .inbound
                .send((peer.clone(), Carried { send, recv }))
                .await;
        }
    };
    let datagrams = async {
        while let Ok(datagram) = connection.read_datagram().await {
            let Some(links) = links.upgrade() else {
                return;
            };
            let _ = links.received.try_send((peer.clone(), datagram));
        }
    };
    let said = async {
        while let Ok(recv) = connection.accept_uni().await {
            tokio::spawn(hearing(links.clone(), peer.clone(), recv));
        }
    };
    let piped = async {
        match &session {
            Some(session) => {
                session.ended().await;
            }
            None => std::future::pending::<()>().await,
        }
        connection.close(0u32.into(), b"relay ended");
    };
    futures::pin_mut!(streams, datagrams, said, piped);
    let ended = futures::future::select(streams, datagrams);
    let ended = futures::future::select(ended, said);
    futures::future::select(ended, piped).await;
    if let Some(links) = links.upgrade() {
        let why = connection.close_reason();
        let relay = session.as_deref().and_then(Session::end);
        tracing::info!(target: "ducktape::halo", %peer, reason = ?why, ?relay, "halo lost a link to a member");
        links.lost(&peer, &connection);
    }
}

async fn hearing(links: Weak<Links>, from: PublicKey, mut recv: quinn::RecvStream) {
    let Ok(version) = recv.read_u8().await else {
        return;
    };
    if version != control::VERSION {
        return;
    }
    while let Ok(Some(said)) = control::read(&mut recv).await {
        let Some(links) = links.upgrade() else {
            return;
        };
        links.heard(&from, said);
    }
}

fn tells_mine(seated: bool, current: &[SocketAddr], said: &[SocketAddr]) -> bool {
    seated && !current.is_empty() && current != said
}

async fn telling(links: Weak<Links>, key: PublicKey, connection: quinn::Connection) {
    let Some(strong) = links.upgrade() else {
        return;
    };
    let mut mine = strong.mine.subscribe();
    let mut ours = strong.lanes.subscribe();
    let Some(peer) = strong.known(&key) else {
        return;
    };
    let members = strong.members.clone();
    drop(strong);
    let mut posted = peer.posted.subscribe();
    let Ok(mut send) = connection.open_uni().await else {
        return;
    };
    if send.write_all(&[control::VERSION]).await.is_err() {
        return;
    }
    let mut said_mine: Vec<SocketAddr> = Vec::new();
    let mut said_lanes: Vec<(String, LaneId)> = Vec::new();
    let mut said: Vec<Said> = Vec::new();
    loop {
        let lanes = ours.borrow_and_update().clone();
        let tells_lanes = !lanes.is_empty() && lanes != said_lanes;
        if tells_lanes {
            let said = Said::Lanes {
                lanes: lanes.clone(),
            };
            if control::write(&mut send, &said).await.is_err() {
                return;
            }
            said_lanes = lanes;
        }
        let current = mine.borrow_and_update().clone();
        let tells = tells_mine(members.seated(&key), &current, &said_mine);
        if tells {
            let said = Said::Mine {
                addrs: control::written(&current),
            };
            if control::write(&mut send, &said).await.is_err() {
                return;
            }
            said_mine = current;
        }
        posted.borrow_and_update();
        let held = peer.said();
        for fresh in held.iter().filter(|held| !said.contains(held)) {
            if control::write(&mut send, fresh).await.is_err() {
                return;
            }
        }
        said = held;
        let woken = futures::future::select_all([
            mine.changed().boxed(),
            posted.changed().boxed(),
            ours.changed().boxed(),
        ]);
        let closed = connection.closed();
        futures::pin_mut!(closed);
        match futures::future::select(woken, closed).await {
            Either::Left(((Ok(()), _, _), _)) => {}
            Either::Left(_) | Either::Right(_) => return,
        }
    }
}

impl Transport for Arc<Links> {
    type Stream = Carried;

    async fn connect(&self, to: &PublicKey) -> Result<Carried, Error> {
        let connection = self.connection(to).await?;
        let (send, recv) = connection
            .open_bi()
            .await
            .map_err(|_| Error::Unreachable(to.clone()))?;
        self.opened.inc();
        Ok(Carried { send, recv })
    }

    async fn accept(&self) -> Option<(PublicKey, Carried)> {
        self.accepted.lock().await.recv().await
    }

    async fn send_datagram(&self, to: &PublicKey, frame: Bytes) -> Result<(), Error> {
        let connection = self.connection(to).await?;
        let most = connection.max_datagram_size().unwrap_or(0);
        let fits = frame.len() <= most;
        if !fits {
            return Err(Error::Oversized(frame.len()));
        }
        connection
            .send_datagram(frame)
            .map_err(|_| Error::NoDatagrams(to.clone()))
    }

    async fn recv_datagram(&self) -> Option<(PublicKey, Bytes)> {
        self.datagrams.lock().await.recv().await
    }

    fn served(&self, lanes: Vec<(String, LaneId)>) {
        self.lanes.send_replace(lanes);
    }

    fn holds_link(&self, to: &PublicKey) -> bool {
        self.known(to).is_some_and(|peer| peer.live().is_some())
    }

    async fn lane_of(&self, to: &PublicKey, name: &str) -> Result<LaneId, Error> {
        let connection = self.connection(to).await?;
        let mut theirs = self.peer(to).theirs.subscribe();
        let closed = connection.closed();
        futures::pin_mut!(closed);
        loop {
            let told = theirs
                .borrow_and_update()
                .as_ref()
                .map(|lanes| lanes.get(name).copied());
            match told {
                Some(Some(id)) => return Ok(id),
                Some(None) => return Err(Error::NoLane(name.to_owned())),
                None => {}
            }
            let heard = theirs.changed();
            futures::pin_mut!(heard);
            match futures::future::select(heard, closed.as_mut()).await {
                Either::Left((Ok(()), _)) => {}
                Either::Left((Err(_), _)) | Either::Right(_) => {
                    return Err(Error::Unreachable(to.clone()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};

    use super::*;
    use crate::members::Seat;

    fn seat(key: PublicKey, port: u16) -> Seat {
        Seat {
            key,
            halo: Some(format!("localhost:{port}")),
            https: None,
            validator: true,
        }
    }

    fn started(context: &runtime::Context, seed: u64, seats: Vec<Seat>) -> Arc<Links> {
        let members = Arc::new(Members::default());
        members.seat(seats);
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        Links::start(
            context,
            PrivateKey::from_seed(seed),
            members,
            udp.into(),
            Queues::default(),
            crate::reach::Https::shared(),
            "test",
        )
        .unwrap()
    }

    #[test]
    fn an_endpoint_that_stops_taking_links_is_told_lost() {
        runtime::Runner::default().start(|context| async move {
            let links = started(&context, 1, vec![]);
            let lost = links.endpoint_lost();
            links.quic.endpoint().close(0u32.into(), b"gone");
            lost.await;
        });
    }

    #[test]
    fn a_failed_dial_waits_only_for_a_change_the_halo_can_hear() {
        runtime::Runner::default().start(|_| async move {
            let began = Instant::now();
            let paced = Next::Until(began + quic::IDLE);
            for hears in [true, false] {
                assert_eq!(Attempt::Unreached.next(began, hears), paced);
                assert_eq!(Attempt::Linked.next(began, hears), Next::Wait);
                assert_eq!(Attempt::Told.next(began, hears), Next::Again);
            }
            assert_eq!(Attempt::Refused.next(began, true), Next::Wait);
            assert_eq!(Attempt::Refused.next(began, false), paced);
        });
    }

    #[test]
    fn an_introduction_that_fails_says_why() {
        runtime::Runner::default().start(|context| async move {
            let links = started(&context, 1, vec![]);
            let elsewhere = quic::open_server(&PrivateKey::from_seed(2), b"elsewhere").unwrap();
            let serving =
                quinn::Endpoint::server(elsewhere, "127.0.0.1:0".parse().unwrap()).unwrap();
            let at = serving.local_addr().unwrap();
            let accepting = serving.clone();
            tokio::spawn(async move {
                while let Some(incoming) = accepting.accept().await {
                    let _ = incoming.await;
                }
            });
            let refused = links.key_at(&at.to_string()).await.unwrap_err();
            assert!(matches!(refused, Unintroduced::Undialed(_)), "{refused}");
            let said = refused.to_string();
            assert!(said.starts_with("undialed: quic: "), "{said}");
        });
    }

    #[test]
    fn a_peer_keeps_the_lane_ids_told_before_it_peered_the_teller_and_a_stranger_tells_none() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let stranger = PrivateKey::from_seed(3).public_key();
            let here = started(&context, 1, vec![seat(near.clone(), 1)]);
            let there = started(&context, 2, vec![seat(far.clone(), 1)]);
            let here_at = here.udp().unwrap().port();
            let there_at = there.udp().unwrap().port();
            here.peered(here.members.peer(1, [seat(far.clone(), there_at)]));
            there.served(vec![("ducktape/crosspond".into(), 7)]);
            let asked = here.lane_of(&far, "ducktape/crosspond");
            let peering = async {
                there.linked(&near).await;
                there.heard(
                    &near,
                    Said::Lanes {
                        lanes: vec![("ducktape/crosspond".into(), 5)],
                    },
                );
                there.peered(there.members.peer(1, [seat(near.clone(), here_at)]));
            };
            let (asked, ()) = futures::join!(asked, peering);
            assert_eq!(asked.unwrap(), 7);
            assert_eq!(there.lane_of(&near, "ducktape/crosspond").await.unwrap(), 5);
            let unserved = here.lane_of(&far, "ducktape/blobs").await;
            assert!(matches!(unserved, Err(Error::NoLane(_))));
            here.heard(
                &stranger,
                Said::Lanes {
                    lanes: vec![("ducktape/crosspond".into(), 9)],
                },
            );
            assert!(!here.peers.lock().unwrap().contains_key(&stranger));
        });
    }

    #[test]
    fn a_word_from_or_about_a_key_that_is_not_seated_moves_nothing() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let stranger = PrivateKey::from_seed(3).public_key();
            let links = started(&context, 1, vec![seat(me, 1), seat(member.clone(), 1)]);
            let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
            let addrs = control::written(&at);
            links.heard(
                &stranger,
                Said::Mine {
                    addrs: addrs.clone(),
                },
            );
            links.heard(
                &stranger,
                Said::Introduce {
                    to: member.as_ref().to_vec(),
                    addrs: addrs.clone(),
                    reply: true,
                },
            );
            links.heard(
                &stranger,
                Said::Introduced {
                    from: member.as_ref().to_vec(),
                    addrs: addrs.clone(),
                    reply: true,
                },
            );
            links.heard(
                &member,
                Said::Introduce {
                    to: stranger.as_ref().to_vec(),
                    addrs: addrs.clone(),
                    reply: true,
                },
            );
            links.heard(
                &member,
                Said::Introduced {
                    from: stranger.as_ref().to_vec(),
                    addrs,
                    reply: true,
                },
            );
            let peers = links.peers.lock().unwrap();
            assert!(
                !peers.contains_key(&stranger),
                "nothing is held for a key that is not seated"
            );
            let moved = peers
                .get(&member)
                .is_some_and(|peer| !peer.told.borrow().is_empty() || !peer.said().is_empty());
            assert!(!moved, "a stranger's word moved nothing of a member's");
        });
    }

    #[test]
    fn connected_names_each_linked_key_with_its_path_and_since_until_its_link_ends() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(&context.child("node"), 1, vec![seat(me.clone(), 1)]);
            assert!(node.connected().is_empty(), "nothing is linked yet");
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let before = unix_ms();
            let stream = stranger.connect(&me).await.unwrap();
            node.linked(&stranger_key).await;
            let connected = node.connected();
            assert_eq!(connected.len(), 1, "{connected:?}");
            let linked = &connected[0];
            assert_eq!(linked.key, stranger_key);
            assert!(!linked.member, "a stranger is no seated member");
            assert_eq!(linked.path, Path::Direct);
            assert!(
                linked.since_ms >= before && linked.since_ms <= unix_ms(),
                "{linked:?} since {before}"
            );
            drop(stream);
            drop(stranger);
            node.unlinked(&stranger_key).await;
            assert!(node.connected().is_empty(), "an ended link is not listed");
        });
    }

    #[test]
    fn a_stranger_carries_no_introduction_and_is_forgotten_once_its_last_link_ends() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let stranger_key = PrivateKey::from_seed(3).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![seat(me.clone(), 1), seat(member.clone(), 1)],
            );
            let port = node.udp().unwrap().port();
            let stranger = started(&context.child("stranger"), 3, vec![seat(me.clone(), port)]);
            let stream = stranger.connect(&me).await.unwrap();
            node.linked(&stranger_key).await;
            node.mine
                .send_replace(vec!["203.0.113.7:9100".parse().unwrap()]);
            node.introduce(&member, &node.peer(&member));
            let peer = node.known(&stranger_key).unwrap();
            let mut changed = peer.changed.subscribe();
            assert!(
                peer.said().is_empty(),
                "no introduction rides a stranger's link"
            );
            drop(stream);
            drop(stranger);
            node.unlinked(&stranger_key).await;
            while node.known(&stranger_key).is_some() {
                changed.changed().await.unwrap();
            }
            let kept = node.peers.lock().unwrap().contains_key(&stranger_key);
            assert!(!kept, "the stranger is forgotten with its last link");
        });
    }

    #[test]
    fn a_peers_link_that_drops_is_dialed_again() {
        runtime::Runner::default().start(|context| async move {
            let near = PrivateKey::from_seed(1).public_key();
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![seat(near.clone(), 1)]);
            let there = started(&context.child("there"), 2, vec![seat(far.clone(), 1)]);
            let there_at = there.udp().unwrap().port();
            let holder = here.members.holder();
            here.peered(here.members.peer(holder, [seat(far.clone(), there_at)]));
            here.linked(&far).await;
            let first = here.known(&far).unwrap().live().unwrap().stable_id();
            there.linked(&near).await;
            there.unlink(&near);
            here.reached(&far, |peer| {
                peer.live().is_some_and(|link| link.stable_id() != first)
            })
            .await;
            let mut changed = here.known(&far).unwrap().changed.subscribe();
            here.unpeered(here.members.let_go(holder));
            while here.known(&far).is_some() {
                if changed.changed().await.is_err() {
                    break;
                }
            }
            assert!(here.known(&far).is_none() && !here.members.dialable(&far));
        });
    }

    #[test]
    fn of_two_connections_between_a_pair_both_ends_prefer_the_one_the_lower_key_dialed() {
        let one = PrivateKey::from_seed(1).public_key();
        let two = PrivateKey::from_seed(2).public_key();
        let (low, high) = if one < two { (one, two) } else { (two, one) };
        assert!(preferred(&low, &high, Side::Dialed));
        assert!(preferred(&high, &low, Side::Accepted));
        assert!(!preferred(&high, &low, Side::Dialed));
        assert!(!preferred(&low, &high, Side::Accepted));
    }

    #[test]
    fn an_introduction_is_said_while_held_and_not_once_its_member_is_forgotten() {
        let to = PrivateKey::from_seed(3).public_key();
        let mine: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let mut outbox = Outbox::default();
        outbox.introduce.insert(to.clone(), (mine.clone(), true));
        assert_eq!(outbox.said().len(), 1);
        assert_eq!(outbox.said(), outbox.said());
        outbox.forget(&to);
        assert!(outbox.said().is_empty());
    }

    #[test]
    fn a_members_newest_addresses_replace_what_it_told_before() {
        let peer = Peer::default();
        let first: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        let second: Vec<SocketAddr> = vec!["198.51.100.2:9100".parse().unwrap()];
        assert!(peer.told(first));
        assert!(peer.told(second.clone()));
        assert_eq!(*peer.told.borrow(), second);
    }

    #[test]
    fn a_node_tells_its_reached_address_to_seated_members_alone() {
        let at: Vec<SocketAddr> = vec!["203.0.113.7:9100".parse().unwrap()];
        assert!(tells_mine(true, &at, &[]));
        assert!(!tells_mine(false, &at, &[]), "a stranger is told nothing");
        assert!(!tells_mine(true, &at, &at), "an address is told once");
        assert!(!tells_mine(true, &[], &[]), "no address, nothing told");
    }

    #[test]
    fn a_key_that_is_not_seated_is_introduced_to_no_one() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let stranger = PrivateKey::from_seed(3).public_key();
            let far = PrivateKey::from_seed(4).public_key();
            let node = started(
                &context.child("node"),
                1,
                vec![
                    seat(me.clone(), 1),
                    seat(member.clone(), 1),
                    seat(far.clone(), 1),
                ],
            );
            let port = node.udp().unwrap().port();
            let linking = started(
                &context.child("member"),
                2,
                vec![seat(me.clone(), port), seat(member.clone(), 1)],
            );
            let _stream = linking.connect(&me).await.unwrap();
            node.linked(&member).await;
            node.mine
                .send_replace(vec!["203.0.113.7:9100".parse().unwrap()]);
            node.introduce(&stranger, &node.peer(&stranger));
            assert!(
                node.peer(&member).said().is_empty(),
                "no member is asked to introduce a key that is not seated"
            );
            node.introduce(&far, &node.peer(&far));
            assert!(
                !node.peer(&member).said().is_empty(),
                "a seated member unlinked is introduced over the same carrier"
            );
        });
    }

    #[test]
    fn a_member_unseated_with_nothing_linked_is_forgotten() {
        runtime::Runner::default().start(|context| async move {
            let me = PrivateKey::from_seed(1).public_key();
            let member = PrivateKey::from_seed(2).public_key();
            let node = started(
                &context,
                1,
                vec![seat(me.clone(), 1), seat(member.clone(), 1)],
            );
            let peer = node.peer(&member);
            node.members.seat([seat(me, 1)]);
            let mut changed = peer.changed.subscribe();
            let mut tries = 0;
            node.keep(&member, &mut tries, &mut changed).await;
            let kept = node.peers.lock().unwrap().contains_key(&member);
            assert!(!kept, "the unseated member is forgotten");
        });
    }

    #[test]
    fn a_member_unseated_is_unlinked_and_its_waiters_woken_before_the_move_returns() {
        runtime::Runner::default().start(|context| async move {
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![]);
            let there = started(&context.child("there"), 2, vec![]);
            let there_at = there.udp().unwrap().port();
            here.seated(here.members.seat([seat(far.clone(), there_at)]));
            here.linked(&far).await;
            let mut unlinked = Box::pin(here.unlinked(&far));
            assert!(
                futures::FutureExt::now_or_never(unlinked.as_mut()).is_none(),
                "a linked member is waited on"
            );
            here.seated(here.members.seat(Vec::new()));
            assert!(
                here.path(&far).is_none() && here.known(&far).is_none(),
                "the unseated member's links are gone once the move returns"
            );
            unlinked.await;
        });
    }

    #[test]
    fn a_link_dialed_to_a_key_unseated_while_it_was_dialed_is_closed_as_it_arrives() {
        runtime::Runner::default().start(|context| async move {
            let far = PrivateKey::from_seed(2).public_key();
            let here = started(&context.child("here"), 1, vec![]);
            let there = started(&context.child("there"), 2, vec![]);
            let there_at = there.udp().unwrap();
            here.members.seat([seat(far.clone(), there_at.port())]);
            let connection = here.quic.dial(&far, there_at).await.unwrap();
            here.members.seat(Vec::new());
            here.carry(&far, connection.clone(), Side::Dialed, Path::Direct, None);
            assert!(here.path(&far).is_none(), "the late link is not kept");
            assert!(
                connection.close_reason().is_some(),
                "the late link is closed"
            );
        });
    }

    fn piped(recv: crate::relay::Inbound) -> Arc<Session> {
        use futures::SinkExt as _;

        let drained = futures::sink::drain::<bytes::Bytes>();
        let send = drained.sink_map_err(|never| -> io::Error { match never {} });
        Session::over(Pipe {
            send: Box::pin(send),
            recv,
        })
    }

    #[tokio::test]
    async fn a_relayed_dial_that_fails_once_its_pipe_ended_says_how_the_pipe_ended() {
        let closed = relay::Ended::Closed {
            code: Some(1006),
            reason: String::new(),
        };
        let ended = piped(Box::pin(futures::stream::iter([Err(closed.clone())])));
        ended.ended().await;
        let failed = over_relay(&ended, quic::Error::Unkeyed);
        assert!(matches!(failed, quic::Error::Relay(end) if end == closed));
        let live = piped(Box::pin(futures::stream::pending()));
        let failed = over_relay(&live, quic::Error::Unkeyed);
        assert!(matches!(failed, quic::Error::Unkeyed));
    }
}
