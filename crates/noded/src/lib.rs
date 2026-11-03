mod activity;
mod archive;
mod blocks;
mod carry;
mod catalog;
mod census;
mod changes;
mod client;
mod config;
mod cores;
mod crosspond;
mod ctx;
mod egress;
mod endpoint;
mod fill;
mod fork;
mod forward;
mod halo_self;
mod health;
mod history;
mod light_node;
mod link;
pub mod live;
mod logs;
pub mod machine;
mod mesh;
mod network;
mod operated;
mod page;
mod pool;
mod published;
mod query;
mod reads;
mod relay;
mod retain;
mod roll;
mod run;
mod server;
mod sessions;
mod settling;
mod setup;
mod showing;
mod snapshot;
mod standing;
pub mod state_lane;
mod storage;
#[cfg(feature = "testkit")]
pub mod testkit;
mod traffic;
mod transport;
mod view;
pub mod wire;
mod workspace;
mod writer;

use std::sync::Arc;

use abi::{ProgramId, Refusal};
use consensus::{Network, Votes};
use host::Applied;
use node::{Checked, Preconfirm, Source, Taken};
use tokio::sync::watch;

pub use carry::{Carry, carry_history, restore_archives, restore_history};
pub use client::{Client, Pooled, Upload};
pub use config::{
    ConsensusSettings, DEFAULT_HTTP, DEFAULT_LOG, LightSettings, LoadSettings, MachineEntry,
    MachineSettings, NodeConfig, Settings, memory_quantity, permits,
};
pub use cores::{CpuList, pin_block_threads};
pub use egress::lane::{LANE as EGRESS_LANE, Seating, seating, serve_halo_node};
pub use egress::{
    TrafficCounts as EgressTraffic, TrafficPage as EgressTrafficPage,
    TrafficRow as EgressTrafficRow,
};
pub use endpoint::{Endpoint, Scheme};
pub use fork::{Forked, fork};
pub use forward::LANE as FORWARD_LANE;
pub use light_node::{LightNode, Seek, Sought};
pub use logs::Logs;
pub use mesh::Mesh;
pub use operated::run_halo_node;
pub use page::{Page, place as place_page, served as page_served};
pub use published::{CLIENTS, PUBLISHER, client_record};
pub use roll::{Rolled, roll};
pub use run::{
    HaloConfig, Listen, Listeners, LoadConfig, Running, enroll, init, invite, join, run, run_on,
};
pub use server::HttpTraffic;
pub use setup::{Programs, SetUp, set_up, settle_sockets};
pub use view::{View, Views};
pub use wire::{NODE_CONTRACT, Status};
pub use workspace::{Descriptor, Founding, HaloNode, Stamp, Workspace};
pub use writer::Held;

use crate::changes::{Changes, Follows, Subscription, Wrote};
use crate::wire::Head;

pub trait Context:
    consensus::Context + commonware_runtime::Network + commonware_runtime::Resolver
{
}

impl<E> Context for E where
    E: consensus::Context + commonware_runtime::Network + commonware_runtime::Resolver
{
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("the founding file does not parse: {0}")]
    Founding(#[from] toml::de::Error),
    #[error("{} is refused: {reason}", .path.display())]
    Settings {
        path: std::path::PathBuf,
        reason: String,
    },
    #[error("the node has no p2p socket: pass --listen or set listen in node.toml")]
    NoListen,
    #[error("the node has no halo socket: pass --halo or set halo in node.toml")]
    NoHalo,
    #[error("the consensus timeouts are refused: {0}")]
    Cadence(#[from] consensus::CadenceError),
    #[error("{count} is past the {most} a tokio semaphore holds")]
    PastPermits {
        count: std::num::NonZeroUsize,
        most: usize,
    },
    #[error("not hex: {0}")]
    Hex(#[from] hex::FromHexError),
    #[error("{0}")]
    Address(String),
    #[error("tls: {0}")]
    Tls(String),
    #[error("the workspace is corrupt: {0}")]
    Corrupt(String),
    #[error("{0}")]
    NetworkName(String),
    #[error("the state's root {held} is not the root {carried} block {height} carries for it")]
    Diverged {
        height: u64,
        held: String,
        carried: String,
    },
    #[error(transparent)]
    Node(#[from] node::Error),
    #[error(transparent)]
    Host(#[from] host::Error),
    #[error(transparent)]
    Blob(#[from] blob::Error),
    #[error(transparent)]
    Sync(#[from] statesync::Error),
    #[error(transparent)]
    Archives(#[from] consensus::ArchivesError),
    #[error(transparent)]
    Store(#[from] fluent31::Error),
    #[error(transparent)]
    Marshal(#[from] consensus::MarshalError),
    #[error(transparent)]
    Lane(#[from] halo::Taken),
    #[error(transparent)]
    Membership(#[from] consensus::MembershipError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Ws(Box<tokio_tungstenite::tungstenite::Error>),
    #[error("the node's answer does not decode: {}", .0.sentence)]
    Decode(Refusal),
    #[error("refused: {}: {}", .0.reason, .0.sentence)]
    Refused(Refusal),
    #[error("the node failed ({status}): {sentence}")]
    Failed { status: u16, sentence: String },
    #[error("the node closed its change stream")]
    Closed,
    #[error("the node's answer ended before every blob it counted")]
    Short,
    #[error("no block carried the frame before its anchor aged out")]
    Unlanded,
    #[error("the node took none of the put's bytes from {held} on")]
    Unheld { held: u64 },
    #[error("the node stopped")]
    Stopped,
    #[error("the node's reader stopped: {0}")]
    Offloaded(String),
    #[error("egress: {0}")]
    Egress(#[from] egress::Refused),
    #[error("no relay node serves the egress lane: {0}")]
    Unrelayed(String),
    #[error("the egress relays told this halo node nothing for {0} blocks")]
    Silent(u64),
    #[error("machine.key is this workspace's identity key: a machine signs with a key of its own")]
    MachineIsIdentity,
    #[error(
        "{} holds no key: a node signs with a key its deployment names with --node-keys or one \
         minted in its own workspace, and a copy of another node's home holds none; open a copy \
         as `ducktape fork new`",
        .0.display()
    )]
    NoKey(std::path::PathBuf),
    #[error("{} already holds a key; `ducktape identity` prints it", .0.display())]
    KeyExists(std::path::PathBuf),
    #[error(
        "a fork signs only with a key minted in its own workspace, never with one --node-keys \
         names at {}",
        .0.display()
    )]
    ForeignForkKeys(std::path::PathBuf),
    #[error("{0}")]
    Unrolled(String),
    #[error("the forward ended before the far side's bytes did")]
    Cut,
    #[error("this node runs consensus, and only a fork makes a block by hand")]
    Unforked,
    #[error("session: {0}")]
    Session(String),
    #[error("setup: {0}")]
    Setup(String),
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(error: tokio_tungstenite::tungstenite::Error) -> Error {
        Error::Ws(Box::new(error))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub struct Daemon<E: Context> {
    pub context: E,
    current: Arc<view::Current<E>>,
    readers: watch::Sender<()>,
    writer: writer::Writer,
    pool: pool::Pooling<E>,
    changes: Changes<E>,
    pub descriptor: Descriptor,
    pub network: Network,
    pub identity: Vec<u8>,
    holds: statesync::Holds<E>,
    holds_ended: Arc<std::sync::atomic::AtomicU64>,
    snapshot: snapshot::Served,
    history: history::History,
    recent: blocks::Recent,
    slowed: health::Slowed,
    started: health::Started,
    dir: std::path::PathBuf,
    counting: std::sync::Arc<tokio::sync::Semaphore>,
    activity: activity::Index,
    pub logs: Logs,
    pub shutdown: watch::Sender<bool>,
    pub tips: watch::Sender<u64>,
    finalized: watch::Receiver<u64>,
    pub relay: Arc<relay::Relay<E>>,
    pub blobs: blob::service::Service,
    halo: Arc<halo::Halo>,
    pub live: Arc<live::Relay<E>>,
    egress: egress::Station,
    egress_lane: Arc<halo::Streams<Arc<halo::Links>>>,
    crosspond: crosspond::Closes,
    settling: Arc<settling::Settling>,
    http: server::HttpLog,
    answered: tokio::sync::mpsc::UnboundedSender<server::Answered>,
    queried: tokio::sync::mpsc::UnboundedSender<census::Queried>,
    key: commonware_cryptography::ed25519::PrivateKey,
    machine: Option<commonware_cryptography::ed25519::PrivateKey>,
    catalog: std::result::Result<Arc<catalog::Shelf>, abi::Refusal>,
    mesh: std::net::SocketAddr,
    /// Each validator's newest finalize vote, as a height (`network.rs`).
    votes: Votes,
    halo_self: watch::Sender<wire::HaloSelf>,
    forward: forward::Forwarding,
    state_lane: state_lane::Lane<E>,
    solo: Option<fork::Solo>,
    #[cfg(feature = "testkit")]
    pub retabling: testkit::Gate,
    #[cfg(feature = "testkit")]
    pub reseating: testkit::Gate,
}

pub struct HeldHead {
    pub height: u64,
    pub number: u64,
    pub hold: statesync::Holding,
}

impl<E: Context> Daemon<E> {
    pub fn egress_traffic(&self, after: Option<&str>, limit: usize) -> EgressTrafficPage {
        self.egress.traffic(after, limit)
    }

    pub fn http_traffic(&self) -> HttpTraffic {
        self.http.read()
    }

    pub fn view(&self) -> Result<Arc<View<E>>> {
        self.current.view()
    }

    pub fn indexed(&self) -> watch::Receiver<Option<wire::activity::Indexed>> {
        self.activity.indexed()
    }

    pub(crate) fn facts(&self) -> view::Facts<'_> {
        view::Facts {
            descriptor: &self.descriptor,
            network: &self.network,
            identity: &self.identity,
            readers: &self.readers,
        }
    }

    pub(crate) fn now(&self) -> u64 {
        millis(&self.context)
    }

    pub async fn submit(
        &self,
        frame: Vec<u8>,
        source: Source,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        let checked = match self.admit(frame).await? {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        self.take(checked, source, preconfirm).await
    }

    pub(crate) async fn admit(
        &self,
        frame: Vec<u8>,
    ) -> Result<std::result::Result<Checked, Refusal>> {
        let network = self.descriptor.id();
        offload(move || node::admissible(frame, &network)).await
    }

    pub(crate) async fn take(
        &self,
        checked: Checked,
        source: Source,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        self.pool.submit(checked, source, preconfirm).await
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
        self.take(checked, Source::Client, preconfirm).await
    }

    pub(crate) async fn advance(&self, height: u64) -> Result<u64> {
        let solo = self.solo.as_ref().ok_or(Error::Unforked)?;
        solo.advance(height).await
    }

    pub async fn hold(&self) -> Result<Held> {
        self.writer.hold().await
    }

    pub async fn held_head(&self) -> Result<(statesync::Response, Option<HeldHead>)> {
        let view = self.view()?;
        let height = view.sync().tip().height;
        let (served, hold) = statesync::held(view.sync().clone(), &self.holds);
        let held = hold.map(|hold| HeldHead {
            height,
            number: hold.number(),
            hold: Box::new(hold),
        });
        Ok((statesync::anchored(served, &**view.sync()).await, held))
    }

    pub async fn sync(&self, request: statesync::Request) -> Result<statesync::Response> {
        let view = self.view()?;
        let bounds = statesync::AnswerBounds::default();
        let served = statesync::serve(view.sync(), &self.holds, request, bounds).await;
        Ok(statesync::anchored(served, &**view.sync()).await)
    }

    pub(crate) fn subscribe(&self, program: ProgramId, keys: bool) -> Subscription {
        self.changes.subscribe(Follows::Program { program, keys })
    }

    pub(crate) fn subscribe_heads(&self) -> Subscription {
        self.changes.subscribe(Follows::Heads)
    }

    pub(crate) async fn hang_up(&self) {
        self.changes.hang_up().await;
    }

    pub(crate) async fn readopted(&self, head: Option<wire::Head>) {
        self.live.readopted();
        self.changes.cut(head).await;
    }

    pub fn publish(&self, applied: &Applied, head: Head) {
        self.live.invalidate(&applied.writes);
        let view = self
            .current
            .view()
            .ok()
            .filter(|view| view.tip().height == applied.height);
        self.changes.wrote(Wrote {
            head,
            root: applied.root,
            writes: Arc::new(applied.writes.clone()),
            places: applied.places.clone(),
            view,
        });
    }
}

pub(crate) async fn offload<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::Offloaded(error.to_string()))
}

pub(crate) fn millis(clock: &impl commonware_runtime::Clock) -> u64 {
    let since_epoch = clock
        .current()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    since_epoch.as_millis() as u64
}
