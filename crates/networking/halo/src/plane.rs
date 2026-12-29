//! halo's lanes over one medium: a stream opens with a hello naming its lane, class and meta, answered
//! with one byte, taken or why not; a datagram carries its lane's id first. A relayed stream carries no
//! authority and reaches only a binding that takes relayed streams. Below `Critical` any linked key opens.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use bytes::Bytes;
use commonware_cryptography::ed25519::PublicKey;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;

use crate::class::{Class, capped, claimed};
use crate::members::Members;
use crate::pacer::{Paced, Pacer};
use crate::transport::{Ends as _, Error, Transport};
use crate::{Lane, LaneId, UNNUMBERED};

#[derive(Debug, thiserror::Error)]
#[error("lane {0} is already bound")]
pub struct Taken(pub String);

pub struct Inbound<S> {
    pub from: PublicKey,
    pub relayed: bool,
    /// An introducer carried it here ([`Ends::introduced`]).
    pub introduced: bool,
    pub class: Class,
    pub meta: Vec<u8>,
    pub stream: Paced<S>,
}

/// How a stream or datagram says its lane: the byte the chain numbered it with, or, where the chain
/// had none left, [`UNNUMBERED`] and the lane's name.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Called {
    Number(LaneId),
    Name(String),
}

impl Called {
    fn of(id: LaneId, name: &str) -> Called {
        match id {
            UNNUMBERED => Called::Name(name.to_owned()),
            id => Called::Number(id),
        }
    }

    fn write(&self, wire: &mut Vec<u8>) {
        match self {
            Called::Number(id) => wire.push(*id),
            Called::Name(name) => {
                let name = name.as_bytes();
                let length = u8::try_from(name.len()).expect("a lane's name fits MAX_NAME");
                wire.extend_from_slice(&[UNNUMBERED, length]);
                wire.extend_from_slice(name);
            }
        }
    }

    fn split(frame: &[u8]) -> Option<(Called, &[u8])> {
        let (&first, rest) = frame.split_first()?;
        if first != UNNUMBERED {
            return Some((Called::Number(first), rest));
        }
        let (&length, rest) = rest.split_first()?;
        let (name, rest) = rest.split_at_checked(usize::from(length))?;
        let name = std::str::from_utf8(name).ok()?;
        Some((Called::Name(name.to_owned()), rest))
    }

    async fn read<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<Called> {
        let first = stream.read_u8().await?;
        if first != UNNUMBERED {
            return Ok(Called::Number(first));
        }
        let mut name = vec![0; usize::from(stream.read_u8().await?)];
        stream.read_exact(&mut name).await?;
        let name = String::from_utf8(name).map_err(std::io::Error::other)?;
        Ok(Called::Name(name))
    }
}

impl std::fmt::Display for Called {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Called::Number(id) => id.fmt(f),
            Called::Name(name) => name.fmt(f),
        }
    }
}

pub fn tells(table: &[Lane]) -> Vec<(String, LaneId)> {
    let mut told = HashSet::new();
    table
        .iter()
        .filter(|lane| lane.enabled)
        .filter(|lane| told.insert(lane.id))
        .map(|lane| (lane.name.clone(), lane.id))
        .collect()
}

struct Hello {
    lane: Called,
    relayed: bool,
    class: Result<Class, u8>,
    meta: Vec<u8>,
}

type Backlog<S> = mpsc::Sender<Inbound<S>>;

struct Binding<S> {
    backlog: Backlog<S>,
    takes: Takes,
}

/// What a binding takes beside the streams a linked key opens for itself.
#[derive(Clone, Copy, Debug, Default)]
struct Takes {
    relayed: bool,
    introduced: bool,
}

const TAKEN: u8 = 0;
const RELAYED: u8 = 0x80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("it serves no lane by that id")]
    NoLane = 1,
    #[error("the lane is capped critical and the key is not seated there")]
    CriticalUnseated = 2,
    #[error("nothing there binds the lane")]
    Unbound = 3,
    #[error("the lane has no room there for another stream")]
    BacklogFull = 4,
    #[error("the lane's binding there takes no relayed stream")]
    Unrelayed = 5,
    #[error("it has no class by the byte the stream asked for")]
    NoClass = 6,
    #[error("the lane's binding there takes no stream an introducer carried")]
    Introduced = 7,
}

impl Refusal {
    fn told(byte: u8) -> Option<Refusal> {
        [
            Refusal::NoLane,
            Refusal::CriticalUnseated,
            Refusal::Unbound,
            Refusal::BacklogFull,
            Refusal::Unrelayed,
            Refusal::NoClass,
            Refusal::Introduced,
        ]
        .into_iter()
        .find(|refusal| *refusal as u8 == byte)
    }

    fn reason(self) -> &'static str {
        match self {
            Refusal::NoLane => "no_lane",
            Refusal::CriticalUnseated => "critical_unseated",
            Refusal::Unbound => "unbound",
            Refusal::BacklogFull => "backlog_full",
            Refusal::Unrelayed => "unrelayed",
            Refusal::NoClass => "no_class",
            Refusal::Introduced => "introduced",
        }
    }
}

struct Shared<T: Transport> {
    transport: Arc<T>,
    members: Arc<Members>,
    pacer: Pacer,
    traffic: crate::traffic::TrafficLog,
    /// `None` until the first table.
    lanes: RwLock<Option<Vec<Lane>>>,
    streams: Mutex<HashMap<String, Binding<T::Stream>>>,
    datagrams: Mutex<HashMap<String, Arc<Queues>>>,
    /// Fires whenever the table is replaced, so a binding can see its lane's served state change.
    served: watch::Sender<()>,
    taking: watch::Sender<bool>,
}

impl<T: Transport> Shared<T> {
    fn meter(&self, lane: &str, peer: &PublicKey) -> crate::traffic::Meter {
        self.traffic.at(lane, peer, || self.members.dialable(peer))
    }

    fn served(&self, serves: impl Fn(&Lane) -> bool) -> Option<Lane> {
        self.lanes
            .read()
            .expect("the lanes lock is never poisoned")
            .iter()
            .flatten()
            .find(|lane| lane.enabled && serves(lane))
            .cloned()
    }

    /// The lane `name` names, while the table lists it enabled.
    fn named(&self, name: &str) -> Option<Lane> {
        self.served(|lane| lane.name == name)
    }

    async fn called_at(&self, to: &PublicKey, lane: &Lane) -> Result<Called, Error> {
        let member = self.members.seated(to);
        if member {
            return Ok(Called::of(lane.id, &lane.name));
        }
        let reachable = self.members.peered(to) || self.transport.holds_link(to);
        let peer = reachable && lane.cap != Class::Critical;
        if !peer {
            return Err(Error::Unreachable(to.clone()));
        }
        let id = self.transport.lane_of(to, &lane.name).await?;
        Ok(Called::of(id, &lane.name))
    }

    fn called(&self, called: &Called) -> Option<Lane> {
        match called {
            Called::Number(id) => self.served(|lane| lane.id == *id),
            Called::Name(name) => self.named(name),
        }
    }

    fn listed(&self, name: &str) -> bool {
        self.lanes
            .read()
            .expect("the lanes lock is never poisoned")
            .iter()
            .flatten()
            .any(|lane| lane.name == name)
    }
}

pub struct Plane<T: Transport> {
    shared: Arc<Shared<T>>,
    tasks: Arc<Tasks>,
}

struct Tasks(Vec<JoinHandle<()>>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}

impl<T: Transport> Clone for Plane<T> {
    fn clone(&self) -> Plane<T> {
        Plane {
            shared: self.shared.clone(),
            tasks: self.tasks.clone(),
        }
    }
}

impl<T: Transport> Plane<T> {
    pub fn new(transport: Arc<T>, members: Arc<Members>, pacer: Pacer) -> Plane<T> {
        Plane::started(transport, members, pacer, watch::Sender::new(true))
    }

    pub fn holding(transport: Arc<T>, members: Arc<Members>, pacer: Pacer) -> Plane<T> {
        Plane::started(transport, members, pacer, watch::Sender::new(false))
    }

    pub fn take_held(&self) {
        self.shared.taking.send_replace(true);
    }

    fn started(
        transport: Arc<T>,
        members: Arc<Members>,
        pacer: Pacer,
        taking: watch::Sender<bool>,
    ) -> Plane<T> {
        let shared = Arc::new(Shared {
            transport,
            members,
            pacer,
            traffic: crate::traffic::TrafficLog::default(),
            lanes: RwLock::default(),
            streams: Mutex::default(),
            datagrams: Mutex::default(),
            served: watch::channel(()).0,
            taking,
        });
        let metered = Arc::downgrade(&shared);
        shared.transport.on_forgotten(move |key| {
            if let Some(shared) = metered.upgrade() {
                shared.traffic.forget(key);
            }
        });
        let tasks = vec![
            tokio::spawn(accepting(shared.clone())),
            tokio::spawn(demuxing(shared.clone())),
        ];
        Plane {
            shared,
            tasks: Arc::new(Tasks(tasks)),
        }
    }

    pub fn traffic(&self, after: Option<&crate::TrafficKey>, limit: usize) -> crate::TrafficPage {
        self.shared.traffic.page(after, limit)
    }

    pub fn pacer(&self) -> &Pacer {
        &self.shared.pacer
    }

    /// The lanes the table lists enabled now.
    pub fn enabled(&self) -> Vec<Lane> {
        self.shared
            .lanes
            .read()
            .expect("the lanes lock is never poisoned")
            .iter()
            .flatten()
            .filter(|lane| lane.enabled)
            .cloned()
            .collect()
    }

    /// Serves `lanes` from now on, in place of the table before: what the halo role lists. A
    /// table that replaces a different one warns for each enabled name nothing on this node binds;
    /// the first is taken before the node's services bind, so it says nothing, and the table it
    /// already serves changes nothing.
    pub fn lanes(&self, lanes: Vec<Lane>) {
        let unchanged = self
            .shared
            .lanes
            .read()
            .expect("the lanes lock is never poisoned")
            .as_ref()
            == Some(&lanes);
        if unchanged {
            return;
        }
        let served: Vec<String> = lanes
            .iter()
            .filter(|lane| lane.enabled)
            .map(|lane| lane.name.clone())
            .collect();
        self.shared.transport.served(tells(&lanes));
        let before = self
            .shared
            .lanes
            .write()
            .expect("the lanes lock is never poisoned")
            .replace(lanes);
        // A binding watching its lane's served state learns the table moved.
        let _ = self.shared.served.send(());
        let first = before.is_none();
        if first {
            return;
        }
        for name in served {
            let bound = self.bound(&name);
            if !bound {
                tracing::warn!(target: "ducktape::halo", event = "halo_unbound", lane = name, reason = "unbound", "the lane table serves a lane nothing on this node binds");
            }
        }
    }

    /// Whether a handler on this node binds the lane `name`, for streams or datagrams.
    fn bound(&self, name: &str) -> bool {
        let streams = self
            .shared
            .streams
            .lock()
            .expect("the streams lock is never poisoned")
            .contains_key(name);
        let datagrams = self
            .shared
            .datagrams
            .lock()
            .expect("the datagrams lock is never poisoned")
            .contains_key(name);
        streams || datagrams
    }

    /// Binds the streams of the lane `name`, at any time: it is served while the table lists it
    /// enabled. A relayed stream on it is refused.
    pub fn streams(&self, name: &str, backlog: usize) -> Result<Streams<T>, Taken> {
        self.bind(name, backlog, Takes::default())
    }

    pub fn streams_however_many_wait(&self, name: &str) -> Result<Streams<T>, Taken> {
        self.bind(name, tokio::sync::Semaphore::MAX_PERMITS, Takes::default())
    }

    /// Binds the streams of the lane `name`, however many wait and those an introducer carried here
    /// too: for the one handler that answers whoever only has the network's link.
    pub fn streams_taking_introduced(&self, name: &str) -> Result<Streams<T>, Taken> {
        let takes = Takes {
            introduced: true,
            ..Takes::default()
        };
        self.bind(name, tokio::sync::Semaphore::MAX_PERMITS, takes)
    }

    /// Binds the streams of the lane `name` as [`Plane::streams`] does, relayed streams taken too:
    /// for a handler that judges what a stream carries, never who opened it.
    pub fn streams_taking_relayed(&self, name: &str, backlog: usize) -> Result<Streams<T>, Taken> {
        let takes = Takes {
            relayed: true,
            ..Takes::default()
        };
        self.bind(name, backlog, takes)
    }

    fn bind(&self, name: &str, backlog: usize, takes: Takes) -> Result<Streams<T>, Taken> {
        let mut bound = self
            .shared
            .streams
            .lock()
            .expect("the streams lock is never poisoned");
        let taken = bound.contains_key(name);
        if taken {
            return Err(Taken(name.to_owned()));
        }
        self.unlisted(name);
        let (queue, inbound) = mpsc::channel(backlog.max(1));
        let binding = Binding {
            backlog: queue,
            takes,
        };
        bound.insert(name.to_owned(), binding);
        Ok(Streams {
            shared: self.shared.clone(),
            name: name.to_owned(),
            inbound: tokio::sync::Mutex::new(inbound),
        })
    }

    /// Binds the datagrams of the lane `name`, at any time: it is served while the table lists it
    /// enabled.
    pub fn datagrams(&self, name: &str, per_sender: usize) -> Result<Datagrams<T>, Taken> {
        let mut bound = self
            .shared
            .datagrams
            .lock()
            .expect("the datagrams lock is never poisoned");
        let taken = bound.contains_key(name);
        if taken {
            return Err(Taken(name.to_owned()));
        }
        self.unlisted(name);
        let queues = Arc::new(Queues::new(per_sender.max(1)));
        bound.insert(name.to_owned(), queues.clone());
        Ok(Datagrams {
            shared: self.shared.clone(),
            name: name.to_owned(),
            queues,
        })
    }

    pub async fn open(
        &self,
        name: &str,
        to: &PublicKey,
        class: Class,
        meta: &[u8],
    ) -> Result<Paced<T::Stream>, Error> {
        opened(&self.shared, name, to, class, meta, false).await
    }

    /// Opens a stream on the lane `name` for another's request, carrying none of this node's
    /// authority: the far end sees it relayed, and only a binding that takes relayed streams takes it.
    pub async fn open_relayed(
        &self,
        name: &str,
        to: &PublicKey,
        class: Class,
        meta: &[u8],
    ) -> Result<Paced<T::Stream>, Error> {
        opened(&self.shared, name, to, class, meta, true).await
    }

    /// One request of another's on the lane `name`: `body` whole, then what the far end writes back,
    /// refused past `most` bytes.
    pub async fn asked_relayed(
        &self,
        name: &str,
        to: &PublicKey,
        class: Class,
        meta: &[u8],
        body: &[u8],
        most: u64,
    ) -> Result<Vec<u8>, Error> {
        let mut stream = self.open_relayed(name, to, class, meta).await?;
        stream.write_all(body).await?;
        stream.shutdown().await?;
        let mut answer = Vec::new();
        (&mut stream)
            .take(most.saturating_add(1))
            .read_to_end(&mut answer)
            .await?;
        match answer.len() as u64 > most {
            true => Err(Error::Overlong(most)),
            false => Ok(answer),
        }
    }

    fn unlisted(&self, name: &str) {
        let listed = self.shared.listed(name);
        if !listed {
            tracing::warn!(target: "ducktape::halo", event = "halo_unlisted", lane = name, reason = "unlisted", "halo bound a lane the table does not list; it is served once the table lists it");
        }
    }
}

async fn accepting<T: Transport>(shared: Arc<Shared<T>>) {
    while let Some((from, stream)) = shared.transport.accept().await {
        tokio::spawn(arrived(shared.clone(), from, stream));
    }
}

async fn arrived<T: Transport>(shared: Arc<Shared<T>>, from: PublicKey, mut stream: T::Stream) {
    let Ok(hello) = read_hello(&mut stream).await else {
        tracing::debug!(target: "ducktape::halo", %from, reason = "no_hello", "halo dropped a stream that named no lane");
        return;
    };
    let taken = shared
        .taking
        .subscribe()
        .wait_for(|taking| *taking)
        .await
        .is_ok();
    if !taken {
        return;
    }
    let introduced = stream.introduced();
    let (lane, asked, backlog) = match admitted(&shared, &from, &hello, introduced) {
        Ok(admitted) => admitted,
        Err(refusal) => return refuse(stream, &from, &hello.lane, refusal).await,
    };
    let Ok(room) = backlog.try_reserve() else {
        return refuse(stream, &from, &hello.lane, Refusal::BacklogFull).await;
    };
    let own = !hello.relayed && !introduced;
    let validator = own && shared.members.validator(&from);
    let class = capped(claimed(asked, validator), lane.cap);
    let taken = async {
        stream.write_u8(TAKEN).await?;
        stream.flush().await
    };
    if let Err(error) = taken.await {
        tracing::debug!(target: "ducktape::halo", %from, lane = %hello.lane, %error, "halo could not tell a stream's opener it was taken");
        return;
    }
    room.send(Inbound {
        from: from.clone(),
        relayed: hello.relayed,
        introduced,
        class,
        meta: hello.meta,
        stream: shared
            .pacer
            .pace(stream, class)
            .measured(shared.meter(&lane.name, &from)),
    });
}

fn admitted<T: Transport>(
    shared: &Shared<T>,
    from: &PublicKey,
    hello: &Hello,
    introduced: bool,
) -> Result<(Lane, Class, Backlog<T::Stream>), Refusal> {
    let lane = shared.called(&hello.lane).ok_or(Refusal::NoLane)?;
    let class = hello.class.map_err(|_| Refusal::NoClass)?;
    let own = !hello.relayed && !introduced;
    let seated = own && shared.members.seated(from);
    let open = lane.cap != Class::Critical || seated;
    if !open {
        return Err(Refusal::CriticalUnseated);
    }
    let bound = shared
        .streams
        .lock()
        .expect("the streams lock is never poisoned");
    let binding = bound.get(&lane.name).ok_or(Refusal::Unbound)?;
    let unrelayed = hello.relayed && !binding.takes.relayed;
    if unrelayed {
        return Err(Refusal::Unrelayed);
    }
    let unintroduced = introduced && !binding.takes.introduced;
    if unintroduced {
        return Err(Refusal::Introduced);
    }
    Ok((lane, class, binding.backlog.clone()))
}

async fn refuse<S: AsyncWrite + Unpin>(
    mut stream: S,
    from: &PublicKey,
    lane: &Called,
    refusal: Refusal,
) {
    let told = async {
        stream.write_u8(refusal as u8).await?;
        stream.flush().await
    };
    let told = told.await.is_ok();
    tracing::debug!(target: "ducktape::halo", %from, %lane, reason = refusal.reason(), %refusal, told, "halo refused a stream");
}

async fn read_hello<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<Hello> {
    let lane = Called::read(stream).await?;
    let told = stream.read_u8().await?;
    let relayed = told & RELAYED != 0;
    let class = Class::try_from(told & !RELAYED);
    let len = usize::from(stream.read_u16_le().await?);
    let mut meta = vec![0; len];
    stream.read_exact(&mut meta).await?;
    Ok(Hello {
        lane,
        relayed,
        class,
        meta,
    })
}

async fn write_hello<S: AsyncWrite + Unpin>(
    stream: &mut S,
    lane: &Called,
    class: Class,
    meta: &[u8],
    relayed: bool,
) -> Result<(), Error> {
    let Ok(len) = u16::try_from(meta.len()) else {
        return Err(Error::Io(std::io::Error::other(
            "the hello's meta is longer than its u16 length field",
        )));
    };
    let mut hello = Vec::with_capacity(4 + meta.len());
    lane.write(&mut hello);
    let relayed = if relayed { RELAYED } else { 0 };
    hello.push(u8::from(class) | relayed);
    hello.extend_from_slice(&len.to_le_bytes());
    hello.extend_from_slice(meta);
    stream.write_all(&hello).await?;
    Ok(())
}

async fn opened<T: Transport>(
    shared: &Shared<T>,
    name: &str,
    to: &PublicKey,
    class: Class,
    meta: &[u8],
    relayed: bool,
) -> Result<Paced<T::Stream>, Error> {
    let meter = shared.meter(name, to);
    match open_stream(shared, name, to, class, meta, relayed).await {
        Ok(stream) => Ok(stream.measured(meter)),
        Err(error) => {
            meter.open_failures(1);
            Err(error)
        }
    }
}

async fn open_stream<T: Transport>(
    shared: &Shared<T>,
    name: &str,
    to: &PublicKey,
    class: Class,
    meta: &[u8],
    relayed: bool,
) -> Result<Paced<T::Stream>, Error> {
    let Some(lane) = shared.named(name) else {
        return Err(Error::NoLane(name.to_owned()));
    };
    let called = shared.called_at(to, &lane).await?;
    let (stream, told) = loop {
        let mut stream = shared.transport.connect(to).await?;
        match asked(&mut stream, &called, class, meta, relayed).await {
            Ok(told) => break (stream, told),
            Err(error) => {
                let outlived = shared.transport.outlived(to, stream).await;
                if !outlived {
                    return Err(error);
                }
            }
        }
    };
    match told {
        TAKEN => Ok(shared.pacer.pace(stream, capped(class, lane.cap))),
        told => match Refusal::told(told) {
            Some(reason) => Err(Error::Refused {
                member: to.clone(),
                reason,
            }),
            None => Err(Error::Untold {
                member: to.clone(),
                told,
            }),
        },
    }
}

async fn asked<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    called: &Called,
    class: Class,
    meta: &[u8],
    relayed: bool,
) -> Result<u8, Error> {
    write_hello(stream, called, class, meta, relayed).await?;
    stream.flush().await?;
    Ok(stream.read_u8().await?)
}

pub struct Streams<T: Transport> {
    shared: Arc<Shared<T>>,
    name: String,
    inbound: tokio::sync::Mutex<mpsc::Receiver<Inbound<T::Stream>>>,
}

impl<T: Transport> Streams<T> {
    pub async fn open(
        &self,
        to: &PublicKey,
        class: Class,
        meta: &[u8],
    ) -> Result<Paced<T::Stream>, Error> {
        opened(&self.shared, &self.name, to, class, meta, false).await
    }

    /// Whether `key` is away, as [`Transport::away`] has it.
    pub fn away(&self, key: &PublicKey) -> bool {
        self.shared.transport.away(key)
    }

    pub async fn accept(&self) -> Option<Inbound<T::Stream>> {
        self.inbound.lock().await.recv().await
    }

    /// Whether the table lists this lane enabled right now.
    pub fn served(&self) -> bool {
        self.shared.named(&self.name).is_some()
    }

    /// Fires whenever the table is replaced, so a binding reconciles its lane's served state.
    pub fn served_changed(&self) -> watch::Receiver<()> {
        self.shared.served.subscribe()
    }
}

impl<T: Transport> Drop for Streams<T> {
    fn drop(&mut self) {
        if let Ok(mut bound) = self.shared.streams.lock() {
            bound.remove(&self.name);
        }
    }
}

async fn demuxing<T: Transport>(shared: Arc<Shared<T>>) {
    while let Some((from, frame)) = shared.transport.recv_datagram().await {
        let Some((called, payload)) = Called::split(&frame) else {
            continue;
        };
        let Some(lane) = shared.called(&called) else {
            continue;
        };
        let open = lane.cap != Class::Critical || shared.members.seated(&from);
        if !open {
            continue;
        }
        let queues = shared
            .datagrams
            .lock()
            .expect("the datagrams lock is never poisoned")
            .get(&lane.name)
            .cloned();
        let Some(queues) = queues else {
            continue;
        };
        let meter = shared.meter(&lane.name, &from);
        meter.bytes_received(payload.len() as u64);
        meter.datagrams_received(1);
        let dropped = queues.push(from, payload.to_vec());
        if dropped {
            meter.datagrams_dropped(1);
        }
    }
}

pub struct Datagrams<T: Transport> {
    shared: Arc<Shared<T>>,
    name: String,
    queues: Arc<Queues>,
}

impl<T: Transport> Datagrams<T> {
    pub async fn send(&self, to: &PublicKey, payload: &[u8]) -> Result<(), Error> {
        let meter = self.shared.meter(&self.name, to);
        let sent = self.send_datagram(to, payload).await;
        match &sent {
            Ok(()) => {
                meter.bytes_sent(payload.len() as u64);
                meter.datagrams_sent(1);
            }
            Err(_) => meter.datagram_failures(1),
        }
        sent
    }

    async fn send_datagram(&self, to: &PublicKey, payload: &[u8]) -> Result<(), Error> {
        let Some(lane) = self.shared.named(&self.name) else {
            return Err(Error::NoLane(self.name.clone()));
        };
        let called = self.shared.called_at(to, &lane).await?;
        let mut frame = Vec::with_capacity(1 + payload.len());
        called.write(&mut frame);
        frame.extend_from_slice(payload);
        self.shared
            .transport
            .send_datagram(to, Bytes::from(frame))
            .await
    }

    pub async fn recv(&self) -> (PublicKey, Vec<u8>) {
        self.queues.recv().await
    }

    /// Waits for one datagram, then takes every other one already queued, senders in turn.
    pub async fn recv_batch(&self) -> Vec<(PublicKey, Vec<u8>)> {
        let mut batch = vec![self.queues.recv().await];
        while let Some(datagram) = self.queues.take() {
            batch.push(datagram);
        }
        batch
    }

    pub fn dropped(&self) -> u64 {
        self.queues.dropped.load(Ordering::Relaxed)
    }
}

impl<T: Transport> Drop for Datagrams<T> {
    fn drop(&mut self) {
        if let Ok(mut bound) = self.shared.datagrams.lock() {
            bound.remove(&self.name);
        }
    }
}

struct Queues {
    per_sender: usize,
    waiting: Mutex<Waiting>,
    ready: Notify,
    dropped: AtomicU64,
}

#[derive(Default)]
struct Waiting {
    by: HashMap<PublicKey, VecDeque<Vec<u8>>>,
    turn: VecDeque<PublicKey>,
}

impl Queues {
    fn new(per_sender: usize) -> Queues {
        Queues {
            per_sender,
            waiting: Mutex::default(),
            ready: Notify::new(),
            dropped: AtomicU64::new(0),
        }
    }

    fn push(&self, from: PublicKey, payload: Vec<u8>) -> bool {
        let mut waiting = self
            .waiting
            .lock()
            .expect("the queue lock is never poisoned");
        let queue = waiting.by.entry(from.clone()).or_default();
        let full = queue.len() >= self.per_sender;
        if full {
            queue.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        queue.push_back(payload);
        let fresh = queue.len() == 1;
        if fresh {
            waiting.turn.push_back(from);
        }
        drop(waiting);
        self.ready.notify_one();
        full
    }

    fn take(&self) -> Option<(PublicKey, Vec<u8>)> {
        let mut waiting = self
            .waiting
            .lock()
            .expect("the queue lock is never poisoned");
        let from = waiting.turn.pop_front()?;
        let queue = waiting
            .by
            .get_mut(&from)
            .expect("a sender in turn has a queue");
        let payload = queue.pop_front().expect("a sender in turn has a datagram");
        let more = !queue.is_empty();
        if more {
            waiting.turn.push_back(from.clone());
        } else {
            waiting.by.remove(&from);
        }
        Some((from, payload))
    }

    async fn recv(&self) -> (PublicKey, Vec<u8>) {
        loop {
            let ready = self.ready.notified();
            if let Some(datagram) = self.take() {
                return datagram;
            }
            ready.await;
        }
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::{Signer as _, ed25519::PrivateKey};

    use super::*;

    #[test]
    fn a_sender_past_its_queue_loses_its_oldest_and_the_others_keep_their_turn() {
        let queues = Queues::new(2);
        let loud = PrivateKey::from_seed(1).public_key();
        let quiet = PrivateKey::from_seed(2).public_key();
        queues.push(loud.clone(), vec![1]);
        queues.push(quiet.clone(), vec![9]);
        queues.push(loud.clone(), vec![2]);
        queues.push(loud.clone(), vec![3]);
        assert_eq!(queues.dropped.load(Ordering::Relaxed), 1);
        assert_eq!(queues.take(), Some((loud.clone(), vec![2])));
        assert_eq!(queues.take(), Some((quiet, vec![9])));
        assert_eq!(queues.take(), Some((loud, vec![3])));
        assert_eq!(queues.take(), None);
    }
}
