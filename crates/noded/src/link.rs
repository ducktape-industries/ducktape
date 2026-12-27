// The p2p mesh's connections: the runtime's own, or the node's, which arrive at the port it was handed or are dialed from here. Each is read and written in pieces so a link dies after a stretch with no bytes moving, never while a long message is still moving.
// `Mesh::start` hands `Linked` to commonware p2p in place of the runtime context, so commonware's one bind takes that port.
// One that arrives counts among the node's connections until the mesh speaks to it as to a member, and is the node's own work from then on.
// How many the mesh had and the bytes they carried is counted here alone, for `/metrics` (`Counts`).

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::{Pin, pin};
use std::sync::Arc;

use arc_swap::ArcSwapOption;
use std::time::{Duration, SystemTime};

use commonware_runtime::signal::Signal;
use commonware_runtime::telemetry::metrics::{Counter, Metric, Registered, raw};
use commonware_runtime::{
    Clock, Error, Handle, IoBufs, Metrics, Name, Network, Resolver, SinkOf, Spawner, StreamOf,
    Supervisor,
};
use connections::{Connections, Held, Kept, Moving};
use futures::future::{Either, select};
use governor::clock::{Clock as GovernorClock, ReasonablyRealtime};
use rand_core::{TryCryptoRng, TryRng};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::handshake;
use crate::transport::Duplex;

const PIECE_BYTES: usize = 64 << 10;

pub struct Linked<E> {
    context: E,
    idle: Duration,
    sockets: Sockets,
    counts: Counts,
}

/// What every connection of the mesh adds to, whichever side dialed it and whichever door it came by.
#[derive(Clone)]
struct Counts {
    dialed: Counter,
    arrived: Counter,
    bytes_in: Counter,
    bytes_out: Counter,
}

impl Counts {
    fn of(context: &impl Metrics) -> Counts {
        let counter = |name, help| context.register(name, help, raw::Counter::default());
        Counts {
            dialed: counter(
                "connections_dialed",
                "connections dialed to members, those no member answered too",
            ),
            arrived: counter(
                "connections_arrived",
                "connections that reached the mesh, strangers' too",
            ),
            bytes_in: counter("bytes_in", "bytes read from the mesh's connections"),
            bytes_out: counter("bytes_out", "bytes written to the mesh's connections"),
        }
    }
}

/// Whose sockets a mesh meets its members over: its runtime's, or the node's, which hold little
/// ahead of a vote. A node hands its port, there until commonware binds it; every child of a
/// `Linked` shares it.
#[derive(Clone)]
enum Sockets {
    Runtime,
    Node(Arc<ArcSwapOption<Port>>),
}

/// Where connections of the mesh arrive: its own listener, bound, and whatever else carries them here.
pub struct Port {
    listener: std::net::TcpListener,
    carried: mpsc::UnboundedReceiver<Arrived>,
    connections: Arc<Connections>,
}

/// Hands the mesh what reached this node by another door.
#[derive(Clone)]
pub struct Carrying(mpsc::UnboundedSender<Arrived>);

/// The bytes of an arrival, whose halves the mesh reads and writes from tasks of their own.
pub type Wire = Pin<Box<dyn Duplex + Sync>>;

/// A connection of the mesh's, whichever door it came by.
pub struct Arrived {
    pub address: SocketAddr,
    pub stream: Wire,
    /// Its place among the node's connections; nothing for one inside a halo link, which has its own.
    pub held: Option<Held>,
}

impl Port {
    pub fn new(listener: std::net::TcpListener, connections: Arc<Connections>) -> (Port, Carrying) {
        let (carrying, carried) = mpsc::unbounded_channel();
        let port = Port {
            listener,
            carried,
            connections,
        };
        (port, Carrying(carrying))
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// The port at work, whose listener must be bound at `socket`.
    fn arriving(self, socket: SocketAddr) -> Result<Arriving, Error> {
        let bound = self.local_addr().map_err(|_| Error::BindFailed)?;
        if bound != socket {
            return Err(Error::BindFailed);
        }
        let listener = crate::transport::served(self.listener).map_err(|_| Error::BindFailed)?;
        Ok(Arriving {
            listener,
            carried: self.carried,
            connections: self.connections,
        })
    }
}

impl Carrying {
    /// A mesh that is gone drops it.
    pub fn carry(&self, arrived: Arrived) {
        let _ = self.0.send(arrived);
    }
}

struct Arriving {
    listener: tokio::net::TcpListener,
    carried: mpsc::UnboundedReceiver<Arrived>,
    connections: Arc<Connections>,
}

impl Arriving {
    /// Lets those the one before made room for close first, so no burst opens files past the room.
    async fn next(&mut self) -> Result<Arrived, Error> {
        tokio::task::yield_now().await;
        tokio::select! {
            accepted = self.listener.accept() => {
                let (stream, address) = accepted.map_err(|_| Error::Closed)?;
                let held = self.connections.open(1);
                Ok(Arrived {
                    address,
                    stream: Box::pin(Moving::new(settled(stream), held.clone())),
                    held: Some(held),
                })
            }
            Some(carried) = self.carried.recv() => Ok(carried),
        }
    }
}

impl Arrived {
    fn halves(self) -> (Written, Read) {
        let Arrived { stream, held, .. } = self;
        let buffer = held.as_ref().map(|held| held.keeps(PIECE_BYTES as u64));
        let (read, write) = tokio::io::split(stream);
        let written = Written {
            sink: write,
            bytes: 0,
            stranger: held,
        };
        let read = Read {
            stream: BufReader::with_capacity(PIECE_BYTES, read),
            _buffer: buffer,
        };
        (written, read)
    }
}

pub struct Listener<L, C> {
    inner: Door<L>,
    clock: C,
    idle: Duration,
    counts: Counts,
}

/// Where a listener accepts: the runtime's own socket, or the port the node was handed.
enum Door<L> {
    Runtime(L),
    Handed(Arriving),
}

/// One end of a connection: the runtime's own, or one that arrived at the handed port.
pub enum Half<R, T> {
    Runtime(R),
    Handed(T),
}

pub struct Written {
    sink: WriteHalf<Wire>,
    bytes: usize,
    /// Its place among the node's connections, until the mesh writes to it as to a member.
    stranger: Option<Held>,
}

pub struct Read {
    stream: BufReader<ReadHalf<Wire>>,
    _buffer: Option<Kept>,
}

impl Written {
    async fn write(&mut self, mut bufs: IoBufs) -> io::Result<()> {
        self.bytes = self.bytes.saturating_add(bufs.len());
        let to_a_member = self.bytes > handshake::answer_bytes();
        if let Some(held) = self.stranger.take_if(|_| to_a_member) {
            held.ours();
        }
        self.sink.write_all_buf(&mut bufs).await?;
        self.sink.flush().await
    }
}

pub struct Sink<S, C> {
    inner: S,
    clock: C,
    idle: Duration,
    bytes: Counter,
}

pub struct Stream<S, C> {
    inner: S,
    clock: C,
    idle: Duration,
    bytes: Counter,
}

impl<E: Metrics> Linked<E> {
    pub fn new(context: E, idle: Duration) -> Linked<E> {
        Linked::over(context, idle, Sockets::Runtime)
    }

    /// A `Linked` over the node's own sockets, whose bind takes `port`, which the caller bound.
    pub fn handing(context: E, idle: Duration, port: Port) -> Linked<E> {
        let handed = Arc::new(ArcSwapOption::from_pointee(port));
        Linked::over(context, idle, Sockets::Node(handed))
    }

    fn over(context: E, idle: Duration, sockets: Sockets) -> Linked<E> {
        Linked {
            counts: Counts::of(&context),
            context,
            idle,
            sockets,
        }
    }
}

impl<E> Linked<E> {
    fn map(self, f: impl FnOnce(E) -> E) -> Linked<E> {
        Linked {
            context: f(self.context),
            idle: self.idle,
            sockets: self.sockets,
            counts: self.counts,
        }
    }

    fn with(&self, context: E) -> Linked<E> {
        Linked {
            context,
            idle: self.idle,
            sockets: self.sockets.clone(),
            counts: self.counts.clone(),
        }
    }
}

async fn moving<T, C: Clock>(
    clock: &C,
    idle: Duration,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    match select(pin!(work), pin!(clock.sleep(idle))).await {
        Either::Left((moved, _)) => moved,
        Either::Right(((), _)) => Err(Error::Timeout),
    }
}

fn wrapped<S, T, C: Supervisor>(
    (sink, stream): (S, T),
    clock: &C,
    idle: Duration,
    counts: &Counts,
) -> (Sink<S, C>, Stream<T, C>) {
    let sink = Sink {
        inner: sink,
        clock: clock.child("sink"),
        idle,
        bytes: counts.bytes_out.clone(),
    };
    let stream = Stream {
        inner: stream,
        clock: clock.child("stream"),
        idle,
        bytes: counts.bytes_in.clone(),
    };
    (sink, stream)
}

impl<E: Network + Clock + Supervisor> Network for Linked<E> {
    type Listener = Listener<E::Listener, E>;

    async fn bind(&self, socket: SocketAddr) -> Result<Self::Listener, Error> {
        let inner = match &self.sockets {
            Sockets::Runtime => Door::Runtime(self.context.bind(socket).await?),
            Sockets::Node(handed) => {
                let port = handed.swap(None).and_then(Arc::into_inner);
                Door::Handed(port.ok_or(Error::BindFailed)?.arriving(socket)?)
            }
        };
        Ok(Listener {
            inner,
            clock: self.context.child("listener"),
            idle: self.idle,
            counts: self.counts.clone(),
        })
    }

    async fn dial(&self, socket: SocketAddr) -> Result<(SinkOf<Self>, StreamOf<Self>), Error> {
        let dialed = match &self.sockets {
            Sockets::Runtime => {
                let (sink, stream) = self.context.dial(socket).await?;
                (Half::Runtime(sink), Half::Runtime(stream))
            }
            Sockets::Node(_) => {
                let stream = TcpStream::connect(socket).await;
                let stream = stream.map_err(|_| Error::ConnectionFailed)?;
                let ours = Arrived {
                    address: socket,
                    stream: Box::pin(settled(stream)),
                    held: None,
                };
                let (sink, stream) = ours.halves();
                (Half::Handed(sink), Half::Handed(stream))
            }
        };
        self.counts.dialed.inc();
        Ok(wrapped(dialed, &self.context, self.idle, &self.counts))
    }
}

/// A connection of the node's own for the mesh: prompt, and closed with no linger, as the runtime
/// closes its own.
fn settled(stream: TcpStream) -> TcpStream {
    if let Err(error) = crate::transport::prompt(&stream) {
        tracing::debug!(target: "ducktape::mesh", %error, "a link keeps its delay");
    }
    if let Err(error) = stream.set_zero_linger() {
        tracing::debug!(target: "ducktape::mesh", %error, "a link keeps its linger");
    }
    stream
}

impl<L: commonware_runtime::Listener, C: Clock + Supervisor> commonware_runtime::Listener
    for Listener<L, C>
{
    type Sink = Sink<Half<L::Sink, Written>, C>;
    type Stream = Stream<Half<L::Stream, Read>, C>;

    async fn accept(&mut self) -> Result<(SocketAddr, Self::Sink, Self::Stream), Error> {
        let (address, sink, stream) = match &mut self.inner {
            Door::Runtime(listener) => {
                let (address, sink, stream) = listener.accept().await?;
                (address, Half::Runtime(sink), Half::Runtime(stream))
            }
            Door::Handed(arriving) => {
                let arrived = arriving.next().await?;
                let address = arrived.address;
                let (sink, stream) = arrived.halves();
                (address, Half::Handed(sink), Half::Handed(stream))
            }
        };
        self.counts.arrived.inc();
        let (sink, stream) = wrapped((sink, stream), &self.clock, self.idle, &self.counts);
        Ok((address, sink, stream))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        match &self.inner {
            Door::Runtime(listener) => listener.local_addr(),
            Door::Handed(arriving) => arriving.listener.local_addr(),
        }
    }
}

impl<R: commonware_runtime::Sink> commonware_runtime::Sink for Half<R, Written> {
    async fn send(&mut self, bufs: impl Into<IoBufs> + Send) -> Result<(), Error> {
        match self {
            Half::Runtime(sink) => sink.send(bufs).await,
            Half::Handed(written) => written
                .write(bufs.into())
                .await
                .map_err(|_| Error::SendFailed),
        }
    }
}

impl<R: commonware_runtime::Stream> commonware_runtime::Stream for Half<R, Read> {
    async fn recv(&mut self, len: usize) -> Result<IoBufs, Error> {
        match self {
            Half::Runtime(stream) => stream.recv(len).await,
            Half::Handed(read) => {
                let mut buf = vec![0; len];
                read.stream
                    .read_exact(&mut buf)
                    .await
                    .map_err(|_| Error::RecvFailed)?;
                Ok(IoBufs::from(buf))
            }
        }
    }

    fn peek(&self, max_len: usize) -> &[u8] {
        match self {
            Half::Runtime(stream) => stream.peek(max_len),
            Half::Handed(read) => {
                let buffered = read.stream.buffer();
                &buffered[..buffered.len().min(max_len)]
            }
        }
    }
}

impl<S: commonware_runtime::Sink, C: Clock> commonware_runtime::Sink for Sink<S, C> {
    async fn send(&mut self, bufs: impl Into<IoBufs> + Send) -> Result<(), Error> {
        let mut unsent = bufs.into();
        while !unsent.is_empty() {
            let piece = unsent.split_to(unsent.len().min(PIECE_BYTES));
            let bytes = piece.len() as u64;
            moving(&self.clock, self.idle, self.inner.send(piece)).await?;
            self.bytes.inc_by(bytes);
        }
        Ok(())
    }
}

impl<S: commonware_runtime::Stream, C: Clock> commonware_runtime::Stream for Stream<S, C> {
    async fn recv(&mut self, len: usize) -> Result<IoBufs, Error> {
        let mut received = IoBufs::default();
        while received.len() < len {
            let buffered = self.inner.peek(len - received.len()).len();
            let piece = buffered.max(1);
            let bytes = moving(&self.clock, self.idle, self.inner.recv(piece)).await?;
            self.bytes.inc_by(piece as u64);
            received.append(bytes.coalesce());
        }
        Ok(received)
    }

    fn peek(&self, max_len: usize) -> &[u8] {
        self.inner.peek(max_len)
    }
}

impl<E: Supervisor> Supervisor for Linked<E> {
    fn name(&self) -> Name {
        self.context.name()
    }

    fn child(&self, label: &'static str) -> Self {
        self.with(self.context.child(label))
    }

    fn with_attribute(self, key: &'static str, value: impl std::fmt::Display) -> Self {
        self.map(|context| context.with_attribute(key, value))
    }
}

impl<E: Spawner> Spawner for Linked<E> {
    fn shared(self, blocking: bool) -> Self {
        self.map(|context| context.shared(blocking))
    }

    fn dedicated(self) -> Self {
        self.map(Spawner::dedicated)
    }

    fn spawn<F, Fut, T>(self, f: F) -> Handle<T>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let (idle, sockets, counts) = (self.idle, self.sockets, self.counts);
        self.context.spawn(move |context| {
            f(Linked {
                context,
                idle,
                sockets,
                counts,
            })
        })
    }

    fn stop(
        self,
        value: i32,
        timeout: Option<Duration>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.context.stop(value, timeout)
    }

    fn stopped(&self) -> Signal {
        self.context.stopped()
    }
}

impl<E: Metrics> Metrics for Linked<E> {
    fn register<N: Into<String>, H: Into<String>, M: Metric>(
        &self,
        name: N,
        help: H,
        metric: M,
    ) -> Registered<M> {
        self.context.register(name, help, metric)
    }

    fn encode(&self) -> String {
        self.context.encode()
    }
}

impl<E: Clock> Clock for Linked<E> {
    fn current(&self) -> SystemTime {
        self.context.current()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.context.sleep(duration)
    }

    fn sleep_until(
        &self,
        deadline: SystemTime,
    ) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.context.sleep_until(deadline)
    }
}

impl<E: Clock> GovernorClock for Linked<E> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.context.current()
    }
}

impl<E: Clock> ReasonablyRealtime for Linked<E> {}

impl<E: Resolver> Resolver for Linked<E> {
    fn resolve(&self, host: &str) -> impl Future<Output = Result<Vec<IpAddr>, Error>> + Send {
        self.context.resolve(host)
    }
}

impl<E: TryRng> TryRng for Linked<E> {
    type Error = E::Error;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        self.context.try_next_u32()
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        self.context.try_next_u64()
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        self.context.try_fill_bytes(dest)
    }
}

impl<E: TryCryptoRng> TryCryptoRng for Linked<E> {}

#[cfg(test)]
mod tests;
