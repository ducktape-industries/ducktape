mod bringing;
#[cfg(test)]
mod enrolls;

use std::collections::BTreeMap;
use std::future::Future;
use std::net::SocketAddr;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use abi::Outcome;
use abi::carrier::valset::Invite;
use abi::carrier::{self, valset};
use abi::kernel::validators::QueryPolicy;
use abi::role;
use blob::contract::Bundle;
use blob::service::Fetched;
use chain_frame::finalized::{Anchor, Certificate, validators_of};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_cryptography::{Digestible as _, Signer as _};
use commonware_p2p::authenticated::lookup::{Oracle, Receiver};
use commonware_runtime::Clock;
use commonware_runtime::Handle;
use commonware_runtime::telemetry::metrics::histogram::Buckets;
use commonware_runtime::telemetry::metrics::{Gauge, Histogram, MetricsExt as _, raw};
use commonware_utils::Acknowledgement as _;
use commonware_utils::acknowledgement::Exact;
use consensus::{
    Ancestry, Arrived, Cadence, Chain, EngineMux, Finalized, Marshal, MarshalReader, Membership,
    Network, Roster, Stores, Timeouts, Transport,
};
use disk::Damage;
use futures::StreamExt as _;
use futures::channel::mpsc;
use halo::{Class, Halo, Lane, Seat};
use halo_node::{Kept, Reached};
use host::protocol::{Schedule, governing};
use host::{Applied, Layer, Source};
use node::{Block, Frame, Node, Sequenced, Signing as _};
use node_home::adopted::{self, Due, moves};
use node_home::{Hold, KeepBlocks};
use tokio::sync::watch;

use crate::card::registering::registering;
use crate::card::whom::Introducers;
use crate::census::Asking;
use crate::changes::Changes;
use crate::exchange::Synced;
use crate::history::History;
use crate::known::{self, Known};
use crate::leaving::{self, Turn};
use crate::live;
use crate::mesh::{Mesh, Outbound, Relaying, Tracker};
use crate::newcomer;
use crate::newest_core::{self, Named, Now};
use crate::node_halo::Ending;
use crate::old_blocks::{Keeping, begin_stretches};
use crate::pool::{self, Pooling};
use crate::relay::{self, Relay};
use crate::snapshot::Placing;
use crate::source;
use crate::transport;
use crate::turns::{Keys, Turns};
use crate::view::{Current, Facts, View, Views};
use crate::writer::{self, Command, Inbox, Writer};
use crate::{Client, Context, Daemon, Endpoint, Error, Logs, Place, Result, Scheme};
use crate::{Descriptor, DescriptorChain as _, Founding, Workspace};
use bringing::{Bringing, Hearing, Raced};

const ROLE: adopted::Role = adopted::Role::Node;

type Boxed<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub(crate) type Delivery = (Arc<Block>, Exact);

type Seating<E> =
    Membership<E, Outbound<E>, Receiver<PublicKey>, Oracle<PublicKey>, Participant<E>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listen {
    pub p2p: Place,
    pub http: Place,
    pub tls: Option<SocketAddr>,
    pub halo: Place,
    /// The UDP socket desktop clients reach the live relay on over QUIC; without it they take
    /// the websocket alone.
    pub live: Option<SocketAddr>,
}

/// Every socket a node serves on, bound: what `run_on` runs on. `Listen::bind` binds them at
/// their addresses; a caller that binds them itself knows each port before the node starts.
pub struct Listeners {
    pub p2p: std::net::TcpListener,
    pub http: std::net::TcpListener,
    pub tls: Option<std::net::TcpListener>,
    pub halo: std::net::UdpSocket,
    pub live: Option<std::net::UdpSocket>,
    pub missed: Missed,
}

/// The usual address of each socket other nodes may be sent to, where another program had its port
/// as this run bound it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Missed {
    pub p2p: Option<SocketAddr>,
    pub http: Option<SocketAddr>,
    pub halo: Option<SocketAddr>,
}

impl Missed {
    /// Refuses a run where the network sends other nodes to a port this one does not have: they
    /// would meet the other program there, so the node waits for its own.
    fn nobody_is_sent_there(&self, member: &abi::kernel::validators::Member) -> Result<()> {
        let address = member.address.as_deref().and_then(|told| {
            let usual = match told.parse::<Endpoint>().ok()?.scheme {
                Scheme::Tcp => self.p2p?,
                Scheme::Ws | Scheme::Wss => self.http?,
                Scheme::Tls => return None,
            };
            Some((told, usual))
        });
        let halo = self.halo.filter(|_| !member.halo.is_empty());
        let halo = halo.map(|usual| (member.halo.as_str(), usual));
        let Some((told, usual)) = address.or(halo) else {
            return Ok(());
        };
        Err(Error::Address(format!(
            "{usual}: another program has this port, and the network sends other nodes to {told} to reach this one"
        )))
    }
}

impl Listen {
    /// Binds every socket, so one that can't be had refuses the start before the node does any work.
    pub fn bind(&self) -> Result<Listeners> {
        self.bind_over(None)
    }

    pub fn bind_over(&self, http: Option<std::net::TcpListener>) -> Result<Listeners> {
        let tcp = |flag, place: Place| named(flag, place.at(), place.tcp());
        let udp = |flag, place: Place| named(flag, place.at(), place.udp());
        let http = match http {
            Some(http) => http,
            None => tcp("--http", self.http)?,
        };
        let p2p = tcp("--listen", self.p2p)?;
        let halo = udp("--halo", self.halo)?;
        let missed = Missed {
            p2p: self.p2p.missed("listen", p2p.local_addr()?),
            http: self.http.missed("http", http.local_addr()?),
            halo: self.halo.missed("halo", halo.local_addr()?),
        };
        let (tls, live) = (self.tls.map(Place::Only), self.live.map(Place::Only));
        Ok(Listeners {
            p2p,
            http,
            tls: tls.map(|at| tcp("--tls", at)).transpose()?,
            halo,
            live: live.map(|at| udp("--live", at)).transpose()?,
            missed,
        })
    }
}

fn named<T>(flag: &str, at: SocketAddr, bound: std::io::Result<T>) -> Result<T> {
    bound.map_err(|error| Error::Address(format!("{flag} {at}: {error}")))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HaloConfig {
    pub egress_bytes_per_sec: Option<u64>,
    pub inbound_streams: NonZeroUsize,
    pub datagrams: NonZeroUsize,
    pub own: crate::OwnHalo,
    pub router_port: bool,
}

impl Default for HaloConfig {
    fn default() -> HaloConfig {
        let queues = halo::Queues::default();
        HaloConfig {
            egress_bytes_per_sec: None,
            inbound_streams: queues.inbound,
            datagrams: queues.datagrams,
            own: crate::OwnHalo::On { owner: None },
            router_port: true,
        }
    }
}

impl HaloConfig {
    pub(crate) fn on(
        &self,
        socket: std::net::UdpSocket,
        door: Option<halo::Door>,
        admission: Option<Arc<dyn halo::Admission>>,
    ) -> halo::Config {
        halo::Config {
            egress_bytes_per_sec: self.egress_bytes_per_sec,
            udp: socket.into(),
            door,
            reach: halo::Https::shared(),
            queues: self.queues(),
            admission,
            connections: halo_node::connections(),
            lanes: None,
        }
    }

    fn queues(&self) -> halo::Queues {
        halo::Queues {
            inbound: self.inbound_streams,
            datagrams: self.datagrams,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadConfig {
    pub blob_backlog: NonZeroUsize,
    pub blob_serves_in_flight: NonZeroUsize,
    pub blob_gatherers: NonZeroUsize,
    pub live_session_inbound: NonZeroUsize,
    pub live_session_outbound: NonZeroUsize,
    pub live_group_queue: NonZeroUsize,
    pub live_peer_queue: NonZeroUsize,
    pub live_lane_per_sender: NonZeroUsize,
    pub live_linger: Duration,
    pub rpc_cpus: Option<Vec<usize>>,
    pub asks_at_once: Option<NonZeroUsize>,
    pub query_fuel: Option<NonZeroU64>,
    pub proven_closes: NonZeroUsize,
    /// None where the owner said nothing.
    pub keep_blocks: Option<KeepBlocks>,
    /// The binary whose `prepare` compiles new code; a node with none prepares and signs nothing.
    pub prepares: Option<PathBuf>,
}

pub const PROVEN_CLOSES: NonZeroUsize = NonZeroUsize::new(4).unwrap();

impl Default for LoadConfig {
    fn default() -> LoadConfig {
        let blobs = blob::service::Config::default();
        let live = live::Config::default();
        LoadConfig {
            blob_backlog: blobs.backlog,
            blob_serves_in_flight: blobs.serving,
            blob_gatherers: blobs.gatherers,
            live_session_inbound: live.session_inbound,
            live_session_outbound: live.session_outbound,
            live_group_queue: live.group_queue,
            live_peer_queue: live.peer_queue,
            live_lane_per_sender: live.lane_per_sender,
            live_linger: live.linger,
            rpc_cpus: None,
            asks_at_once: None,
            query_fuel: None,
            proven_closes: PROVEN_CLOSES,
            keep_blocks: None,
            prepares: None,
        }
    }
}

impl LoadConfig {
    fn blobs(&self) -> blob::service::Config {
        blob::service::Config {
            backlog: self.blob_backlog,
            serving: self.blob_serves_in_flight,
            gatherers: self.blob_gatherers,
        }
    }

    fn live(&self) -> live::Config {
        live::Config {
            session_inbound: self.live_session_inbound,
            session_outbound: self.live_session_outbound,
            group_queue: self.live_group_queue,
            peer_queue: self.live_peer_queue,
            lane_per_sender: self.live_lane_per_sender,
            linger: self.live_linger,
        }
    }
}

pub struct Running<E: Context> {
    pub http: SocketAddr,
    pub first_halo: Option<String>,
    pub p2p: SocketAddr,
    pub daemon: Arc<Daemon<E>>,
    marshal: Option<Marshal>,
    mesh: Mesh<E>,
    pump: Handle<()>,
    halo_stop: crate::node_halo::HaloStop,
    tasks: Vec<Handle<()>>,
    rpc: crate::server::Rpc,
    router_port: Option<router_port::RouterPort>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stop {
    Asked,
    Signalled,
    HaloEnded(Ending),
}

impl Stop {
    fn reason(&self) -> &'static str {
        match self {
            Stop::Asked => "shutdown",
            Stop::Signalled => "signal",
            Stop::HaloEnded(Ending::Failed(_)) => "node_halo",
            Stop::HaloEnded(Ending::AskedAgain { .. }) => "asked_again",
        }
    }

    /// How a node stopped for this ends, by the height its state closed at. One asked to start again does so though its
    /// state would not close, as after a crash: nobody may be there to start it.
    fn ends(self, closed: Result<u64>) -> Result<()> {
        match (&closed, &self) {
            (Ok(height), _) => tracing::info!(
                target: "ducktape::node",
                event = "node_stopped",
                reason = self.reason(),
                height,
                "the node stopped taking blocks and closed its state"
            ),
            (Err(error), Stop::HaloEnded(Ending::AskedAgain { .. })) => tracing::error!(
                target: "ducktape::node",
                event = "state_unclosed",
                %error,
                "the node could not close its state; it starts again as its owner asked, as after a crash"
            ),
            (Err(_), _) => {}
        }
        match self {
            Stop::HaloEnded(Ending::AskedAgain { at }) => Err(Error::AskedAgain { at }),
            Stop::HaloEnded(Ending::Failed(why)) => closed.and(Err(Error::HaloEnded(why))),
            Stop::Asked | Stop::Signalled => closed.map(|_| ()),
        }
    }
}

impl<E: Context> Running<E> {
    pub fn rpc(&self) -> Option<tokio::runtime::Handle> {
        self.rpc.handle()
    }

    pub fn child(&self, label: &'static str) -> E {
        self.daemon.context.child(label)
    }

    pub async fn stopped(self, signalled: impl Future<Output = ()>) -> Result<()> {
        let mut down = self.daemon.shutdown.subscribe();
        let stop = tokio::select! {
            _ = down.wait_for(|down| *down) => Stop::Asked,
            () = signalled => Stop::Signalled,
            ending = crate::node_halo::ended_serving(self.daemon.node_halo.subscribe()) => {
                Stop::HaloEnded(ending)
            }
        };
        self.close(stop).await
    }

    async fn close(self, stop: Stop) -> Result<()> {
        let Running {
            daemon,
            marshal,
            mesh,
            pump,
            halo_stop,
            tasks,
            rpc,
            router_port,
            ..
        } = self;
        let giving_back = router_port.map(|port| tokio::spawn(port.given_back()));
        daemon.shutdown.send_replace(true);
        daemon.live.gone().await;
        stopping("sessions_gone");
        halo_stop.stopped().await;
        stopping("halo_stopped");
        drop(rpc);
        for task in &tasks {
            task.abort();
        }
        stopping("serving_stopped");
        let closed = daemon.writer.close().await;
        stopping("writer_closed");
        pump.abort();
        daemon.hang_up().await;
        if let Some(marshal) = marshal {
            marshal.stop().await;
            stopping("marshal_stopped");
        }
        drop(mesh);
        let hanging_up = async {
            daemon.halo.hang_up().await;
            stopping("links_closed");
        };
        let ending_activity = async {
            daemon.activity.close().await;
            stopping("activity_closed");
        };
        tokio::join!(hanging_up, ending_activity);
        let flushed = daemon.history.close();
        stopping("history_closed");
        if let Some(giving_back) = giving_back {
            giving_back.abort();
        }
        stop.ends(closed.and_then(|height| flushed.map(|()| height)))
    }
}

pub fn init<'a, E: Context>(
    context: E,
    workspace: &'a Workspace,
    founding: &'a Path,
    halo: &'a str,
) -> Boxed<'a, Result<()>> {
    Box::pin(found(context, workspace, founding, halo))
}

/// How far a join is, told as it gets there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Joining {
    /// The node asks for its seat, which the network gives as its next epoch begins.
    Seating {
        network: String,
        within: Duration,
    },
    /// The network took the node in, which receives the state, most of it before its seat comes.
    Receiving,
    Joined {
        network: String,
        height: u64,
    },
}

/// Joins through the first of `sources` that is reached, each a node of one network.
pub fn join<'a, E: Context>(
    mut context: E,
    workspace: &'a Workspace,
    sources: Vec<halo_node::Source>,
    address: Option<Endpoint>,
    halo: Option<String>,
    invite: Option<Invite>,
    told: impl Fn(Joining) + Send + 'a,
) -> Boxed<'a, Result<()>> {
    Box::pin(async move {
        let reached = sourced(&mut context, workspace, &sources).await?;
        adopt(context, workspace, reached, address, halo, invite, told).await
    })
}

pub fn enroll<'a, E: Context>(
    mut context: E,
    workspace: &'a Workspace,
    source: halo_node::Source,
    halo: Option<String>,
    invite: Option<Invite>,
) -> Boxed<'a, Result<()>> {
    Box::pin(async move {
        let sources = std::slice::from_ref(&source);
        let reached = sourced(&mut context, workspace, sources).await?;
        seated(&context, workspace, reached, halo, invite).await
    })
}

async fn sourced<E: Context>(
    context: &mut E,
    workspace: &Workspace,
    sources: &[halo_node::Source],
) -> Result<Reached> {
    let identity = workspace.identity_or_create(&mut *context)?;
    let context = context.child("source");
    let reached = halo_node::reached_any(&context, &identity, sources, workspace.dir()).await;
    let mut reached = reached.map_err(crate::node_halo::halo_failed)?;
    reached.client = reached.client.asking_as(identity);
    Ok(reached)
}

async fn seated<E: Context>(
    context: &E,
    workspace: &Workspace,
    mut reached: Reached,
    halo: Option<String>,
    invite: Option<Invite>,
) -> Result<()> {
    let identity = workspace.identity()?;
    let source = &reached.client;
    let pause = block_time(&source.status().await?);
    enrolled(context, &identity, source, pause, None, halo, invite).await?;
    let_in(&mut reached, &identity).await?;
    let member = reached.client.clone();
    let key = identity.public_key();
    let ask = || newcomer::seated(&member, key.as_ref());
    newcomer::until_answered(context, pause, ask).await?;
    Ok(())
}

/// Goes on with a node of the network that enrolled `identity`.
async fn let_in(reached: &mut Reached, identity: &PrivateKey) -> Result<()> {
    let let_in = reached.let_in().await;
    let_in.map_err(crate::node_halo::halo_failed)?;
    reached.client = reached.client.clone().asking_as(identity.clone());
    Ok(())
}

pub(crate) fn listed_before(workspace: &Workspace) -> abi::role::halo::Coordinators {
    workspace.listed_coordinators().unwrap_or_else(|error| {
        tracing::warn!(
            target: "ducktape::halo",
            event = "listed_coordinators_unread",
            %error,
            "the coordinators the network listed last do not read; they are kept again once the state opens"
        );
        abi::role::halo::Coordinators::default()
    })
}

pub(crate) fn kept_source(workspace: &Workspace) -> Result<Option<Kept>> {
    let kept = workspace.source()?.map(|text| Kept::read(&text));
    kept.transpose().map_err(crate::node_halo::halo_failed)
}

/// Runs the workspace's node on sockets the caller bound. The caller's `hold` says that it serves before it answers
/// anyone, so whoever it answers reads there that it does.
#[allow(clippy::too_many_arguments)]
pub fn run_on<'a, E: Context>(
    context: E,
    workspace: &'a Workspace,
    hold: &'a Hold,
    logs: Logs,
    web: node_home::Web,
    listeners: Listeners,
    halo: HaloConfig,
    load: LoadConfig,
    timeouts: Timeouts,
) -> Boxed<'a, Result<Running<E>>> {
    Box::pin(start(
        context, workspace, hold, logs, web, listeners, halo, load, timeouts,
    ))
}

async fn found<E: Context>(
    context: E,
    workspace: &Workspace,
    founding: &Path,
    halo: &str,
) -> Result<()> {
    let (founding, base) = Founding::read(founding)?;
    founded(context, workspace, founding, &base, Some(halo)).await
}

pub(crate) async fn founded<E: Context>(
    mut context: E,
    workspace: &Workspace,
    mut founding: Founding,
    base: &Path,
    halo: Option<&str>,
) -> Result<()> {
    let identity = workspace.identity_or_create(&mut context)?;
    if let Some(halo) = halo {
        founding.seat_halo(identity.public_key().as_ref(), halo)?;
    }
    let descriptor = founding.descriptor();
    descriptor.named()?;
    let genesis = founding.genesis(base)?;
    crate::home::clear_unfounded(workspace, &[node_home::RUNTIME])?;
    let (_, block, _) = Node::found(
        context.child("node"),
        &descriptor.network,
        workspace.dir(),
        genesis,
    )
    .await?;
    Ok(workspace.mark_founded(&descriptor, Some(&Anchor::Genesis(block)))?)
}

async fn adopt<E: Context>(
    context: E,
    workspace: &Workspace,
    mut reached: Reached,
    address: Option<Endpoint>,
    halo: Option<String>,
    invite: Option<Invite>,
    told: impl Fn(Joining) + Send,
) -> Result<()> {
    let identity = workspace.identity()?;
    let asked = reached.client.status().await?;
    let pause = block_time(&asked);
    told(Joining::Seating {
        network: asked.network,
        within: Duration::from_millis(asked.block_time_ms.saturating_mul(asked.epoch_length)),
    });
    let source = &reached.client;
    let status = enrolled(&context, &identity, source, pause, address, halo, invite).await?;
    let_in(&mut reached, &identity).await?;
    let member = reached.client.clone();
    told(Joining::Receiving);
    let descriptor = Descriptor {
        network: status.network,
        time: status.time,
        block_time_ms: status.block_time_ms,
    };
    let (kept, listed) = (reached.kept(), reached.listed());
    let place = || Placing::new(member.clone(), workspace.dir(), workspace.runtime_dir());
    let source = Synced::at(member.clone(), identity.clone(), workspace, status.time);
    let joined =
        newcomer::joined(context, workspace, &descriptor, &identity, source, place).await?;
    newcomer::marked(workspace, &descriptor, kept, listed, &joined)?;
    told(Joining::Joined {
        network: descriptor.network,
        height: joined.node.tip()?.height,
    });
    Ok(())
}

fn block_time(status: &crate::Status) -> Duration {
    Duration::from_millis(status.block_time_ms)
}

async fn enrolled<E: Context>(
    context: &E,
    identity: &PrivateKey,
    source: &Client,
    pause: Duration,
    address: Option<Endpoint>,
    halo: Option<String>,
    invite: Option<Invite>,
) -> Result<crate::Status> {
    let halo = halo.map(|halo| crate::founding::halo_address(&halo));
    let halo = halo.transpose()?.unwrap_or_default();
    let refusal_of_no_address = valset::registered_halo(&halo).err();
    let enroll = abi::encode(&carrier::Act::Valset(valset::Act::Enroll {
        address: address.as_ref().map(Endpoint::to_string),
        halo,
        invite,
    }));
    let ask = || enrolling(context.child("enroll"), identity, source, &enroll);
    let enrolled = newcomer::until_answered(context, pause, ask).await;
    enrolled.map_err(|error| match error {
        Error::Refused(refusal) if Some(&refusal) == refusal_of_no_address.as_ref() => {
            Error::NoHaloAddress
        }
        error => error,
    })
}

async fn enrolling<E: Context>(
    mut context: E,
    identity: &PrivateKey,
    source: &Client,
    enroll: &[u8],
) -> Result<crate::Status> {
    let status = source.status().await?;
    let salt = rand_core::Rng::next_u64(&mut context);
    let frame = Frame::sign(
        identity,
        status.network.as_bytes(),
        status.anchor(),
        Some(salt),
        carrier::PROGRAM,
        enroll.to_vec(),
    );
    let (_, receipt) = match source.land(&frame).await {
        Err(node_client::Error::Refused(refusal)) => return Err(Error::Refused(refusal)),
        landed => landed?,
    };
    if let Outcome::Rejected(refusal) = receipt.outcome {
        return Err(Error::Refused(refusal));
    }
    Ok(status)
}

/// The state store a workspace keeps, both halves of it.
struct StateStore {
    network: String,
    database: PathBuf,
    runtime: PathBuf,
}

impl StateStore {
    fn of(workspace: &Workspace, network: &str) -> StateStore {
        StateStore {
            network: network.to_owned(),
            database: workspace.dir().join(host::STATE_DIR),
            runtime: workspace.runtime_dir(),
        }
    }

    async fn lost(&self, damage: Damage) -> bool {
        match damage {
            Damage::None => return false,
            Damage::Found => return true,
            Damage::Suspected => {}
        }
        let (database, runtime) = (self.database.clone(), self.runtime.clone());
        let network = self.network.clone();
        let read = move || state::unreadable(&database, &runtime, &network);
        let read = crate::offload(read).await.and_then(|read| Ok(read?));
        read.unwrap_or_else(|error| {
            tracing::warn!(
                target: "ducktape::node",
                event = "state_unread",
                %error,
                "the node could not read its state store through to tell whether the disk holds it; it keeps it"
            );
            false
        })
    }

    async fn discard<E: Context>(&self, context: &E) -> Result<()> {
        state::discard(context, &self.database, &self.runtime, &self.network).await?;
        Ok(())
    }
}

/// Why a state does not open, though a member may give it again.
#[derive(Clone, Copy)]
enum Unopened {
    /// It records no height, as a stop while the node re-adopted it leaves it. What was synced of
    /// it stays, for the join to go on from.
    Unmarked,
    Damaged,
}

impl Unopened {
    fn reason(self) -> &'static str {
        match self {
            Unopened::Unmarked => "state_unmarked",
            Unopened::Damaged => "state_corrupt",
        }
    }
}

async fn opened<E: Context>(
    context: &E,
    workspace: &Workspace,
    descriptor: &Descriptor,
    beside: Vec<usize>,
    halo: &HaloConfig,
    socket: &std::net::UdpSocket,
    known: &Known,
) -> Result<Node<E>> {
    let (network, time) = (descriptor.network.clone(), descriptor.time);
    let dir = workspace.dir().to_path_buf();
    let opened = crate::cores::open_beside_blocks(
        context.child("node"),
        beside.clone(),
        move |context| async move { Node::open(context, &network, &dir, time).await },
    )
    .await?;
    let error = match opened {
        Ok(node) => return Ok(node),
        Err(error) => error,
    };
    if let Some(behind) = behind(&error) {
        let taken = taken_back(context, workspace, descriptor, beside, behind).await?;
        if let Some(node) = taken {
            return Ok(node);
        }
    }
    let store = StateStore::of(workspace, &descriptor.network);
    let unmarked = matches!(&error, node::Error::Host(host::Error::Unfounded));
    let damage = error.state_damage();
    let unopened = match unmarked {
        true => Some(Unopened::Unmarked),
        false => store.lost(damage).await.then_some(Unopened::Damaged),
    };
    let Some(unopened) = unopened else {
        return Err(error.into());
    };
    let me = workspace.identity()?.public_key();
    let leads_back = known::leads_back(workspace, me.as_ref())?;
    if !leads_back {
        return Err(error.into());
    }
    let reason = unopened.reason();
    tracing::warn!(
        target: "ducktape::node",
        event = "state_rejoining",
        reason,
        %error,
        "the state records no height, as a stop while the node re-adopted it leaves it, or fails its own checks; the node joins again from the first member that links"
    );
    match unopened {
        Unopened::Unmarked => {}
        Unopened::Damaged => store.discard(context).await?,
    }
    let runtime = workspace.runtime_dir();
    let own = Finalized::open(&context.child("kept"), &descriptor.network, &runtime).await;
    let joined = crate::rejoin::rejoined(
        context,
        workspace,
        descriptor,
        halo,
        socket,
        known,
        own.as_ref(),
    )
    .await?;
    if let Some(own) = own {
        own.close().await;
    }
    known::anchored(workspace, &joined.anchor)?;
    tracing::warn!(
        target: "ducktape::node",
        event = "state_rejoined",
        height = joined.node.tip()?.height,
        reason,
        %error,
        "the node joined its network again"
    );
    Ok(joined.node)
}

fn behind(error: &node::Error) -> Option<state::Behind> {
    match error {
        node::Error::Host(host::Error::State(state::Error::Behind(behind))) => Some(behind.clone()),
        _ => None,
    }
}

async fn taken_back<E: Context>(
    context: &E,
    workspace: &Workspace,
    descriptor: &Descriptor,
    beside: Vec<usize>,
    behind: state::Behind,
) -> Result<Option<Node<E>>> {
    let (network, time) = (descriptor.network.clone(), descriptor.time);
    let (dir, runtime) = (workspace.dir().to_path_buf(), workspace.runtime_dir());
    let state::Behind { at, reached, .. } = behind;
    let taken = crate::cores::open_beside_blocks(
        context.child("taken_back"),
        beside,
        move |context| async move {
            let own = Finalized::open(&context, &network, &runtime).await?;
            let state = context.child("state");
            let taken = statesync::taken_back(state, &network, &dir, time, &behind, &own).await;
            own.close().await;
            Some(taken)
        },
    )
    .await?;
    match taken {
        Some(Ok(node)) => {
            tracing::warn!(
                target: "ducktape::node",
                event = "state_taken_back",
                height = at,
                reached,
                "the disk lost the newest blocks of the state; the node goes on from the block it still holds and applies its own finalized blocks after it once more"
            );
            Ok(Some(node))
        }
        Some(Err(error)) => {
            tracing::warn!(
                target: "ducktape::node",
                event = "state_not_taken_back",
                height = at,
                reached,
                %error,
                "the finalized blocks this node keeps do not lead on from what is left of its state"
            );
            Ok(None)
        }
        None => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
async fn start<E: Context>(
    context: E,
    workspace: &Workspace,
    hold: &Hold,
    logs: Logs,
    web: node_home::Web,
    listeners: Listeners,
    halo: HaloConfig,
    load: LoadConfig,
    timeouts: Timeouts,
) -> Result<Running<E>> {
    let p2p = listeners.p2p.local_addr()?;
    let udp = listeners.halo.local_addr()?;
    let own_halo = halo.own;
    let mut remembered = Known::open(workspace);
    let this = open_this_node(
        &context,
        workspace,
        &listeners,
        &load,
        timeouts,
        &halo,
        &remembered,
    )
    .await?;
    let tip = this.node.tip()?;
    let root = this.node.host().root()?;
    let at_tip = epoch_at_tip(&this.node, &this.network, tip.height)?;
    let current = Arc::new(Current::new());
    let Standing {
        seats,
        lanes,
        first_halo,
    } = halo_standing(&this, udp, listeners.missed).await?;
    let views = Arc::new(Views::new(current.clone(), context.child("views")));
    let keys = Arc::new(Keys::new(views.clone()));
    let at_once = asks_at_once(&load, &this.rpc_cpus);
    let turns = Arc::new(Turns::new(at_once, keys.clone()));
    let admission = crate::admission::Founded {
        views: views.clone(),
        turns: turns.clone(),
        node: this.identity.public_key().as_ref().to_vec(),
    };
    let (door, beside) = crate::door::opened(udp, halo.router_port)?.unzip();
    let config = halo.on(listeners.halo, door, Some(Arc::new(admission)));
    let halo = halo_started(&context, &this, config, udp)?;
    let asked = beside.map(|beside| beside.asked(&this.identity, halo.outside()));
    let (halo_door, router_port) = asked.unzip();
    keys.seating(halo.members().clone());
    halo.seat(seats.clone());
    tabled(&halo, lanes.clone(), tip.height);
    let identity_key = this.identity.public_key().as_ref().to_vec();
    let (readers, _) = watch::channel(());
    let recognised = Arc::default();
    let (asking, queries) = Asking::by_the_node();
    let facts = Facts {
        descriptor: &this.descriptor,
        network: &this.network,
        identity: &identity_key,
        readers: &readers,
        recognised: &recognised,
        asking: &asking,
    };
    let base = Arc::new(View::of(&this.node, &facts, None)?);
    current.views.store(Some(base.clone()));
    let introducers = Introducers::kept(workspace.clone(), {
        let halo = halo.clone();
        move |seats| halo.coordinate(seats)
    });
    let finds = watch::Sender::new(None);
    coordinate_halo(&this.node, tip.height, &introducers, &finds).await;
    let anyone_joins = watch::Sender::new(false);
    read_who_joins(&this.node, tip.height, &anyone_joins).await;
    let founded = crate::card::began(&this.node, &this.descriptor)?;
    let source = match this.solo {
        true => None,
        false => Some(source::Source::of(&halo, workspace, this.identity.clone())?),
    };
    let began = this.node.recovery().began().cloned();
    if !this.solo {
        let trust = trust_of(
            &this.descriptor,
            &this.network,
            at_tip.epoch,
            &at_tip.validators,
        );
        remembered.keep(known::Network::of(trust, &seats, lanes));
    }
    let ThisNode {
        descriptor,
        identity,
        history,
        node,
        rpc_cpus,
        solo,
        network,
        cadence,
        voted,
    } = this;
    let EpochAtTip {
        epoch,
        validators,
        members,
        voters,
    } = at_tip;
    let blobs = blob::service::Service::start(
        halo.clone(),
        node.host().blobs().clone(),
        recorded_bundles(
            &node.host().source(),
            node.host().blobs().unsettled().listed().numbers,
        )?,
        load.blobs(),
    )?;
    let identity_role = node.host().role(role::IDENTITY)?.clone();
    let seeding = base.clone();
    node.place_tidy(crate::cores::onto_the_rpc_cpus(rpc_cpus.clone()));
    let indexed = workspace.dir().join(crate::activity::DIR);
    let lag = crate::activity::Lag {
        from: tip.height,
        epoch: network.epoch_length,
    };
    let snapshot_keeper = crate::cores::beside_blocks(rpc_cpus.clone(), {
        let dir = workspace.dir().join(crate::snapshot::DIR);
        let runtime = workspace.runtime_dir();
        move || crate::snapshot::Keeper::start(dir, runtime, crate::snapshot::reflink)
    })??;
    let activity = crate::cores::beside_blocks(rpc_cpus.clone(), move || {
        crate::activity::Index::open(&indexed, lag, move || Ok(seed_of(seeding)))
    })??;

    // the live door opens on its socket here, beside halo's, before consensus does any work
    let (shutdown, _) = watch::channel(false);
    let door = listeners
        .live
        .map(|socket| {
            let at = socket.local_addr()?;
            live::door(&identity, socket)
                .map_err(|error| Error::Address(format!("--live {at}: {error}")))
        })
        .transpose()?;
    let live = live::Relay::start(
        context.child("live"),
        identity.clone(),
        live::Network {
            id: live::Network::chain_id(&descriptor.network, &node.host().genesis()),
            genesis: node.host().genesis(),
            identity: identity_role,
            crosspond: node.host().role(role::CROSSPOND).ok().cloned(),
        },
        views,
        turns.clone(),
        halo.clone(),
        door,
        load.live(),
        shutdown.subscribe(),
    )?;

    let (port, carrying) = crate::link::Port::new(listeners.p2p, halo.connections().clone());
    let (mesh, mut tracker, marshal_lanes, engine_channels, (relay_senders, relay_receivers)) =
        Mesh::start(
            context.child("mesh"),
            identity.clone(),
            &descriptor.id(),
            port,
            members.len(),
            crate::transport::over_halo(halo.clone()),
        )?;
    if !solo {
        tracker.track(epoch, &members);
    }
    let declared = mesh.declared();
    let recorded = current.clone();
    let roster = Roster::new(descriptor.id(), Some(identity.clone()), move |epoch| {
        recorded_seats(&recorded, epoch)
    });

    let (changes, fanout) = Changes::new(network.clone());
    let (tips, _) = watch::channel(tip.height);
    let Relaying { frames, names } = relay_senders;
    let relay = Relay::new(identity.public_key(), frames, names, voters.as_ref());
    let arrived = Arrived::default();
    let pooling = pool::start(
        context.child("pool"),
        node.verified(),
        base,
        pool::Publishing {
            published: current.clone(),
            changes: changes.clone(),
        },
        relay,
        pool::Kept {
            arrived: arrived.clone(),
            posts: blobs.posts(),
        },
        tips.subscribe(),
    )?;
    let (inbox, deliveries) = mpsc::unbounded();
    let (finalized, known) = watch::channel(tip.height);
    let settling = Arc::new(crate::settling::Settling::new(
        node::Settled {
            height: tip.height,
            root: root.0,
        },
        node.host().schedule(),
    ));
    let chain = Participant {
        epoch_length: network.epoch_length,
        pool: pooling.clone(),
        inbox: inbox.clone(),
        finalized: Arc::new(finalized),
        history: history.clone(),
        settling: settling.clone(),
        heard: blobs.heard(),
    };
    let keeping = Keeping {
        set: load.keep_blocks,
        proven_closes: load.proven_closes,
        epoch_length: network.epoch_length,
    };
    let steered = match solo {
        true => None,
        false => {
            let another_votes = validators.iter().any(|key| *key != identity_key);
            let kept = kept_to(
                &network,
                tip.height,
                [
                    history.span().map(|(_, newest)| newest),
                    activity.held_through_at_open(),
                ],
            );
            let stores = match another_votes {
                true => {
                    let runtime = workspace.runtime_dir();
                    Stores::given_again(&descriptor.network, kept, runtime)
                }
                false => Stores::alone(&descriptor.network, kept),
            };
            let marshal = Marshal::start(
                context.child("marshal"),
                stores,
                &network,
                roster.clone(),
                workspace.anchor()?,
                Transport {
                    me: identity.public_key(),
                    provider: mesh.oracle(),
                    blocker: mesh.oracle(),
                    lanes: marshal_lanes,
                    arrived: arrived.clone(),
                },
                chain.clone(),
            )
            .await?;
            let mux = EngineMux::start(context.child("lanes"), engine_channels, mesh.oracle());
            let mut membership = Membership::new(
                context.child("membership"),
                descriptor.network.clone(),
                network.clone(),
                roster,
                mux,
                &marshal,
                chain,
            );
            let standing = membership.seat(tip, root, &validators, cadence).await?;
            Some((marshal, membership, standing))
        }
    };
    let standing = steered.as_ref().map(|(_, _, standing)| standing);
    tracing::info!(
        target: "ducktape::node",
        event = "node_started",
        network = descriptor.network,
        epoch,
        solo,
        ?standing,
        build = ?node_home::build_commit(),
        block_time_ms = cadence.block_time_ms(),
        leader_timeout_ms = cadence.leader_timeout().as_millis() as u64,
        certification_timeout_ms = cadence.certification_timeout().as_millis() as u64,
        timeout_retry_ms = cadence.timeout_retry().as_millis() as u64,
        link_timeout_ms = crate::mesh::LINK_TIMEOUT.as_millis() as u64,
        ping_frequency_ms = crate::mesh::PING_FREQUENCY.as_millis() as u64,
        "the node is up"
    );

    let writing = context.child("writer");
    let tally = Tally::registered(&writing);
    let (writer, commands) = Writer::new(tally.queued.clone());
    let (answered, answers) = tokio::sync::mpsc::unbounded_channel();
    let (worked, blocks) = tokio::sync::mpsc::unbounded_channel();
    let (reads, reads_heard) = tokio::sync::mpsc::unbounded_channel();
    let (sessions, sessions_heard) = tokio::sync::mpsc::unbounded_channel();
    let halo_self = watch::Sender::new(crate::halo_self::first(&halo));
    let founding_open = {
        let mut founding = context.child("founding");
        crate::founder::Open::read(&context, workspace, rand_core::Rng::next_u64(&mut founding))?
    };
    let founder = founding_open
        .as_ref()
        .map(|(_, record)| record.founder().to_vec());
    let halo_cpus = rpc_cpus.clone();
    let node_halo = watch::Sender::new(crate::node_halo::NodeHalo::Unlisted);
    let halo_lane = crate::halo::bind(halo.plane())?;
    let (solo_handle, driving) = match solo {
        true => {
            let (handle, driving) = crate::fork::solo(pooling.clone(), inbox, tip);
            (Some(handle), Some(driving))
        }
        false => (None, None),
    };
    let crosspond = crate::crosspond::Closes::load(history.clone(), load.proven_closes)?;
    crosspond.hold_reopened(&node);
    let daemon = Arc::new(Daemon {
        introducers,
        finds,
        anyone_joins,
        founded,
        found: watch::Sender::new(None),
        context: context.child("daemon"),
        current,
        readers,
        recognised,
        writer,
        pool: pooling,
        arrived,
        changes,
        descriptor: descriptor.clone(),
        network,
        identity: identity_key,
        loans: Arc::new(crate::loans::Loans::new(tips.subscribe())),
        turns,
        holds: statesync::Holds::default(),
        holds_ended: Default::default(),
        http: Default::default(),
        spending: Default::default(),
        snapshots: snapshot_keeper.lender(),
        history,
        recent: crate::blocks::Recent::new(),
        slowed: crate::health::Slowed::new(),
        every: crate::work::Every::new(),
        asked: Default::default(),
        started: crate::health::Started {
            at_ms: context.date_ms(),
            height: tip.height,
        },
        dir: workspace.dir().to_path_buf(),
        web,
        voted_page: watch::Sender::new(node.host().adopted_web()?),
        activity,
        logs,
        shutdown,
        tips,
        finalized: known.clone(),
        held: steered.as_ref().map(|(marshal, ..)| marshal.held()),
        votes: steered
            .as_ref()
            .map_or_else(consensus::Votes::default, |(_, membership, _)| {
                membership.votes().clone()
            }),
        blobs,
        halo,
        live,
        crosspond,
        settling,
        answered,
        asking,
        worked,
        reads,
        sessions,
        key: identity.clone(),
        catalog: crate::catalog::online::Online::new(
            node_home::release::Channel::of_this_build(),
            workspace.dir(),
        ),
        founding: founding_open.as_ref().map(|(open, _)| open.clone()),
        mesh: carrying,
        leaves: watch::Sender::new(None),
        halo_self,
        halo_door,
        node_halo,
        doors: halo_node::Doors::default(),
        halo_lane,
        solo: solo_handle,
    });
    crate::placing::place(&daemon);
    tokio::spawn({
        let catalog = daemon.catalog.clone();
        async move { catalog.settled().await }
    });
    let first = steered.as_ref().map(|(marshal, _, _)| marshal.anchor());
    let ahead = steered
        .as_ref()
        .map(|(_, membership, _)| membership.ahead());
    if let Some(Anchor::Genesis(genesis)) = first
        && tip.height == 0
    {
        daemon
            .record_unrecorded(&node, genesis, genesis.digest(), None)
            .await?;
    }
    let (marshal, consensus) = match steered {
        Some((marshal, membership, _)) => {
            let consensus = Consensus {
                timeouts,
                finalized: marshal.reader(),
                membership,
                snapshots: crate::snapshot::Snapshots::new(
                    workspace.dir().join(crate::snapshot::DIR),
                    workspace.runtime_dir(),
                    crate::snapshot::reflink,
                    snapshot_keeper,
                    known,
                    daemon.network.epoch_length,
                ),
            };
            (Some(marshal), Some(consensus))
        }
        None => (None, None),
    };
    let anchor = match &consensus {
        Some(consensus) => consensus.finalized.anchor(tip).await,
        None => None,
    };
    let finalized = consensus
        .as_ref()
        .map(|consensus| consensus.finalized.clone());
    if let Some(finalized) = &finalized {
        if daemon.network.closes_an_epoch(tip.height) {
            daemon
                .history
                .protocol_close(&node, &daemon.network, &descriptor)?
                .await?;
        }
        daemon
            .history
            .recover_protocol(finalized, tip.height)
            .await?;
    }
    published(&node, &daemon, anchor);
    if let Some(head) = daemon.head(tip.height).await? {
        daemon.opened(head);
    }

    let mut following = Following::default();
    awaits(
        &daemon,
        &node,
        workspace,
        source.as_ref(),
        voted,
        &mut following,
    )?;
    let (stranded, strands) = watch::channel(None);
    let fills = watch::Sender::new(true);
    let may_fill = fills.subscribe();
    let streams = Arc::<crate::fill::Streams>::default();
    let pump = writer::own_thread(&context).spawn({
        let writing = Writing {
            daemon: daemon.clone(),
            node,
            commands,
            consensus,
            tracker,
            tally,
            source: source.clone(),
            known: remembered,
            strands,
            query_fuel: load.query_fuel.map(NonZeroU64::get),
            rpc_cpus,
            unmarked: None,
            began: tip.height,
            ended: None,
            following,
            streams: streams.clone(),
            fills,
            taken_over: None,
            workspace: workspace.clone(),
            housekeeping: Housekeeping::Owed,
            keeping,
        };
        move |_| write(writing, deliveries)
    });
    let http = listeners.http.local_addr()?;
    workspace.write_http(http)?;
    let tls = match listeners.tls {
        Some(socket) => Some((transport::served(socket)?, transport::acceptor()?)),
        None => None,
    };
    hold.serving()?;
    crate::page::announced(&daemon.web, &daemon.voted_page.borrow(), &daemon);
    let rpc = crate::server::Rpc::start(
        daemon.clone(),
        listeners.http,
        fanout,
        answers,
        queries,
        blocks,
        load.rpc_cpus,
    )?;
    if let (Some(blocks), Some(handle)) = (finalized, rpc.handle()) {
        let runtime = workspace.runtime_dir();
        handle.spawn(crate::old_blocks::letting_go(
            blocks,
            daemon.clone(),
            keeping,
            runtime,
        ));
    }
    if let (Some(source), Some(handle)) = (source, rpc.handle()) {
        handle.spawn(crate::retain::hold(daemon.clone(), source.clone()));
        if let Some(ahead) = ahead {
            let (daemon, source) = (daemon.clone(), source.clone());
            handle.spawn(crate::behind::watching(daemon, source, ahead, stranded));
        }
        if let Some(first) = began {
            let history = daemon.history.clone();
            handle.spawn(crate::history::gathering(history, first, source.clone()));
        }
        handle.spawn(crate::fill::filling(
            daemon.clone(),
            source,
            streams,
            at_once,
            may_fill,
        ));
    }
    let relayed = rpc.handle().map(|asks| {
        let daemon = daemon.clone();
        let serving = move |_| relay::serve(daemon, relay_receivers, asks);
        context.child("relay").spawn(serving)
    });
    if let Some(handle) = rpc.handle() {
        crate::halo::spawn(daemon.clone(), handle);
    }
    if let Some(handle) = rpc.handle() {
        crate::reads::spawn(daemon.clone(), &handle, reads_heard);
    }
    if let Some(handle) = rpc.handle() {
        handle.spawn(crate::speaks::speaking(
            daemon.clone(),
            declared,
            workspace.clone(),
        ));
    }
    let leading = crate::sessions::spawn(daemon.clone(), sessions_heard);
    let preparing = load
        .prepares
        .map(|binary| crate::preparing::spawn(daemon.clone(), binary));
    let dialing = context.child("halo_self").spawn({
        let daemon = daemon.clone();
        move |_| crate::halo_self::dialing(daemon)
    });
    let halo_stop = crate::node_halo::HaloStop::unasked();
    let node_halo = context.child("node_halo").spawn({
        let daemon = daemon.clone();
        let kept = crate::node_halo::Kept {
            workspace: workspace.clone(),
            own: own_halo,
            founder,
            cpus: halo_cpus,
            node: halo_node::reachable_base(http),
            bound: udp,
            stop: halo_stop.clone(),
        };
        move |_| crate::node_halo::running(daemon, kept)
    });
    let browsers = context.child("browsers").spawn({
        let daemon = daemon.clone();
        let node = halo_node::reachable_base(http);
        move |context| crate::browsers::meeting(context, daemon, node)
    });
    let registering = context.child("registering").spawn({
        let daemon = daemon.clone();
        move |_| async move {
            let finds = daemon.finds.subscribe();
            let tips = daemon.tips.subscribe();
            registering(&*daemon, &daemon.halo, finds, tips).await;
        }
    });
    let page = context.child("page").spawn({
        let daemon = daemon.clone();
        let voted = daemon.voted_page.subscribe();
        move |_| crate::page::following(daemon.web.clone(), voted, daemon)
    });
    let mut tasks = vec![leading, dialing, node_halo, browsers, registering, page];
    tasks.extend(relayed);
    tasks.extend(preparing);
    if let Some((open, record)) = founding_open {
        let base = halo_node::reachable_base(http);
        let network = descriptor.network.clone();
        let founding = context.child("founding");
        let halo = daemon.node_halo.clone();
        tokio::spawn(open.run(founding, workspace.clone(), record, base, network, halo));
    }
    if let Some(driving) = driving {
        let driven = context.child("solo").spawn({
            let daemon = daemon.clone();
            move |context| crate::fork::drive(context, daemon, driving)
        });
        tasks.push(driven);
    }
    if let Some((listener, acceptor)) = tls {
        let connections = daemon.halo.connections().clone();
        let mesh = daemon.mesh.clone();
        tasks.push(
            context
                .child("tls")
                .spawn(move |_| transport::inbound_tls(connections, listener, acceptor, mesh)),
        );
    }
    daemon.halo.plane().take_held();
    Ok(Running {
        http,
        first_halo,
        p2p,
        daemon,
        marshal,
        mesh,
        pump,
        halo_stop,
        tasks,
        rpc,
        router_port: router_port.flatten(),
    })
}

struct ThisNode<E: Context> {
    descriptor: Descriptor,
    identity: PrivateKey,
    history: History,
    node: Node<E>,
    rpc_cpus: Vec<usize>,
    solo: bool,
    network: Network,
    cadence: Cadence,
    voted: Voted,
}

async fn open_this_node<E: Context>(
    context: &E,
    workspace: &Workspace,
    listeners: &Listeners,
    load: &LoadConfig,
    timeouts: Timeouts,
    halo: &HaloConfig,
    known: &Known,
) -> Result<ThisNode<E>> {
    let descriptor = workspace.descriptor()?;
    descriptor.named()?;
    let identity = workspace.identity()?;
    let rpc_cpus = match &load.rpc_cpus {
        Some(cpus) => cpus.clone(),
        None => node_home::cpus::usable()?,
    };
    let history = History::open(&workspace.dir().join(crate::history::DIR))?;
    history.adopt_protocol(&descriptor, workspace.dir())?;
    let mut node = opened(
        context,
        workspace,
        &descriptor,
        rpc_cpus.clone(),
        halo,
        &listeners.halo,
        known,
    )
    .await?;
    node.meter_queries(load.query_fuel.map(NonZeroU64::get));
    moves::began(workspace.dir(), ROLE)?;
    let next = node.host().source().next_height()?;
    let version = node.host().schedule().version(next);
    moves::passes(workspace.dir(), ROLE, version)?;
    let me = identity.public_key();
    let others = Others {
        me: me.as_ref(),
        signed: &BTreeMap::new(),
    };
    let voted = follows_the_vote(&node, workspace, &others)?;
    let solo = node.host().parent().is_some();
    if solo {
        loopback_only(listeners)?;
        workspace.own_keys_only()?;
    }
    let network = Network {
        epoch_length: node.epoch_length()?,
    };
    let cadence = cadence_in_force(&node, &descriptor, timeouts)?;
    Ok(ThisNode {
        descriptor,
        identity,
        history,
        node,
        rpc_cpus,
        solo,
        network,
        cadence,
        voted,
    })
}

fn cadence_in_force<E: Context>(
    node: &Node<E>,
    descriptor: &Descriptor,
    timeouts: Timeouts,
) -> Result<Cadence> {
    let block_time = descriptor.block_time(node.block_time_ms()?);
    let (cadence, unfit) = Cadence::fitting(block_time, timeouts)?;
    if let Some(unfit) = unfit {
        tracing::warn!(
            target: "ducktape::node",
            event = "timeouts_unfit",
            block_time_ms = cadence.block_time_ms(),
            %unfit,
            "the consensus timeouts this node is set to do not fit the network's block time; it runs at that block time's defaults"
        );
    }
    Ok(cadence)
}

struct EpochAtTip {
    epoch: u64,
    validators: Vec<Vec<u8>>,
    members: Vec<abi::kernel::validators::Member>,
    voters: commonware_utils::ordered::Set<PublicKey>,
}

fn epoch_at_tip<E: Context>(node: &Node<E>, network: &Network, height: u64) -> Result<EpochAtTip> {
    let epoch = network.epoch_after(height);
    let validators = node.epoch_validators(epoch)?.ok_or(Error::Corrupt(format!(
        "the state records no validators for epoch {epoch}: it predates validators being \
         recorded apart from members and must be founded again"
    )))?;
    let members = node.epoch_members(epoch)?.ok_or(Error::Corrupt(format!(
        "the state records no members for epoch {epoch}"
    )))?;
    let voters = validators_of(&validators).ok_or(Error::Corrupt(format!(
        "epoch {epoch} seats an undecodable key"
    )))?;
    Ok(EpochAtTip {
        epoch,
        validators,
        members,
        voters,
    })
}

pub(crate) fn trust_of(
    descriptor: &Descriptor,
    network: &Network,
    epoch: u64,
    validators: &[Vec<u8>],
) -> light::Trust {
    let mut validators = validators.to_vec();
    validators.sort();
    light::Trust {
        network: descriptor.network.clone(),
        epoch_length: network.epoch_length,
        epoch,
        validators,
    }
}

/// What the state says of this node's halo: whom it seats, the lanes it serves, and the address it
/// registers first when it has none on the chain.
struct Standing {
    seats: Vec<Seat>,
    lanes: Vec<Lane>,
    first_halo: Option<String>,
}

async fn halo_standing<E: Context>(
    this: &ThisNode<E>,
    udp: SocketAddr,
    missed: Missed,
) -> Result<Standing> {
    let mut first_halo = None;
    let mut waits_for_its_own = Ok(());
    let seats = match this.solo {
        true => Vec::new(),
        false => {
            let own = this.identity.public_key();
            let key: &[u8] = own.as_ref();
            halo_seats(&this.node, &this.network, |member| {
                if member.key == key {
                    waits_for_its_own = missed.nobody_is_sent_there(member);
                    first_halo = match missed.halo {
                        Some(_) => None,
                        None => first_registration(member, udp),
                    };
                }
            })
            .await?
        }
    };
    waits_for_its_own?;
    let lanes = halo_lanes(&this.node).await?;
    Ok(Standing {
        seats,
        lanes,
        first_halo,
    })
}

/// As many as run beside each other without waiting for a CPU, unless the operator says otherwise.
fn asks_at_once(load: &LoadConfig, rpc_cpus: &[usize]) -> NonZeroUsize {
    let cpus = NonZeroUsize::new(rpc_cpus.len()).unwrap_or(NonZeroUsize::MIN);
    load.asks_at_once.unwrap_or(cpus)
}

fn halo_started<E: Context>(
    context: &E,
    this: &ThisNode<E>,
    config: halo::Config,
    udp: SocketAddr,
) -> Result<Arc<Halo>> {
    let halo = Halo::holding(&context.child("halo"), this.identity.clone(), config)
        .map_err(|error| Error::Address(format!("--halo {udp}: {error}")))?;
    Ok(Arc::new(halo))
}

fn loopback_only(listeners: &Listeners) -> Result<()> {
    let mut bound = vec![
        ("p2p", listeners.p2p.local_addr()?),
        ("http", listeners.http.local_addr()?),
        ("halo", listeners.halo.local_addr()?),
    ];
    if let Some(tls) = &listeners.tls {
        bound.push(("tls", tls.local_addr()?));
    }
    if let Some(live) = &listeners.live {
        bound.push(("live", live.local_addr()?));
    }
    let exposed: Vec<String> = bound
        .iter()
        .filter(|(_, address)| !address.ip().is_loopback())
        .map(|(socket, address)| format!("{socket} {address}"))
        .collect();
    if exposed.is_empty() {
        return Ok(());
    }
    Err(Error::Address(format!(
        "a fork takes ops as any signer, so it listens on loopback only, and {} is not",
        exposed.join(", ")
    )))
}

fn seed_of<E: Context>(view: Arc<View<E>>) -> crate::activity::Seed {
    let place = view
        .source()
        .place_of(crate::activity::PROGRAM)
        .unwrap_or_else(|| crate::activity::PROGRAM.to_owned());
    crate::activity::Seed {
        height: view.tip().height,
        rows: Box::new(move |scan| {
            let confirmed = view.source().view(Layer::Confirmed);
            Ok(confirmed.scan(&place, scan).map_err(host::Error::from)?)
        }),
    }
}

fn recorded_bundles<E: Context>(
    source: &Source<'_, E>,
    numbers: impl IntoIterator<Item = u64>,
) -> Result<Vec<(u64, Bundle)>> {
    let mut found = Vec::new();
    for n in numbers {
        if let Some(bundle) = recorded_bundle(source, n)? {
            found.push((n, bundle));
        }
    }
    Ok(found)
}

fn recorded_bundle<E: Context>(source: &Source<'_, E>, n: u64) -> Result<Option<Bundle>> {
    let role = source.role(role::BLOBS)?;
    let row = source.get(Layer::Confirmed, role, &blob::contract::bundle_key(n))?;
    row.map(|row| {
        abi::decode::<Bundle>(&row).map_err(|refusal| {
            Error::Corrupt(format!("bundle {n} does not decode: {}", refusal.sentence))
        })
    })
    .transpose()
}

fn bundles_put<E: Context>(source: &Source<'_, E>) -> Result<u64> {
    let role = source.role(role::BLOBS)?;
    let Some(row) = source.get(Layer::Confirmed, role, blob::contract::NEXT)? else {
        return Ok(0);
    };
    abi::decode::<u64>(&row).map_err(|refusal| {
        Error::Corrupt(format!(
            "the blobs program's next bundle number does not decode: {}",
            refusal.sentence
        ))
    })
}

enum Looked {
    One,
    Caught,
}

fn look_at_next_bundle<E: Context>(
    node: &Node<E>,
    blobs: &blob::service::Service,
) -> Result<Looked> {
    let source = node.host().source();
    let n = blobs.unlooked();
    let every_put_bundle_looked_at = n >= bundles_put(&source)?;
    if every_put_bundle_looked_at {
        return Ok(Looked::Caught);
    }
    let bundle = recorded_bundle(&source, n)?;
    blobs.look(n, bundle);
    Ok(Looked::One)
}

fn first_registration(
    member: &abi::kernel::validators::Member,
    bound: SocketAddr,
) -> Option<String> {
    match member.halo.is_empty() {
        true => crate::founding::published(bound),
        false => None,
    }
}

async fn halo_seats<E: Context>(
    node: &Node<E>,
    network: &Network,
    mut member_read: impl FnMut(&abi::kernel::validators::Member) + Send,
) -> Result<Vec<Seat>> {
    let epoch = network.epoch_after(node.tip()?.height);
    let validators = node.epoch_validators(epoch)?.ok_or(Error::Corrupt(format!(
        "the state records no validators for epoch {epoch}"
    )))?;
    let read = carrier::Read::Valset(valset::Read::Members);
    let members = role_read(node, read, |answer| match answer {
        carrier::Answer::Valset(valset::Answer::Members(members)) => Some(members),
        _ => None,
    })
    .await?;
    let read = carrier::Read::Valset(valset::Read::HaloCleared);
    let cleared = role_read(node, read, |answer| match answer {
        carrier::Answer::Valset(valset::Answer::HaloCleared(cleared)) => Some(cleared),
        _ => None,
    })
    .await?;
    let read = members.iter().inspect(|member| member_read(member));
    Ok(seating::seats(read, &validators, &cleared))
}

async fn role_read<E: Context, T>(
    node: &Node<E>,
    read: carrier::Read,
    answered: impl FnOnce(carrier::Answer) -> Option<T>,
) -> Result<T> {
    let role = read.role();
    let program = node.host().role(role)?.clone();
    let unanswered = |refusal: abi::Refusal| {
        Error::Role(crate::Unanswered {
            role,
            program: program.clone(),
            read: format!("{read:?}"),
            refusal,
        })
    };
    let answer = node
        .query(
            Layer::Confirmed,
            abi::Origin::System,
            carrier::PROGRAM,
            abi::encode(&read),
        )
        .await?
        .map_err(unanswered)?;
    let decoded = abi::decode::<carrier::Answer>(&answer).map_err(unanswered)?;
    answered(decoded).ok_or_else(|| {
        unanswered(abi::Refusal::new(
            abi::reason::UNEXPECTED_REPLY,
            "it answered with another answer",
        ))
    })
}

/// The lanes the halo role lists, at the confirmed tip.
async fn halo_lanes<E: Context>(node: &Node<E>) -> Result<Vec<Lane>> {
    let read = carrier::Read::Halo(carrier::halo::Read::Lanes);
    role_read(node, read, |answer| match answer {
        carrier::Answer::Halo(carrier::halo::Answer::Lanes(lanes)) => Some(lanes),
        _ => None,
    })
    .await
}

/// Whether a block's writes change what `program` answers: it wrote the program's state, or the
/// host swapped its code (a write under `$programs` at the program's id).
fn rewrites(applied: &Applied, program: &str) -> bool {
    let state = applied
        .wrote(program)
        .is_some_and(|written| !written.is_empty());
    let code = applied
        .writes
        .programs
        .get(host::PROGRAMS)
        .is_some_and(|written| written.contains_key(program.as_bytes()));
    state || code
}

async fn halo_coordinators<E: Context>(node: &Node<E>) -> Result<abi::role::halo::Coordinators> {
    let read = carrier::Read::Halo(carrier::halo::Read::Coordinators);
    let listed = role_read(node, read, |answer| match answer {
        carrier::Answer::Halo(carrier::halo::Answer::Coordinators(listed)) => Some(listed),
        _ => None,
    })
    .await?;
    Ok(listed)
}

async fn coordinate_halo<E: Context>(
    node: &Node<E>,
    height: u64,
    introducers: &Introducers,
    finds: &watch::Sender<Option<abi::role::halo::Coordinators>>,
) {
    match halo_coordinators(node).await {
        Ok(listed) => {
            if let Err(error) = introducers.lists(listed.clone()) {
                tracing::warn!(
                    target: "ducktape::halo",
                    event = "halo_uncoordinated",
                    height,
                    %error,
                    reason = "coordinators_unwritten",
                    "a sync that finds no state reaches its source through the coordinators listed before"
                );
            }
            read_who_finds(node, height, &listed, finds);
        }
        Err(error) => tracing::warn!(
            target: "ducktape::halo",
            event = "halo_uncoordinated",
            height,
            %error,
            reason = "coordinators_unread",
            "halo keeps the coordinators it has: the node could not read the halo program's coordinators"
        ),
    }
}

/// Which of the `listed` coordinators find the network by its link, as the halo program says at
/// `height`.
fn read_who_finds<E: Context>(
    node: &Node<E>,
    height: u64,
    listed: &abi::role::halo::Coordinators,
    held: &watch::Sender<Option<abi::role::halo::Coordinators>>,
) {
    match crate::card::finds(node, listed) {
        Ok(finds) => {
            let finds = Some(finds);
            held.send_if_modified(|held| {
                let moved = *held != finds;
                *held = finds;
                moved
            });
        }
        Err(error) => tracing::warn!(
            target: "ducktape::node",
            event = "finding_unread",
            height,
            %error,
            "the network goes on being found by its link, or not, as it was"
        ),
    }
}

/// Whether anyone may join, as the validators program's read policy says at `height`: a network that
/// answers its own alone makes no account without an invitation.
async fn read_who_joins<E: Context>(node: &Node<E>, height: u64, held: &watch::Sender<bool>) {
    let read = carrier::Read::Valset(valset::Read::QueryPolicy);
    let policy = role_read(node, read, |answer| match answer {
        carrier::Answer::Valset(valset::Answer::QueryPolicy(policy)) => Some(policy),
        _ => None,
    });
    match policy.await {
        Ok(policy) => {
            let anyone_joins = policy != QueryPolicy::Closed;
            held.send_if_modified(|held| std::mem::replace(held, anyone_joins) != anyone_joins);
        }
        Err(error) => tracing::warn!(
            target: "ducktape::node",
            event = "policy_unread",
            height,
            %error,
            "the network's card goes on saying what it said of who may join"
        ),
    }
}

async fn retable_halo<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    height: u64,
    known: &mut Known,
) {
    coordinate_halo(node, height, &daemon.introducers, &daemon.finds).await;
    match halo_lanes(node).await {
        Ok(lanes) => {
            tabled(&daemon.halo, lanes.clone(), height);
            known.tabled(lanes);
        }
        Err(error) => tracing::warn!(
            target: "ducktape::halo",
            event = "halo_untabled",
            height,
            %error,
            reason = "lanes_unread",
            "halo keeps its lane table: the node could not read the halo program's lanes"
        ),
    }
}

/// Has halo serve `lanes`, the halo role's table at `height`, from now on, and says so.
fn tabled(halo: &Halo, lanes: Vec<Lane>, height: u64) {
    tracing::info!(
        target: "ducktape::halo",
        event = "halo_retabled",
        height,
        lanes = listing(&lanes),
        "halo serves the halo role's lane table"
    );
    halo.plane().lanes(lanes);
}

/// The lane table as one log field, in id order: `name#id cap`, then `paused` or `served`, then
/// `pinned` for a pinned lane.
fn listing(lanes: &[Lane]) -> String {
    let lane = |lane: &Lane| {
        let served = match lane.enabled {
            true => "served",
            false => "paused",
        };
        let pinned = match lane.pinned {
            true => " pinned",
            false => "",
        };
        let cap = match lane.cap {
            Class::Critical => "critical",
            Class::Member => "member",
            Class::Client => "client",
        };
        format!("{}#{} {cap} {served}{pinned}", lane.name, lane.id)
    };
    lanes.iter().map(lane).collect::<Vec<_>>().join(", ")
}

async fn reseat_halo<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    height: u64,
    known: &mut Known,
) {
    match halo_seats(node, &daemon.network, |_| {}).await {
        Ok(seats) => {
            daemon.halo.seat(seats.clone());
            let epoch = daemon.network.epoch_after(height);
            if let Ok(Some(validators)) = node.epoch_validators(epoch) {
                let trust = trust_of(&daemon.descriptor, &daemon.network, epoch, &validators);
                known.seated(trust, &seats);
            }
        }
        Err(error) => tracing::warn!(
            target: "ducktape::halo",
            event = "halo_unseated",
            height,
            %error,
            reason = "members_unread",
            "halo keeps its seating: the node could not read the validators program's members"
        ),
    }
}

fn recorded_seats<E: Context>(
    current: &Current<E>,
    epoch: u64,
) -> Option<commonware_utils::ordered::Set<PublicKey>> {
    let keys = current
        .view()
        .ok()?
        .source()
        .epoch_validators(epoch)
        .ok()??;
    validators_of(&keys)
}

pub struct Participant<E: Context> {
    epoch_length: u64,
    pool: Pooling<E>,
    inbox: mpsc::UnboundedSender<Delivery>,
    finalized: Arc<watch::Sender<u64>>,
    history: History,
    settling: Arc<crate::settling::Settling>,
    heard: blob::service::NetworkHeard,
}

impl<E: Context> Clone for Participant<E> {
    fn clone(&self) -> Participant<E> {
        Participant {
            pool: self.pool.clone(),
            epoch_length: self.epoch_length,
            inbox: self.inbox.clone(),
            finalized: self.finalized.clone(),
            history: self.history.clone(),
            settling: self.settling.clone(),
            heard: self.heard.clone(),
        }
    }
}

impl<E: Context> Chain for Participant<E> {
    fn form(&self, height: u64) -> impl std::future::Future<Output = Option<node::Form>> + Send {
        self.heard.went_on();
        let settling = self.settling.clone();
        let epoch_length = self.epoch_length;
        async move { settling.form(height, epoch_length).await }
    }

    async fn propose(
        &mut self,
        parent: Arc<Block>,
        ancestors: impl Ancestry<Block>,
        time: u64,
    ) -> Option<Block> {
        let applied = self.pool.applied();
        let unapplied = consensus::unapplied(parent.clone(), ancestors, applied).await;
        self.pool.build(parent.tip(), unapplied, time).await
    }

    fn deliver(&mut self, block: Arc<Block>, ack: Exact) {
        let _ = self.inbox.unbounded_send((block, ack));
    }

    fn finalized(&mut self, height: u64) {
        self.heard.went_on();
        self.finalized.send_replace(height);
    }

    fn applied_id(&self, height: u64) -> Option<[u8; 32]> {
        let summary = self.history.summary(height).ok()??;
        Some(summary.id())
    }

    fn settled_tip(&self) -> Option<node::Settled> {
        self.settling.tip()
    }

    fn settled_at(
        &self,
        height: u64,
    ) -> impl std::future::Future<Output = Option<[u8; 32]>> + Send {
        let settling = self.settling.clone();
        async move { settling.at(height).await }
    }
}

struct Writing<E: Context> {
    daemon: Arc<Daemon<E>>,
    node: Node<E>,
    commands: Inbox,
    consensus: Option<Consensus<E>>,
    tracker: Tracker,
    tally: Tally,
    source: Option<source::Source>,
    known: Known,
    /// The height this node cannot go on from, since no member holds the block after it any more.
    strands: watch::Receiver<Option<u64>>,
    query_fuel: Option<u64>,
    rpc_cpus: Vec<usize>,
    unmarked: Option<u64>,
    began: u64,
    ended: Option<Ended>,
    following: Following,
    streams: Arc<crate::fill::Streams>,
    /// Whether the filler runs: not while the node takes another state over.
    fills: watch::Sender<bool>,
    /// The height of the state taken over last: a block below it is part of that state.
    taken_over: Option<u64>,
    workspace: Workspace,
    housekeeping: Housekeeping,
    keeping: Keeping,
}

enum Ended {
    Core(Error),
    Broke { damage: Damage, error: Error },
}

impl Ended {
    fn of(error: Error) -> Self {
        let left = matches!(
            error,
            Error::Outdated { .. }
                | Error::Unfollowed { .. }
                | Error::Unreleased { .. }
                | Error::Unrunnable { .. }
        );
        if left {
            return Self::Core(error);
        }
        let damage = error.state_damage();
        Self::Broke { damage, error }
    }
}

impl<E: Context> Writing<E> {
    fn past(&self, block: &Block) -> bool {
        self.taken_over.is_some_and(|height| block.height < height)
    }

    fn ends_by(&mut self, event: &'static str, height: Option<u64>, error: Error) {
        let ended = Ended::of(error);
        match &ended {
            Ended::Core(error) => tracing::info!(
                target: "ducktape::node",
                event = "core_adopted",
                %error,
                "the node stops for the core its network adopted"
            ),
            Ended::Broke { damage, error } => tracing::error!(
                target: "ducktape::node",
                event,
                height,
                ?damage,
                %error,
                "the node cannot go on and stops"
            ),
        }
        self.ended.get_or_insert(ended);
        self.daemon.shutdown.send_replace(true);
    }
}

struct Consensus<E: Context> {
    timeouts: Timeouts,
    finalized: MarshalReader,
    membership: Seating<E>,
    snapshots: crate::snapshot::Snapshots,
}

struct Tally {
    queued: Gauge,
    applying: Histogram,
    commands: u64,
    commanding: Duration,
}

impl Tally {
    fn registered<E: Context>(context: &E) -> Tally {
        Tally {
            queued: context.register(
                "queued_commands",
                "commands sent to the writer and not yet taken",
                raw::Gauge::default(),
            ),
            applying: context.histogram(
                "block_apply_seconds",
                "time from the writer taking a block to finishing with it",
                Buckets::NETWORK,
            ),
            commands: 0,
            commanding: Duration::ZERO,
        }
    }
}

struct Lap<'a, C> {
    clock: &'a C,
    at: SystemTime,
}

impl<'a, C: Clock> Lap<'a, C> {
    fn start(clock: &'a C) -> Lap<'a, C> {
        Lap {
            clock,
            at: clock.current(),
        }
    }

    fn lap(&mut self) -> Duration {
        let now = self.clock.current();
        let spent = now.duration_since(self.at).unwrap_or_default();
        self.at = now;
        spent
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Slowest {
    spent: Duration,
    program: String,
    position: u32,
    tx: String,
}

fn slowest_of(
    spent: Option<host::Slowest>,
    receipts: &[abi::Receipt],
    carried: &[node::Carried],
) -> Option<Slowest> {
    let spent = spent?;
    let at = spent.position as usize;
    Some(Slowest {
        spent: spent.spent,
        program: receipts.get(at)?.program.clone(),
        position: spent.position,
        tx: hex::encode(carried.get(at)?.id),
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Phases {
    total: Duration,
    behind: Duration,
    applying: Duration,
    executing: Duration,
    committing: Duration,
    releasing: Duration,
    execute: host::Executing,
    commit: host::Committing,
    publishing: Duration,
    recording: Duration,
    proposing: Duration,
    keeping: Duration,
    receipting: Duration,
    seating: Duration,
    snapshotting: Duration,
    slowest: Option<Slowest>,
    wrote: Option<crate::work::Wrote>,
}

impl Phases {
    fn slow(&self, block_time_ms: u64) -> bool {
        ms(self.total) > block_time_ms
    }

    fn verifying(&self) -> Duration {
        self.applying
            .saturating_sub(self.executing)
            .saturating_sub(self.committing)
            .saturating_sub(self.releasing)
    }

    fn took(&mut self, spent: &host::Spent, receipts: &[abi::Receipt], carried: &[node::Carried]) {
        self.executing = spent.executing;
        self.committing = spent.committing;
        self.releasing = spent.releasing;
        self.execute = spent.execute.clone();
        self.commit = spent.commit.clone();
        self.slowest = slowest_of(spent.slowest, receipts, carried);
    }

    fn steps(&self) -> Vec<(crate::work::Step, Duration)> {
        let executing = self.execute.parts();
        let of_the_slowest_program_alone = |part: &host::Part| part.program.is_some();
        let committing = self.commit.parts();
        let committing = committing.filter(|part| !of_the_slowest_program_alone(part));
        let every_programs_commitment = self.commit.wrote.commitments;
        [
            (("block", "publishing"), self.publishing),
            (("block", "executing"), self.executing),
            (("block", "committing"), self.committing),
            (("block", "releasing"), self.releasing),
            (("block", "verifying"), self.verifying()),
            (("block", "recording"), self.recording),
            (("block", "receipting"), self.receipting),
            (("block", "seating"), self.seating),
            (("block", "snapshot"), self.snapshotting),
            (("recording", "proposer"), self.proposing),
            (("recording", "history"), self.keeping),
            (("committing", "commitments"), every_programs_commitment),
        ]
        .into_iter()
        .chain(executing.map(|part| (("executing", part.step), part.spent)))
        .chain(committing.map(|part| (("committing", part.step), part.spent)))
        .collect()
    }
}

pub(crate) fn ms(spent: Duration) -> u64 {
    spent.as_millis() as u64
}

fn commit_parts(commit: &host::Committing) -> String {
    let mut parts: Vec<String> = commit
        .parts()
        .map(|part| format!("{}_ms={}", part.step, ms(part.spent)))
        .collect();
    parts.push(format!("commitments_ms={}", ms(commit.wrote.commitments)));
    parts.push(format!("keys={}", commit.wrote.keys));
    if let Some((program, _)) = &commit.wrote.slowest {
        parts.push(format!("commitment={program}"));
    }
    parts.join(" ")
}

fn execute_parts(execute: &host::Executing) -> String {
    let mut parts: Vec<String> = execute
        .parts()
        .map(|part| format!("{}_ms={}", part.step, ms(part.spent)))
        .collect();
    if let Some(scheduled) = &execute.scheduled {
        parts.push(format!(
            "scheduled_entry={} scheduled_program={} scheduled_entry_ms={}",
            scheduled.entry,
            scheduled.target,
            ms(scheduled.spent)
        ));
    }
    if let Some((program, spent)) = execute.inside.busiest() {
        parts.push(format!(
            "inside_program={program} inside_program_ms={}",
            ms(spent)
        ));
    }
    let inside = execute.inside.total();
    parts.push(format!(
        "inside_programs_ms={} inside_state_ms={} inside_blobs_ms={} inside_queries_ms={} inside_loading_ms={} inside_parking_ms={} inside_instances_ms={}",
        ms(inside.own),
        ms(inside.state),
        ms(inside.blobs),
        ms(inside.queries),
        ms(inside.loading),
        ms(inside.parking),
        ms(inside.instances)
    ));
    parts.join(" ")
}

fn reported(phases: &Phases, tally: &Tally, height: u64, block_time_ms: u64) {
    tally.applying.observe(phases.total.as_secs_f64());
    if !phases.slow(block_time_ms) {
        return;
    }
    let step = phases.commit.slowest();
    let executed = phases.execute.slowest();
    tracing::warn!(
        target: "ducktape::node",
        event = "apply_slow",
        height,
        total_ms = ms(phases.total),
        block_time_ms,
        behind_ms = ms(phases.behind),
        queued = tally.queued.get(),
        commands = tally.commands,
        commands_ms = ms(tally.commanding),
        executing_ms = ms(phases.executing),
        execute_step = executed.map(|part| part.step),
        execute_parts = %execute_parts(&phases.execute),
        committing_ms = ms(phases.committing),
        commit_step = step.map(|part| part.step),
        commit_program = step.and_then(|part| part.program),
        commit_step_ms = step.map(|part| ms(part.spent)),
        commit_parts = %commit_parts(&phases.commit),
        releasing_ms = ms(phases.releasing),
        verifying_ms = ms(phases.verifying()),
        publishing_ms = ms(phases.publishing),
        recording_ms = ms(phases.recording),
        proposer_ms = ms(phases.proposing),
        history_ms = ms(phases.keeping),
        receipting_ms = ms(phases.receipting),
        seating_ms = ms(phases.seating),
        snapshot_ms = ms(phases.snapshotting),
        slowest_ms = phases.slowest.as_ref().map(|slowest| ms(slowest.spent)),
        slowest_program = phases.slowest.as_ref().map(|slowest| slowest.program.as_str()),
        slowest_position = phases.slowest.as_ref().map(|slowest| slowest.position),
        slowest_tx = phases.slowest.as_ref().map(|slowest| slowest.tx.as_str()),
        reason = "block_time_exceeded",
        "the writer took longer than a block time to apply a block"
    );
}

fn slow_of(
    phases: &Phases,
    height: u64,
    block_time_ms: u64,
    commands: u64,
    commanding: Duration,
) -> Option<crate::health::Slow> {
    if !phases.slow(block_time_ms) {
        return None;
    }
    let slowest = phases
        .slowest
        .as_ref()
        .map(|slowest| crate::health::Slowest {
            ms: ms(slowest.spent),
            program: slowest.program.clone(),
            position: slowest.position,
            tx: slowest.tx.clone(),
        });
    let commit_step = phases.commit.slowest().map(|part| crate::health::Step {
        step: part.step.to_owned(),
        program: part.program.map(str::to_owned),
        ms: ms(part.spent),
    });
    let execute_step = phases.execute.slowest().map(|part| crate::health::Step {
        step: part.step.to_owned(),
        program: part.program.map(str::to_owned),
        ms: ms(part.spent),
    });
    let busiest = phases.execute.inside.busiest();
    let inside = phases.execute.inside.total();
    let inside = crate::health::Inside {
        program: busiest.map(|(program, _)| program.clone()),
        program_ms: busiest.map_or(0, |(_, spent)| ms(spent)),
        programs_ms: ms(inside.own),
        state_ms: ms(inside.state),
        blobs_ms: ms(inside.blobs),
        queries_ms: ms(inside.queries),
        loading_ms: ms(inside.loading),
        parking_ms: ms(inside.parking),
        instances_ms: ms(inside.instances),
    };
    let scheduled = phases
        .execute
        .scheduled
        .as_ref()
        .map(|scheduled| crate::health::Scheduled {
            entry: scheduled.entry,
            program: scheduled.target.clone(),
            ms: ms(scheduled.spent),
        });
    Some(crate::health::Slow {
        height,
        total_ms: ms(phases.total),
        behind_ms: ms(phases.behind),
        commands,
        commands_ms: ms(commanding),
        executing_ms: ms(phases.executing),
        committing_ms: ms(phases.committing),
        releasing_ms: ms(phases.releasing),
        verifying_ms: ms(phases.verifying()),
        publishing_ms: ms(phases.publishing),
        recording_ms: ms(phases.recording),
        proposer_ms: ms(phases.proposing),
        history_ms: ms(phases.keeping),
        receipting_ms: ms(phases.receipting),
        seating_ms: ms(phases.seating),
        snapshot_ms: ms(phases.snapshotting),
        slowest,
        commit_step,
        execute_step,
        scheduled,
        inside,
    })
}

enum Event<D = Delivery, C = Command> {
    Delivered(D),
    /// The core the vote recorded landed, or the network runs something else by now, named here.
    CoreLanded(Option<Now>),
    /// A validator's vote was heard while this node waits for the others to do without it.
    Voted,
    Unfed,
    /// A blob an open bundle awaits landed with no block waiting, which would look at it itself.
    BlobsLanded,
    /// No member holds the block after this height any more.
    Stranded(u64),
    Asked(Option<C>),
    Housekeeping,
}

type Closer = futures::channel::oneshot::Sender<Result<u64>>;

enum Flow {
    Writing,
    Closing(Closer),
    Unasked,
}

enum Held {
    Sequenced(Sequenced),
    /// The node took over a state past the block.
    TakenOver,
    Closing(Closer),
    Unasked,
}

impl Held {
    fn flow(self) -> Flow {
        match self {
            Held::Sequenced(_) | Held::TakenOver => Flow::Writing,
            Held::Closing(closer) => Flow::Closing(closer),
            Held::Unasked => Flow::Unasked,
        }
    }
}

async fn write<E: Context>(mut writing: Writing<E>, deliveries: mpsc::UnboundedReceiver<Delivery>) {
    let mut deliveries = Some(deliveries);
    let arrivals = writing.daemon.blobs.arrivals();
    loop {
        let mut feeding = Feeding {
            deliveries: &mut deliveries,
            core: writing
                .following
                .core
                .as_mut()
                .map(|lacked| &mut lacked.landed),
            votes: writing.following.votes.as_mut(),
            arrivals: writing.consensus.is_some().then_some(&*arrivals),
            strands: &mut writing.strands,
            held: !writing.following.runs_next,
        };
        let event = feeding
            .next(&mut writing.commands, writing.housekeeping)
            .await;
        let flow = match event {
            Event::Delivered(delivery) => delivered(&mut writing, &mut deliveries, delivery).await,
            Event::CoreLanded(since) => core_landed(&mut writing, &mut deliveries, since),
            Event::Voted => follows_again(&mut writing, &mut deliveries, None),
            Event::Unfed => unfed(&mut deliveries),
            Event::BlobsLanded => receipted(&mut writing),
            Event::Stranded(past) => stranded(&mut writing, &mut deliveries, past).await,
            Event::Asked(command) => commanded(&mut writing, command).await,
            Event::Housekeeping => housekept(&mut writing, &mut deliveries).await,
        };
        match flow {
            Flow::Writing => {}
            Flow::Closing(closer) => return closing(writing, closer).await,
            Flow::Unasked => return,
        }
    }
}

struct Feeding<'a, D> {
    deliveries: &'a mut Option<mpsc::UnboundedReceiver<D>>,
    core: Option<&'a mut futures::channel::oneshot::Receiver<Option<Now>>>,
    votes: Option<&'a mut watch::Receiver<()>>,
    /// The blobs that land here, on a node that says its receipts.
    arrivals: Option<&'a tokio::sync::Notify>,
    strands: &'a mut watch::Receiver<Option<u64>>,
    /// The next height runs a protocol this binary does not, so it waits for the core that does.
    held: bool,
}

impl<D> Feeding<'_, D> {
    async fn next<C, S: futures::Stream<Item = C> + Unpin>(
        &mut self,
        commands: &mut S,
        housekeeping: Housekeeping,
    ) -> Event<D, C> {
        let core = landed(self.core.as_deref_mut());
        let held = self.held;
        let Some(fed) = self.deliveries.as_mut().filter(|_| !held) else {
            return tokio::select! {
                since = core => Event::CoreLanded(since),
                command = commands.next() => Event::Asked(command),
            };
        };
        if housekeeping == Housekeeping::Owed {
            return Event::Housekeeping;
        }
        let spare = housekeeping == Housekeeping::Spare;
        tokio::select! {
            biased;
            since = core => Event::CoreLanded(since),
            () = heard(self.votes.as_deref_mut()) => Event::Voted,
            delivery = fed.next() => delivery.map_or(Event::Unfed, Event::Delivered),
            () = blobs_landed(self.arrivals) => Event::BlobsLanded,
            past = stranding(self.strands) => Event::Stranded(past),
            command = commands.next() => Event::Asked(command),
            () = tokio::task::yield_now(), if spare => Event::Housekeeping,
        }
    }
}

async fn landed(
    core: Option<&mut futures::channel::oneshot::Receiver<Option<Now>>>,
) -> Option<Now> {
    let Some(landing) = core else {
        return std::future::pending().await;
    };
    match landing.await {
        Ok(since) => since,
        Err(_) => std::future::pending().await,
    }
}

async fn blobs_landed(arrivals: Option<&tokio::sync::Notify>) {
    match arrivals {
        Some(arrivals) => arrivals.notified().await,
        None => std::future::pending().await,
    }
}

async fn stranding(strands: &mut watch::Receiver<Option<u64>>) -> u64 {
    while strands.changed().await.is_ok() {
        let past = *strands.borrow_and_update();
        if let Some(past) = past {
            return past;
        }
    }
    std::future::pending().await
}

async fn heard(votes: Option<&mut watch::Receiver<()>>) {
    let Some(votes) = votes else {
        return std::future::pending().await;
    };
    if votes.changed().await.is_err() {
        std::future::pending().await
    }
}

fn core_landed<E: Context>(
    writing: &mut Writing<E>,
    deliveries: &mut Option<mpsc::UnboundedReceiver<Delivery>>,
    since: Option<Now>,
) -> Flow {
    writing.following.core = None;
    follows_again(writing, deliveries, since)
}

fn follows_again<E: Context>(
    writing: &mut Writing<E>,
    deliveries: &mut Option<mpsc::UnboundedReceiver<Delivery>>,
    since: Option<Now>,
) -> Flow {
    let Writing {
        daemon,
        node,
        workspace,
        source,
        following,
        ..
    } = &mut *writing;
    let signed = daemon.votes.heights();
    let others = Others {
        me: &daemon.identity,
        signed: &signed,
    };
    let voted = match since {
        None => follows_the_vote(node, workspace, &others),
        Some(now) => follows_the_network(node, workspace, now, &others),
    };
    let awaited =
        voted.and_then(|voted| awaits(daemon, node, workspace, source.as_ref(), voted, following));
    if let Err(error) = awaited {
        writing.ends_by("core_untaken", None, error);
        *deliveries = None;
    }
    Flow::Writing
}

fn unfed(deliveries: &mut Option<mpsc::UnboundedReceiver<Delivery>>) -> Flow {
    *deliveries = None;
    Flow::Writing
}

/// Whose turn it is to do what no block waits for: take in the packs a thread wrote of the logs, and
/// look at the next bundle the blobs program put past the ones this node looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Housekeeping {
    /// A block was applied: one turn goes before the next block or command, whatever waits.
    Owed,
    /// More is left: a turn goes whenever no block or command waits.
    Spare,
    /// Nothing is left until the next block.
    Done,
}

async fn housekept<E: Context>(
    writing: &mut Writing<E>,
    deliveries: &mut Option<mpsc::UnboundedReceiver<Delivery>>,
) -> Flow {
    if let Err(error) = packs(&mut writing.node, &writing.workspace).await {
        writing.ends_by("packs_untaken", None, error);
        *deliveries = None;
        return Flow::Writing;
    }
    writing.housekeeping = match looked(writing) {
        Some(Looked::One) => Housekeeping::Spare,
        Some(Looked::Caught) | None => Housekeeping::Done,
    };
    Flow::Writing
}

async fn packs<E: Context>(node: &mut Node<E>, workspace: &Workspace) -> Result<()> {
    if let Some(core) = node_home::build_commit() {
        says_that_it_works(node, workspace, core)?;
    }
    Ok(node.pack_logs().await?)
}

fn says_that_it_works<E: Context>(node: &Node<E>, workspace: &Workspace, core: &str) -> Result<()> {
    let is_said = node.host().is_run_by(core)?;
    let is_owed = !is_said && moves::has_worked(workspace.dir(), ROLE)?;
    match is_owed {
        true => Ok(node.host().runs_as(core)?),
        false => Ok(()),
    }
}

fn looked<E: Context>(writing: &mut Writing<E>) -> Option<Looked> {
    match look_at_next_bundle(&writing.node, &writing.daemon.blobs) {
        Ok(looked) => Some(looked),
        Err(error) => {
            writing.ends_by("bundle_unread", None, error);
            None
        }
    }
}

async fn delivered<E: Context>(
    writing: &mut Writing<E>,
    deliveries: &mut Option<mpsc::UnboundedReceiver<Delivery>>,
    (block, ack): Delivery,
) -> Flow {
    let daemon = writing.daemon.clone();
    let mut whole = Lap::start(&daemon.context);
    let mut phases = Phases {
        behind: Duration::from_millis(daemon.context.date_ms().saturating_sub(block.time)),
        ..Phases::default()
    };
    match applied(writing, &block, &mut phases).await {
        Ok(Flow::Writing) => {
            ack.acknowledge();
            phases.total = whole.lap();
            let block_time_ms = daemon.block_time().as_millis() as u64;
            reported(&phases, &writing.tally, block.height, block_time_ms);
            let slow = slow_of(
                &phases,
                block.height,
                block_time_ms,
                writing.tally.commands,
                writing.tally.commanding,
            );
            let _ = daemon.worked.send(crate::work::Block {
                total: phases.total,
                executing: phases.executing,
                committing: phases.committing,
                steps: phases.steps(),
                inside: phases.execute.inside.clone(),
                wrote: phases.wrote,
                slow,
            });
            writing.tally.commands = 0;
            writing.tally.commanding = Duration::ZERO;
            writing.housekeeping = Housekeeping::Owed;
            Flow::Writing
        }
        Ok(Flow::Closing(closer)) => Flow::Closing(closer),
        Ok(Flow::Unasked) => Flow::Unasked,
        Err(error) => {
            writing.ends_by("apply_failed", Some(block.height), error);
            *deliveries = None;
            Flow::Writing
        }
    }
}

/// Takes the state anew where the block after `past` is gone, unless the node went on meanwhile.
async fn stranded<E: Context>(
    writing: &mut Writing<E>,
    deliveries: &mut Option<mpsc::UnboundedReceiver<Delivery>>,
    past: u64,
) -> Flow {
    let taken = async {
        let stands_there = writing.node.tip()?.height == past;
        let source = writing.source.clone().filter(|_| stands_there);
        let Some(source) = source else {
            return Ok(None);
        };
        let raced = takes_the_state(writing, &source, Lacks::Block(past + 1)).await;
        raced.map(Raced::held)
    };
    match taken.await {
        Ok(held) => held.map_or(Flow::Writing, Held::flow),
        Err(error) => {
            writing.ends_by("state_untaken", Some(past + 1), error);
            *deliveries = None;
            Flow::Writing
        }
    }
}

async fn commanded<E: Context>(writing: &mut Writing<E>, command: Option<Command>) -> Flow {
    let clock = writing.daemon.clone();
    asked(&mut writing.tally, &clock.context, command).await
}

async fn asked<E: Context>(tally: &mut Tally, clock: &E, command: Option<Command>) -> Flow {
    let Some(command) = command else {
        return Flow::Unasked;
    };
    let mut lap = Lap::start(clock);
    let flow = match command {
        Command::Close(closer) => Flow::Closing(closer),
    };
    tally.commands += 1;
    tally.commanding += lap.lap();
    flow
}

fn stopping(step: &'static str) {
    tracing::info!(
        target: "ducktape::node",
        event = "node_stopping",
        step,
        "the node finished a step of its stop"
    );
}

/// What the validators' vote leaves this node to do about the core it runs.
struct Voted {
    /// The adopted node's blob this node does not hold yet.
    lacks: Option<abi::BlobId>,
    runs_next: bool,
    says: Option<leaving::Word>,
    waits: bool,
}

impl Voted {
    fn goes_on(runs_next: bool) -> Voted {
        Voted {
            lacks: None,
            runs_next,
            says: None,
            waits: false,
        }
    }
}

/// What this node knows of the validators beside what its state holds.
struct Others<'a> {
    me: &'a [u8],
    signed: &'a BTreeMap<Vec<u8>, u64>,
}

/// Where this node is with the core its network adopted last.
struct Following {
    core: Option<Lacked>,
    runs_next: bool,
    waits: bool,
    votes: Option<watch::Receiver<()>>,
}

impl Default for Following {
    fn default() -> Following {
        Following {
            core: None,
            runs_next: true,
            waits: false,
            votes: None,
        }
    }
}

/// The adopted node's blob being fetched, and the end of its fetch.
struct Lacked {
    blob: abi::BlobId,
    /// The next height waits for it.
    holds: bool,
    /// Says what the network runs by now, where that is not `blob`.
    landed: futures::channel::oneshot::Receiver<Option<Now>>,
}

/// What a node checks the proof of the network's newest core against: the validators of the epoch it
/// stopped in.
#[derive(Clone)]
struct Proving {
    workspace: Workspace,
    source: source::Source,
    trusts: node_home::LightSettings,
    valset: String,
    after: u64,
}

impl Proving {
    fn from<E: Context>(
        daemon: &Daemon<E>,
        node: &Node<E>,
        workspace: &Workspace,
        source: &source::Source,
    ) -> Result<Proving> {
        let after = node.tip()?.height;
        let at_tip = epoch_at_tip(node, &daemon.network, after)?;
        let trusts = node_home::LightSettings {
            network: daemon.descriptor.network.clone(),
            epoch_length: daemon.network.epoch_length,
            epoch: at_tip.epoch,
            validators: at_tip.validators.iter().map(hex::encode).collect(),
            verify: true,
        };
        Ok(Proving {
            workspace: workspace.clone(),
            source: source.clone(),
            trusts,
            valset: node.host().role(role::VALIDATORS)?.to_string(),
            after,
        })
    }

    async fn runs_now(self) -> std::result::Result<Now, String> {
        let client = self.source.client();
        let light = halo_node::LightNode::open(&self.workspace, &self.trusts, &client)?;
        newest_core::runs_now(&light, &self.valset, self.after).await
    }
}

impl Lacked {
    fn fetched<E: Context>(
        daemon: &Arc<Daemon<E>>,
        source: Option<(source::Source, Option<Proving>)>,
        blob: abi::BlobId,
        holds: bool,
    ) -> Lacked {
        let (mut landing, landed) = futures::channel::oneshot::channel();
        let fetcher = daemon.clone();
        daemon.context.child("core").spawn(move |_| async move {
            let since = tokio::select! {
                since = core_fetched(&fetcher, source, blob) => since,
                () = landing.cancellation() => return,
            };
            let _ = landing.send(since);
        });
        Lacked {
            blob,
            holds,
            landed,
        }
    }
}

async fn core_fetched<E: Context>(
    daemon: &Daemon<E>,
    source: Option<(source::Source, Option<Proving>)>,
    blob: abi::BlobId,
) -> Option<Now> {
    let Some((source, proving)) = source else {
        let fetching = daemon.blobs.fetch(blob, Class::Critical);
        fetching.landed().await;
        return None;
    };
    let after = proving.as_ref().map(|proving| proving.after);
    let runs_now = proving.map(|proving| move || proving.clone().runs_now());
    let fetched = newest_core::fetched(&daemon.blobs, blob, source.clone(), runs_now);
    let Some(after) = after else {
        return fetched.await;
    };
    let heard = daemon.blobs.heard();
    let pause = daemon.block_time();
    let ahead = |past| {
        let context = daemon.context.child("core_source");
        let passed = statesync::ahead(context, pause, source.clone(), past);
        async move {
            let ahead = passed.await.map_err(|error| error.to_string())?;
            Ok(ahead.height())
        }
    };
    let moves = blob::service::Source::moves(&source);
    let going_on = newest_core::going_on(|| heard.went_on(), moves, after, ahead);
    tokio::select! {
        since = fetched => since,
        never = going_on => match never {},
    }
}

fn awaits<E: Context>(
    daemon: &Arc<Daemon<E>>,
    node: &Node<E>,
    workspace: &Workspace,
    source: Option<&source::Source>,
    voted: Voted,
    following: &mut Following,
) -> Result<()> {
    let Following {
        core,
        runs_next,
        waits,
        votes,
    } = following;
    let holds = !voted.runs_next;
    let fetching = core.as_ref().map(|lacked| (lacked.blob, lacked.holds));
    let lacks = voted.lacks.map(|blob| (blob, holds));
    let changed = fetching != lacks;
    if changed {
        *core = match voted.lacks {
            None => None,
            Some(blob) => {
                let proving = |source: &source::Source| {
                    let proving = holds.then(|| Proving::from(daemon, node, workspace, source));
                    proving.transpose().map(|proving| (source.clone(), proving))
                };
                let source = source.map(proving).transpose()?;
                Some(Lacked::fetched(daemon, source, blob, holds))
            }
        };
    }
    *runs_next = voted.runs_next;
    *waits = voted.waits;
    let is_heard = votes.is_some();
    match voted.says {
        None => *votes = None,
        Some(_) if is_heard => {}
        Some(_) => *votes = Some(daemon.votes.changes()),
    }
    daemon.leaves.send_if_modified(|leaves| {
        let changed = *leaves != voted.says;
        *leaves = voted.says;
        changed
    });
    Ok(())
}

fn leaves_for_the_core(
    workspace: &Workspace,
    Named { version, blob }: Named,
    decision: Option<u64>,
) -> Result<Voted> {
    let executes = host::protocol::CURRENT;
    moves::choose(workspace.dir(), ROLE, blob, decision, executes)?;
    Err(Error::Outdated { version })
}

fn goes_in_turn<E: Context>(
    node: &Node<E>,
    workspace: &Workspace,
    named: Named,
    turns: Option<&abi::protocol::Turns>,
    runs_next: bool,
    others: &Others<'_>,
) -> Result<Voted> {
    let decision = turns.map(|turns| turns.decision);
    if !runs_next {
        return leaves_for_the_core(workspace, named, decision);
    }
    let went_back = moves::went_back(workspace.dir(), ROLE)?;
    let went_back_from_it =
        went_back.is_some_and(|tried| tried.core == named.blob && tried.decision == decision);
    if went_back_from_it {
        return Ok(Voted::goes_on(runs_next));
    }
    let Some(turns) = turns else {
        return leaves_for_the_core(workspace, named, decision);
    };
    let tip = node.tip()?.height;
    let epoch = tip.saturating_add(1) / node.epoch_length()?;
    let unrecorded = || Error::Corrupt(format!("the state records no epoch {epoch}"));
    let seated = node.epoch_validators(epoch)?.ok_or_else(unrecorded)?;
    let standing = leaving::Standing {
        me: others.me,
        seated: &seated,
        signed: others.signed,
        tip,
    };
    let word = |stands| leaving::Word {
        decision: turns.decision,
        stands,
    };
    let says = match leaving::turn(turns, &standing) {
        Turn::Leaves => return leaves_for_the_core(workspace, named, decision),
        Turn::Says => Some(word(false)),
        Turn::Stands => Some(word(true)),
        Turn::Waits => None,
    };
    Ok(Voted {
        says,
        waits: true,
        ..Voted::goes_on(runs_next)
    })
}

/// Whether the workspace took the core, out of the node's own store.
fn takes<E: Context>(
    node: &Node<E>,
    workspace: &Workspace,
    Named { version, blob }: Named,
) -> Result<bool> {
    let Some(framed) = node.host().blobs().framed(&blob)? else {
        return Ok(false);
    };
    let (_, body) = blob::parse(&framed)
        .ok_or_else(|| Error::Corrupt(format!("the blob {blob:?} is not framed")))?;
    adopted::take(workspace.dir(), ROLE, version, &blob, body)?;
    Ok(true)
}

/// What the network adopted past the blocks this node can apply: a core it goes on as, or none for
/// its platform.
fn follows_the_network<E: Context>(
    node: &Node<E>,
    workspace: &Workspace,
    now: Now,
    others: &Others<'_>,
) -> Result<Voted> {
    let named = match now {
        Now::Named(named) => named,
        Now::Unreleased { version } => return Err(unreleased(workspace, version)?),
    };
    let version = named.version;
    let is_running = adopted::running() == Some(named.blob);
    if is_running {
        return Err(Error::Unrunnable { version });
    }
    match takes(node, workspace, named)? {
        true => leaves_for_the_core(workspace, named, None),
        false => follows_the_vote(node, workspace, others),
    }
}

/// Kept in the workspace, so that a file a person installs runs from the next start on.
fn unreleased(workspace: &Workspace, version: u64) -> Result<Error> {
    adopted::unnamed(workspace.dir(), ROLE, version)?;
    let platform = adopted::platform();
    Ok(Error::Unreleased { version, platform })
}

fn follows_the_vote<E: Context>(
    node: &Node<E>,
    workspace: &Workspace,
    others: &Others<'_>,
) -> Result<Voted> {
    let host = node.host();
    let next = host.source().next_height()?;
    let runs_next = match host.schedule().execution(next) {
        Ok(_) => true,
        Err(host::Error::UnsupportedProtocol { .. }) => false,
        Err(error) => return Err(error.into()),
    };
    let voted = host.voted()?;
    let Some(host::protocol::Voted {
        version,
        core,
        turns,
    }) = voted
    else {
        return Ok(Voted::goes_on(runs_next));
    };
    let goes_on_unless = |stuck: Error| match runs_next {
        true => Ok(Voted::goes_on(runs_next)),
        false => Err(stuck),
    };
    let platform = adopted::platform();
    let named = adopted::blob_named(core.as_ref(), ROLE, &platform);
    let follows = match named {
        Some(blob) => adopted::follows(workspace, blob)?,
        None => workspace.settings()?.follows_the_core(),
    };
    if !follows {
        let unaccepted = goes_on_unless(Error::Unfollowed { version })?;
        return Ok(Voted {
            waits: named != adopted::running(),
            ..unaccepted
        });
    }
    let newest = adopted::newest(workspace.dir(), ROLE)?;
    let runs_a_later_one = newest.is_some_and(|newest| newest.version > version);
    if runs_a_later_one {
        return goes_on_unless(Error::Unrunnable { version });
    }
    let taken = adopted::taken(workspace.dir(), ROLE, version)?;
    let running = adopted::running();
    let goes = |blob| {
        let named = Named { version, blob };
        goes_in_turn(node, workspace, named, turns.as_ref(), runs_next, others)
    };
    let lacks = match adopted::due(core.as_ref(), ROLE, &platform, taken, running) {
        Due::Take(blob) => match takes(node, workspace, Named { version, blob })? {
            true => return goes(blob),
            false => Some(blob),
        },
        Due::Taken(blob) => return goes(blob),
        Due::Running if !runs_next => return Err(Error::Unrunnable { version }),
        Due::Unreleased => {
            let unreleased = unreleased(workspace, version)?;
            if !runs_next {
                return Err(unreleased);
            }
            None
        }
        Due::Running => None,
    };
    Ok(Voted {
        lacks,
        ..Voted::goes_on(runs_next)
    })
}

async fn closing<E: Context>(writing: Writing<E>, closer: Closer) {
    let Writing {
        daemon,
        mut node,
        commands,
        consensus,
        tracker,
        unmarked,
        began,
        ended,
        workspace,
        ..
    } = writing;
    daemon.hang_up().await;
    stopping("changes_hung_up");
    withdraw_views(&daemon);
    daemon.pool.close().await;
    stopping("pool_closed");
    drop(commands);
    if let Some(consensus) = consensus {
        consensus.membership.stop().await;
        stopping("consensus_stopped");
    }
    drop(tracker);
    let closed = match unmarked {
        Some(height) => {
            let storage = node.host().store().storage();
            storage
                .unmark()
                .and_then(|()| storage.flush())
                .map(|()| height)
                .map_err(host::Error::from)
                .map_err(Error::from)
        }
        None => {
            let synced = node.close().await;
            synced
                .map_err(Error::from)
                .and_then(|()| Ok(node.tip()?.height))
        }
    };
    stopping("state_closed");
    let answer = match ended {
        Some(Ended::Broke {
            damage: damage @ (Damage::Suspected | Damage::Found),
            error,
        }) => {
            daemon.loans.end_all();
            daemon.readers.closed().await;
            stopping("readers_closed");
            drop(node);
            let store = StateStore::of(&workspace, &daemon.descriptor.network);
            match store.lost(damage).await {
                true => {
                    let me = &daemon.identity;
                    Err(corrupted(&daemon.context, &store, &workspace, me, &error).await)
                }
                false => outcome(Some(Ended::Broke { damage, error }), closed, began),
            }
        }
        ended => outcome(ended, closed, began),
    };
    let _ = closer.send(answer);
}

fn outcome(ended: Option<Ended>, closed: Result<u64>, began: u64) -> Result<u64> {
    let error = match ended {
        None => return closed,
        Some(Ended::Core(error)) => return closed.and(Err(error)),
        Some(Ended::Broke { error, .. }) => Box::new(error),
    };
    if let Err(unclosed) = &closed {
        tracing::error!(
            target: "ducktape::node",
            event = "state_unclosed",
            error = %unclosed,
            "the node broke and could not close its state either"
        );
    }
    let gone_on = |height| height > began || error.begins_again();
    let again = closed.is_ok_and(gone_on);
    Err(Error::Broke { again, error })
}

async fn corrupted<E: Context>(
    context: &E,
    store: &StateStore,
    workspace: &Workspace,
    me: &[u8],
    error: &Error,
) -> Error {
    let (again, then) = match cleared(context, store, workspace, me).await {
        Ok(true) => (
            true,
            "the node removed its state and joins again from a member of its network when it starts"
                .to_owned(),
        ),
        Ok(false) => (
            false,
            "the node knows no other member to join again from, so it keeps its state".to_owned(),
        ),
        Err(kept) => (
            false,
            format!("the node could not remove its state: {kept}"),
        ),
    };
    Error::Broke {
        again,
        error: Box::new(Error::Corrupt(format!("{error}; {then}"))),
    }
}

async fn cleared<E: Context>(
    context: &E,
    store: &StateStore,
    workspace: &Workspace,
    me: &[u8],
) -> Result<bool> {
    let rejoins = known::leads_back(workspace, me)?;
    if rejoins {
        store.discard(context).await?;
    }
    tracing::error!(
        target: "ducktape::node",
        event = "state_corrupt",
        rejoins,
        "the state store failed its own checks"
    );
    Ok(rejoins)
}

fn published<E: Context>(node: &Node<E>, daemon: &Daemon<E>, anchor: Option<Anchor>) {
    publish(daemon, viewed(node, daemon, anchor));
}

fn publish<E: Context>(daemon: &Daemon<E>, view: Option<Arc<View<E>>>) {
    if let Some(view) = view {
        daemon.current.views.store(Some(view));
    }
}

fn announce<E: Context>(
    daemon: &Daemon<E>,
    in_history: crate::blocks::InHistory,
    view: Option<Arc<View<E>>>,
    applied: Option<&host::Applied>,
) {
    let head = in_history.head();
    publish(daemon, view);
    daemon.tips.send_replace(head.height);
    if let Some(applied) = applied {
        daemon.publish(applied, head);
    }
}

fn withdraw_views<E: Context>(daemon: &Daemon<E>) {
    daemon.current.withdraw();
    daemon.crosspond.withdraw();
}

fn viewed<E: Context>(
    node: &Node<E>,
    daemon: &Daemon<E>,
    anchor: Option<Anchor>,
) -> Option<Arc<View<E>>> {
    match View::of(node, &daemon.facts(), anchor) {
        Ok(view) => Some(Arc::new(view)),
        Err(error) => {
            tracing::warn!(
                target: "ducktape::node",
                event = "view_unpublished",
                %error,
                reason = "view_unread",
                "the node could not pin a view of its state; reads see the last one"
            );
            None
        }
    }
}

async fn holding<E: Context>(writing: &mut Writing<E>, block: &Block) -> Result<Held> {
    let reachable = writing.source.as_ref().filter(|source| source.reachable());
    if let Some(source) = reachable {
        crate::fill::landing(&writing.daemon, source, block, &writing.streams);
    }
    let mut seen = 0;
    loop {
        let daemon = writing.daemon.clone();
        let source = writing.source.clone();
        let streams = writing.streams.clone();
        let past = writing.node.tip()?.height.max(seen);
        let fetch = |id| unblocked(&daemon, source.as_ref(), id, &streams, past);
        let (brings, asks) = Bringing::new();
        let mut hearing = Hearing {
            commands: &mut writing.commands,
            tally: &mut writing.tally,
            clock: &daemon.context,
        };
        let applying = writing.node.apply_bringing(block, brings);
        let (applied, unbrought) = hearing.carrying(block.height, applying, asks, fetch).await;
        let unblocked = match unbrought {
            Some(Raced::Held(held)) => return Ok(held),
            Some(Raced::Done(unblocked)) => Some(unblocked?),
            None => None,
        };
        let Err(node::Error::Host(host::Error::BlobUnavailable(id))) = applied else {
            return Ok(Held::Sequenced(applied?));
        };
        let unblocked = match unblocked {
            Some(unblocked) => unblocked,
            None => {
                bringing::lacks(block.height, id);
                match hearing.racing(Box::pin(fetch(id))).await {
                    Raced::Done(unblocked) => unblocked?,
                    Raced::Held(held) => return Ok(held),
                }
            }
        };
        match unblocked {
            Unblocked::Landed => continue,
            Unblocked::Passed(height) => seen = height,
        }
        let Some(source) = source else {
            continue;
        };
        let lacks = Lacks::Blob {
            block: block.height,
            id,
        };
        if let Raced::Held(held) = takes_the_state(writing, &source, lacks).await? {
            return Ok(held);
        }
        if writing.past(block) {
            return Ok(Held::TakenOver);
        }
    }
}

/// What a node lacks to go on from its own state, and no member gives it.
#[derive(Clone, Copy)]
enum Lacks {
    /// The blob a block reads.
    Blob { block: u64, id: abi::BlobId },
    /// The block after its tip.
    Block(u64),
}

impl Lacks {
    fn reason(&self) -> &'static str {
        match self {
            Lacks::Blob { .. } => "blob_unheld",
            Lacks::Block(_) => "block_unheld",
        }
    }

    /// The block it can't go on with.
    fn block(&self) -> u64 {
        match self {
            Lacks::Blob { block, .. } | Lacks::Block(block) => *block,
        }
    }

    fn blob(&self) -> Option<abi::BlobId> {
        match self {
            Lacks::Blob { id, .. } => Some(*id),
            Lacks::Block(_) => None,
        }
    }
}

/// Lets go of the state and takes the one at a head a member past it holds, answering nothing until it
/// has it. One of a version this core does not run would be of no use to it, so there it keeps its own
/// and leaves for the core that does.
async fn takes_the_state<E: Context>(
    writing: &mut Writing<E>,
    source: &source::Source,
    lacks: Lacks,
) -> Result<Raced<()>> {
    let daemon = writing.daemon.clone();
    let past = writing.node.tip()?.height;
    let pause = daemon.block_time();
    let mut hearing = Hearing {
        commands: &mut writing.commands,
        tally: &mut writing.tally,
        clock: &daemon.context,
    };
    let context = daemon.context.child("ahead");
    let ahead = Box::pin(statesync::ahead(context, pause, source.clone(), past));
    let ahead = match hearing.racing(ahead).await {
        Raced::Done(Ok(ahead)) => ahead,
        Raced::Done(Err(why)) => return Ok(keeps_its_state(past, &why.to_string())),
        Raced::Held(held) => return Ok(Raced::Held(held)),
    };
    let schedule = writing.node.host().schedule();
    let version = match version_after(schedule, past, ahead.height(), daemon.network.epoch_length) {
        Told::Here(version) => version,
        Told::Past(after) => {
            let own = Proving::from(&daemon, &writing.node, &writing.workspace, source)?;
            let proving = Proving { after, ..own };
            let now = match hearing.racing(Box::pin(proving.clone().runs_now())).await {
                Raced::Done(Ok(now)) => now,
                Raced::Done(Err(why)) => return Ok(keeps_its_state(past, &why)),
                Raced::Held(held) => return Ok(Raced::Held(held)),
            };
            if now.version() > host::protocol::CURRENT {
                return leaves_for_the_core_of(writing, source, now, proving).await;
            }
            now.version()
        }
    };
    moves::passes(writing.workspace.dir(), ROLE, version)?;
    let recovery = writing.node.recovery().clone();
    tracing::warn!(
        target: "ducktape::node",
        event = "state_readopting",
        height = past,
        block = lacks.block(),
        blob = lacks.blob().map(tracing::field::debug),
        reason = lacks.reason(),
        "no member gives what this node lacks to go on from its state; it lets go of that state and takes the one at the source's head, answering nothing until it has it"
    );
    writing.fills.send_replace(false);
    let (parts, adoption) = writing.node.release().await?;
    writing.unmarked = Some(past);
    let adopting = Box::pin(statesync::readopt(
        daemon.context.child("readopt"),
        &daemon.descriptor.network,
        parts,
        adoption,
        daemon.descriptor.id(),
        pause,
        source.clone(),
        ahead,
        recovery,
    ));
    let joined = match hearing.racing(adopting).await {
        Raced::Done(joined) => joined?,
        Raced::Held(held) => return Ok(Raced::Held(held)),
    };
    writing.node = joined.node;
    known::anchored(&writing.workspace, &joined.anchor)?;
    writing.unmarked = None;
    let tip = writing.node.tip()?;
    let head = match hearing
        .racing(Box::pin(head_at(source.client(), tip)))
        .await
    {
        Raced::Done(head) => head,
        Raced::Held(held) => return Ok(Raced::Held(held)),
    };
    Box::pin(readopted(writing, joined.anchor, head, past, lacks)).await?;
    writing.taken_over = Some(tip.height);
    writing.fills.send_replace(true);
    Ok(Raced::Done(()))
}

/// What tells which version the block after a head runs.
#[derive(Debug, PartialEq, Eq)]
enum Told {
    /// This node's own state, which holds the close that governs that block.
    Here(u64),
    /// The network's records at or past this height.
    Past(u64),
}

fn version_after(schedule: Schedule, past: u64, head: u64, epoch_length: u64) -> Told {
    let next = head + 1;
    let governs = governing(next, epoch_length);
    let is_held = governs.is_none_or(|close| close <= past);
    match schedule.execution(next) {
        Ok(_) if is_held => Told::Here(schedule.version(next)),
        _ => Told::Past(governs.map_or(past, |close| close.max(past))),
    }
}

/// Leaves for the core of the version the validators' records prove the network went on to, with the
/// state as it stands: that core opens it and takes the network's own.
async fn leaves_for_the_core_of<E: Context>(
    writing: &mut Writing<E>,
    source: &source::Source,
    now: Now,
    proving: Proving,
) -> Result<Raced<()>> {
    let daemon = writing.daemon.clone();
    let mut hearing = Hearing {
        commands: &mut writing.commands,
        tally: &mut writing.tally,
        clock: &daemon.context,
    };
    let now = match now {
        Now::Unreleased { .. } => now,
        Now::Named(Named { version, blob }) => {
            if !adopted::follows(&writing.workspace, blob)? {
                return Err(Error::Unfollowed { version });
            }
            let from = Some((source.clone(), Some(proving)));
            let fetched = Box::pin(core_fetched(&daemon, from, blob));
            match hearing.racing(fetched).await {
                Raced::Done(since) => since.unwrap_or(now),
                Raced::Held(held) => return Ok(Raced::Held(held)),
            }
        }
    };
    let signed = daemon.votes.heights();
    let others = Others {
        me: &daemon.identity,
        signed: &signed,
    };
    follows_the_network(&writing.node, &writing.workspace, now, &others)?;
    Ok(Raced::Done(()))
}

fn keeps_its_state(height: u64, why: &str) -> Raced<()> {
    tracing::warn!(
        target: "ducktape::node",
        event = "state_kept",
        height,
        %why,
        "no member gives what this node lacks to go on from its state, and it could not learn which version its network runs by now; it keeps the state it has and asks again as the network goes on"
    );
    Raced::Done(())
}

/// How a block that reads a blob this node lacks goes on.
enum Unblocked {
    Landed,
    /// Nobody gave it, and a member at this height is past the block that reads it.
    Passed(u64),
}

async fn unblocked<E: Context>(
    daemon: &Arc<Daemon<E>>,
    source: Option<&source::Source>,
    id: abi::BlobId,
    streams: &Arc<crate::fill::Streams>,
    past: u64,
) -> Result<Unblocked> {
    let reachable = source.filter(|source| source.reachable());
    let asked = reachable.map(|source| (source, crate::fill::batch(daemon, source, id, streams)));
    if let Some((source, Ok(()))) = asked {
        tokio::select! {
            () = streams.settled(&id) => {}
            () = source.unreachable() => {}
        }
    }
    let mut fetching = daemon.blobs.fetch_or(id, halo::Class::Critical, source);
    loop {
        match (fetching.next().await, source) {
            (Fetched::Landed, _) => return Ok(Unblocked::Landed),
            (Fetched::Unheld, None) => {}
            (Fetched::Unheld, Some(source)) => {
                let ahead = statesync::ahead(
                    daemon.context.child("readopt"),
                    daemon.block_time(),
                    source.clone(),
                    past,
                );
                let landed = async { while fetching.next().await == Fetched::Unheld {} };
                let height = tokio::select! {
                    ahead = ahead => ahead?.height(),
                    () = landed => return Ok(Unblocked::Landed),
                };
                return Ok(match fetching.again().await {
                    Fetched::Landed => Unblocked::Landed,
                    Fetched::Unheld => Unblocked::Passed(height),
                });
            }
        }
    }
}

async fn head_at(source: Client, tip: host::Tip) -> Option<crate::wire::Head> {
    let ask = crate::wire::BlockAsk {
        by: crate::wire::BlockRef::Height(tip.height),
        most: 0,
    };
    let block = source.block(ask).await.ok().flatten()?;
    let named = block.id == tip.id;
    named.then_some(crate::wire::Head {
        height: block.height,
        id: block.id,
        time: block.time,
    })
}

async fn readopted<E: Context>(
    writing: &mut Writing<E>,
    anchor: Anchor,
    head: Option<crate::wire::Head>,
    past: u64,
    lacked: Lacks,
) -> Result<()> {
    let daemon = writing.daemon.clone();
    let Writing {
        node,
        consensus,
        tracker,
        known,
        query_fuel,
        rpc_cpus,
        ..
    } = writing;
    node.meter_queries(*query_fuel);
    node.place_tidy(crate::cores::onto_the_rpc_cpus(rpc_cpus.clone()));
    let tip = node.tip()?;
    tracing::warn!(
        target: "ducktape::node",
        event = "state_readopted",
        height = tip.height,
        block = lacked.block(),
        blob = lacked.blob().map(tracing::field::debug),
        reason = lacked.reason(),
        "the node took the state at the source's head in place of its own, which no member gave it what it lacked to go on from, and goes on from there"
    );
    retable_halo(&daemon, node, tip.height, known).await;
    read_who_joins(node, tip.height, &daemon.anyone_joins).await;
    let consenting = consensus.is_some();
    if consenting {
        reseat_halo(&daemon, node, tip.height, known).await;
    }
    published(node, &daemon, Some(anchor.clone()));
    daemon.settling.adopted(
        node::Settled {
            height: tip.height,
            root: node.host().root()?.0,
        },
        node.host().schedule(),
    );
    daemon.tips.send_replace(tip.height);
    daemon.readopted(head, tip.height).await;
    daemon.blobs.readopted(
        tip.height,
        recorded_bundles(&node.host().source(), daemon.blobs.open())?,
    )?;
    crate::page::told(&daemon.voted_page, node.host().adopted_web()?);
    let Some(consensus) = consensus.as_mut() else {
        return Ok(());
    };
    consensus.membership.anchored(anchor.clone());
    consensus.snapshots.rest(node.host().store());
    let epoch = daemon.network.epoch_after(tip.height);
    let crossed = epoch != daemon.network.epoch_after(past);
    if crossed {
        let unrecorded =
            || Error::Corrupt(format!("the re-adopted state records no epoch {epoch}"));
        let members = node.epoch_members(epoch)?.ok_or_else(unrecorded)?;
        let validators = node.epoch_validators(epoch)?.ok_or_else(unrecorded)?;
        let seated = validators_of(&validators).ok_or(Error::Corrupt(format!(
            "epoch {epoch} seats an undecodable key"
        )))?;
        daemon.pool.seated(seated.as_ref().to_vec());
        tracker.track(epoch, &members);
        let cadence = cadence_in_force(node, &daemon.descriptor, consensus.timeouts)?;
        consensus
            .membership
            .seat(tip, node.host().root()?, &validators, cadence)
            .await?;
    } else {
        votes_again(&daemon, node, consensus, tip).await?;
    }
    if let Anchor::Finalized(certificate) = anchor {
        consensus.membership.goes_on_from(certificate);
    }
    Ok(())
}

fn kept_to(network: &Network, tip: u64, beside_the_state: [Option<u64>; 2]) -> u64 {
    let given_again = network.anchor(network.epoch_after(tip));
    let behind = beside_the_state
        .into_iter()
        .flatten()
        .filter(|height| *height >= given_again);
    behind.fold(tip, u64::min)
}

async fn votes_again<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    consensus: &mut Consensus<E>,
    tip: host::Tip,
) -> Result<()> {
    let caught_up = consensus.membership.caught_up(tip.height);
    if !caught_up {
        return Ok(());
    }
    let epoch = daemon.network.epoch_after(tip.height);
    let unrecorded = || Error::Corrupt(format!("the state records no epoch {epoch}"));
    let validators = node.epoch_validators(epoch)?.ok_or_else(unrecorded)?;
    let root = node.host().root()?;
    let cadence = cadence_in_force(node, &daemon.descriptor, consensus.timeouts)?;
    let standing = consensus
        .membership
        .seat(tip, root, &validators, cadence)
        .await?;
    tracing::info!(
        target: "ducktape::node",
        event = "state_caught_up",
        height = tip.height,
        epoch,
        ?standing,
        "the state took every finalized block the node held when it started"
    );
    Ok(())
}

/// Says the receipts of the bundles made whole since the block before, over that block.
fn receipted<E: Context>(writing: &mut Writing<E>) -> Flow {
    let Writing { daemon, node, .. } = &*writing;
    let due = daemon.blobs.owed();
    let said = node
        .tip()
        .map_err(Error::from)
        .and_then(|tip| receipts_for(daemon, node, tip.height, due, false));
    if let Err(error) = said {
        writing.ends_by("receipts_unsaid", None, error);
    }
    Flow::Writing
}

fn receipts_for<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    height: u64,
    due: Vec<blob::service::Due>,
    reseated: bool,
) -> Result<()> {
    let role = node.host().role(role::BLOBS)?.clone();
    for due in due {
        let fresh = Frame::sign(
            &daemon.key,
            &daemon.descriptor.id(),
            node.tip()?,
            Some(height),
            &role,
            abi::encode(&blob::contract::Op::from(due.says.clone())),
        )
        .encode();
        daemon.pool.receipt(pool::Receipt {
            says: due.says,
            posted: due.posted,
            fresh,
            reseated,
        });
    }
    Ok(())
}

fn vouched<E: Context>(writing: &Writing<E>, block: &Block) -> Result<()> {
    let tip = writing.node.tip()?;
    let carried = block
        .records()
        .find(|(_, settled)| settled.height == tip.height);
    let Some((_, settled)) = carried else {
        return Ok(());
    };
    let host = writing.node.host();
    let held = host.root()?.0;
    if held == settled.root {
        return Ok(());
    }
    Err(off_the_network(
        block.height,
        host.unmade()?,
        &held,
        &settled.root,
    ))
}

/// Why the state is another than the network's: a program it runs that this computer cannot, which
/// a state taken anew would not mend, or else damage.
fn off_the_network(
    height: u64,
    unmade: Option<(abi::ProgramId, abi::BlobId)>,
    held: &[u8],
    carried: &[u8],
) -> Error {
    match unmade {
        Some((program, code)) => Error::Unmade {
            height,
            program,
            code: abi::hex(code.digest()),
        },
        None => Error::Diverged {
            height,
            held: abi::hex(held),
            carried: abi::hex(carried),
        },
    }
}

async fn finalized_by<E: Context>(writing: &Writing<E>, block: &Block) -> Option<Certificate> {
    let consensus = writing.consensus.as_ref()?;
    consensus.finalized.certificate(block.height).await
}

async fn kept_again<E: Context>(writing: &Writing<E>, block: &Block) -> Result<()> {
    let certificate = finalized_by(writing, block).await;
    let daemon = &writing.daemon;
    let id = block.digest();
    daemon.votes.applied(id, block.height);
    daemon
        .record_unrecorded(&writing.node, block, id, certificate)
        .await?;
    listed_again(daemon, block);
    Ok(())
}

fn listed_again<E: Context>(daemon: &Daemon<E>, block: &Block) {
    if !block.carries_only_records() {
        return;
    }
    daemon.activity.offer(crate::activity::Block {
        height: block.height,
        time: block.time,
        records: Vec::new(),
        refused: Vec::new(),
        settles: false,
    });
}

async fn applied<E: Context>(
    writing: &mut Writing<E>,
    block: &Block,
    phases: &mut Phases,
) -> Result<Flow> {
    let clock = writing.daemon.clone();
    let mut lap = Lap::start(&clock.context);
    if writing.past(block) {
        return Ok(Flow::Writing);
    }
    let before_the_tip = block.height < writing.node.tip()?.height;
    if before_the_tip {
        kept_again(writing, block).await?;
        return Ok(Flow::Writing);
    }
    vouched(writing, block)?;
    let certificate = finalized_by(writing, block).await;
    let opened = match &certificate {
        Some(certificate) => writing.daemon.crosspond.opened_by(block, certificate)?,
        None => None,
    };
    phases.publishing = lap.lap();
    let sequenced = match holding(writing, block).await? {
        Held::Sequenced(sequenced) => sequenced,
        Held::TakenOver => return Ok(Flow::Writing),
        Held::Closing(closer) => return Ok(Flow::Closing(closer)),
        Held::Unasked => return Ok(Flow::Unasked),
    };
    phases.applying = lap.lap();
    let workspace = writing.workspace.clone();
    let Writing {
        daemon,
        node,
        consensus,
        tracker,
        known,
        source,
        following,
        keeping,
        ..
    } = writing;
    let daemon: &Daemon<E> = daemon;
    let consenting = consensus.is_some();
    let anchor = match (certificate, consensus.as_mut()) {
        (Some(certificate), _) => Some(Anchor::Finalized(certificate)),
        (None, Some(consensus)) => consensus.finalized.anchor(node.tip()?).await,
        (None, None) => None,
    };
    let finalization = match &anchor {
        Some(Anchor::Finalized(certificate)) => Some(certificate.clone()),
        Some(Anchor::Genesis(_)) | None => None,
    };
    let closes = daemon.network.closes_an_epoch(block.height);
    let (members_written, joining_written, lanes_written) = match &sequenced {
        Sequenced::Applied { applied, .. } => {
            let validators = node.host().role(role::VALIDATORS)?;
            let members_written = applied
                .wrote(validators)
                .is_some_and(|writes| !writes.is_empty());
            let halo = node.host().role(role::HALO)?;
            (
                members_written,
                rewrites(applied, validators),
                rewrites(applied, halo),
            )
        }
        Sequenced::Replayed => (false, false, false),
    };
    if lanes_written {
        retable_halo(daemon, node, block.height, known).await;
    }
    if joining_written {
        read_who_joins(node, block.height, &daemon.anyone_joins).await;
    }
    let reseats = consenting && (members_written || closes);
    if reseats {
        reseat_halo(daemon, node, block.height, known).await;
    }
    let replayed = matches!(sequenced, Sequenced::Replayed);
    let opens_an_epoch = !replayed && closes;
    let state_view = viewed(node, daemon, anchor.clone());
    let protocol_close = consenting && closes && node.tip()?.height == block.height;
    if protocol_close {
        daemon
            .history
            .protocol_close(node, &daemon.network, &daemon.descriptor)?
            .await?;
    }
    if closes {
        record_close(daemon, node, block.height, state_view.clone())?;
    } else {
        remember_close(daemon, node, block.height, state_view.clone())?;
    }
    let opening = daemon.network.opens_an_epoch(block.height);
    let opens_a_close = opened
        .as_ref()
        .is_some_and(|(closed, _)| daemon.network.closes_an_epoch(closed.height));
    let settles = [
        !block.carries_only_records(),
        closes,
        opens_a_close,
        !consenting,
    ]
    .contains(&true);
    if let Some((closed, opened)) = opened {
        keep_change(daemon, node, closed, opened).await;
    }
    let protocol_opening = opening && consenting;
    if protocol_opening {
        daemon
            .history
            .protocol_opening(block, finalization.as_ref())
            .await?;
    }
    let anchored_anew = daemon
        .network
        .anchors_anew(block.height, node.tip()?.height);
    let opened_on = finalization.clone().filter(|_| anchored_anew);
    let id = block.digest();
    daemon.votes.applied(id, block.height);
    if let Some(consensus) = consensus {
        begin_stretches(&consensus.finalized, daemon, node, keeping)?;
    }
    let floor = daemon
        .network
        .first(daemon.network.epoch_after(block.height))
        .saturating_sub(1);
    daemon.settling.applied(
        node::Settled {
            height: block.height,
            root: node.host().root()?.0,
        },
        floor,
        node.host().schedule(),
    );
    phases.publishing += lap.lap();
    let (wrote, in_history) = match sequenced {
        Sequenced::Applied {
            mut applied,
            carried,
        } => {
            let ran = crate::blocks::ran(block, &carried)?;
            let receipts = std::mem::take(&mut applied.submissions);
            phases.took(node.host().spent(), &receipts, &carried);
            phases.wrote = Some(crate::work::Wrote {
                writes: applied.writes.clone(),
                stood: phases.commit.wrote.stood.clone(),
                places: applied.places.clone(),
            });
            let records = std::mem::take(&mut applied.records);
            let refused = crate::activity::refused(&records, &receipts);
            let did = crate::blocks::Did {
                receipts,
                waits: std::mem::take(&mut applied.waits),
                ended: std::mem::take(&mut applied.ended),
            };
            let recorded = daemon
                .record(node, block, id, ran, Some(did), finalization)
                .await?;
            phases.proposing = recorded.proposing;
            phases.keeping = recorded.keeping;
            daemon.activity.offer(crate::activity::Block {
                height: block.height,
                time: block.time,
                records,
                refused,
                settles,
            });
            (Some(applied), recorded.in_history)
        }
        Sequenced::Replayed => {
            let in_history = daemon
                .record_unrecorded(node, block, id, finalization)
                .await?;
            listed_again(daemon, block);
            (None, in_history)
        }
    };
    if settles {
        daemon.history.settle()?;
    }
    if let Some(certificate) = opened_on {
        known::anchored(&workspace, &Anchor::Finalized(certificate))?;
    }
    phases.recording = lap.lap();
    announce(daemon, in_history, state_view, wrote.as_deref());
    phases.publishing += lap.lap();
    let (adopts_a_core, adopts_a_web) = match &wrote {
        Some(applied) => (
            node.host().adopts_core(&applied.writes)?,
            node.host().adopts_web(&applied.writes)?,
        ),
        None => (false, false),
    };
    if adopts_a_web {
        crate::page::told(&daemon.voted_page, node.host().adopted_web()?);
    }
    if let Some(applied) = wrote {
        let blobs = node.host().role(role::BLOBS)?;
        let writes = applied.wrote(blobs).cloned();
        let due = daemon
            .blobs
            .applied(block.height, &writes.unwrap_or_default())?;
        let reseated = members_written || closes;
        if consenting {
            receipts_for(daemon, node, block.height, due, reseated)?;
        }
        phases.receipting = lap.lap();
    }
    let next = node.host().source().next_height()?;
    let schedule = node.host().schedule();
    let begins_a_version = schedule.version(next) != schedule.version(block.height);
    if begins_a_version {
        moves::passes(workspace.dir(), ROLE, schedule.version(next))?;
    }
    let executes_next = schedule.execution(next).is_ok();
    let follows = adopts_a_core || !executes_next || following.waits;
    if follows {
        let signed = daemon.votes.heights();
        let others = Others {
            me: &daemon.identity,
            signed: &signed,
        };
        let voted = follows_the_vote(node, &workspace, &others)?;
        awaits(&clock, node, &workspace, source.as_ref(), voted, following)?;
    }
    if !opens_an_epoch {
        if let Some(consensus) = consensus.as_mut() {
            votes_again(daemon, node, consensus, block.tip()).await?;
        }
        phases.seating = lap.lap();
        return Ok(Flow::Writing);
    }
    let epoch = daemon.network.epoch_after(block.height);
    let unrecorded = || Error::Corrupt(format!("the boundary block records no epoch {epoch}"));
    let members = node.epoch_members(epoch)?.ok_or_else(unrecorded)?;
    let validators = node.epoch_validators(epoch)?.ok_or_else(unrecorded)?;
    let seated = validators_of(&validators).ok_or(Error::Corrupt(format!(
        "epoch {epoch} seats an undecodable key"
    )))?;
    daemon.pool.seated(seated.as_ref().to_vec());
    let Some(Consensus {
        timeouts,
        membership,
        snapshots,
        ..
    }) = consensus.as_mut()
    else {
        phases.seating = lap.lap();
        return Ok(Flow::Writing);
    };
    // The mesh admits every member, so a resident follows the chain; only
    // the validators vote and propose.
    tracker.track(epoch, &members);
    let cadence = cadence_in_force(node, &daemon.descriptor, *timeouts)?;
    membership
        .seat(block.tip(), node.host().root()?, &validators, cadence)
        .await?;
    phases.seating = lap.lap();
    let follows = !validators.contains(&daemon.identity);
    match follows {
        true => snapshots.take(node, block.height, anchor),
        false => snapshots.rest(node.host().store()),
    }
    phases.snapshotting = lap.lap();
    Ok(Flow::Writing)
}

fn record_close<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    height: u64,
    view: Option<Arc<View<E>>>,
) -> Result<()> {
    let at_the_tip = node.tip()?.height == height;
    if !at_the_tip {
        return Ok(());
    }
    daemon.crosspond.close(node, &daemon.network, height, view)
}

fn remember_close<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    height: u64,
    view: Option<Arc<View<E>>>,
) -> Result<()> {
    let at_the_tip = node.tip()?.height == height;
    if !at_the_tip {
        return Ok(());
    }
    daemon
        .crosspond
        .remember(node, &daemon.network, height, view)
}

async fn keep_change<E: Context>(
    daemon: &Daemon<E>,
    node: &Node<E>,
    closed: Arc<crate::crosspond::Closed>,
    opened: Arc<crate::crosspond::Opened>,
) {
    let signing = crate::history::Signing {
        network: &daemon.descriptor.network,
        epoch_length: daemon.network.epoch_length,
    };
    let height = closed.height;
    let kept = daemon
        .history
        .change_point(node, &signing, closed, opened)
        .await;
    if let Err(error) = kept {
        tracing::warn!(height, %error, "the validator-set change at this close is not kept");
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use commonware_runtime::{Runner as _, Storage as _, Supervisor as _, tokio as runtime};
    use futures::channel::mpsc;

    use node_home::Place;

    fn listen(live: Option<std::net::SocketAddr>) -> super::Listen {
        let any = Place::Only("127.0.0.1:0".parse().unwrap());
        super::Listen {
            p2p: any,
            http: any,
            tls: None,
            halo: any,
            live,
        }
    }

    #[test]
    fn a_role_program_that_cannot_read_the_nodes_ask_is_named_and_set_first_not_corrupt() {
        let said = |reason: &str| {
            crate::Error::Role(crate::Unanswered {
                role: abi::role::VALIDATORS,
                program: "valset".into(),
                read: "Valset(Members)".into(),
                refusal: abi::Refusal::new(reason, "unknown variant"),
            })
            .to_string()
        };
        let older = said(abi::reason::PROTOCOL);
        assert!(
            older.contains("reads Valset(Members) from valset"),
            "{older}"
        );
        assert!(older.contains("Set the newer valset"), "{older}");
        assert!(!older.contains("corrupt"), "{older}");
        let refused = said(abi::reason::UNAUTHORIZED);
        assert!(!refused.contains("Set the newer"), "{refused}");
    }

    #[test]
    fn a_nodes_own_state_tells_the_version_past_a_head_only_where_it_holds_the_close_that_governs()
    {
        use super::{Schedule, Told, version_after};
        use host::protocol::{Activation, CURRENT};
        let schedule = |version| Schedule::initial(Activation { version, from: 1 });
        let told = |past, head| version_after(schedule(CURRENT), past, head, 64);
        assert_eq!(told(10, 63), Told::Here(CURRENT), "nothing governs yet");
        assert_eq!(told(10, 64), Told::Past(63));
        assert_eq!(told(126, 190), Told::Past(127));
        assert_eq!(told(127, 191), Told::Here(CURRENT));
        assert_eq!(told(127, 192), Told::Past(191));
        let later = version_after(schedule(CURRENT + 1), 127, 130, 64);
        assert_eq!(later, Told::Past(127), "a version this core does not run");
    }

    #[test]
    fn a_node_is_handed_the_blocks_its_tables_lost_since_the_epoch_opened_once_more() {
        let network = super::Network { epoch_length: 64 };
        let kept = |history, activity| super::kept_to(&network, 150, [history, activity]);
        assert_eq!(kept(Some(150), Some(150)), 150);
        assert_eq!(kept(Some(140), Some(150)), 140);
        assert_eq!(kept(Some(150), Some(127)), 127);
        assert_eq!(kept(Some(126), None), 150, "a state taken over since");
        assert_eq!(super::kept_to(&network, 127, [Some(126), Some(120)]), 127);
    }

    #[test]
    fn only_a_never_addressed_member_publishes_its_first_direct_bind() {
        let mut member = abi::kernel::validators::Member {
            key: vec![1; 32],
            address: None,
            halo: String::new(),
        };
        for bind in ["127.0.0.1:9100", "[::]:9100", "0.0.0.0:9100"] {
            assert_eq!(
                super::first_registration(&member, bind.parse().unwrap()),
                None
            );
        }
        let direct = "192.0.2.1:9100".parse().unwrap();
        assert_eq!(
            super::first_registration(&member, direct),
            Some("192.0.2.1:9100".into())
        );
        member.halo = "node.example:9100".into();
        assert_eq!(super::first_registration(&member, direct), None);
    }

    #[test]
    fn a_node_whose_socket_a_flag_names_is_taken_names_it_and_does_not_start() {
        use super::Listen;

        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (by_tcp, by_udp) = (tcp.local_addr().unwrap(), udp.local_addr().unwrap());
        let free = listen(None);
        let (p2p, http) = (Place::Only(by_tcp), Place::Only(by_tcp));
        let halo = Place::Only(by_udp);
        let (tls, live) = (Some(by_tcp), Some(by_udp));
        let taken = [
            ("--listen", by_tcp, Listen { p2p, ..free }),
            ("--http", by_tcp, Listen { http, ..free }),
            ("--tls", by_tcp, Listen { tls, ..free }),
            ("--halo", by_udp, Listen { halo, ..free }),
            ("--live", by_udp, Listen { live, ..free }),
        ];
        for (flag, at, listen) in taken {
            let Err(crate::Error::Address(said)) = listen.bind() else {
                panic!("a taken {flag} socket refuses the start");
            };
            assert!(said.starts_with(&format!("{flag} {at}: ")), "{said}");
        }
    }

    #[test]
    fn a_node_whose_usual_ports_are_taken_starts_and_knows_which_it_missed() {
        use super::{Listen, Missed};

        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let (by_tcp, by_udp) = (tcp.local_addr().unwrap(), udp.local_addr().unwrap());
        let usual = Listen {
            p2p: Place::Usual(by_tcp),
            halo: Place::Usual(by_udp),
            ..listen(None)
        };
        let bound = usual.bind().unwrap();
        assert_ne!(bound.p2p.local_addr().unwrap(), by_tcp);
        assert_ne!(bound.halo.local_addr().unwrap(), by_udp);
        let missed = Missed {
            p2p: Some(by_tcp),
            http: None,
            halo: Some(by_udp),
        };
        assert_eq!(bound.missed, missed);
        assert_eq!(listen(None).bind().unwrap().missed, Missed::default());
    }

    #[test]
    fn a_node_waits_for_a_port_the_network_sends_other_nodes_to() {
        use super::Missed;

        let usual = Some("0.0.0.0:9000".parse().unwrap());
        let sent = |missed: Missed, address: Option<&str>, halo: &str| {
            let member = abi::kernel::validators::Member {
                key: vec![1; 32],
                address: address.map(str::to_owned),
                halo: halo.to_owned(),
            };
            missed.nobody_is_sent_there(&member).err()
        };
        let none = Missed::default();
        let (p2p, http, halo) = (
            Missed { p2p: usual, ..none },
            Missed {
                http: usual,
                ..none
            },
            Missed {
                halo: usual,
                ..none
            },
        );
        let (tcp, wss) = (Some("tcp://a.example:9000"), Some("wss://a.example"));
        for missed in [p2p, http, halo] {
            assert!(sent(missed, None, "").is_none(), "{missed:?}");
        }
        assert!(sent(http, tcp, "a.example:9100").is_none());
        assert!(sent(p2p, wss, "a.example:9100").is_none());
        assert!(sent(halo, tcp, "").is_none());
        for (missed, address, told) in [
            (p2p, tcp, "tcp://a.example:9000"),
            (http, wss, "wss://a.example"),
            (halo, wss, "a.example:9100"),
        ] {
            let said = sent(missed, address, "a.example:9100").unwrap().to_string();
            assert!(said.starts_with("0.0.0.0:9000: "), "{said}");
            assert!(said.contains(told), "{said}");
        }
    }

    #[test]
    fn a_node_run_without_live_binds_no_live_socket() {
        assert!(listen(None).bind().unwrap().live.is_none());
        let live = Some("127.0.0.1:0".parse().unwrap());
        assert!(listen(live).bind().unwrap().live.is_some());
    }

    use abi::{Outcome, role};
    use blob::contract::{Entry, Op};
    use disk::Damage;
    use fixture_programs::Change;
    use host::Applied;

    use super::{
        Event, Feeding, Housekeeping, Phases, Slowest, bundles_put, commit_parts, execute_parts,
        listing, ms, recorded_bundles, rewrites, slow_of, slowest_of,
    };
    use crate::view::tests::{hosted, next_block};

    async fn fed_next(
        deliveries: &mut Option<mpsc::UnboundedReceiver<u32>>,
        asked: &mut mpsc::UnboundedReceiver<u32>,
        housekeeping: Housekeeping,
    ) -> Event<u32, u32> {
        let mut feeding = Feeding {
            deliveries,
            core: None,
            votes: None,
            arrivals: None,
            strands: &mut tokio::sync::watch::channel(None).1,
            held: false,
        };
        feeding.next(asked, housekeeping).await
    }

    fn follow<E: crate::Context>(
        node: &node::Node<E>,
        workspace: &crate::Workspace,
    ) -> crate::Result<super::Voted> {
        let signed = BTreeMap::new();
        let me = node.epoch_validators(0)?.unwrap_or_default().concat();
        let others = super::Others {
            me: &me,
            signed: &signed,
        };
        super::follows_the_vote(node, workspace, &others)
    }

    #[test]
    fn a_core_whose_turns_are_counted_is_left_for_once_said_and_not_again_after_going_back() {
        use abi::protocol::{Away, Binary, Core, Platform, TURNS, Turns, core_key};
        use commonware_runtime::{Runner as _, tokio as runtime};
        use fixture_valset::{Motion, Op};
        use host::protocol::CURRENT;
        use node_home::adopted::{
            self,
            moves::{self, Moves, Step, Try},
        };

        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::Workspace::at(dir.path());
        let path = dir.path().to_owned();
        let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
        runtime::Runner::new(config).start(|context| async move {
            let context = node::Steady::new(context);
            let (mut node, _, key) = crate::view::tests::found_at(&context, &path).await;
            let framed = blob::frame("program", b"the next node").unwrap();
            let core = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
            node.host().blobs().write(&core, &framed).unwrap();
            let binary = Binary {
                blob: core,
                len: framed.len() as u64,
            };
            let adopted = Core {
                version: CURRENT,
                platforms: vec![Platform {
                    name: adopted::platform(),
                    node: binary,
                    halo: binary,
                }],
            };
            let turns = |away| Turns {
                decision: 7,
                version: CURRENT,
                signed: false,
                failed: None,
                away,
                source: None,
            };
            let counted = |turns: Turns| {
                let rows = vec![
                    (core_key(CURRENT), abi::encode(&adopted)),
                    (TURNS.as_bytes().to_vec(), abi::encode(&turns)),
                ];
                Op::Vote(Motion::Write { rows })
            };
            next_block(&mut node, &[(&key, counted(turns(Vec::new())))]).await;
            let first = follow(&node, &workspace).unwrap();
            let unlisted = crate::leaving::Word {
                decision: 7,
                stands: false,
            };
            assert_eq!(
                (first.lacks, first.says, first.waits),
                (None, Some(unlisted), true)
            );
            let me = node.epoch_validators(0).unwrap().unwrap().remove(0);
            let said = Away {
                key: me,
                decision: 7,
            };
            next_block(&mut node, &[(&key, counted(turns(vec![said])))]).await;
            let leaves = follow(&node, &workspace).err().unwrap();
            assert!(matches!(leaves, crate::Error::Outdated { version } if version == CURRENT));
            let kept = moves::read(&path, super::ROLE).unwrap().unwrap();
            let chosen = Try {
                core,
                decision: Some(7),
                executes_before: CURRENT,
                step: Step::Next,
            };
            assert_eq!(kept.tries, Some(chosen.clone()));

            let step = Step::Failed {
                why: "it did not open".to_owned(),
            };
            let back = Moves {
                worked: None,
                tries: Some(Try { step, ..chosen }),
            };
            std::fs::write(path.join("core/node.moves"), stored::encode(&back)).unwrap();
            let stays = follow(&node, &workspace).unwrap();
            assert_eq!((stays.says, stays.waits), (None, false));
        });
    }

    #[test]
    fn a_vote_is_followed_from_its_block_and_a_height_past_this_binary_waits_for_its_core() {
        use abi::protocol::{
            Activation, Adoption, Binary, Core, LATEST, Platform, Upgrade, change_key, core_key,
        };
        use commonware_runtime::{Runner as _, tokio as runtime};
        use fixture_valset::{Motion, Op};
        use host::protocol::CURRENT;
        use node_home::adopted::{self, Role};

        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::Workspace::at(dir.path());
        let path = dir.path().to_owned();
        let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
        runtime::Runner::new(config).start(|context| async move {
            let context = node::Steady::new(context);
            let (mut node, _, key) = crate::view::tests::found_at(&context, &path).await;
            let signed = BTreeMap::new();
            let alone = super::Others {
                me: &[],
                signed: &signed,
            };
            let quiet = follow(&node, &workspace).unwrap();
            assert!(quiet.runs_next);
            assert_eq!(quiet.lacks, None);

            let framed = blob::frame("program", b"the next node").unwrap();
            let core = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
            let binary = Binary {
                blob: core,
                len: framed.len() as u64,
            };
            let previous = Activation {
                version: CURRENT,
                from: 0,
            };
            let next = Activation {
                version: CURRENT + 1,
                from: 9,
            };
            let adoption = Adoption {
                at: 1,
                upgrade: Upgrade { previous, next },
            };
            let adopted = Core {
                version: next.version,
                platforms: vec![Platform {
                    name: adopted::platform(),
                    node: binary,
                    halo: binary,
                }],
            };
            let unnamed = Core {
                version: next.version,
                platforms: Vec::new(),
            };
            let votes = |core: &Core| {
                let rows = vec![
                    (change_key(next.from), abi::encode(&adoption)),
                    (LATEST.as_bytes().to_vec(), abi::encode(&next.from)),
                    (core_key(core.version), abi::encode(core)),
                ];
                Op::Vote(Motion::Write { rows })
            };
            next_block(&mut node, &[(&key, votes(&unnamed))]).await;
            let voted = follow(&node, &workspace).unwrap();
            assert_eq!((voted.lacks, voted.runs_next), (None, true));
            let marked = path.join("core").join(format!("{:020}", next.version));
            assert!(marked.join("node.none").exists());

            next_block(&mut node, &[(&key, votes(&adopted))]).await;
            let voted = follow(&node, &workspace).unwrap();
            assert_eq!(
                voted.lacks,
                Some(core),
                "the vote's core is fetched before it is due"
            );
            assert!(voted.runs_next);

            let away = tempfile::tempdir().unwrap();
            let away = crate::Workspace::at(away.path());
            let later = b"the node after it";
            let framed_later = blob::frame("program", later).unwrap();
            let later = super::Named {
                version: next.version + 1,
                blob: blob::id_of(abi::HashKind::Sha256, &framed_later).unwrap(),
            };
            let landed = super::Now::Named(later);
            let not_landed = super::follows_the_network(&node, &away, landed, &alone).unwrap();
            assert_eq!(not_landed.lacks, Some(core));
            node.host()
                .blobs()
                .write(&later.blob, &framed_later)
                .unwrap();
            let passed_on = super::follows_the_network(&node, &away, landed, &alone);
            assert!(
                matches!(passed_on, Err(crate::Error::Outdated { version }) if version == later.version)
            );
            let newest = adopted::newest(away.dir(), Role::Node).unwrap().unwrap();
            assert_eq!((newest.version, newest.blob), (later.version, later.blob));
            let none_here = tempfile::tempdir().unwrap();
            let none_here = crate::Workspace::at(none_here.path());
            let version = later.version;
            let dropped = super::Now::Unreleased { version };
            let ends = super::follows_the_network(&node, &none_here, dropped, &alone);
            let error = ends.err().unwrap();
            assert!(matches!(error, crate::Error::Unreleased { version: at, .. } if at == version));
            assert!(matches!(super::Ended::of(error), super::Ended::Core(_)));
            let marked = none_here.dir().join("core").join(format!("{version:020}"));
            assert!(marked.join("node.none").exists());
            let replays = follow(&node, &away).unwrap();
            assert_eq!(
                (replays.lacks, replays.runs_next),
                (None, true),
                "a node that runs a later core never goes back to one its old blocks name"
            );

            while node.tip().unwrap().height + 1 < next.from {
                next_block(&mut node, &[]).await;
            }
            let cannot = follow(&node, &away).err().unwrap();
            assert!(
                matches!(cannot, crate::Error::Unrunnable { version } if version == next.version)
            );
            let due = follow(&node, &workspace).unwrap();
            assert_eq!(due.lacks, Some(core));
            assert!(
                !due.runs_next,
                "the height waits, and the node goes on running"
            );

            node.host().blobs().write(&core, &framed).unwrap();
            let landed = follow(&node, &workspace).err().unwrap();
            assert!(
                matches!(landed, crate::Error::Outdated { version } if version == next.version)
            );
            assert!(matches!(super::Ended::of(landed), super::Ended::Core(_)));
            let newest = adopted::newest(&path, Role::Node).unwrap().unwrap();
            assert_eq!(newest.blob, core);
            assert_eq!(std::fs::read(newest.program).unwrap(), b"the next node");

            std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
            let stays = follow(&node, &workspace).err().unwrap();
            assert!(
                matches!(stays, crate::Error::Unfollowed { version } if version == next.version)
            );
            assert!(matches!(super::Ended::of(stays), super::Ended::Core(_)));

            std::fs::write(workspace.settings_file(), "follow_core = \n").unwrap();
            let unread = follow(&node, &workspace).err().unwrap();
            let broke = super::Ended::of(unread);
            assert!(
                matches!(broke, super::Ended::Broke { damage: Damage::None, .. }),
                "a landing that fails for the node's own reason never reads as left for the core"
            );
        });
    }

    #[tokio::test]
    async fn a_height_this_binary_does_not_run_waits_for_its_core_while_commands_are_answered() {
        let (blocks, fed) = mpsc::unbounded();
        let (commands, mut asked) = mpsc::unbounded::<u32>();
        let (landing, mut landed) = futures::channel::oneshot::channel();
        blocks.unbounded_send(7).unwrap();
        commands.unbounded_send(0).unwrap();
        let mut deliveries = Some(fed);
        let mut feeding = Feeding {
            deliveries: &mut deliveries,
            core: Some(&mut landed),
            votes: None,
            arrivals: None,
            strands: &mut tokio::sync::watch::channel(None).1,
            held: true,
        };
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Asked(Some(0))));
        landing.send(None).unwrap();
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::CoreLanded(None)));
        feeding.core = None;
        feeding.held = false;
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Delivered(7)));
    }

    #[tokio::test]
    async fn a_block_that_came_goes_before_the_word_that_none_will() {
        let (blocks, fed) = mpsc::unbounded();
        let (_commands, mut asked) = mpsc::unbounded::<u32>();
        let (stranded, mut strands) = tokio::sync::watch::channel(None);
        blocks.unbounded_send(7).unwrap();
        stranded.send_replace(Some(6));
        let mut deliveries = Some(fed);
        let mut feeding = Feeding {
            deliveries: &mut deliveries,
            core: None,
            votes: None,
            arrivals: None,
            strands: &mut strands,
            held: false,
        };
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Delivered(7)));
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Stranded(6)));
        blocks.unbounded_send(8).unwrap();
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Delivered(8)), "a word is heard once");
    }

    #[test]
    fn only_a_failure_of_the_state_store_says_its_disk_lost_it() {
        let failed = || fluent31::Error::Corruption("block crc mismatch".into());
        let state = || host::Error::State(state::Error::Storage(failed()));
        let of_the_state = [
            crate::Error::from(state()),
            crate::Error::from(node::Error::Host(state())),
            crate::Error::from(statesync::Error::from(state())),
        ];
        for error in of_the_state {
            assert_eq!(error.state_damage(), Damage::Found, "{error}");
            assert!(!error.begins_again(), "{error}");
            let ended = super::Ended::of(error);
            let found = Damage::Found;
            assert!(matches!(ended, super::Ended::Broke { damage, .. } if damage == found));
        }
        let beside_it = [
            crate::Error::from(failed()),
            crate::Error::from(blob::Error::from(failed())),
            crate::Error::from(host::Error::from(blob::Error::from(failed()))),
        ];
        for error in beside_it {
            assert_eq!(error.state_damage(), Damage::None, "{error}");
            assert!(error.begins_again(), "{error}");
        }
        let unfloored = crate::Error::Corrupt("epoch 3 has no floor".into());
        assert_eq!(unfloored.state_damage(), Damage::None);
        assert!(!unfloored.begins_again());
    }

    #[test]
    fn a_writer_that_what_the_next_open_builds_again_broke_starts_again() {
        let failed = fluent31::Error::Corruption("block crc mismatch".into());
        let index = state::Error::Index("a key's row ends inside a place".into());
        let beside_the_state = [failed.into(), host::Error::from(index).into()];
        for error in beside_the_state {
            let broke = super::Ended::of(error);
            let of_the_state =
                matches!(&broke, super::Ended::Broke { damage, .. } if *damage != Damage::None);
            assert!(!of_the_state);
            let ended = super::outcome(Some(broke), Ok(7), 7).unwrap_err();
            assert!(matches!(ended, crate::Error::Broke { again: true, .. }));
        }
    }

    #[test]
    fn a_node_asked_to_start_again_does_though_its_state_would_not_close() {
        use super::{Ending, Stop};

        let unclosed = || Err(crate::Error::Corrupt("the disk is full".into()));
        let asked = || Stop::HaloEnded(Ending::AskedAgain { at: 91 });
        for closed in [Ok(7), unclosed()] {
            let ended = asked().ends(closed).unwrap_err();
            assert!(matches!(ended, crate::Error::AskedAgain { at: 91 }));
        }
        assert!(Stop::Asked.ends(Ok(7)).is_ok());
        let ended = Stop::Asked.ends(unclosed()).unwrap_err();
        assert!(matches!(ended, crate::Error::Corrupt(_)));
        let lost = || Stop::HaloEnded(Ending::Failed("lost".into()));
        let ended = lost().ends(Ok(7)).unwrap_err();
        assert!(matches!(ended, crate::Error::HaloEnded(_)));
        let ended = lost().ends(unclosed()).unwrap_err();
        assert!(matches!(ended, crate::Error::Corrupt(_)));
    }

    #[test]
    fn a_state_off_the_network_for_a_code_this_computer_cannot_compile_is_no_damaged_one() {
        let code = abi::BlobId::Sha256([7; 32]);
        for (unmade, damage) in [
            (Some(("p".to_owned(), code)), Damage::None),
            (None, Damage::Found),
        ] {
            let error = super::off_the_network(40, unmade, &[1], &[2]);
            assert_eq!(error.state_damage(), damage, "{error}");
            let ended = super::outcome(Some(super::Ended::of(error)), Ok(7), 7).unwrap_err();
            assert!(matches!(ended, crate::Error::Broke { again: false, .. }));
        }
    }

    #[test]
    fn a_corrupt_state_is_removed_whole_and_only_where_a_member_can_give_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::Workspace::at(dir.path());
        let partitions = workspace.runtime_dir();
        let config = runtime::Config::new().with_storage_directory(&partitions);
        runtime::Runner::new(config).start(|context| async move {
            let context = node::Steady::new(context);
            let store = super::StateStore::of(&workspace, "pond");
            let state = workspace.dir().join(host::STATE_DIR);
            let storage = state::Storage::open(&state).unwrap();
            let programs = ["kept".to_owned()];
            let opened = state::Store::open(context.child("store"), "pond", storage, programs);
            drop(opened.await.unwrap());
            let (marshal, _) = context.open("pond-marshal", b"tip").await.unwrap();
            drop(marshal);
            let commitments = || state::commitments(&partitions, "pond").unwrap().len();
            assert!(commitments() > 0);

            let found = crate::Error::Diverged {
                height: 40,
                held: "aa".to_owned(),
                carried: "bb".to_owned(),
            };
            let corrupted = || super::corrupted(&context, &store, &workspace, &[1; 32], &found);
            let kept = corrupted().await;
            assert!(matches!(kept, crate::Error::Broke { again: false, .. }));
            assert!(kept.to_string().contains(&found.to_string()), "{kept}");
            assert!(state.exists());
            assert!(commitments() > 0);
            workspace.write_source("https://source.example").unwrap();
            let removed = corrupted().await;
            assert!(matches!(removed, crate::Error::Broke { again: true, .. }));
            assert!(
                removed.to_string().contains(&found.to_string()),
                "{removed}"
            );
            assert!(!state.exists());
            assert_eq!(commitments(), 0);
            assert!(partitions.join("pond-marshal").exists());
        });
    }

    #[test]
    fn a_read_that_gave_nothing_back_leaves_a_store_the_disk_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = crate::Workspace::at(dir.path());
        std::fs::create_dir(workspace.dir().join(host::STATE_DIR)).unwrap();
        std::fs::write(workspace.dir().join(host::STATE_DIR).join("page"), b"held").unwrap();
        let store = super::StateStore::of(&workspace, "pond");
        futures::executor::block_on(async {
            assert!(store.lost(Damage::Found).await);
            assert!(!store.lost(Damage::None).await);
        });
        let config = runtime::Config::new().with_storage_directory(workspace.runtime_dir());
        runtime::Runner::new(config).start(|_| async move {
            assert!(!store.lost(Damage::Suspected).await);
        });
    }

    #[test]
    fn a_writer_that_broke_ends_with_what_broke_it_however_well_its_state_closed() {
        let full = || {
            crate::Error::from(std::io::Error::new(
                std::io::ErrorKind::StorageFull,
                "no space left on device",
            ))
        };
        let unclosed = || Err(crate::Error::Stopped);
        let ends = [(Ok(9), true), (Ok(7), false), (unclosed(), false)];
        for (closed, starts_again) in ends {
            let broke = super::Ended::of(full());
            let ended = super::outcome(Some(broke), closed, 7).unwrap_err();
            assert!(
                ended.to_string().contains("no space left on device"),
                "{ended}"
            );
            assert!(matches!(ended, crate::Error::Broke { again, .. } if again == starts_again));
        }
        assert_eq!(super::outcome(None, Ok(9), 7).unwrap(), 9);
    }

    #[test]
    fn a_program_is_rewritten_by_its_own_state_or_a_swap_of_its_code() {
        let applied = |place: &str, key: &[u8]| {
            let written = BTreeMap::from([(key.to_vec(), Some(vec![1]))]);
            applied(BTreeMap::from([(place.to_owned(), written)]))
        };
        assert!(rewrites(&applied("halo", b"l/x"), "halo"));
        assert!(rewrites(&applied(host::PROGRAMS, b"halo"), "halo"));
        assert!(!rewrites(&applied(host::PROGRAMS, b"blobs"), "halo"));
        assert!(!rewrites(&applied("blobs", b"halo"), "halo"));
        assert!(!rewrites(&self::applied(BTreeMap::new()), "halo"));

        let placed = BTreeMap::from([("owner/halo".to_owned(), "halo".to_owned())]);
        let renamed = Applied {
            places: Arc::new(host::Places::new(placed)),
            ..applied("halo", b"l/x")
        };
        assert!(rewrites(&renamed, "owner/halo"));
    }

    fn applied(programs: BTreeMap<String, BTreeMap<Vec<u8>, Option<Vec<u8>>>>) -> Applied {
        Applied {
            height: 1,
            admissions: Vec::new(),
            submissions: Vec::new(),
            unbegun: Vec::new(),
            waits: Vec::new(),
            ended: BTreeMap::new(),
            records: Vec::new(),
            writes: Arc::new(state::Writes {
                programs,
                local: BTreeMap::new(),
            }),
            changed: Arc::default(),
            root: abi::Root([0; 32]),
            places: Arc::default(),
        }
    }

    #[test]
    fn the_bundles_of_a_renamed_blobs_program_are_read_where_its_rows_stay() {
        const RENAMED: &str = "owner/blobs";
        hosted(|mut hosted| async move {
            let put = |body: &[u8]| {
                let entry = Entry::of(&blob::frame("chunk", body).unwrap()).unwrap();
                abi::encode(&Op::Put { blobs: vec![entry] })
            };
            let moved = abi::encode(&Change::Rename {
                from: "blobs".into(),
                to: RENAMED.into(),
            });
            let filled = abi::encode(&Change::Fill {
                role: role::BLOBS.into(),
                program: Some(RENAMED.into()),
            });
            let sent = vec![
                ("blobs", put(b"before")),
                ("programs", moved),
                ("programs", filled),
            ];
            hosted.apply(1, sent).await;
            let applied = hosted.apply(2, vec![(RENAMED, put(b"after"))]).await;

            let source = hosted.host.source();
            assert_eq!(source.role(role::BLOBS).unwrap(), RENAMED);
            assert_eq!(bundles_put(&source).unwrap(), 2);
            let recorded = recorded_bundles(&source, [0, 1, 2]).unwrap();
            assert_eq!(recorded.iter().map(|(n, _)| *n).collect::<Vec<_>>(), [0, 1]);
            let written = applied.wrote(RENAMED).unwrap();
            assert!(written.contains_key(&blob::contract::bundle_key(1)));
        });
    }

    #[tokio::test]
    async fn a_waiting_block_goes_before_a_waiting_command() {
        let (blocks, fed) = mpsc::unbounded();
        let (commands, mut asked) = mpsc::unbounded();
        let turns = 16;
        for turn in 0..turns {
            commands.unbounded_send(turn).unwrap();
            blocks.unbounded_send(turn).unwrap();
        }
        let mut deliveries = Some(fed);
        for turn in 0..turns {
            let event = fed_next(&mut deliveries, &mut asked, Housekeeping::Done).await;
            assert!(matches!(event, Event::Delivered(block) if block == turn));
        }
        let event = fed_next(&mut deliveries, &mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Asked(Some(0))));
    }

    #[tokio::test]
    async fn a_blob_that_landed_is_heard_with_no_block_and_after_one_that_waits() {
        let (blocks, fed) = mpsc::unbounded();
        let (_commands, mut asked) = mpsc::unbounded::<u32>();
        let mut deliveries = Some(fed);
        let arrivals = tokio::sync::Notify::new();
        let mut feeding = Feeding {
            deliveries: &mut deliveries,
            core: None,
            votes: None,
            arrivals: Some(&arrivals),
            strands: &mut tokio::sync::watch::channel(None).1,
            held: false,
        };
        arrivals.notify_one();
        blocks.unbounded_send(7).unwrap();
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::Delivered(7)));
        let event = feeding.next(&mut asked, Housekeeping::Done).await;
        assert!(matches!(event, Event::BlobsLanded));
    }

    #[tokio::test]
    async fn an_applied_block_owes_housekeeping_one_turn_before_whatever_waits() {
        let (blocks, fed) = mpsc::unbounded();
        let (commands, mut asked) = mpsc::unbounded();
        blocks.unbounded_send(7).unwrap();
        commands.unbounded_send(0).unwrap();
        let mut deliveries = Some(fed);
        let owed = Housekeeping::Owed;
        let event = fed_next(&mut deliveries, &mut asked, owed).await;
        assert!(matches!(event, Event::Housekeeping));
        let spare = Housekeeping::Spare;
        let event = fed_next(&mut deliveries, &mut asked, spare).await;
        assert!(matches!(event, Event::Delivered(7)));
        let event = fed_next(&mut deliveries, &mut asked, spare).await;
        assert!(matches!(event, Event::Asked(Some(0))));
        let event = fed_next(&mut deliveries, &mut asked, spare).await;
        assert!(matches!(event, Event::Housekeeping));
    }

    #[test]
    fn a_block_is_slow_past_one_block_time_and_its_verifying_is_what_the_host_did_not_spend() {
        let phases = Phases {
            total: Duration::from_millis(1001),
            applying: Duration::from_millis(900),
            executing: Duration::from_millis(200),
            committing: Duration::from_millis(300),
            releasing: Duration::from_millis(100),
            ..Phases::default()
        };
        assert!(phases.slow(1000));
        assert!(!phases.slow(1001));
        assert_eq!(phases.verifying(), Duration::from_millis(300));
        let replayed = Phases {
            applying: Duration::from_millis(5),
            executing: Duration::from_millis(9),
            ..Phases::default()
        };
        assert_eq!(replayed.verifying(), Duration::ZERO);
    }

    #[test]
    fn a_block_under_a_millisecond_past_its_time_is_not_slow_since_its_report_says_it_took_the_block_time()
     {
        let half_a_millisecond_past = Phases {
            total: Duration::from_micros(1_000_500),
            ..Phases::default()
        };
        assert_eq!(super::ms(half_a_millisecond_past.total), 1000);
        assert!(!half_a_millisecond_past.slow(1000));
        assert_eq!(
            slow_of(&half_a_millisecond_past, 7, 1000, 0, Duration::ZERO),
            None
        );
    }

    #[test]
    fn a_slow_commit_names_its_slowest_part_and_logs_every_part() {
        let commit = host::Committing {
            preparing: Duration::from_millis(2),
            promoted: host::Promoted {
                syncing: Duration::from_millis(40),
                ..host::Promoted::default()
            },
            wrote: host::Wrote {
                storing: Duration::from_millis(5),
                commitments: Duration::from_millis(900),
                keys: 12,
                slowest: Some((
                    "chat".into(),
                    host::Steps {
                        pruning: Duration::from_millis(880),
                        ..host::Steps::default()
                    },
                )),
                ..host::Wrote::default()
            },
            closing: Duration::from_millis(1),
        };
        let phases = Phases {
            total: Duration::from_millis(1100),
            committing: Duration::from_millis(950),
            commit,
            ..Phases::default()
        };
        let kept = slow_of(&phases, 9, 1000, 0, Duration::ZERO).unwrap();
        assert_eq!(
            kept.commit_step,
            Some(crate::health::Step {
                step: "commitment_prune".into(),
                program: Some("chat".into()),
                ms: 880,
            })
        );
        assert_eq!(
            commit_parts(&phases.commit),
            "prepare_ms=2 blob_lookup_ms=0 blob_encode_ms=0 blob_large_ms=0 blob_write_ms=0 \
             blob_roll_ms=0 blob_wait_ms=0 blob_sync_ms=40 store_write_ms=5 close_ms=1 commitment_merkleize_ms=0 commitment_apply_ms=0 commitment_commit_ms=0 \
             commitment_prune_ms=880 commitment_persist_ms=0 commitment_reader_ms=0 commitments_ms=900 keys=12 commitment=chat"
        );
        let replayed = Phases {
            total: Duration::from_millis(1100),
            ..Phases::default()
        };
        let kept = slow_of(&replayed, 9, 1000, 0, Duration::ZERO).unwrap();
        assert_eq!(kept.commit_step, None);
    }

    #[test]
    fn a_slow_block_names_the_slowest_part_of_the_commit_a_real_block_spent() {
        crate::view::tests::founded(|founded| async move {
            let commit = &founded.spent.commit;
            assert!(commit.wrote.keys > 0, "{commit:?}");
            assert!(!commit.wrote.storing.is_zero(), "{commit:?}");
            let mut phases = Phases {
                total: Duration::from_millis(1100),
                ..Phases::default()
            };
            phases.took(&founded.spent, &[], &[]);
            let step = commit.slowest().unwrap();
            let kept = slow_of(&phases, 1, 1000, 0, Duration::ZERO).unwrap();
            assert_eq!(
                kept.commit_step,
                Some(crate::health::Step {
                    step: step.step.to_owned(),
                    program: step.program.map(str::to_owned),
                    ms: ms(step.spent),
                })
            );
            let keys = format!("keys={}", commit.wrote.keys);
            assert!(commit_parts(&phases.commit).contains(&keys), "{phases:?}");
        });
    }

    #[test]
    fn a_slow_block_names_where_its_runs_spent_their_time_inside_them() {
        let mut phases = Phases {
            total: Duration::from_millis(5700),
            executing: Duration::from_millis(5695),
            ..Phases::default()
        };
        let harness = host::Ran {
            own: Duration::from_millis(900),
            state: Duration::from_millis(4000),
            blobs: Duration::from_millis(300),
            instances: Duration::from_millis(60),
            ..host::Ran::default()
        };
        let files = host::Ran {
            own: Duration::from_millis(50),
            state: Duration::from_millis(200),
            ..host::Ran::default()
        };
        let runs_an_op = |program: &str| host::clock::Work {
            program: program.to_owned(),
            purpose: abi::Purpose::Op(0),
        };
        phases.execute.inside = Arc::new(host::Inside {
            runs: BTreeMap::from([
                (runs_an_op("files"), files),
                (runs_an_op("harness"), harness),
            ]),
            outside_programs: host::Ran {
                parking: Duration::from_millis(40),
                ..host::Ran::default()
            },
            ..host::Inside::default()
        });
        let kept = slow_of(&phases, 1, 1000, 0, Duration::ZERO).unwrap();
        assert_eq!(
            kept.inside,
            crate::health::Inside {
                program: Some("harness".to_owned()),
                program_ms: 900,
                programs_ms: 950,
                state_ms: 4200,
                blobs_ms: 300,
                parking_ms: 40,
                instances_ms: 60,
                ..crate::health::Inside::default()
            }
        );
        let parts = execute_parts(&phases.execute);
        assert!(
            parts.contains("inside_program=harness inside_program_ms=900"),
            "{parts}"
        );
        assert!(
            parts.contains("inside_programs_ms=950 inside_state_ms=4200"),
            "{parts}"
        );
        assert!(
            parts.contains("inside_parking_ms=40 inside_instances_ms=60"),
            "{parts}"
        );
    }

    #[test]
    fn the_parts_of_every_block_are_told_by_what_they_are_within_and_commitments_are_one() {
        let ms = Duration::from_millis;
        let phases = Phases {
            total: ms(400),
            applying: ms(380),
            executing: ms(250),
            committing: ms(100),
            recording: ms(12),
            proposing: ms(7),
            execute: host::Executing {
                framing: ms(60),
                scheduling: ms(190),
                ..host::Executing::default()
            },
            commit: host::Committing {
                wrote: host::Wrote {
                    storing: ms(30),
                    commitments: ms(70),
                    keys: 12,
                    slowest: Some((
                        "chat".into(),
                        host::Steps {
                            pruning: ms(65),
                            ..host::Steps::default()
                        },
                    )),
                    ..host::Wrote::default()
                },
                ..host::Committing::default()
            },
            ..Phases::default()
        };
        let steps = phases.steps();
        let told: BTreeMap<crate::work::Step, Duration> = steps.iter().copied().collect();
        assert_eq!(told.len(), steps.len(), "each part once: {steps:?}");
        let mut spent = steps;
        spent.retain(|(_, spent)| !spent.is_zero());
        assert_eq!(
            spent,
            [
                (("block", "executing"), ms(250)),
                (("block", "committing"), ms(100)),
                (("block", "verifying"), ms(30)),
                (("block", "recording"), ms(12)),
                (("recording", "proposer"), ms(7)),
                (("committing", "commitments"), ms(70)),
                (("executing", "frames"), ms(60)),
                (("executing", "scheduled"), ms(190)),
                (("committing", "store_write"), ms(30)),
            ]
        );
    }

    #[test]
    fn a_slow_block_names_the_slowest_step_outside_its_frames_and_its_slowest_scheduled_entry() {
        let mut phases = Phases {
            total: Duration::from_millis(13500),
            executing: Duration::from_millis(13400),
            ..Phases::default()
        };
        phases.execute = host::Executing {
            framing: Duration::from_millis(4),
            scheduling: Duration::from_millis(13300),
            scheduled: Some(host::Scheduled {
                entry: 7,
                target: "egress".into(),
                spent: Duration::from_millis(13200),
            }),
            ..host::Executing::default()
        };
        let kept = slow_of(&phases, 1, 1000, 0, Duration::ZERO).unwrap();
        assert_eq!(
            kept.execute_step,
            Some(crate::health::Step {
                step: "scheduled".to_owned(),
                program: None,
                ms: 13300,
            })
        );
        assert_eq!(
            kept.scheduled,
            Some(crate::health::Scheduled {
                entry: 7,
                program: "egress".to_owned(),
                ms: 13200,
            })
        );
        let parts = execute_parts(&phases.execute);
        assert!(parts.contains("frames_ms=4"), "{parts}");
        assert!(parts.contains("scheduled_entry=7"), "{parts}");
    }

    #[test]
    fn a_slow_block_is_kept_with_its_phases_and_a_block_within_its_time_is_not() {
        let phases = Phases {
            total: Duration::from_millis(1500),
            behind: Duration::from_millis(40),
            applying: Duration::from_millis(1400),
            executing: Duration::from_millis(900),
            committing: Duration::from_millis(300),
            releasing: Duration::from_millis(100),
            slowest: Some(Slowest {
                spent: Duration::from_millis(800),
                program: "harness".into(),
                position: 3,
                tx: "ab".into(),
            }),
            ..Phases::default()
        };
        let kept = slow_of(&phases, 7, 1000, 2, Duration::from_millis(5)).unwrap();
        assert_eq!(
            (
                kept.height,
                kept.total_ms,
                kept.behind_ms,
                kept.executing_ms,
                kept.committing_ms,
                kept.releasing_ms,
                kept.verifying_ms,
                kept.commands,
                kept.commands_ms,
            ),
            (7, 1500, 40, 900, 300, 100, 100, 2, 5)
        );
        assert_eq!(
            kept.slowest,
            Some(crate::health::Slowest {
                ms: 800,
                program: "harness".into(),
                position: 3,
                tx: "ab".into(),
            })
        );
        assert_eq!(slow_of(&phases, 7, 1500, 0, Duration::ZERO), None);
    }

    #[test]
    fn the_slowest_frame_is_named_by_its_receipt_and_its_carried_id() {
        let receipt = |program: &str| abi::Receipt {
            program: program.into(),
            outcome: Outcome::Applied { output: Vec::new() },
            events: Vec::new(),
            nested: Vec::new(),
        };
        let receipts = [receipt("chat"), receipt("probe")];
        let carried = [
            node::Carried {
                frame: 0,
                id: [1; 32],
            },
            node::Carried {
                frame: 2,
                id: [2; 32],
            },
        ];
        let slowest = host::Slowest {
            position: 1,
            spent: Duration::from_millis(7),
        };
        assert_eq!(
            slowest_of(Some(slowest), &receipts, &carried),
            Some(Slowest {
                spent: Duration::from_millis(7),
                program: "probe".into(),
                position: 1,
                tx: hex::encode([2; 32]),
            })
        );
        assert_eq!(slowest_of(None, &receipts, &carried), None);
    }

    #[test]
    fn the_table_reads_as_one_line() {
        let lane = |name: &str, id, enabled, pinned| halo::Lane {
            name: name.into(),
            id,
            cap: halo::Class::Critical,
            enabled,
            pinned,
            since: 0,
        };
        let table = [
            lane("a/blobs", 0, true, true),
            lane("a/live", 1, false, false),
        ];
        assert_eq!(
            listing(&table),
            "a/blobs#0 critical served pinned, a/live#1 critical paused"
        );
    }
}
