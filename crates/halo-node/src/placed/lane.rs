//! A placed program's lanes: every enabled lane named under its id, or under an id it had before
//! a rename, so a lane's name stays the address other networks reach it by, bound while its
//! placement grants Lane. A peer's stream is announced and then read by the program's own asks; a
//! datagram batch is handed on, unless a route forwards it here without a run.
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use abi::role::halo::{Arrived, Batch, Event, LaneAsk, StreamId};
use abi::{Refusal, reason};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Datagrams, Paced, Plane, Streams, Transport};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::TARGET;

const LANE_BACKLOG: usize = 64;
const PER_SENDER: usize = 256;
const ARRIVALS: usize = 1024;
const READ_CHUNK: usize = 64 << 10;

type Stream<T> = Paced<<T as Transport>::Stream>;
type Reader<T> = Arc<tokio::sync::Mutex<ReadHalf<Stream<T>>>>;
type Writer<T> = Arc<tokio::sync::Mutex<WriteHalf<Stream<T>>>>;

/// Makes a key reachable at a halo address before a stream is opened to it.
pub(crate) type Peer = Arc<dyn Fn(PublicKey, String) + Send + Sync>;

pub(crate) struct Lanes<T: Transport> {
    plane: Plane<T>,
    peer: Peer,
    program: String,
    earlier: Vec<String>,
    shared: Arc<Shared<T>>,
}

struct Shared<T: Transport> {
    bound: Mutex<HashMap<String, Bound<T>>>,
    readers: Mutex<HashMap<StreamId, Reader<T>>>,
    writers: Mutex<HashMap<StreamId, Writer<T>>>,
    routes: Mutex<HashMap<String, Vec<Route>>>,
    next: AtomicU64,
    arrivals: mpsc::Sender<Event>,
    tasks: Mutex<JoinSet<()>>,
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
        self.shared.tasks().abort_all();
    }
}

impl<T: Transport> Lanes<T> {
    pub(crate) fn bind(
        plane: Plane<T>,
        peer: Peer,
        program: &str,
        earlier: &[String],
    ) -> (Lanes<T>, mpsc::Receiver<Event>) {
        let (arrivals, arrived) = mpsc::channel(ARRIVALS);
        let shared = Arc::new(Shared {
            bound: Mutex::default(),
            readers: Mutex::default(),
            writers: Mutex::default(),
            routes: Mutex::default(),
            next: AtomicU64::new(0),
            arrivals,
            tasks: Mutex::new(JoinSet::new()),
        });
        let lanes = Lanes {
            plane,
            peer,
            program: program.to_owned(),
            earlier: earlier.to_vec(),
            shared,
        };
        lanes.reconcile();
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

    pub(crate) async fn release(&self) {
        let mut tasks = std::mem::take(&mut *self.shared.tasks());
        tasks.shutdown().await;
        self.shared.bound().clear();
        self.shared.readers().clear();
        self.shared.writers().clear();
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
    }

    pub(crate) fn held(&self, handed: Option<StreamId>) -> Held<'_, T> {
        Held {
            lanes: self,
            streams: Mutex::new(handed.into_iter().collect()),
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
            (self.peer)(peer.clone(), at);
        }
        let opened = streams
            .open(&peer, Class::Client, meta)
            .await
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        Ok(self.shared.adopt(opened))
    }

    async fn read(&self, stream: StreamId) -> Result<Vec<u8>, Refusal> {
        let reader = self.shared.reader(stream)?;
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
}

impl<T: Transport> Drop for Held<'_, T> {
    fn drop(&mut self) {
        let lanes = self.lanes;
        let streams = self
            .streams
            .get_mut()
            .expect("the held lock is never poisoned");
        for stream in streams.drain(..) {
            lanes.shared.readers().remove(&stream);
            lanes.shared.writers().remove(&stream);
        }
    }
}

impl<T: Transport> Held<'_, T> {
    pub(crate) async fn asked(&self, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
        let ask: LaneAsk = abi::decode(payload)?;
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

    fn adopt(&self, stream: Stream<T>) -> StreamId {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (read, write) = tokio::io::split(stream);
        self.readers()
            .insert(id, Arc::new(tokio::sync::Mutex::new(read)));
        self.writers()
            .insert(id, Arc::new(tokio::sync::Mutex::new(write)));
        id
    }

    fn routed(&self, lane: &str, datagram: &[u8]) -> Option<Route> {
        self.routes()
            .get(lane)?
            .iter()
            .find(|route| datagram.starts_with(&route.prefix))
            .cloned()
    }

    async fn hand(
        &self,
        lane: &str,
        arrived: Arrived,
    ) -> Result<(), mpsc::error::SendError<Event>> {
        let event = Event::Lane {
            lane: lane.to_owned(),
            arrived,
        };
        self.arrivals.send(event).await
    }
}

async fn accepting<T: Transport>(shared: Arc<Shared<T>>, lane: String, streams: Arc<Streams<T>>) {
    while let Some(inbound) = streams.accept().await {
        let from = match inbound.relayed {
            true => Vec::new(),
            false => inbound.from.as_ref().to_vec(),
        };
        let meta = inbound.meta;
        let stream = shared.adopt(inbound.stream);
        let opened = Arrived::Opened { stream, from, meta };
        if shared.hand(&lane, opened).await.is_err() {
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
        if shared.hand(&lane, batch).await.is_err() {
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

pub(crate) fn peer_through(peers: halo::Peers) -> Peer {
    Arc::new(move |key: PublicKey, at: String| {
        peers.peer([crate::mesh::seat_at(key, &at, false)]);
    })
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
    PublicKey::decode(key).map_err(|error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("{} is no node key: {error}", hex::encode(key)),
        )
    })
}
