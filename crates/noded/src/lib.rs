mod access;
mod activity;
mod admission;
mod behind;
mod blocks;
mod browsers;
mod card;
mod catalog;
mod census;
mod changes;
mod config;
mod cores;
mod crosspond;
mod ctx;
mod door;
mod exchange;
pub use exchange::{Synced, streamed_blobs};
pub use snapshot::fetch as fetch_snapshot;
mod fill;
mod fork;
mod founder;
mod founding;
mod halo;
mod halo_self;
mod handshake;
mod health;
mod history;
mod home;
mod known;
mod lane_call;
mod leaving;
mod link;
pub mod live;
mod loans;
mod mesh;
mod network;
mod newcomer;
mod newest_core;
mod node_halo;
mod old_blocks;
mod onboarding;
mod pack;
mod placing;
mod pool;
mod preparing;
mod query;
mod readers;
mod reads;
mod rejoin;
mod relay;
mod retain;
mod run;
mod section;
mod server;
mod sessions;
mod settling;
mod setup;
mod showing;
mod snapshot;
mod source;
mod speaks;
mod spending;
mod standing;
mod storage;
#[cfg(feature = "testkit")]
pub mod testkit;
mod traffic;
mod transport;
mod turns;
mod view;
mod work;
pub use node_client::wire;
mod page;
mod writer;

use std::sync::Arc;
use std::task::{self, Poll, Wake, Waker};
use std::time::Duration;

use abi::chain::Layer;
use abi::{AccountNumber, Origin, ProgramId, Refusal, carrier, reason};
use connections::Held;
use consensus::{Network, Votes};
use host::Applied;
use node::{Checked, Preconfirm, Taken};
use tokio::sync::watch;

pub use ::halo_lane::LANE as HALO_LANE;
pub use config::{
    ArtifactSettings, ConsensusSettings, CpuList, DEFAULT_HTTP, DEFAULT_LOG, KeepBlocks,
    LightSettings, LoadSettings, NodeConfig, Place, Resolve, Settings, asks_router, permits,
};
pub use cores::pin_block_threads;
pub use fork::{Forked, fork};
pub use founding::Founding;
pub use halo_node::Source;
pub use home::{DescriptorChain, runtime_config};
pub use mesh::{LINK_TIMEOUT, Mesh};
pub use node_client::{Client, Pooled, Upload};
pub use node_halo::OwnHalo;
pub use node_home::Logs;
use node_home::archive;
pub use node_home::cors;
pub use node_home::settle_sockets;
pub use node_home::signalled;
pub use node_home::{Descriptor, HaloNode, Workspace};
pub use node_home::{Pairing, Placement, Web};
pub use node_seal::SetupCode;
pub use node_seal::reach::Pass;
pub use run::{
    HaloConfig, Joining, Listen, Listeners, LoadConfig, Missed, Running, enroll, init, join, run_on,
};
pub use seating::endpoint::{Endpoint, Scheme};
pub use server::HttpTraffic;
pub use setup::{Programs, SetUp, is_met_by_its_code, set_up};
pub use view::{View, Views};
pub use wire::{NODE_CONTRACT, Status};

use crate::changes::{Changes, Follows, Subscription, Wrote};
use crate::turns::Party;
use crate::wire::Head;

pub trait Context:
    clock::Context + commonware_runtime::Network + commonware_runtime::Resolver
{
}

impl<E> Context for E where
    E: clock::Context + commonware_runtime::Network + commonware_runtime::Resolver
{
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the founding file does not parse: {0}")]
    Founding(#[from] toml::de::Error),
    #[error(
        "the founding file's limits.{name} is under {least}, the least a network runs its vote on"
    )]
    Limits { name: &'static str, least: u64 },
    #[error("the node has no p2p socket: pass --listen or set listen in node.toml")]
    NoListen,
    #[error("the node has no halo socket: pass --halo or set halo in node.toml")]
    NoHalo,
    #[error(
        "this network takes in no computer without an address: run the same command with --halo-address <host:port>, the host and UDP port where its members reach this computer"
    )]
    NoHaloAddress,
    #[error("the consensus timeouts are refused: {0}")]
    Cadence(#[from] consensus::CadenceError),
    #[error("{0}")]
    Address(String),
    #[error("tls: {0}")]
    Tls(String),
    #[error("the workspace is corrupt: {0}")]
    Corrupt(String),
    #[error("the workspace holds a record this release does not read: {0}")]
    Unread(#[from] stored::Unread),
    #[error("{0}")]
    Role(Unanswered),
    #[error("the state's root {held} is not the root {carried} block {height} carries for it")]
    Diverged {
        height: u64,
        held: String,
        carried: String,
    },
    #[error(
        "this computer cannot compile code {code}, which {program} runs on the network, so the node follows it no further than block {height}"
    )]
    Unmade {
        height: u64,
        program: ProgramId,
        code: String,
    },
    #[error(transparent)]
    Client(#[from] node_client::Error),
    #[error("the node cannot tell whether its source's state is its network's: {0}")]
    SourceUnfollowed(#[from] node_client::Unfollowed),
    #[error(transparent)]
    Home(#[from] node_home::Error),
    #[error(transparent)]
    Node(#[from] node::Error),
    #[error(transparent)]
    Host(#[from] host::Error),
    #[error(transparent)]
    Blob(#[from] blob::Error),
    #[error(transparent)]
    Sync(#[from] statesync::Error),
    #[error("a database the node keeps beside its state: {0}")]
    Store(#[from] fluent31::Error),
    #[error(transparent)]
    Marshal(#[from] consensus::MarshalError),
    #[error(transparent)]
    Lane(#[from] ::halo::Taken),
    #[error(transparent)]
    Membership(#[from] consensus::MembershipError),
    #[error("the node's answer does not decode: {}", .0.sentence)]
    Decode(Refusal),
    #[error("refused: {}: {}", .0.reason, .0.sentence)]
    Refused(Refusal),
    #[error("the node closed its change stream")]
    Closed,
    #[error("the node stopped")]
    Stopped,
    #[error("the node's reader stopped: {0}")]
    Offloaded(String),
    #[error(
        "this node has no room for the request: too many wait here already, from the same account or \
         from others no account here speaks for, and it is taken once they are answered"
    )]
    Full,
    #[error("the node's open stopped: {0}")]
    Unopened(commonware_runtime::Error),
    #[error("this node runs consensus, and only a fork makes a block by hand")]
    Unforked,
    #[error("session: {0}")]
    Session(String),
    #[error("{0}")]
    Setup(String),
    #[error("the node's halo ended: {0}")]
    HaloEnded(String),
    #[error("its owner asked on the network that this node starts again")]
    AskedAgain { at: u64 },
    #[error("the node could not go on: {error}")]
    Broke { again: bool, error: Box<Error> },
    #[error("the network adopted a core for protocol {version}, which this workspace now holds")]
    Outdated { version: u64 },
    #[error(
        "the network runs protocol {version}, and the core it adopted for it, which this node is, does not run it"
    )]
    Unrunnable { version: u64 },
    #[error(
        "the network runs protocol {version}, which this program does not, and node.toml says follow_core = false"
    )]
    Unfollowed { version: u64 },
    #[error("the network's vote adopted no {platform} binaries for protocol {version}")]
    Unreleased { version: u64, platform: String },
}

impl Error {
    pub(crate) fn state_damage(&self) -> disk::Damage {
        match self {
            Error::Host(error) => error.state_damage(),
            Error::Node(error) => error.state_damage(),
            Error::Sync(error) => error.state_damage(),
            Error::Diverged { .. } => disk::Damage::Found,
            _ => disk::Damage::None,
        }
    }

    pub(crate) fn begins_again(&self) -> bool {
        match self {
            Error::Store(error) => disk::table_damage(error) == disk::Damage::Found,
            Error::Blob(error) => error.begins_again(),
            Error::Host(error) => error.begins_again(),
            Error::Node(error) => error.begins_again(),
            _ => false,
        }
    }

    pub(crate) fn of_a_table(&self) -> Option<&fluent31::Error> {
        match self {
            Error::Store(error) => Some(error),
            _ => None,
        }
    }
}

/// A role program's refusal of what this node reads from it to run.
#[derive(Debug)]
pub struct Unanswered {
    pub role: &'static str,
    pub program: ProgramId,
    pub read: String,
    pub refusal: Refusal,
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Unanswered {
            role,
            program,
            read,
            refusal,
        } = self;
        write!(
            f,
            "this node reads {read} from {program}, the program of the {role} role, which did \
             not answer it: {}: {}",
            refusal.reason, refusal.sentence
        )?;
        let reads_a_shape_the_program_does_not = [
            reason::PROTOCOL,
            reason::UNSUPPORTED,
            reason::UNEXPECTED_REPLY,
        ]
        .contains(&refusal.reason.as_str());
        match reads_a_shape_the_program_does_not {
            true => write!(
                f,
                "; the network runs an older {program} than this node reads: Set the newer \
                 {program} on the running nodes first, then start this node"
            ),
            false => Ok(()),
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Daemon<E: Context> {
    pub context: E,
    current: Arc<view::Current<E>>,
    readers: watch::Sender<()>,
    recognised: Arc<readers::Recognised>,
    writer: writer::Writer,
    pool: pool::Pooling<E>,
    /// What a listed block is put together from: every door frames come in by keeps them here.
    arrived: consensus::Arrived,
    changes: Changes<E>,
    pub descriptor: Descriptor,
    pub network: Network,
    pub identity: Vec<u8>,
    loans: Arc<loans::Loans>,
    turns: Arc<turns::Turns>,
    holds: statesync::Holds<E>,
    holds_ended: Arc<std::sync::atomic::AtomicU64>,
    snapshots: snapshot::Lender,
    history: history::History,
    recent: blocks::Recent,
    slowed: health::Slowed,
    every: work::Every,
    asked: census::Asked,
    started: health::Started,
    dir: std::path::PathBuf,
    web: node_home::Web,
    voted_page: watch::Sender<Option<page::Named>>,
    activity: activity::Index,
    pub logs: Logs,
    pub shutdown: watch::Sender<bool>,
    pub tips: watch::Sender<u64>,
    finalized: watch::Receiver<u64>,
    /// Which finalized blocks this node holds, where it follows its network.
    held: Option<consensus::Held>,
    pub blobs: blob::service::Service,
    halo: Arc<::halo::Halo>,
    introducers: card::whom::Introducers,
    /// Those of them the network has find it by its link, once that was read.
    finds: watch::Sender<Option<abi::role::halo::Coordinators>>,
    anyone_joins: watch::Sender<bool>,
    founded: Option<finding::Founding>,
    /// Whether the network's link leads here, by what its coordinators have said since the node began.
    found: watch::Sender<Option<bool>>,
    pub live: Arc<live::Relay<E>>,
    halo_lane: Arc<::halo::Streams<Arc<::halo::Links>>>,
    crosspond: crosspond::Closes<std::sync::Arc<crate::view::View<E>>>,
    settling: Arc<settling::Settling>,
    http: server::HttpLog,
    spending: Arc<spending::Spending>,
    answered: tokio::sync::mpsc::UnboundedSender<server::Answered>,
    asking: census::Asking,
    worked: tokio::sync::mpsc::UnboundedSender<work::Block>,
    reads: tokio::sync::mpsc::UnboundedSender<reads::Heard>,
    sessions: tokio::sync::mpsc::UnboundedSender<sessions::Heard>,
    key: commonware_cryptography::ed25519::PrivateKey,
    catalog: catalog::online::Online,
    founding: Option<Arc<founder::Open>>,
    mesh: link::Carrying,
    /// Each validator's newest finalize vote, as a height (`network.rs`).
    votes: Votes,
    leaves: watch::Sender<Option<leaving::Word>>,
    halo_self: watch::Sender<wire::HaloSelf>,
    halo_door: Option<door::Told>,
    node_halo: watch::Sender<node_halo::NodeHalo>,
    doors: halo_node::Doors,
    solo: Option<fork::Solo>,
}

pub struct HeldHead {
    pub height: u64,
    pub number: u64,
    pub hold: statesync::Holding,
}

impl<E: Context> Daemon<E> {
    pub fn http_traffic(&self) -> HttpTraffic {
        self.http.read()
    }

    pub fn view(&self) -> Result<Arc<View<E>>> {
        self.current.view()
    }

    pub(crate) fn newest(&self) -> Result<view::Newest<E>> {
        self.current.newest()
    }

    pub(crate) fn chain(&self) -> query::Chain<'_, E> {
        query::Chain {
            current: &self.current,
            tips: self.tips.subscribe(),
            finalized: &self.finalized,
        }
    }

    pub(crate) fn block_time(&self) -> Duration {
        let founded = || self.descriptor.block_time(None);
        self.view()
            .map_or_else(|_| founded(), |view| view.block_time)
    }

    pub(crate) fn facts(&self) -> view::Facts<'_> {
        view::Facts {
            descriptor: &self.descriptor,
            network: &self.network,
            identity: &self.identity,
            readers: &self.readers,
            recognised: &self.recognised,
            asking: &self.asking,
        }
    }

    pub(crate) fn validates(&self, epoch: u64) -> Result<bool> {
        let seated = self.view()?.source().epoch_validators(epoch)?;
        Ok(seated.is_some_and(|seated| seated.contains(&self.identity.to_vec())))
    }

    /// The block from which on the network waits for this node's word that it caught up.
    pub(crate) fn awaited(&self) -> Result<Option<u64>> {
        let view = self.view()?;
        let source = view.source();
        let validators = source.role(abi::role::VALIDATORS)?;
        let key = abi::protocol::awaited_key(&self.identity);
        let row = source.get(Layer::Confirmed, validators, &key)?;
        let awaited = row.and_then(|row| abi::open::read::<abi::protocol::Awaited>(&row));
        Ok(awaited.map(|awaited| awaited.since))
    }

    pub(crate) fn now(&self) -> u64 {
        self.context.date_ms()
    }

    pub(crate) async fn carried(&self, read: carrier::Read) -> Result<carrier::Answer> {
        let view = self.view()?;
        let source = view.source();
        let asked = abi::encode(&read);
        let (origin, program) = (Origin::System, carrier::PROGRAM);
        let answering = source.query(Layer::Confirmed, self.now(), origin, program, asked);
        let answer = answering.await?.map_err(Error::Refused)?;
        abi::decode(&answer).map_err(Error::Decode)
    }

    pub(crate) async fn account(
        &self,
        read: carrier::identity::Read,
    ) -> Result<Option<AccountNumber>> {
        match self.carried(carrier::Read::Identity(read)).await? {
            carrier::Answer::Identity(carrier::identity::Answer::Account(account)) => Ok(account),
            _ => Err(Error::Corrupt(
                "the identity role answered with something else".into(),
            )),
        }
    }

    pub(crate) async fn proven<T: Send + 'static>(
        &self,
        asker: &turns::Asker,
        frame: bytes::Bytes,
        check: impl FnOnce(bytes::Bytes, &[u8]) -> std::result::Result<T, Refusal> + Send + 'static,
    ) -> Result<std::result::Result<(T, turns::Asker), Refusal>> {
        let network = self.descriptor.id();
        asker
            .proven(frame, move |frame| check(frame, &network))
            .await
    }

    /// Hands the pool a frame this node says itself.
    pub async fn submit(
        &self,
        frame: Vec<u8>,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        let frame = self.arrived.keep(frame.into());
        let checked = match self.admit(frame).await? {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let itself = Party::Node(self.identity.clone());
        self.take(checked, itself, node::Source::Client, preconfirm)
            .await
    }

    pub(crate) async fn admit(
        &self,
        frame: bytes::Bytes,
    ) -> Result<std::result::Result<Checked, Refusal>> {
        let network = self.descriptor.id();
        offload(move || node::admissible(frame, &network)).await
    }

    pub(crate) async fn take(
        &self,
        checked: Checked,
        from: Party,
        source: node::Source,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        self.pool.submit(checked, from, source, preconfirm).await
    }

    pub(crate) fn forked(&self) -> bool {
        self.solo.is_some()
    }

    pub(crate) async fn play(
        &self,
        body: node::Body,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        if !self.forked() {
            let refusal = Refusal::new(
                abi::reason::NOT_FOUND,
                "only a fork takes a frame with no proof",
            );
            return Ok(Err(refusal));
        }
        let checked = match node::played(body, &self.descriptor.id()) {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let from = (self.turns)
            .party_of(checked.submission().signer.clone())
            .await?;
        self.take(checked, from, node::Source::Client, preconfirm)
            .await
    }

    pub(crate) async fn advance(&self, height: u64) -> Result<u64> {
        let solo = self.solo.as_ref().ok_or(Error::Unforked)?;
        solo.advance(height).await
    }

    pub async fn held_head(&self) -> Result<(statesync::Response, HeldHead)> {
        let view = self.view()?;
        let height = view.sync().tip().height;
        let (served, hold) = statesync::held(view.sync().clone(), &self.holds);
        let held = HeldHead {
            height,
            number: hold.number(),
            hold: Box::new(hold),
        };
        Ok((statesync::anchored(served, &**view.sync()).await, held))
    }

    pub async fn sync(
        &self,
        request: statesync::Request,
        form: statesync::Form,
    ) -> Result<statesync::Response> {
        let view = self.view()?;
        let bounds = statesync::AnswerBounds::default();
        let served = statesync::serve(view.sync(), &self.holds, request, bounds).await;
        let answer = statesync::anchored(served, &**view.sync()).await;
        Ok(answer.in_form(form)?)
    }

    pub(crate) fn subscribe(
        &self,
        program: ProgramId,
        keys: bool,
        connection: Option<&Held>,
    ) -> Subscription {
        let changes = self.changes.over(connection);
        changes.subscribe(Follows::Program { program, keys })
    }

    pub(crate) fn subscribe_heads(&self, connection: Option<&Held>) -> Subscription {
        self.changes.over(connection).subscribe(Follows::Heads)
    }

    pub(crate) async fn hang_up(&self) {
        self.changes.hang_up().await;
    }

    pub(crate) async fn readopted(&self, head: Option<wire::Head>, height: u64) {
        self.live.readopted();
        self.changes.cut(head, self.confirmed_at(height)).await;
    }

    pub fn publish(&self, applied: &Applied, head: Head) {
        self.live.invalidate(applied);
        let _ = self.reads.send(reads::Heard::Applied {
            height: applied.height,
            writes: applied.writes.clone(),
        });
        let heard = sessions::Heard::applied(applied.height, applied.changed.clone());
        let _ = self.sessions.send(heard);
        self.changes.wrote(Wrote {
            head,
            root: applied.root,
            writes: applied.writes.clone(),
            changed: applied.changed.clone(),
            places: applied.places.clone(),
            view: self.confirmed_at(applied.height),
        });
    }

    pub(crate) fn opened(&self, head: Head) {
        self.changes.opened(head, self.confirmed_at(head.height));
    }

    fn confirmed_at(&self, height: u64) -> Option<Arc<View<E>>> {
        let view = self.current.view().ok()?;
        let pinned_at_height = view.tip().height == height;
        pinned_at_height.then_some(view)
    }
}

pub(crate) async fn offload<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    disk::cpus::spawn_computing(spending::aside(work))
        .await
        .map_err(|error| Error::Offloaded(error.to_string()))
}

struct Wakes(tokio::sync::Notify);

impl Wake for Wakes {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

/// Runs work that computes and waits by turns: it computes where [`offload`] does, and holds no
/// thread there while it waits.
pub(crate) async fn offload_waiting<T: Send + 'static>(
    work: impl Future<Output = T> + Send + 'static,
) -> Result<T> {
    let wakes = Arc::new(Wakes(tokio::sync::Notify::new()));
    let mut work = Box::pin(work);
    loop {
        let waker = Waker::from(wakes.clone());
        let (polled, begun) = offload(move || {
            let polled = work.as_mut().poll(&mut task::Context::from_waker(&waker));
            (polled, work)
        })
        .await?;
        if let Poll::Ready(done) = polled {
            return Ok(done);
        }
        work = begun;
        wakes.0.notified().await;
    }
}
