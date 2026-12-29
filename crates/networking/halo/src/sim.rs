//! An in-memory medium for tests. A key that joins a `SimNet` by itself reaches every other one there. Two
//! halos on it are linked while both are there and one keeps the other, so what ends a link is what the
//! test does: it seats a halo without the other, or drops one.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::task::{Context, Poll};

use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use connections::{Connections, Held};
use tokio::io::{AsyncRead, AsyncWrite, DuplexStream, ReadBuf};
use tokio::sync::{mpsc, watch};

use crate::links::id_told;
use crate::transport::{Ends, Error, Medium, Transport};
use crate::{Halo, Lane, LaneId, Members, Pacer, Plane, tells};

const WINDOW: usize = 64 << 10;
const DATAGRAM_QUEUE: usize = 1024;

/// Holds a link for as long as it stands; whoever watches it hears it end as this drops.
type Standing = watch::Sender<()>;

#[derive(Default)]
pub struct SimNet {
    there: Mutex<There>,
}

#[derive(Default)]
struct There {
    joined: HashMap<PublicKey, Joined>,
    links: HashMap<(PublicKey, PublicKey), Standing>,
    joins: u64,
}

struct Joined {
    join: u64,
    streams: mpsc::UnboundedSender<(PublicKey, SimStream)>,
    datagrams: mpsc::Sender<(PublicKey, Bytes)>,
    connections: Arc<Connections>,
    /// None for a key that joined by itself.
    halo: Option<Keeping>,
}

/// Whom a halo keeps, the lanes it tells, and what it hears of each key.
struct Keeping {
    members: Arc<Members>,
    lanes: Vec<(String, LaneId)>,
    heard: HashMap<PublicKey, Heard>,
}

struct Heard {
    changed: watch::Sender<()>,
    lanes: watch::Sender<Option<HashMap<String, LaneId>>>,
}

impl Default for Heard {
    fn default() -> Heard {
        Heard {
            changed: watch::channel(()).0,
            lanes: watch::channel(None).0,
        }
    }
}

fn pair(one: &PublicKey, other: &PublicKey) -> (PublicKey, PublicKey) {
    match one < other {
        true => (one.clone(), other.clone()),
        false => (other.clone(), one.clone()),
    }
}

impl There {
    fn keys(&self) -> Vec<PublicKey> {
        self.joined.keys().cloned().collect()
    }

    fn halo(&self, key: &PublicKey) -> Option<&Keeping> {
        self.joined.get(key)?.halo.as_ref()
    }

    fn keeps(&self, one: &PublicKey, other: &PublicKey) -> bool {
        self.halo(one).is_some_and(|halo| halo.members.kept(other))
    }

    fn heard(&mut self, at: &PublicKey, of: &PublicKey) -> Option<&mut Heard> {
        let halo = self.joined.get_mut(at)?.halo.as_mut()?;
        Some(halo.heard.entry(of.clone()).or_default())
    }

    fn stands(&self, one: &PublicKey, other: &PublicKey) -> bool {
        self.links.contains_key(&pair(one, other))
    }

    /// Links two halos where one keeps the other and no link stands, and tells each the other's lanes.
    fn link(&mut self, one: &PublicKey, other: &PublicKey) {
        let both = one != other && self.halo(one).is_some() && self.halo(other).is_some();
        let kept = self.keeps(one, other) || self.keeps(other, one);
        let due = both && kept && !self.stands(one, other);
        if !due {
            return;
        }
        self.links.insert(pair(one, other), watch::channel(()).0);
        self.tell(one, other);
        self.tell(other, one);
        self.changed(one, other);
        self.changed(other, one);
    }

    fn unlink(&mut self, one: &PublicKey, other: &PublicKey) {
        let stood = self.links.remove(&pair(one, other)).is_some();
        if stood {
            self.changed(one, other);
            self.changed(other, one);
        }
    }

    fn tell(&mut self, from: &PublicKey, to: &PublicKey) {
        let told = self
            .halo(from)
            .map(|halo| halo.lanes.iter().cloned().collect());
        if let Some(heard) = self.heard(to, from) {
            heard.lanes.send_replace(told);
        }
    }

    fn changed(&mut self, at: &PublicKey, of: &PublicKey) {
        if let Some(heard) = self.heard(at, of) {
            heard.changed.send_replace(());
        }
    }

    fn leaves(&mut self, key: &PublicKey) {
        for other in self.keys() {
            self.unlink(key, &other);
        }
        self.joined.remove(key);
    }

    /// Where `to` takes what `from` sends it, with the link it goes over between two halos.
    fn way(
        &self,
        from: &PublicKey,
        to: &PublicKey,
    ) -> Option<(&Joined, Option<watch::Receiver<()>>)> {
        let joined = self.joined.get(to)?;
        let between_halos = joined.halo.is_some() && self.halo(from).is_some();
        if !between_halos {
            return Some((joined, None));
        }
        let link = self.links.get(&pair(from, to))?;
        Some((joined, Some(link.subscribe())))
    }
}

impl SimNet {
    pub fn new() -> Arc<SimNet> {
        Arc::new(SimNet::default())
    }

    fn there(&self) -> MutexGuard<'_, There> {
        self.there.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn join(self: &Arc<SimNet>, me: PublicKey) -> SimLink {
        self.joined(me, None)
    }

    /// A halo of `me` that serves `lanes` and is linked with whoever here it keeps or is kept by.
    pub fn halo(self: &Arc<SimNet>, me: PublicKey, lanes: Vec<Lane>) -> Halo<SimLink> {
        let members = Arc::new(Members::default());
        let keeping = Keeping {
            members: members.clone(),
            lanes: tells(&lanes),
            heard: HashMap::new(),
        };
        let link = Arc::new(self.joined(me.clone(), Some(keeping)));
        let plane = Plane::holding(link.clone(), members.clone(), Pacer::unlimited());
        plane.lanes(lanes);
        plane.take_held();
        Halo::over(link, members, plane, me)
    }

    fn joined(self: &Arc<SimNet>, me: PublicKey, halo: Option<Keeping>) -> SimLink {
        let (streams, accepted) = mpsc::unbounded_channel();
        let (datagrams, received) = mpsc::channel(DATAGRAM_QUEUE);
        let connections = Arc::<Connections>::default();
        let mut there = self.there();
        there.leaves(&me);
        there.joins += 1;
        let join = there.joins;
        let joined = Joined {
            join,
            streams,
            datagrams,
            connections: connections.clone(),
            halo,
        };
        there.joined.insert(me.clone(), joined);
        for other in there.keys() {
            there.link(&me, &other);
        }
        drop(there);
        SimLink {
            me,
            join,
            net: self.clone(),
            streams: tokio::sync::Mutex::new(accepted),
            datagrams: tokio::sync::Mutex::new(received),
            connections,
        }
    }
}

pub struct SimLink {
    me: PublicKey,
    join: u64,
    net: Arc<SimNet>,
    streams: tokio::sync::Mutex<mpsc::UnboundedReceiver<(PublicKey, SimStream)>>,
    datagrams: tokio::sync::Mutex<mpsc::Receiver<(PublicKey, Bytes)>>,
    connections: Arc<Connections>,
}

impl SimLink {
    fn keeps(&self, changed: Vec<PublicKey>) {
        let mut there = self.net.there();
        for key in changed {
            if !there.keeps(&self.me, &key) {
                there.unlink(&self.me, &key);
            }
            there.link(&self.me, &key);
            there.changed(&self.me, &key);
        }
    }

    async fn until(&self, key: &PublicKey, linked: bool) {
        let mut changed = self.link_changes(key);
        while self.holds_link(key) != linked {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }
}

impl Drop for SimLink {
    /// A halo that goes ends its links; a key that joined by itself stays, and takes nothing any more.
    fn drop(&mut self) {
        let mut there = self.net.there();
        let halo_of_mine = there
            .joined
            .get(&self.me)
            .is_some_and(|joined| joined.halo.is_some() && joined.join == self.join);
        if halo_of_mine {
            there.leaves(&self.me);
        }
    }
}

impl Transport for SimLink {
    type Stream = SimStream;

    async fn connect(&self, to: &PublicKey) -> Result<SimStream, Error> {
        let there = self.net.there();
        let way = there.way(&self.me, to);
        let (joined, link) = way.ok_or_else(|| Error::Unreachable(to.clone()))?;
        let (ours, theirs) = piped(&self.connections, &joined.connections, link);
        joined
            .streams
            .send((self.me.clone(), theirs))
            .map_err(|_| Error::Unreachable(to.clone()))?;
        Ok(ours)
    }

    async fn accept(&self) -> Option<(PublicKey, SimStream)> {
        self.streams.lock().await.recv().await
    }

    async fn send_datagram(&self, to: &PublicKey, frame: Bytes) -> Result<(), Error> {
        let there = self.net.there();
        let way = there.way(&self.me, to);
        let (joined, _) = way.ok_or_else(|| Error::Unreachable(to.clone()))?;
        let _ = joined.datagrams.try_send((self.me.clone(), frame));
        Ok(())
    }

    async fn recv_datagram(&self) -> Option<(PublicKey, Bytes)> {
        self.datagrams.lock().await.recv().await
    }

    fn served(&self, lanes: Vec<(String, LaneId)>) {
        let mut there = self.net.there();
        let halo = there.joined.get_mut(&self.me);
        let Some(halo) = halo.and_then(|joined| joined.halo.as_mut()) else {
            return;
        };
        halo.lanes = lanes;
        for other in there.keys() {
            if there.stands(&self.me, &other) {
                there.tell(&self.me, &other);
            }
        }
    }

    fn holds_link(&self, to: &PublicKey) -> bool {
        self.net.there().stands(&self.me, to)
    }

    fn away(&self, key: &PublicKey) -> bool {
        !self.net.there().joined.contains_key(key)
    }

    async fn outlived(&self, to: &PublicKey, stream: SimStream) -> bool {
        stream.link_lost() && self.holds_link(to)
    }

    async fn lane_of(&self, to: &PublicKey, name: &str) -> Result<LaneId, Error> {
        if !self.holds_link(to) {
            return Err(Error::Unreachable(to.clone()));
        }
        let told = self.told_lanes(to).borrow().clone();
        told.and_then(|lanes| id_told(&lanes, name))
            .ok_or_else(|| Error::NoLane(name.to_owned()))
    }
}

impl Medium for SimLink {
    fn seated(&self, changed: Vec<PublicKey>) {
        self.keeps(changed);
    }

    fn peered(&self, changed: Vec<PublicKey>) {
        self.keeps(changed);
    }

    fn unpeered(&self, gone: Vec<PublicKey>) {
        self.keeps(gone);
    }

    async fn linked(&self, key: &PublicKey) {
        self.until(key, true).await;
    }

    async fn unlinked(&self, key: &PublicKey) {
        self.until(key, false).await;
    }

    fn link_changes(&self, key: &PublicKey) -> watch::Receiver<()> {
        let mut there = self.net.there();
        match there.heard(&self.me, key) {
            Some(heard) => heard.changed.subscribe(),
            None => watch::channel(()).1,
        }
    }

    fn told_lanes(&self, key: &PublicKey) -> watch::Receiver<Option<HashMap<String, LaneId>>> {
        let mut there = self.net.there();
        match there.heard(&self.me, key) {
            Some(heard) => heard.lanes.subscribe(),
            None => watch::channel(None).1,
        }
    }

    fn connections(&self) -> &Arc<Connections> {
        &self.connections
    }
}

type Lost = Pin<Box<dyn Future<Output = ()> + Send + Sync>>;

/// The link a stream runs over, and what wakes its reader and its writer once that ends.
struct Over {
    link: watch::Receiver<()>,
    reading: Lost,
    writing: Lost,
}

fn ends(mut link: watch::Receiver<()>) -> Lost {
    Box::pin(async move { while link.changed().await.is_ok() {} })
}

impl Over {
    fn new(link: watch::Receiver<()>) -> Over {
        Over {
            reading: ends(link.clone()),
            writing: ends(link.clone()),
            link,
        }
    }

    fn lost(&self) -> bool {
        self.link.has_changed().is_err()
    }

    fn poll_reading(&mut self, cx: &mut Context<'_>) -> bool {
        self.lost() || self.reading.as_mut().poll(cx).is_ready()
    }

    fn poll_writing(&mut self, cx: &mut Context<'_>) -> bool {
        self.lost() || self.writing.as_mut().poll(cx).is_ready()
    }
}

/// One end of an in-memory stream: its far end sees it gone once `_held_here` drops with it, and reads
/// a clean end but where `broken_here` says otherwise.
pub struct SimStream {
    pipe: DuplexStream,
    over: Option<Over>,
    held: Held,
    _held_here: watch::Sender<()>,
    held_there: watch::Receiver<()>,
    finished_here: Arc<AtomicBool>,
    broken_here: Arc<OnceLock<io::ErrorKind>>,
    broken_there: Arc<OnceLock<io::ErrorKind>>,
}

fn piped(
    here: &Arc<Connections>,
    there: &Arc<Connections>,
    link: Option<watch::Receiver<()>>,
) -> (SimStream, SimStream) {
    let (ours, theirs) = tokio::io::duplex(WINDOW);
    let (held_by_us, watched_by_them) = watch::channel(());
    let (held_by_them, watched_by_us) = watch::channel(());
    let broken_by_us = Arc::<OnceLock<io::ErrorKind>>::default();
    let broken_by_them = Arc::<OnceLock<io::ErrorKind>>::default();
    let our_end = SimStream {
        pipe: ours,
        over: link.clone().map(Over::new),
        held: here.open(0),
        _held_here: held_by_us,
        held_there: watched_by_us,
        finished_here: Arc::default(),
        broken_here: broken_by_us.clone(),
        broken_there: broken_by_them.clone(),
    };
    let their_end = SimStream {
        pipe: theirs,
        over: link.map(Over::new),
        held: there.open(0),
        _held_here: held_by_them,
        held_there: watched_by_them,
        finished_here: Arc::default(),
        broken_here: broken_by_them,
        broken_there: broken_by_us,
    };
    (our_end, their_end)
}

impl SimStream {
    fn link_lost(&self) -> bool {
        self.over.as_ref().is_some_and(Over::lost)
    }
}

impl Drop for SimStream {
    fn drop(&mut self) {
        let unfinished = !self.finished_here.load(Ordering::Acquire);
        if unfinished && self.link_lost() {
            let _ = self.broken_here.set(io::ErrorKind::NotConnected);
        }
    }
}

impl Ends for SimStream {
    fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut held_there = self.held_there.clone();
        let finished_here = self.finished_here.clone();
        let link = self.over.as_ref().map(|over| over.link.clone());
        async move {
            let far_end_let_go = async {
                while held_there.changed().await.is_ok() {}
                let finished_before_its_far_end_let_go = finished_here.load(Ordering::Acquire);
                if finished_before_its_far_end_let_go {
                    std::future::pending::<()>().await;
                }
            };
            let link_lost = async {
                match link {
                    Some(link) => ends(link).await,
                    None => std::future::pending().await,
                }
            };
            futures::pin_mut!(far_end_let_go, link_lost);
            futures::future::select(far_end_let_go, link_lost).await;
        }
    }

    fn held(&self) -> &Held {
        &self.held
    }

    fn reset(self) {
        let _ = self.broken_here.set(io::ErrorKind::ConnectionReset);
    }
}

impl AsyncRead for SimStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let room = buf.remaining();
        let read = Pin::new(&mut this.pipe).poll_read(cx, buf);
        if read.is_pending() {
            let lost = this.over.as_mut().is_some_and(|over| over.poll_reading(cx));
            return match lost {
                true => Poll::Ready(Err(io::ErrorKind::NotConnected.into())),
                false => Poll::Pending,
            };
        }
        let at_the_end = room > 0 && buf.remaining() == room;
        match this.broken_there.get() {
            Some(broken) if at_the_end => Poll::Ready(Err((*broken).into())),
            Some(_) | None => read,
        }
    }
}

impl AsyncWrite for SimStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let lost = this.over.as_mut().is_some_and(|over| over.poll_writing(cx));
        if lost {
            return Poll::Ready(Err(io::ErrorKind::NotConnected.into()));
        }
        Pin::new(&mut this.pipe).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().pipe).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let shut = Pin::new(&mut this.pipe).poll_shutdown(cx);
        if let Poll::Ready(Ok(())) = shut {
            this.finished_here.store(true, Ordering::Release);
        }
        shut
    }
}
