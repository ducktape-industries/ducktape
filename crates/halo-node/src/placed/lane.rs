//! A placement with Lane binds enabled lanes under the program's current and earlier ids. A peer's
//! stream is handed to one run with its life and custody, then read by that run's asks; datagrams are
//! handed on unless a route forwards them. Past so many arrivals unfinished, the next takes the place
//! of the request at the door whose client is waited for longest, and waits where none is.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};

use abi::role::halo::{Arrived, Batch, Coordinator, Event, HttpAsked, KeptPeer, LaneAsk, StreamId};
use abi::{Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use futures::FutureExt as _;
use futures::future::{BoxFuture, Either, Shared as Common};
use halo::{Class, Datagrams, Ends, Error, Paced, Plane, Seat, Streams, Transport};
use tokio::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, ReadBuf, ReadHalf,
    WriteHalf,
};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use super::TARGET;
use super::feeds::{Feeds, Saying};

const LANE_BACKLOG: usize = 64;
const PER_SENDER: usize = 256;
const ARRIVALS: usize = 1024;
pub(crate) const READ_CHUNK: usize = 64 << 10;
const NEVER_CLOSED: &str = "a placement's room is never closed";

type Stream<T> = Paced<<T as Transport>::Stream>;
type Reader<T> = Arc<tokio::sync::Mutex<ReadHalf<Duplex<T>>>>;
type Writer<T> = Arc<tokio::sync::Mutex<WriteHalf<Duplex<T>>>>;

/// A stream a run reads and writes: a halo stream, or the local end of a request at a lane's door.
enum Duplex<T: Transport> {
    Halo(Pin<Box<Stream<T>>>),
    Door(DuplexStream, Whole),
}

/// Whether what a run wrote at a door is its whole answer: said as the answer is finished, or the run
/// ended by itself. The stream ends the same way for a run that was dropped in the middle of it.
#[derive(Clone, Default)]
pub(crate) struct Whole(Arc<AtomicBool>);

impl Whole {
    pub(crate) fn say(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub(crate) fn said(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl<T: Transport> AsyncRead for Duplex<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Duplex::Halo(stream) => stream.as_mut().poll_read(cx, buf),
            Duplex::Door(stream, _) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl<T: Transport> AsyncWrite for Duplex<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Duplex::Halo(stream) => stream.as_mut().poll_write(cx, buf),
            Duplex::Door(stream, _) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Duplex::Halo(stream) => stream.as_mut().poll_flush(cx),
            Duplex::Door(stream, _) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Duplex::Halo(stream) => stream.as_mut().poll_shutdown(cx),
            Duplex::Door(stream, whole) => {
                whole.say();
                Pin::new(stream).poll_shutdown(cx)
            }
        }
    }
}

/// Makes keys reachable: one at a halo address before a stream opens, or a kept set and its coordinators.
pub(crate) trait Reaching: Send + Sync {
    fn peer(&self, key: PublicKey, at: String);

    fn keep(&self, peers: Vec<Seat>, coordinators: Vec<Seat>);

    /// Lets go of every key it made reachable.
    fn let_go(&self);
}

pub(crate) type Peer = Arc<dyn Reaching>;

/// An event a lane hands its placement, with the life of what it handed.
pub(crate) struct Arrival {
    pub(crate) event: Event,
    pub(crate) life: Life,
    pub(crate) custody: Custody,
    pub(crate) room: OwnedSemaphorePermit,
}

/// A handed stream's halves in this halo's maps, taken out when its custody drops.
pub(crate) struct Custody {
    forget: Option<Box<dyn FnOnce() + Send>>,
    whole: Whole,
}

/// What an arrival's run lives for: a stream until it has ended, a batch for its placement.
#[derive(Clone)]
pub(crate) struct Life(Common<BoxFuture<'static, ()>>);

/// A plain HTTP request at a lane's door: its head, the run's end of its stream, its client's leaving,
/// and whether its answer is whole.
pub(crate) struct Knock {
    pub(crate) asked: HttpAsked,
    pub(crate) stream: DuplexStream,
    pub(crate) gone: CancellationToken,
    pub(crate) whole: Whole,
}

/// The door of each lane a placement on this halo binds, by the lane's name.
#[derive(Clone, Default)]
pub struct Doors(Arc<Mutex<HashMap<String, mpsc::Sender<Knock>>>>);

const HTTP_SEGMENT: &str = "/http";

impl Doors {
    fn doors(&self) -> MutexGuard<'_, HashMap<String, mpsc::Sender<Knock>>> {
        self.0.lock().expect("the doors lock is never poisoned")
    }

    pub(crate) fn open(&self, lane: &str, knocks: mpsc::Sender<Knock>) {
        self.doors().insert(lane.to_owned(), knocks);
    }

    pub(crate) fn close(&self, lane: &str) {
        self.doors().remove(lane);
    }

    pub(crate) fn entered(&self, rest: &str) -> Option<(mpsc::Sender<Knock>, String)> {
        let doors = self.doors();
        rest.match_indices(HTTP_SEGMENT).find_map(|(at, _)| {
            let after = &rest[at + HTTP_SEGMENT.len()..];
            let names_the_door = after.is_empty() || after.starts_with('/');
            let knocks = doors.get(&rest[..at]).filter(|_| names_the_door)?;
            Some((knocks.clone(), after.to_owned()))
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Lived<T> {
    /// The run ended on its own.
    Ran(T),
    /// What the run was handed ended first, and the run was dropped with all it held.
    Outlived,
}

impl Life {
    fn stream(stream: &impl Ends) -> Life {
        Life(stream.ended().boxed().shared())
    }

    fn placement() -> Life {
        Life(std::future::pending().boxed().shared())
    }

    pub(super) fn door(gone: CancellationToken) -> Life {
        Life(gone.cancelled_owned().boxed().shared())
    }

    pub(crate) async fn lived<T>(self, run: impl Future<Output = T>) -> Lived<T> {
        match futures::future::select(self.0, std::pin::pin!(run)).await {
            Either::Left(((), _)) => Lived::Outlived,
            Either::Right((ran, _)) => Lived::Ran(ran),
        }
    }
}

impl Custody {
    fn of<T: Transport>(shared: &Arc<Shared<T>>, stream: StreamId, whole: Whole) -> Custody {
        let shared = Arc::downgrade(shared);
        let forget = move || {
            if let Some(shared) = shared.upgrade() {
                shared.forget(stream);
            }
        };
        Custody {
            forget: Some(Box::new(forget)),
            whole,
        }
    }

    fn nothing() -> Custody {
        Custody {
            forget: None,
            whole: Whole::default(),
        }
    }

    /// The run ended by itself: what it wrote is all it had to say.
    pub(crate) fn ran(&self) {
        self.whole.say();
    }
}

impl Drop for Custody {
    fn drop(&mut self) {
        if let Some(forget) = self.forget.take() {
            forget();
        }
    }
}

pub(crate) struct Lanes<T: Transport> {
    plane: Plane<T>,
    peer: Peer,
    program: String,
    earlier: Vec<String>,
    shared: Arc<Shared<T>>,
    doors: Doors,
}

struct Shared<T: Transport> {
    bound: Mutex<HashMap<String, Bound<T>>>,
    readers: Mutex<HashMap<StreamId, Reader<T>>>,
    writers: Mutex<HashMap<StreamId, Writer<T>>>,
    lives: Mutex<HashMap<StreamId, Life>>,
    clients: Mutex<HashMap<StreamId, CancellationToken>>,
    waits: Mutex<BTreeMap<u64, CancellationToken>>,
    waited: Notify,
    routes: Mutex<HashMap<String, Vec<Route>>>,
    next: AtomicU64,
    arrivals: mpsc::UnboundedSender<Arrival>,
    unfinished: Arc<Semaphore>,
    making_room: tokio::sync::Mutex<()>,
    tasks: Mutex<JoinSet<()>>,
}

/// A run that waits for a client at the door, for the rest of its body or to take the answer.
struct Waiting<'a, T: Transport> {
    shared: &'a Shared<T>,
    since: u64,
}

impl<T: Transport> Drop for Waiting<'_, T> {
    fn drop(&mut self) {
        self.shared.waits().remove(&self.since);
    }
}

struct Bound<T: Transport> {
    streams: Arc<Streams<T>>,
    datagrams: Arc<Datagrams<T>>,
}

/// Datagrams on a lane that start with `prefix`, forwarded to `to` by the host.
#[derive(Clone)]
struct Route {
    prefix: Vec<u8>,
    to: Vec<PublicKey>,
}

impl<T: Transport> Drop for Lanes<T> {
    fn drop(&mut self) {
        self.close_doors();
        self.shared.tasks().abort_all();
    }
}

impl<T: Transport> Lanes<T> {
    pub(crate) fn unbound(
        plane: Plane<T>,
        peer: Peer,
        program: &str,
        earlier: &[String],
        doors: Doors,
    ) -> (Lanes<T>, mpsc::UnboundedReceiver<Arrival>) {
        let (arrivals, arrived) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            bound: Mutex::default(),
            readers: Mutex::default(),
            writers: Mutex::default(),
            lives: Mutex::default(),
            clients: Mutex::default(),
            waits: Mutex::default(),
            waited: Notify::new(),
            routes: Mutex::default(),
            next: AtomicU64::new(0),
            arrivals,
            unfinished: Arc::new(Semaphore::new(ARRIVALS)),
            making_room: tokio::sync::Mutex::default(),
            tasks: Mutex::new(JoinSet::new()),
        });
        let lanes = Lanes {
            plane,
            peer,
            program: program.to_owned(),
            earlier: earlier.to_vec(),
            shared,
            doors,
        };
        (lanes, arrived)
    }

    pub(crate) fn reconcile(&self) {
        let namespaces: Vec<String> = std::iter::once(&self.program)
            .chain(&self.earlier)
            .map(|id| format!("{id}/"))
            .collect();
        for lane in self.plane.enabled() {
            let under_the_program = namespaces
                .iter()
                .any(|namespace| lane.name.starts_with(namespace));
            let already_bound = self.shared.bound().contains_key(&lane.name);
            if !under_the_program {
                continue;
            }
            if already_bound {
                continue;
            }
            self.bind_lane(&lane.name);
        }
    }

    /// Reaches no computer outside the network from now on, nor tells one where this computer is.
    pub(crate) fn stays_within(&self) {
        self.peer.let_go();
    }

    pub(crate) async fn release(&self) {
        let mut tasks = std::mem::take(&mut *self.shared.tasks());
        tasks.shutdown().await;
        self.close_doors();
        self.shared.bound().clear();
        self.shared.readers().clear();
        self.shared.writers().clear();
        self.shared.lives().clear();
        self.shared.clients().clear();
        self.shared.routes().clear();
    }

    fn bind_lane(&self, lane: &str) {
        let streams = self.plane.streams_taking_relayed(lane, LANE_BACKLOG);
        let datagrams = self.plane.datagrams(lane, PER_SENDER);
        let (streams, datagrams) = match (streams, datagrams) {
            (Ok(streams), Ok(datagrams)) => (Arc::new(streams), Arc::new(datagrams)),
            (Err(taken), _) | (_, Err(taken)) => {
                tracing::warn!(target: TARGET, event = "placed_lane_taken", program = %self.program, %taken, "another binding on this halo holds the program's lane");
                return;
            }
        };
        self.shared.spawn(accepting(
            self.shared.clone(),
            lane.to_owned(),
            streams.clone(),
        ));
        self.shared.spawn(receiving(
            self.shared.clone(),
            lane.to_owned(),
            datagrams.clone(),
        ));
        self.shared
            .bound()
            .insert(lane.to_owned(), Bound { streams, datagrams });
        let (knocks, knocked_at) = mpsc::channel(LANE_BACKLOG);
        self.shared
            .spawn(knocked(self.shared.clone(), lane.to_owned(), knocked_at));
        self.doors.open(lane, knocks);
    }

    fn close_doors(&self) {
        for lane in self.shared.bound().keys() {
            self.doors.close(lane);
        }
    }

    pub(crate) fn held(&self, feeds: &Feeds) -> Held<'_, T> {
        Held {
            lanes: self,
            streams: Mutex::default(),
            saying: feeds.saying(),
        }
    }

    async fn open(
        &self,
        lane: &str,
        to: &[u8],
        at: Option<String>,
        meta: &[u8],
    ) -> Result<StreamId, Refusal> {
        let streams = self.bound(lane)?.streams;
        let peer = peer(to)?;
        if let Some(at) = at {
            self.peer.peer(peer.clone(), at);
        }
        let opened = match streams.open(&peer, Class::Client, meta).await {
            Ok(opened) => opened,
            Err(error) => {
                let unanswered = matches!(error, Error::Unreachable(_) | Error::Io(_));
                let code = match unanswered && streams.away(&peer) {
                    true => reason::AWAY,
                    false => reason::WRONG_STATE,
                };
                return Err(Refusal::new(code, error.to_string()));
            }
        };
        let life = Life::stream(&opened);
        Ok(self.shared.adopt(Duplex::Halo(Box::pin(opened)), life))
    }

    async fn read(&self, stream: StreamId) -> Result<Vec<u8>, Refusal> {
        let reader = self.shared.reader(stream)?;
        let _waiting = self.shared.waiting(stream);
        let mut buffer = vec![0; READ_CHUNK];
        let count = reader
            .lock()
            .await
            .read(&mut buffer)
            .await
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        buffer.truncate(count);
        let finished = count == 0;
        if finished {
            self.shared.readers().remove(&stream);
        }
        Ok(buffer)
    }

    async fn write(&self, stream: StreamId, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
        let writer = self.shared.writer(stream)?;
        let _waiting = self.shared.waiting(stream);
        writer
            .lock()
            .await
            .write_all(bytes)
            .await
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        Ok(Vec::new())
    }

    async fn finish(&self, stream: StreamId) -> Result<Vec<u8>, Refusal> {
        let writer = self.shared.writer(stream)?;
        self.shared.writers().remove(&stream);
        writer
            .lock()
            .await
            .shutdown()
            .await
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        Ok(Vec::new())
    }

    fn reset(&self, stream: StreamId) -> Result<Vec<u8>, Refusal> {
        let written = self.shared.writers().remove(&stream);
        let read = self.shared.readers().remove(&stream);
        match (written, read) {
            (None, None) => Err(unopened(stream)),
            _ => Ok(Vec::new()),
        }
    }

    async fn send(&self, lane: &str, to: &[Vec<u8>], batch: &Batch) -> Result<Vec<u8>, Refusal> {
        let datagrams = self.bound(lane)?.datagrams;
        let split = batch.split().ok_or_else(|| {
            Refusal::new(
                reason::INVALID_INPUT,
                "a batch's ends must rise within its bytes",
            )
        })?;
        let peers = peers(to)?;
        for peer in &peers {
            for datagram in &split {
                if let Err(error) = datagrams.send(peer, datagram).await {
                    tracing::debug!(target: TARGET, event = "placed_datagram_unsent", program = %self.program, %error, "a placed program's datagram did not go out");
                }
            }
        }
        Ok(Vec::new())
    }

    fn route(&self, lane: String, prefix: Vec<u8>, to: &[Vec<u8>]) -> Result<Vec<u8>, Refusal> {
        self.bound(&lane)?;
        let to = peers(to)?;
        let mut routes = self.shared.routes();
        let lane_routes = routes.entry(lane).or_default();
        lane_routes.retain(|route| route.prefix != prefix);
        lane_routes.push(Route { prefix, to });
        Ok(Vec::new())
    }

    fn unroute(&self, lane: &str, prefix: &[u8]) -> Result<Vec<u8>, Refusal> {
        let mut routes = self.shared.routes();
        if let Some(lane_routes) = routes.get_mut(lane) {
            lane_routes.retain(|route| route.prefix != prefix);
        }
        Ok(Vec::new())
    }

    fn keep(&self, peers: &[KeptPeer], coordinators: &[Coordinator]) -> Result<Vec<u8>, Refusal> {
        let peers = peers
            .iter()
            .map(|kept| -> Result<Seat, Refusal> {
                Ok(kept_seat(peer(&kept.key)?, kept.at.as_deref()))
            })
            .collect::<Result<Vec<Seat>, Refusal>>()?;
        let coordinators = coordinators
            .iter()
            .map(|listed| -> Result<Seat, Refusal> {
                Ok(crate::mesh::seat_at(peer(&listed.key)?, &listed.at, false))
            })
            .collect::<Result<Vec<Seat>, Refusal>>()?;
        self.peer.keep(peers, coordinators);
        Ok(Vec::new())
    }

    fn pipe(&self, from: StreamId, to: Vec<StreamId>) -> Result<Vec<u8>, Refusal> {
        let writers = to
            .iter()
            .map(|target| self.shared.writer(*target))
            .collect::<Result<Vec<_>, _>>()?;
        let reader = self
            .shared
            .readers()
            .remove(&from)
            .ok_or_else(|| unopened(from))?;
        self.shared.spawn(piping::<T>(reader, writers));
        Ok(Vec::new())
    }

    fn hear(&self, feeds: &Feeds, feed: Vec<u8>, stream: StreamId) -> Result<Vec<u8>, Refusal> {
        let writer = self.shared.writers().remove(&stream);
        let life = self.shared.lives().remove(&stream);
        let (writer, life) = writer.zip(life).ok_or_else(|| unopened(stream))?;
        feeds.tell(feed, writer, life);
        Ok(Vec::new())
    }

    fn bound(&self, lane: &str) -> Result<Bound<T>, Refusal> {
        self.shared.bound().get(lane).cloned().ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("{} binds no lane {lane} on this halo", self.program),
            )
        })
    }
}

pub(crate) struct Held<'a, T: Transport> {
    lanes: &'a Lanes<T>,
    streams: Mutex<Vec<StreamId>>,
    saying: Saying,
}

impl<T: Transport> Drop for Held<'_, T> {
    fn drop(&mut self) {
        let lanes = self.lanes;
        let streams = self
            .streams
            .get_mut()
            .expect("the held lock is never poisoned");
        for stream in streams.drain(..) {
            lanes.shared.forget(stream);
        }
    }
}

impl<T: Transport> Held<'_, T> {
    pub(crate) async fn asked(&self, ask: LaneAsk) -> Result<Vec<u8>, Refusal> {
        let lanes = self.lanes;
        match ask {
            LaneAsk::Open { lane, to, at, meta } => self.opened(&lane, &to, at, &meta).await,
            LaneAsk::Read { stream } => lanes.read(stream).await,
            LaneAsk::Write { stream, bytes } => lanes.write(stream, &bytes).await,
            LaneAsk::Finish { stream } => lanes.finish(stream).await,
            LaneAsk::Reset { stream } => lanes.reset(stream),
            LaneAsk::Send { lane, to, batch } => lanes.send(&lane, &to, &batch).await,
            LaneAsk::Route { lane, prefix, to } => lanes.route(lane, prefix, &to),
            LaneAsk::Unroute { lane, prefix } => lanes.unroute(&lane, &prefix),
            LaneAsk::Pipe { from, to } => lanes.pipe(from, to),
            LaneAsk::Keep {
                peers,
                coordinators,
            } => lanes.keep(&peers, &coordinators),
            LaneAsk::Say { feed, bytes } => {
                self.saying.say(feed, &bytes)?;
                Ok(Vec::new())
            }
            LaneAsk::Hear { feed, stream } => lanes.hear(self.saying.feeds(), feed, stream),
        }
    }

    async fn opened(
        &self,
        lane: &str,
        to: &[u8],
        at: Option<String>,
        meta: &[u8],
    ) -> Result<Vec<u8>, Refusal> {
        let stream = self.lanes.open(lane, to, at, meta).await?;
        self.streams
            .lock()
            .expect("the held lock is never poisoned")
            .push(stream);
        Ok(abi::encode(&stream))
    }
}

impl<T: Transport> Clone for Bound<T> {
    fn clone(&self) -> Bound<T> {
        Bound {
            streams: self.streams.clone(),
            datagrams: self.datagrams.clone(),
        }
    }
}

impl<T: Transport> Shared<T> {
    fn bound(&self) -> MutexGuard<'_, HashMap<String, Bound<T>>> {
        self.bound.lock().expect("the bound lock is never poisoned")
    }

    fn readers(&self) -> MutexGuard<'_, HashMap<StreamId, Reader<T>>> {
        self.readers
            .lock()
            .expect("the readers lock is never poisoned")
    }

    fn writers(&self) -> MutexGuard<'_, HashMap<StreamId, Writer<T>>> {
        self.writers
            .lock()
            .expect("the writers lock is never poisoned")
    }

    fn lives(&self) -> MutexGuard<'_, HashMap<StreamId, Life>> {
        self.lives.lock().expect("the lives lock is never poisoned")
    }

    fn clients(&self) -> MutexGuard<'_, HashMap<StreamId, CancellationToken>> {
        self.clients
            .lock()
            .expect("the clients lock is never poisoned")
    }

    fn waits(&self) -> MutexGuard<'_, BTreeMap<u64, CancellationToken>> {
        self.waits.lock().expect("the waits lock is never poisoned")
    }

    fn routes(&self) -> MutexGuard<'_, HashMap<String, Vec<Route>>> {
        self.routes
            .lock()
            .expect("the routes lock is never poisoned")
    }

    fn tasks(&self) -> MutexGuard<'_, JoinSet<()>> {
        self.tasks.lock().expect("the tasks lock is never poisoned")
    }

    fn spawn(&self, task: impl std::future::Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks();
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    fn reader(&self, stream: StreamId) -> Result<Reader<T>, Refusal> {
        self.readers()
            .get(&stream)
            .cloned()
            .ok_or_else(|| unopened(stream))
    }

    fn writer(&self, stream: StreamId) -> Result<Writer<T>, Refusal> {
        self.writers()
            .get(&stream)
            .cloned()
            .ok_or_else(|| unopened(stream))
    }

    fn forget(&self, stream: StreamId) {
        self.readers().remove(&stream);
        self.writers().remove(&stream);
        self.lives().remove(&stream);
        self.clients().remove(&stream);
    }

    fn adopt(&self, stream: Duplex<T>, life: Life) -> StreamId {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (read, write) = tokio::io::split(stream);
        self.readers()
            .insert(id, Arc::new(tokio::sync::Mutex::new(read)));
        self.writers()
            .insert(id, Arc::new(tokio::sync::Mutex::new(write)));
        self.lives().insert(id, life);
        id
    }

    fn routed(&self, lane: &str, datagram: &[u8]) -> Option<Route> {
        self.routes()
            .get(lane)?
            .iter()
            .find(|route| datagram.starts_with(&route.prefix))
            .cloned()
    }

    fn waiting(&self, stream: StreamId) -> Option<Waiting<'_, T>> {
        let gone = self.clients().get(&stream)?.clone();
        let since = self.next.fetch_add(1, Ordering::Relaxed);
        self.waits().insert(since, gone);
        self.waited.notify_one();
        Some(Waiting {
            shared: self,
            since,
        })
    }

    async fn waited_for_longest(&self) -> CancellationToken {
        loop {
            let longest = self.waits().pop_first();
            if let Some((_, gone)) = longest {
                return gone;
            }
            self.waited.notified().await;
        }
    }

    /// Room for one more arrival. Whoever reaches the door names itself to nobody, so once all is
    /// taken a request there gives way, and never a stream a peer opened.
    async fn room(&self) -> OwnedSemaphorePermit {
        let _one_at_a_time = self.making_room.lock().await;
        let mut room = pin!(self.unfinished.clone().acquire_owned());
        let longest = pin!(self.waited_for_longest());
        let gone = match futures::future::select(room.as_mut(), longest).await {
            Either::Left((room, _)) => return room.expect(NEVER_CLOSED),
            Either::Right((gone, _)) => gone,
        };
        tracing::info!(target: TARGET, event = "placed_request_let_go", "a request at a lane's door was let go for the next: the placement held all it can, and waited for this client longest");
        gone.cancel();
        room.await.expect(NEVER_CLOSED)
    }

    fn hand(
        &self,
        lane: &str,
        arrived: Arrived,
        life: Life,
        custody: Custody,
        room: OwnedSemaphorePermit,
    ) -> bool {
        let event = Event::Lane {
            lane: lane.to_owned(),
            arrived,
        };
        let arrival = Arrival {
            event,
            life,
            custody,
            room,
        };
        self.arrivals.send(arrival).is_ok()
    }
}

async fn accepting<T: Transport>(shared: Arc<Shared<T>>, lane: String, streams: Arc<Streams<T>>) {
    loop {
        let Some(inbound) = streams.accept().await else {
            return;
        };
        let room = shared.room().await;
        let from = match inbound.relayed {
            true => Vec::new(),
            false => inbound.from.as_ref().to_vec(),
        };
        let meta = inbound.meta;
        let life = Life::stream(&inbound.stream);
        let stream = shared.adopt(Duplex::Halo(Box::pin(inbound.stream)), life.clone());
        let custody = Custody::of(&shared, stream, Whole::default());
        let opened = Arrived::Opened { stream, from, meta };
        if !shared.hand(&lane, opened, life, custody, room) {
            return;
        }
    }
}

async fn knocked<T: Transport>(
    shared: Arc<Shared<T>>,
    lane: String,
    mut knocks: mpsc::Receiver<Knock>,
) {
    while let Some(knock) = knocks.recv().await {
        let room = shared.room().await;
        let Knock {
            asked,
            stream,
            gone,
            whole,
        } = knock;
        let life = Life::door(gone.clone());
        let stream = shared.adopt(Duplex::Door(stream, whole.clone()), life.clone());
        shared.clients().insert(stream, gone);
        let custody = Custody::of(&shared, stream, whole);
        let http = Arrived::Http { stream, asked };
        if !shared.hand(&lane, http, life, custody, room) {
            return;
        }
    }
}

async fn piping<T: Transport>(reader: Reader<T>, writers: Vec<Writer<T>>) {
    let mut buffer = vec![0; READ_CHUNK];
    let mut read = reader.lock().await;
    loop {
        let count = match read.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        for writer in &writers {
            let _ = writer.lock().await.write_all(&buffer[..count]).await;
        }
    }
    for writer in &writers {
        let _ = writer.lock().await.shutdown().await;
    }
}

async fn receiving<T: Transport>(
    shared: Arc<Shared<T>>,
    lane: String,
    datagrams: Arc<Datagrams<T>>,
) {
    loop {
        let arrived = datagrams.recv_batch().await;
        let mut from = Vec::new();
        let mut handed = Batch::default();
        for (sender, datagram) in arrived {
            match shared.routed(&lane, &datagram) {
                Some(route) => forwarded(&datagrams, &route, &sender, &datagram).await,
                None => {
                    from.push(sender.as_ref().to_vec());
                    handed.push(&datagram);
                }
            }
        }
        if handed.is_empty() {
            continue;
        }
        let batch = Arrived::Datagrams {
            from,
            batch: handed,
        };
        let (life, unheld) = (Life::placement(), Custody::nothing());
        let room = shared.room().await;
        if !shared.hand(&lane, batch, life, unheld, room) {
            return;
        }
    }
}

async fn forwarded<T: Transport>(
    datagrams: &Datagrams<T>,
    route: &Route,
    sender: &PublicKey,
    datagram: &[u8],
) {
    for peer in route.to.iter().filter(|peer| *peer != sender) {
        let _ = datagrams.send(peer, datagram).await;
    }
}

pub(crate) fn peer_through(peering: &halo::Peering) -> Peer {
    Arc::new(Through {
        opened: peering.peers(),
        kept: peering.peers(),
    })
}

struct Through {
    opened: halo::Peers,
    kept: halo::Peers,
}

impl Reaching for Through {
    fn peer(&self, key: PublicKey, at: String) {
        self.opened.peer([crate::mesh::seat_at(key, &at, false)]);
    }

    fn keep(&self, peers: Vec<Seat>, coordinators: Vec<Seat>) {
        self.kept.hold(peers, coordinators);
        self.kept.welcome_strangers();
    }

    fn let_go(&self) {
        self.opened.let_go();
        self.kept.let_go();
    }
}

fn kept_seat(key: PublicKey, at: Option<&str>) -> Seat {
    match at {
        Some(at) => crate::mesh::seat_at(key, at, false),
        None => Seat {
            key,
            halo: None,
            https: None,
            validator: false,
        },
    }
}

fn unopened(stream: StreamId) -> Refusal {
    Refusal::new(
        reason::NOT_FOUND,
        format!("no stream {stream} is open on this halo"),
    )
}

fn peers(keys: &[Vec<u8>]) -> Result<Vec<PublicKey>, Refusal> {
    keys.iter().map(|key| peer(key)).collect()
}

fn peer(key: &[u8]) -> Result<PublicKey, Refusal> {
    PublicKey::decode(Copying(key)).map_err(|error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("{} is no node key: {error}", hex::encode(key)),
        )
    })
}
