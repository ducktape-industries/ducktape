mod answering;
mod answers;
mod as_one;
pub mod clock;
mod crypto;
mod held;
mod limits;
mod namespace;
mod outlasting;
mod parked;
mod parking;
mod preparing;
pub mod protocol;
pub mod query;
mod reads;
mod scheduling;
mod snapshot;
pub mod stowed;
pub mod trial;
mod turns;
mod unit;

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use abi::Roles;
use abi::kernel::awaits::FrameId;
use abi::protocol::Beginning;
use abi::stowed::Stowed;
use abi::{
    AccountNumber, BlobId, Cause, Env, HashKind, Invocation, ItemRef, Origin, Outcome, Principal,
    ProgramCall, ProgramId, Purpose, Receipt, Refusal, Root, Scan, bulk, carrier, hook,
    kernel::{access, identity::Founder, ownership, programs, validators},
    reason, rename, role,
};
use blob::contract::storage::STOWING;
use blob::stows::Stows;
use blob::{Blobs, Layered, Listing, Stage, Tidier, Told};
use commonware_runtime::Spawner;
use commonware_runtime::telemetry::metrics::{MetricsExt as _, histogram::Buckets};
use commonware_storage::Context;
pub use namespace::Responder;
use runtime::{Suspended, price};
use sha2::{Digest as _, Sha256};
use state::{
    Checkpoint, Commitment, Committed, Overlay, Reads, Storage, Store, View, Writes,
    valid_program_id,
};

use crate::answers::Answers;
use crate::clock::{Came, Clock, Work};
use crate::limits::{Allowance, Meter};
use crate::outlasting::Outlasting;
use crate::parked::Waiter;
use crate::parking::{Run, Segment, Start, Status};
use crate::reads::{Recorder, every_key_written};
use crate::unit::{Compiled, Emitted, Frame, Loaded, Rulings, Slot, World, refusal_of};

pub use answering::{ReadsMoved, Responders};
pub use blob::Promoted;
pub use clock::{Inside, Ran};
pub use crypto::serve as serve_crypto;
pub use limits::Limits;
pub use namespace::{
    BLOBS, INDEXED_AT, LACKED_AT, NETWORK, PARKED, PROGRAMS, RECENT, RESERVED, ROLES, SPENT,
    epoch_validators, place,
};
pub use parking::PAGE_FUEL;
pub use preparing::{Listed, Preparing, Wanted};
pub use reads::{ReadSet, Written};
pub use runtime::OUT_OF_FUEL;
pub use snapshot::{Cost, Hears, Queried, Reached, Snapshot, Source, out_of_fuel};
pub use state::{LOCAL, Steps, Stood, Totals, Wrote};
pub use unit::one_a_core;
pub use unit::{Bringing, Brings, Places};

pub const STATE_DIR: &str = "state";
pub const BLOBS_DIR: &str = "blobs";
pub const IMAGES_DIR: &str = "images";
pub const CODE_KIND: &str = "program";
pub const MAX_DEPTH: u32 = 11;
pub const UNMEASURED_DEPTH: u32 = 8;
pub use abi::BLOCK_BYTES;
pub use abi::chain::{ANCHOR_WINDOW, BlockId, Layer, Submission, SubmissionId, Tip};
use abi::kernel;
use abi::version::Version;
const _: () = assert!(blob::SEGMENT_BYTES == BLOCK_BYTES as u64);
pub const HOOK_FUEL: u64 = 2_000_000;
const STREAK_LOG_EVERY: u64 = 64;

fn refused_with(receipt: &Receipt) -> Option<Refusal> {
    match &receipt.outcome {
        Outcome::Rejected(refusal) => Some(refusal.clone()),
        Outcome::Applied { .. } => None,
    }
}

fn log_unadmitted(height: u64, entry: &programs::Entry, refusal: &Refusal) {
    tracing::warn!(
        target: "ducktape::programs",
        event = "admission_refused",
        height,
        program = %entry.program,
        code = %abi::hex(entry.code.digest()),
        reason = %refusal.reason,
        sentence = %refusal.sentence,
    );
}

fn log_unfollowed(height: u64, program: &str, (from, to): (&str, &str), refusal: &Refusal) {
    tracing::warn!(
        target: "ducktape::programs",
        event = "rename_unfollowed",
        height,
        program,
        from,
        to,
        reason = %refusal.reason,
        sentence = %refusal.sentence,
    );
}

fn roster_of(bytes: &[u8]) -> std::result::Result<Vec<programs::Entry>, Refusal> {
    match abi::decode::<kernel::programs::Reply>(bytes)? {
        kernel::programs::Reply::Programs(entries) => Ok(entries),
        _ => Err(Refusal::new(
            reason::UNEXPECTED_REPLY,
            "the programs role answered At with another reply",
        )),
    }
}

fn before_in(view: &View<'_>) -> Result<BTreeMap<ProgramId, BlobId>> {
    let rows = view.scan(NETWORK, &Scan::prefix(namespace::BEFORE))?;
    rows.into_iter()
        .map(|row| {
            let program = program_id(row.key[namespace::BEFORE.len()..].to_vec())?;
            Ok((program, abi::decode(&row.value).map_err(corrupt)?))
        })
        .collect()
}

fn unadmitted_in(view: &View<'_>) -> Result<BTreeMap<ProgramId, namespace::Unadmitted>> {
    view.scan(NETWORK, &Scan::prefix(namespace::UNADMITTED))?
        .into_iter()
        .map(|row| {
            let program = program_id(row.key[namespace::UNADMITTED.len()..].to_vec())?;
            Ok((program, abi::decode(&row.value).map_err(corrupt)?))
        })
        .collect()
}

fn deepest_nesting(measured_depth_from: u64, height: u64) -> u32 {
    let measured = height >= measured_depth_from;
    match measured {
        true => MAX_DEPTH,
        false => UNMEASURED_DEPTH,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    State(#[from] state::Error),
    #[error(transparent)]
    Blobs(#[from] blob::Error),
    #[error("blob {0:?} is recorded on chain but not on this node")]
    BlobUnavailable(BlobId),
    #[error("the ledger has no verifiable protocol history")]
    ProtocolHistory,
    #[error("the protocol trust record could not be read or installed: {0}")]
    ProtocolFile(std::io::Error),
    #[error("the programs role does not tell which code waits: {0}")]
    Waiting(Refusal),
    #[error("upgrade required: the ledger uses protocol {version} from block {from}")]
    UnsupportedProtocol { version: u64, from: u64 },
    #[error("block {got} is out of sequence; the next block is {expected}")]
    Height { expected: u64, got: u64 },
    #[error("founding program {program} was not admitted: {refusal}")]
    Genesis {
        program: ProgramId,
        refusal: Refusal,
    },
    #[error("the founding programs' roles are refused: {0}")]
    Roles(Refusal),
    #[error("the network binds no program to the {role} role, which the kernel calls")]
    Unfilled { role: String },
    #[error("no program runs under {0}, so where its rows are kept is not known")]
    Unplaced(ProgramId),
    #[error("genesis hooks {0:?}, which is not a founding program")]
    Unhooked(ProgramId),
    #[error("no network was founded here")]
    Unfounded,
    #[error("the programs' code stopped loading: {0}")]
    Unloaded(commonware_runtime::Error),
    #[error("host state is corrupt: {0}")]
    Corrupt(String),
    #[error("a fork takes a network id of its own, and this state is already {0}")]
    Unrenamed(String),
}

impl Error {
    pub fn state_damage(&self) -> disk::Damage {
        match self {
            Error::State(error) => state::damage(error),
            _ => disk::Damage::None,
        }
    }

    pub fn begins_again(&self) -> bool {
        match self {
            Error::Blobs(error) => error.begins_again(),
            Error::State(state::Error::Index(_)) => true,
            _ => false,
        }
    }
}

pub type Result<T> = std::result::Result<T, Error>;

type Sender = std::result::Result<Option<Principal>, Refusal>;

pub struct Genesis {
    pub network: Vec<u8>,
    /// The validators program's founding params: the kernel writes them.
    pub validators: Vec<validators::Member>,
    /// The programs role's founding params carry its own inside the kernel's
    /// `programs::Genesis`.
    pub programs: Vec<Founding>,
    /// What the network stores from genesis beside its programs: each blob is
    /// handed to the programs role under its name; nothing is admitted.
    pub blobs: Vec<FoundingBlob>,
    pub hooks: Vec<ProgramId>,
    pub limits: Option<Limits>,
    pub epoch_length: u64,
    pub time: u64,
    pub member_cap: u32,
    pub block_time_ms: NonZeroU64,
    pub queries: validators::QueryPolicy,
    pub founder: Option<Founder>,
}

impl Genesis {
    pub fn beginning(&self) -> Beginning {
        Beginning {
            version: protocol::CURRENT,
            epoch_length: self.epoch_length,
            validators: self
                .validators
                .iter()
                .map(|member| member.key.clone())
                .collect(),
        }
    }
}

pub struct Founding {
    pub program: ProgramId,
    pub code: Vec<u8>,
    pub params: Vec<u8>,
    pub roles: Vec<String>,
}

pub struct FoundingBlob {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub struct Block {
    pub height: u64,
    pub id: BlockId,
    pub time: u64,
    pub submissions: Vec<Submission>,
}

/// What a block did: `unbegun` holds the places of the submissions it had no fuel left to begin,
/// which ran nowhere, so a later block may carry them. `waits` names each of `submissions` whose op is
/// not over with its run, by its position there and the frame it waits in, and `ended` says how the
/// frames that no program waits on ended in this block, such an op's own among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    pub height: u64,
    pub admissions: Vec<Receipt>,
    pub submissions: Vec<Receipt>,
    pub unbegun: Vec<usize>,
    pub waits: Vec<(usize, FrameId)>,
    pub ended: BTreeMap<FrameId, Outcome>,
    pub records: Vec<hook::Record>,
    pub writes: Arc<Writes>,
    /// Of what it wrote, the rows it left other than they were.
    pub changed: Arc<Written>,
    pub root: Root,
    pub places: Arc<Places>,
}

impl Applied {
    pub fn wrote(&self, program: &str) -> Option<&BTreeMap<Vec<u8>, Option<Vec<u8>>>> {
        self.writes.programs.get(self.places.of(program)?)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spent {
    pub executing: Duration,
    pub execute: Executing,
    pub committing: Duration,
    pub commit: Committing,
    pub releasing: Duration,
    pub slowest: Option<Slowest>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Executing {
    pub refreshing: Duration,
    pub hooking: Duration,
    pub framing: Duration,
    pub batching: Duration,
    pub scheduling: Duration,
    pub scheduled: Option<Scheduled>,
    pub expiring: Duration,
    pub recording: Duration,
    pub inside: Arc<Inside>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scheduled {
    pub entry: u64,
    pub target: String,
    pub spent: Duration,
}

impl Executing {
    pub fn parts(&self) -> impl Iterator<Item = Part<'_>> {
        [
            ("programs", None, self.refreshing),
            ("hooks", None, self.hooking),
            ("frames", None, self.framing),
            ("hooks_batched", None, self.batching),
            ("scheduled", None, self.scheduling),
            ("reads_expired", None, self.expiring),
            ("epoch", None, self.recording),
        ]
        .into_iter()
        .map(|(step, program, spent)| Part {
            step,
            program,
            spent,
        })
    }

    pub fn slowest(&self) -> Option<Part<'_>> {
        self.parts()
            .filter(|part| !part.spent.is_zero())
            .max_by_key(|part| part.spent)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Committing {
    pub preparing: Duration,
    pub promoted: Promoted,
    pub wrote: Wrote,
    pub closing: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Part<'a> {
    pub step: &'static str,
    pub program: Option<&'a str>,
    pub spent: Duration,
}

impl Committing {
    pub fn parts(&self) -> impl Iterator<Item = Part<'_>> {
        let whole = [
            ("prepare", self.preparing),
            ("blob_lookup", self.promoted.looking),
            ("blob_encode", self.promoted.encoding),
            ("blob_large", self.promoted.large),
            ("blob_write", self.promoted.writing),
            ("blob_roll", self.promoted.rolling),
            ("blob_wait", self.promoted.waiting),
            ("blob_sync", self.promoted.syncing),
            ("store_write", self.wrote.storing),
            ("close", self.closing),
        ]
        .map(|(step, spent)| Part {
            step,
            program: None,
            spent,
        });
        let commitment = self.wrote.slowest.iter().flat_map(|(program, steps)| {
            steps.named().map(move |(step, spent)| Part {
                step,
                program: Some(program.as_str()),
                spent,
            })
        });
        whole.into_iter().chain(commitment)
    }

    pub fn slowest(&self) -> Option<Part<'_>> {
        self.parts()
            .filter(|part| !part.spent.is_zero())
            .max_by_key(|part| part.spent)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slowest {
    pub position: u32,
    pub spent: Duration,
}

#[derive(Debug)]
enum Settled {
    Stale,
    Until { lands: Option<u64>, reads: ReadSet },
}

impl Settled {
    fn due(&self, height: u64) -> bool {
        match self {
            Settled::Stale => true,
            Settled::Until { lands, .. } => lands.is_some_and(|lands| lands <= height),
        }
    }

    fn after(self, writes: &Writes) -> Settled {
        let Settled::Until { lands, reads } = self else {
            return Settled::Stale;
        };
        match reads.touched(&every_key_written(writes)) {
            true => Settled::Stale,
            false => Settled::Until { lands, reads },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flush {
    Held,
    Shown,
}

pub type Flushed = BTreeMap<ProgramId, BTreeMap<Vec<u8>, Option<Vec<u8>>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Predicted {
    pub receipt: Receipt,
    pub flushed: Flushed,
}

pub struct Host<E>
where
    E: Context + Spawner,
{
    store: Store<E>,
    blobs: Blobs,
    listing: Listing,
    tidier: Tidier,
    network: Vec<u8>,
    parent: Option<Vec<u8>>,
    roles: Roles,
    loaded: Loaded,
    hook_streaks: BTreeMap<ProgramId, u64>,
    scheduler_streak: u64,
    roster_streak: u64,
    rename_streaks: BTreeMap<ProgramId, u64>,
    admission_streaks: BTreeMap<ProgramId, u64>,
    settled: Settled,
    hooked: Vec<ProgramId>,
    reading: Option<Recorder>,
    brings: Option<Arc<dyn Brings>>,
    spent: Spent,
    left_unbegun: bool,
    clock: Clock,
    outlasting: Outlasting,
    meter: Meter,
    protocol: protocol::Protocol,
    layout_from: u64,
    reads_from: u64,
    preparation_responder: Option<Responder>,
    read_responder: Option<Responder>,
    measured_depth_from: u64,
    renamed_from: u64,
    carrier_from: u64,
    kernel_from: u64,
}

/// A network as a fork starts from it, read whole, so the fork needs no runtime but its own.
pub struct ForkParent {
    record: protocol::Recovery,
    network: Vec<u8>,
    tip: Tip,
    root: Root,
    schedule: protocol::Schedule,
    storage: Storage,
    blobs: Blobs,
}

impl ForkParent {
    pub fn tip(&self) -> Tip {
        self.tip
    }

    pub async fn branch<E>(self, context: E, dir: &Path, network: &str, now: u64) -> Result<()>
    where
        E: Context + Spawner,
    {
        if self.network.as_slice() == network.as_bytes() {
            return Err(Error::Unrenamed(network.to_owned()));
        }
        let proof = self.record.verify()?;
        let record = self.record.branch(
            self.network,
            self.tip,
            self.root.0,
            network.to_owned(),
            self.schedule,
        )?;
        let branch = record.fork.as_ref().ok_or(Error::ProtocolHistory)?;
        self.storage.fork_to(&dir.join(STATE_DIR), network)?;
        self.blobs.link(&dir.join(BLOBS_DIR))?;
        let host = Host::recover(context, network, dir, Some(proof.copied_rows()), now).await?;
        if host.tip()? != branch.tip || host.schedule() != self.schedule {
            return Err(Error::ProtocolHistory);
        }
        record.install(dir)?;
        host.rename_fork(network, branch.hash).await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct Parts {
    pub storage: Storage,
    pub blobs: Blobs,
    pub images: PathBuf,
}

impl Parts {
    pub fn open(dir: &Path) -> Result<Parts> {
        Ok(Parts {
            storage: Storage::open(&dir.join(STATE_DIR))?,
            blobs: Blobs::open(&dir.join(BLOBS_DIR))?,
            images: dir.join(IMAGES_DIR),
        })
    }
}

/// The code a host lacks, written and compiled as it comes beside whatever brings it: the host maps
/// the images this leaves once it takes the code in.
pub struct ComingCode {
    loaded: Loaded,
    height: u64,
    blobs: Blobs,
}

impl ComingCode {
    pub fn write(&self, code: &BlobId, framed: &[u8]) -> Result<()> {
        Ok(self.blobs.write(code, framed)?)
    }

    pub fn compile(&self, code: &BlobId) -> Result<()> {
        let stage = Stage::default();
        let layered = Layered {
            stage: &stage,
            blobs: &self.blobs,
        };
        self.loaded.compile_running(code, self.height, &layered)
    }

    /// How many codes to compile at once: one for each core.
    pub fn at_once(&self) -> usize {
        unit::cores()
    }
}

pub struct Adopted<E>
where
    E: Context + Spawner,
{
    store: Store<E>,
    blobs: Blobs,
    images: PathBuf,
    height: u64,
}

impl<E> Adopted<E>
where
    E: Context + Spawner,
{
    pub fn view(&self) -> View<'_> {
        self.store.view(Vec::new())
    }

    pub async fn host(self, proof: Option<&protocol::Verified>) -> Result<Host<E>> {
        let Adopted {
            store,
            blobs,
            images,
            height,
        } = self;
        let view = store.view(Vec::new());
        let protocol = protocol::Protocol::recover(&view, height, proof)?;
        protocol.reconcile(&view, height, || Ok(light::roots::root(&store.roots()?).0))?;
        let loaded = loaded(&view, height, &blobs, &images, &protocol)?;
        let host = Host::assemble(store, blobs, loaded, protocol)?;
        Box::pin(host.sweep_images()).await?;
        Ok(host)
    }
}

#[derive(Clone, Default)]
pub(crate) struct Preconfirmed {
    pub(crate) overlay: Overlay,
    pub(crate) stage: Stage,
    pub(crate) flushed: Overlay,
}

impl Preconfirmed {
    pub(crate) fn flush(&mut self, flush: Flush, after: Checkpoint) -> Flushed {
        match flush {
            Flush::Held => Flushed::new(),
            Flush::Shown => self.shown(after),
        }
    }

    fn shown(&mut self, after: Checkpoint) -> Flushed {
        let mut flushed = Flushed::new();
        for entry in self.overlay.written_after(after) {
            let local = entry.program == LOCAL;
            if local {
                continue;
            }
            flushed
                .entry(entry.program.to_owned())
                .or_default()
                .insert(entry.key.to_vec(), entry.slot.map(<[u8]>::to_vec));
        }
        for (program, slots) in &flushed {
            for (key, slot) in slots {
                self.flushed.put(program, key, slot.as_deref());
            }
        }
        flushed
    }
}

enum Submitted {
    Stale(Receipt),
    Carried {
        receipt: Receipt,
        account: Option<AccountNumber>,
    },
}

#[derive(Default)]
pub(crate) struct Accounts(BTreeMap<Vec<u8>, Asked>);

struct Asked {
    code: Option<BlobId>,
    reply: std::result::Result<Option<AccountNumber>, Refusal>,
    reads: ReadSet,
    writes_and_undos: u64,
}

impl Asked {
    fn holds(&self, code: Option<BlobId>, overlay: &Overlay) -> bool {
        let same_code = self.code == code;
        let unmoved = self
            .reads
            .programs()
            .all(|program| !overlay.written_or_undone_since(program, self.writes_and_undos));
        same_code && unmoved
    }
}

impl Submitted {
    fn receipt(self) -> Receipt {
        match self {
            Submitted::Stale(receipt) | Submitted::Carried { receipt, .. } => receipt,
        }
    }
}

struct Hooks {
    programs: Vec<ProgramId>,
    batched: Vec<ProgramId>,
    tallies: BTreeMap<ProgramId, HookTally>,
}

impl Hooks {
    fn fuel_per_record(&self) -> u64 {
        let told = self.programs.len() + 2 * self.batched.len();
        HOOK_FUEL.saturating_mul(told as u64)
    }
}

#[derive(Default)]
struct HookTally {
    refused: u64,
    reason: Option<String>,
}

impl<E> Host<E>
where
    E: Context + Spawner,
{
    /// Founds the network `genesis` describes as the store `name` in `dir`.
    ///
    /// A store already at a height was founded or joined, and is refused.
    /// A refused founding removes the `state/`, `blobs/` and `images/` this call made; a
    /// directory that was there before, or that cannot be told apart from
    /// one, is left as the refusal leaves it. The commitments it opened stay
    /// in the runtime's storage: an unfounded store opens each commitment
    /// empty, so the next founding under `name` builds on none of them. A
    /// removal that fails is dropped: the founding's own error is what
    /// returns.
    pub async fn found(
        context: E,
        name: &str,
        dir: &Path,
        block: BlockId,
        genesis: Genesis,
    ) -> Result<(Host<E>, Applied)> {
        let state = dir.join(STATE_DIR);
        let blobs = dir.join(BLOBS_DIR);
        let made_state = !state.try_exists().unwrap_or(true);
        let made_blobs = !blobs.try_exists().unwrap_or(true);
        let images = dir.join(IMAGES_DIR);
        let made_images = !images.try_exists().unwrap_or(true);
        // boxed: unboxed, a caller that awaits the founding deep in its own
        // futures nests past the compiler's layout query depth
        let founding = Host::found_in(context, name, dir, block, genesis, protocol::CURRENT);
        let founded = Box::pin(founding).await;
        if founded.is_ok() {
            return founded;
        }
        // the refused host is dropped, its store closed
        if made_state {
            let _ = std::fs::remove_dir_all(&state);
        }
        if made_blobs {
            let _ = std::fs::remove_dir_all(&blobs);
        }
        if made_images {
            let _ = std::fs::remove_dir_all(&images);
        }
        founded
    }

    async fn found_in(
        context: E,
        name: &str,
        dir: &Path,
        block: BlockId,
        genesis: Genesis,
        version: u64,
    ) -> Result<(Host<E>, Applied)> {
        let mut overlay = Overlay::default();
        let mut stage = Stage::default();
        overlay.set(NETWORK, namespace::ID.to_vec(), genesis.network.clone());
        let founds = |began: Version| version >= began as u64;
        let limits = genesis.limits.filter(|_| founds(Version::Limits));
        let mut settings = BTreeMap::new();
        let mut found = |name: &str, row: &[u8], value: Vec<u8>| {
            overlay.set(NETWORK, row.to_vec(), value.clone());
            settings.insert(name.to_owned(), value);
        };
        if founds(Version::Limits) {
            found(validators::LIMITS, namespace::BOUNDS, abi::encode(&limits));
        }
        if founds(Version::Growth) {
            let block_time = abi::encode(&genesis.block_time_ms);
            found(
                validators::BLOCK_TIME_MS,
                namespace::BLOCK_TIME_MS,
                block_time,
            );
        }
        overlay.set(
            NETWORK,
            namespace::EPOCH_LENGTH.to_vec(),
            abi::encode(&genesis.epoch_length),
        );
        let declared = genesis.programs.iter().flat_map(|founding| {
            founding
                .roles
                .iter()
                .map(|role| (role.as_str(), founding.program.as_str()))
        });
        let roles = Roles::declared(declared)
            .and_then(|roles| roles.filled().map(|()| roles))
            .map_err(Error::Roles)?;
        overlay.set(NETWORK, namespace::ROLES.to_vec(), abi::encode(&roles));
        let roles = &roles;
        let mut entries: Vec<programs::Entry> = genesis
            .programs
            .into_iter()
            .map(|founding| programs::Entry {
                program: founding.program,
                code: put_code(&mut overlay, &mut stage, &founding.code),
                params: founding.params,
            })
            .collect();
        for hook in &genesis.hooks {
            let founded = entries.iter().any(|entry| entry.program == *hook);
            if !founded {
                return Err(Error::Unhooked(hook.clone()));
            }
        }
        let founding_roles = [
            role::PROGRAMS,
            role::VALIDATORS,
            role::IDENTITY,
            role::BLOBS,
            role::ACCESS,
        ]
        .into_iter()
        .filter_map(|role| roles.get(role))
        .collect::<Vec<_>>();
        let validators_role = bound(roles, role::VALIDATORS)?;
        entries.sort_by_key(|entry| {
            founding_roles
                .iter()
                .position(|role| **role == entry.program)
                .unwrap_or(founding_roles.len())
        });
        let founding = protocol::Founding {
            genesis: block,
            epoch_length: genesis.epoch_length,
            version,
        };
        let seated = validators::Genesis {
            validators: genesis.validators,
            member_cap: genesis.member_cap,
            queries: genesis.queries,
        };
        let params = match founds(Version::Limits) {
            true => abi::encode(&(seated, &founding, settings)),
            false => abi::encode(&(seated, &founding)),
        };
        for entry in entries.iter_mut() {
            if entry.program == *validators_role {
                entry.params = params.clone();
            }
        }
        let blobs = genesis
            .blobs
            .into_iter()
            .map(|founding| programs::Stored {
                name: founding.name,
                blob: put_code(&mut overlay, &mut stage, &founding.bytes),
            })
            .collect();
        let mut seen = BTreeSet::new();
        for name in entries.iter().map(|entry| &entry.program) {
            let admissible = valid_program_id(name) && seen.insert(name.clone());
            if !admissible {
                return Err(Error::Genesis {
                    program: name.clone(),
                    refusal: Refusal::new(reason::INVALID_INPUT, "not a distinct program id"),
                });
            }
        }
        entries[0].params = abi::encode(&programs::Genesis {
            programs: entries.clone(),
            blobs,
            hooks: genesis.hooks,
            roles: roles.clone(),
            founder: genesis.founder,
            params: std::mem::take(&mut entries[0].params),
        });
        // the roles init before identity can give an account; every other
        // program has its account before its init runs, so what it emits
        // carries it
        let is_role = |entry: &programs::Entry| founding_roles.contains(&&entry.program);
        let (role_entries, rest) = entries.split_at(entries.partition_point(is_role));
        // nothing above touches `dir`: a genesis refused there leaves no state
        let storage = Storage::open(&dir.join(STATE_DIR))?;
        // a store at a height was founded or joined: block 0 is not its next
        if let Some(height) = storage.height()? {
            return Err(Error::Height {
                expected: height + 1,
                got: 0,
            });
        }
        let own = RESERVED.into_iter().map(str::to_owned);
        let programs = own.chain(entries.iter().map(|entry| entry.program.clone()));
        let blobs = Blobs::open(&dir.join(BLOBS_DIR))?;
        let namespace::Activations {
            layout_from,
            reads_from,
            preparation_responder,
            read_responder,
            measured_depth_from,
            counted_depth_from,
            renamed_from,
            carrier_from,
            kernel_from,
            follows_from,
            calls_follow_from,
        } = namespace::Activations::default();
        let protocol = protocol::Protocol::created(founding);
        let loaded = Loaded::new(
            runtime::Limits::default(),
            limits,
            Rulings {
                counted_depth_from,
                metered_from: protocol.schedule.first(Version::Limits),
                follows_from,
                calls_follow_from,
            },
            dir.join(IMAGES_DIR),
        );
        let compiling = context.child("code").dedicated().spawn({
            let codes: BTreeSet<BlobId> = entries.iter().map(|entry| entry.code).collect();
            let (loaded, stage, blobs) = (loaded.clone(), stage.clone(), blobs.clone());
            move |_| async move {
                let layered = Layered {
                    stage: &stage,
                    blobs: &blobs,
                };
                loaded.compile_all(&codes, 0, &layered)
            }
        });
        let store = Store::open(context, name, storage, programs).await;
        let compiled = compiling.await;
        let store = store?;
        compiled.map_err(Error::Unloaded)??;
        let tidier = tidier_of(&store, &blobs)?;
        let mut host = Host {
            protocol,
            store,
            listing: blobs.listing(),
            blobs,
            tidier,
            network: genesis.network,
            parent: None,
            roles: roles.clone(),
            loaded,
            clock: Clock::default(),
            outlasting: Outlasting::default(),
            meter: Meter::default(),
            hook_streaks: BTreeMap::new(),
            scheduler_streak: 0,
            roster_streak: 0,
            rename_streaks: BTreeMap::new(),
            admission_streaks: BTreeMap::new(),
            spent: Spent::default(),
            left_unbegun: false,
            layout_from,
            reads_from,
            preparation_responder,
            read_responder,
            measured_depth_from,
            renamed_from,
            carrier_from,
            kernel_from,
            settled: Settled::Stale,
            hooked: Vec::new(),
            reading: None,
            brings: None,
        };
        let mut receipts = Vec::new();
        for entry in role_entries {
            let receipt = host
                .admit(entry, 0, genesis.time, &mut overlay, &mut stage)
                .await?;
            receipts.push(founded(entry, receipt)?);
        }
        for entry in role_entries {
            let mut fuel = host.allowance();
            let receipt = host
                .register(
                    &entry.program,
                    &mut fuel,
                    0,
                    genesis.time,
                    &mut overlay,
                    &mut stage,
                )
                .await?;
            receipts.push(founded(entry, receipt)?);
        }
        for entry in rest {
            let mut fuel = host.allowance();
            let registered = host
                .register(
                    &entry.program,
                    &mut fuel,
                    0,
                    genesis.time,
                    &mut overlay,
                    &mut stage,
                )
                .await?;
            drop(fuel);
            receipts.push(founded(entry, registered)?);
            let admitted = host
                .admit(entry, 0, genesis.time, &mut overlay, &mut stage)
                .await?;
            receipts.push(founded(entry, admitted)?);
        }
        host.record_epoch(0, 0, genesis.time, &mut overlay, &stage)
            .await?;
        let (applied, _) = host
            .commit(
                Tip {
                    height: 0,
                    id: block,
                },
                overlay,
                stage,
                receipts,
                Vec::new(),
                Vec::new(),
            )
            .await?;
        host.close().await?;
        Ok((host, applied))
    }

    /// Opens the store `name` a founding or a join left in `dir`. A store at
    /// no height was never founded here, and is refused before any of its
    /// commitments opens: the commitments under `name` stay as they are.
    pub async fn open(context: E, name: &str, dir: &Path, now: u64) -> Result<Host<E>> {
        Self::recover(context, name, dir, None, now).await
    }

    pub async fn recover(
        context: E,
        name: &str,
        dir: &Path,
        proof: Option<protocol::Verified>,
        now: u64,
    ) -> Result<Host<E>> {
        let storage = Storage::open(&dir.join(STATE_DIR))?;
        Box::pin(Host::recover_over(context, name, dir, storage, proof, now)).await
    }

    pub async fn recover_over(
        context: E,
        name: &str,
        dir: &Path,
        storage: Storage,
        proof: Option<protocol::Verified>,
        now: u64,
    ) -> Result<Host<E>> {
        let height = storage.height()?.ok_or(Error::Unfounded)?;
        let protocol =
            protocol::Protocol::recover(&View::new(&storage, Vec::new()), height, proof.as_ref())?;
        let programs = programs_in(&storage)?;
        let dropped = dropped_in(&storage)?;
        let worker = context.child("code").dedicated();
        let at_close = proof
            .as_ref()
            .and_then(|proof| proof.settlement())
            .is_some_and(|point| point.close == height);
        let opening = Store::open(context, name, storage.clone(), programs);
        let load = |protocol| {
            worker.spawn({
                let storage = storage.clone();
                let (blobs, images) = (dir.join(BLOBS_DIR), dir.join(IMAGES_DIR));
                move |_| async move {
                    let blobs = Blobs::open(&blobs)?;
                    let view = View::new(&storage, Vec::new());
                    let loaded = loaded(&view, height, &blobs, &images, &protocol)?;
                    Ok::<_, Error>((blobs, loaded, protocol))
                }
            })
        };
        let reconciled = async {
            let mut store = opening.await?;
            for program in &dropped {
                store.remove_program(program).await?;
            }
            Ok::<_, Error>(store)
        };
        let view = View::new(&storage, Vec::new());
        let (store, code) = if at_close {
            let store = reconciled.await?;
            protocol.reconcile(&view, height, || Ok(light::roots::root(&store.roots()?).0))?;
            (store, load(protocol).await)
        } else {
            protocol.reconcile(&view, height, || Err(Error::ProtocolHistory))?;
            let code = load(protocol);
            let store = reconciled.await;
            let code = code.await;
            (store?, code)
        };
        let (blobs, loaded, protocol) = code.map_err(Error::Unloaded)??;
        let mut host = Host::assemble(store, blobs, loaded, protocol)?;
        host.learn_renames(now).await?;
        Box::pin(host.sweep_images()).await?;
        Ok(host)
    }

    async fn sweep_images(&self) -> Result<()> {
        if runnable(&self.loaded).is_err() {
            return Ok(());
        }
        let source = self.source();
        let codes = match source.waiting(None, 0).await {
            Err(Error::Waiting(_)) => return Ok(()),
            Err(error) => return Err(error),
            Ok(Some(waiting)) => waiting.into_iter().map(|it| it.code).collect(),
            Ok(None) => {
                let last = source.once_all_landed(0).await?;
                last.into_iter().map(|entry| entry.code).collect()
            }
        };
        self.loaded.sweep_images(&codes, self.next_height()?);
        Ok(())
    }

    pub fn fork_parent(&self, record: protocol::Recovery) -> Result<ForkParent> {
        Ok(ForkParent {
            record,
            network: self.network.clone(),
            tip: self.tip()?,
            root: self.root()?,
            schedule: self.schedule(),
            storage: self.store.storage().clone(),
            blobs: self.blobs.clone(),
        })
    }

    async fn rename_fork(self, network: &str, fork: [u8; 32]) -> Result<Host<E>> {
        let mut host = self;
        let parent = host.parent.clone().unwrap_or_else(|| host.network.clone());
        let tip = host.tip()?;
        let mut overlay = Overlay::default();
        overlay.set(NETWORK, namespace::ID.to_vec(), network.as_bytes().to_vec());
        overlay.set(NETWORK, namespace::PARENT.to_vec(), parent.clone());
        overlay.set(NETWORK, namespace::FORK.to_vec(), fork.to_vec());
        host.network = network.as_bytes().to_vec();
        host.parent = Some(parent);
        host.commit(
            tip,
            overlay,
            Stage::default(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
        .await?;
        host.close().await?;
        Ok(host)
    }

    pub async fn adopt_from(
        context: E,
        name: &str,
        dir: &Path,
        height: u64,
        commitments: BTreeMap<ProgramId, Commitment<E>>,
        adoption: &mut state::Adoption<E>,
    ) -> Result<Host<E>> {
        let parts = Parts::open(dir)?;
        let rows = Host::adopt_rows(context, name, parts, height, commitments, adoption).await?;
        rows.host(None).await
    }

    pub async fn adopt_rows(
        context: E,
        name: &str,
        parts: Parts,
        height: u64,
        commitments: BTreeMap<ProgramId, Commitment<E>>,
        adoption: &mut state::Adoption<E>,
    ) -> Result<Adopted<E>> {
        let storage = parts.storage;
        Ok(Adopted {
            store: Store::adopt_from(context, name, storage, height, commitments, adoption).await?,
            blobs: parts.blobs,
            images: parts.images,
            height,
        })
    }

    pub async fn release(&mut self) -> Result<(Parts, state::Adoption<E>)> {
        self.blobs.retention().uncommitted();
        self.close().await?;
        let adoption = self.store.release().await?;
        let storage = self.store.storage().clone();
        storage.unmark()?;
        storage.flush()?;
        let parts = Parts {
            storage,
            blobs: self.blobs.clone(),
            images: self.loaded.images().to_path_buf(),
        };
        Ok((parts, adoption))
    }

    fn assemble(
        store: Store<E>,
        blobs: Blobs,
        loaded: Loaded,
        protocol: protocol::Protocol,
    ) -> Result<Host<E>> {
        let height = store.height()?.ok_or(Error::Unfounded)?;
        let network = network_of(&store.view(Vec::new()))?;
        let roles = roles_of(&store.view(Vec::new()))?;
        let parent = store.view(Vec::new()).get(NETWORK, namespace::PARENT)?;
        let namespace::Activations {
            layout_from,
            reads_from,
            preparation_responder,
            read_responder,
            measured_depth_from,
            counted_depth_from: _,
            renamed_from,
            carrier_from,
            kernel_from,
            follows_from: _,
            calls_follow_from: _,
        } = protocol.activations()?;
        blobs.retention().opened(height);
        let tidier = tidier_of(&store, &blobs)?;
        let mut host = Host {
            protocol,
            store,
            listing: blobs.listing(),
            blobs,
            tidier,
            network,
            parent,
            roles,
            loaded,
            clock: Clock::default(),
            outlasting: Outlasting::default(),
            meter: Meter::default(),
            hook_streaks: BTreeMap::new(),
            scheduler_streak: 0,
            roster_streak: 0,
            rename_streaks: BTreeMap::new(),
            admission_streaks: BTreeMap::new(),
            spent: Spent::default(),
            left_unbegun: false,
            layout_from,
            reads_from,
            preparation_responder,
            read_responder,
            measured_depth_from,
            renamed_from,
            carrier_from,
            kernel_from,
            settled: Settled::Stale,
            hooked: Vec::new(),
            reading: None,
            brings: None,
        };
        host.index()?;
        host.listing = host.listing_of_its_state()?;
        Ok(host)
    }

    pub async fn learn_renames(&mut self, now: u64) -> Result<()> {
        let height = self.height()?;
        let (overlay, stage) = (Overlay::default(), Stage::default());
        let asked = match self
            .renames(&self.roles, height, now, &overlay, &stage)
            .await
        {
            Err(Error::BlobUnavailable(_)) => return Ok(()),
            asked => asked?,
        };
        let running = programs_of(&self.store.view(Vec::new()))?;
        self.note_renames(asked.ok(), &running);
        Ok(())
    }

    fn note_renames(
        &mut self,
        asked: Option<Vec<(ProgramId, ProgramId)>>,
        running: &BTreeMap<ProgramId, BlobId>,
    ) {
        let answered = asked.is_some();
        let mut followed = BTreeMap::new();
        let mut refused = BTreeMap::new();
        for (from, to) in asked.unwrap_or_default() {
            match (running.contains_key(&from), running.contains_key(&to)) {
                (false, true) => {
                    followed.insert(from, to);
                }
                (true, false) => {
                    refused.entry(to).or_insert(from);
                }
                (true, true) | (false, false) => {}
            }
        }
        self.loaded.set_renamed(followed);
        if answered {
            self.loaded.set_refused_renames(refused);
        }
    }

    fn index(&self) -> Result<()> {
        let height = self.height()?;
        let indexed = self
            .store
            .view(Vec::new())
            .get(LOCAL, namespace::INDEXED_AT)?;
        if indexed == Some(namespace::height(height)) {
            return Ok(());
        }
        let started = self.store.clock().current();
        let rebuilt = rebuild_index(self.store.storage(), height, BLOCK_BYTES)?;
        let elapsed = self
            .store
            .clock()
            .current()
            .duration_since(started)
            .unwrap_or_default();
        tracing::info!(
            target: "ducktape::host",
            event = "spent_indexed",
            height,
            ids = rebuilt.ids,
            largest_batch = rebuilt.largest,
            elapsed_ms = elapsed.as_millis() as u64,
            "the node rebuilt its index of spent frames from the committed spent rows"
        );
        Ok(())
    }

    fn listing_of_its_state(&self) -> Result<Listing> {
        let at = namespace::height(self.height()?);
        let listed = self
            .store
            .view(Vec::new())
            .get(LOCAL, namespace::LACKED_AT)?;
        if listed.as_ref() == Some(&at) {
            return Ok(self.blobs.listing());
        }
        let listing = self.blobs.unlist_lacked()?;
        let stamp = (namespace::LACKED_AT.to_vec(), Some(at));
        self.store.storage().write_local([stamp])?;
        Ok(listing)
    }

    pub fn coming_code(&self) -> Result<ComingCode> {
        Ok(ComingCode {
            loaded: self.loaded.clone(),
            height: self.next_height()?,
            blobs: self.blobs.clone(),
        })
    }

    /// Takes in the code that came since the host last did.
    pub fn sync_code(&mut self) -> Result<()> {
        let next = self.next_height()?;
        let view = self.store.view(Vec::new());
        sync_code(&mut self.loaded, &view, next, &self.blobs)
    }

    fn ready(&mut self) -> Result<()> {
        self.sync_code()?;
        runnable(&self.loaded)
    }

    pub fn store(&self) -> &Store<E> {
        &self.store
    }

    pub fn into_store(self) -> Store<E> {
        self.store
    }

    pub fn network(&self) -> &[u8] {
        &self.network
    }

    pub fn parent(&self) -> Option<&[u8]> {
        self.parent.as_deref()
    }

    pub fn source(&self) -> Source<'_, E> {
        Source {
            committed: Committed::Live(&self.store),
            clock: Some(&self.clock),
            outlasting: Some(&self.outlasting),
            meter: Some(&self.meter),
            blobs: &self.blobs,
            listing: self.listing,
            loaded: &self.loaded,
            network: &self.network,
            roles: &self.roles,
            preconfirmed: None,
            recorder: self.reading.as_ref(),
            answers: None,
            brings: self.brings.as_deref(),
            hears: None,
            schedule: self.protocol.schedule,
            layout_from: self.layout_from,
            reads_from: self.reads_from,
            preparation_responder: self.preparation_responder.clone(),
            read_responder: self.read_responder.clone(),
            measured_depth_from: self.measured_depth_from,
            carrier_from: self.carrier_from,
            kernel_from: self.kernel_from,
        }
    }

    pub fn spent(&self) -> &Spent {
        &self.spent
    }

    pub fn meter_queries(&mut self, fuel: Option<u64>) {
        self.loaded.meter_queries(fuel);
    }

    pub fn set_layout_from(&mut self, height: u64) {
        self.layout_from = height;
    }

    pub fn set_reads_from(&mut self, height: u64) {
        self.reads_from = height;
    }

    pub fn set_preparation_responder(&mut self, responder: Option<Responder>) {
        self.preparation_responder = responder;
    }

    pub fn set_read_responder(&mut self, responder: Option<Responder>) {
        self.read_responder = responder;
    }

    pub fn set_kernel_from(&mut self, height: u64) {
        self.kernel_from = height;
    }

    pub fn set_calls_follow_from(&mut self, height: u64) {
        let follows_from = self.loaded.follows_from();
        self.loaded.follow_from(follows_from, height);
    }

    pub fn snapshot(&self) -> Result<Snapshot<E>> {
        let height = self.next_height()?.saturating_sub(1);
        Ok(Snapshot {
            pinned: self.store.pin()?,
            blobs: self.blobs.clone(),
            listing: self.listing,
            retaining: Arc::new(self.blobs.hold(height, u64::MAX)),
            loaded: self.loaded.clone(),
            network: self.network.clone(),
            roles: self.roles.clone(),
            preconfirmed: Arc::default(),
            left_unbegun: self.left_unbegun,
            schedule: self.protocol.schedule,
            layout_from: self.layout_from,
            reads_from: self.reads_from,
            preparation_responder: self.preparation_responder.clone(),
            read_responder: self.read_responder.clone(),
            measured_depth_from: self.measured_depth_from,
            carrier_from: self.carrier_from,
            kernel_from: self.kernel_from,
            context: std::marker::PhantomData,
        })
    }

    pub fn height(&self) -> Result<u64> {
        self.source().height()
    }

    fn next_height(&self) -> Result<u64> {
        self.source().next_height()
    }

    pub fn tip(&self) -> Result<Tip> {
        self.source().tip()
    }

    pub fn epoch_length(&self) -> Result<u64> {
        self.source().epoch_length()
    }

    pub fn block_time_ms(&self) -> Result<Option<NonZeroU64>> {
        self.source().block_time_ms()
    }

    pub fn epoch_members(&self, epoch: u64) -> Result<Option<Vec<validators::Member>>> {
        self.source().epoch_members(epoch)
    }

    /// The keys that vote and propose in `epoch`: the validators program's
    /// `Validators` answer. [`Host::epoch_members`] is who the mesh admits,
    /// residents included; consensus seats only these.
    pub fn epoch_validators(&self, epoch: u64) -> Result<Option<Vec<Vec<u8>>>> {
        self.source().epoch_validators(epoch)
    }

    pub fn roles(&self) -> &Roles {
        &self.roles
    }

    pub fn role(&self, role: &str) -> Result<&ProgramId> {
        bound(&self.roles, role)
    }

    pub fn root(&self) -> Result<Root> {
        self.source().root()
    }

    pub fn view(&self, layer: Layer) -> View<'_> {
        self.source().view(layer)
    }

    pub fn fresh(&self, submission: &Submission) -> Result<std::result::Result<(), Refusal>> {
        self.source().fresh(submission.anchor, &submission.id())
    }

    pub fn programs(&self) -> Result<BTreeMap<ProgramId, BlobId>> {
        self.source().programs()
    }

    pub fn missing_blobs(&self) -> Result<Vec<BlobId>> {
        self.source().missing_blobs()
    }

    /// A program the network runs, and its code, that this computer cannot run in the next block.
    pub fn unmade(&self) -> Result<Option<(ProgramId, BlobId)>> {
        let next = self.next_height()?;
        let unmade = self.loaded.unmade(next);
        Ok(unmade.map(|(program, code)| (program.clone(), code)))
    }

    pub async fn close(&mut self) -> Result<()> {
        let dropped = dropped_in(self.store.storage())?;
        Ok(self.store.close(&dropped).await?)
    }

    pub fn blobs(&self) -> &Blobs {
        &self.blobs
    }

    pub fn place_tidy(&self, step_aside: impl FnOnce() + Send + 'static) {
        self.tidier.place(step_aside);
    }

    pub async fn readable(&self, id: &BlobId, time: u64) -> Result<bool> {
        self.source().readable(id, time).await
    }

    pub async fn blob(&self, id: &BlobId, time: u64) -> Result<Option<Vec<u8>>> {
        self.source().blob(id, time).await
    }

    fn world(&self, height: u64, time: u64) -> World<'_, E> {
        self.source().world(height, time)
    }

    fn allowance(&self) -> Allowance<'_> {
        self.source().allowance()
    }

    fn unmetered(&self) -> Source<'_, E> {
        Source {
            meter: None,
            ..self.source()
        }
    }

    pub async fn query(
        &self,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<std::result::Result<Vec<u8>, Refusal>> {
        self.source()
            .query(layer, time, origin, program, request)
            .await
    }

    /// Records who `epoch` seats (`Validators`) and who its mesh admits
    /// (`Members`, residents included).
    async fn record_epoch(
        &self,
        epoch: u64,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &Stage,
    ) -> Result<()> {
        let trial::Seats {
            members,
            validators,
        } = self.seats_for(epoch, height, time, overlay, stage).await?;
        overlay.set(NETWORK, namespace::epoch(epoch), abi::encode(&members));
        overlay.set(
            NETWORK,
            namespace::epoch_validators(epoch),
            abi::encode(&validators),
        );
        Ok(())
    }

    async fn voted_settings(
        &self,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<BTreeMap<String, Vec<u8>>> {
        let asked = unit::kernel_read(
            self.world(height, time),
            vec![overlay],
            stage,
            kernel::Read::Validators(kernel::validators::Read::Settings),
            &mut self.allowance(),
        )
        .await?;
        let Ok(kernel::validators::Reply::Settings(voted)) =
            asked.and_then(|bytes| abi::decode(&bytes))
        else {
            return Ok(BTreeMap::new());
        };
        Ok(voted)
    }

    async fn adopt_settings(
        &self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &Stage,
    ) -> Result<()> {
        for (name, value) in self.voted_settings(height, time, overlay, stage).await? {
            let known = namespace::setting(&name, &value)
                .filter(|setting| self.protocol.schedule.runs(height, setting.began));
            let Some(setting) = known else {
                continue;
            };
            let held = self.store.view(vec![&*overlay]).get(NETWORK, setting.row)?;
            let moved = held.as_ref() != Some(&value);
            if !moved {
                continue;
            }
            overlay.set(NETWORK, setting.row.to_vec(), value);
            if let Some(since) = setting.since {
                let first = abi::encode(&height.saturating_add(1));
                overlay.set(NETWORK, since.to_vec(), first);
            }
        }
        Ok(())
    }

    pub fn genesis(&self) -> [u8; 32] {
        self.protocol.genesis
    }

    pub fn schedule(&self) -> protocol::Schedule {
        self.protocol.schedule
    }

    pub fn voted(&self) -> Result<Option<protocol::Voted>> {
        self.protocol.voted(&self.view(Layer::Confirmed))
    }

    pub fn adopted_web(&self) -> Result<Option<abi::open::Open<abi::web::Web>>> {
        protocol::adopted_web(&self.view(Layer::Confirmed))
    }

    pub fn adopts_web(&self, writes: &Writes) -> Result<bool> {
        protocol::adopts_web(&self.view(Layer::Confirmed), writes)
    }

    pub fn adopts_core(&self, writes: &Writes) -> Result<bool> {
        protocol::adopts_core(&self.view(Layer::Confirmed), writes)
    }

    /// Applies a block that waits at each blob it reads and this node lacks, and goes on from there
    /// once `brings` has it. A lacked code still ends it: a block reads those before its first frame.
    pub async fn apply_bringing(
        &mut self,
        block: Block,
        brings: Arc<dyn Brings>,
    ) -> Result<Applied> {
        self.brings = Some(brings);
        let applied = self.apply(block).await;
        self.brings = None;
        applied
    }

    pub async fn apply(&mut self, block: Block) -> Result<Applied> {
        let started = self.store.clock().current();
        self.clock.take();
        self.outlasting = Outlasting::default();
        let expected = self.next_height()?;
        let in_sequence = block.height == expected;
        if !in_sequence {
            return Err(Error::Height {
                expected,
                got: block.height,
            });
        }
        self.protocol.schedule.execution(block.height)?;
        self.ready()?;
        let mut overlay = Overlay::default();
        let mut stage = Stage::default();
        self.meter.open_block(self.loaded.limits());
        self.meter.open_step();
        let settles = self.protocol.schedule.opens(block.height, Version::Settled);
        if settles {
            self.source().name_by_place(&mut overlay)?;
        }
        if self.protocol.schedule.opens(block.height, Version::Turns) {
            self.source().stand_what_was_owed_in_line(&mut overlay)?;
        }
        let mut admissions = self
            .tell_running(block.height, block.time, &mut overlay, &mut stage)
            .await?;
        let tries_code = self.protocol.schedule.opens(block.height, Version::Trial);
        let settled = std::mem::replace(&mut self.settled, Settled::Stale);
        let refreshes = settled.due(block.height) || tries_code;
        let (landed, settled) = if refreshes {
            self.refresh_programs(block.height, block.time, &mut overlay, &mut stage)
                .await?
        } else {
            (Vec::new(), settled)
        };
        admissions.extend(landed);
        let cancelled = self
            .cancel_changed(block.height, block.time, &mut overlay, &mut stage)
            .await?;
        admissions.extend(cancelled);
        let refreshed = self.store.clock().current();
        let mut hooks = self.source().hooks(&self.hooked, block.height, &stage)?;
        let hook_fuel = hooks.fuel_per_record();
        let hooked = self.store.clock().current();
        self.meter.open_step();
        let mut submissions = Vec::new();
        let mut unbegun = Vec::new();
        let mut waits = Vec::new();
        let mut records = Vec::new();
        let mut slowest: Option<Slowest> = None;
        let mut accounts = Accounts::default();
        let answers = Answers::default();
        for (place, submission) in block.submissions.into_iter().enumerate() {
            if !self.meter.room() {
                unbegun.push(place);
                continue;
            }
            let position = submissions.len();
            let began = self.store.clock().current();
            let signer = submission.signer.clone();
            let target = submission.target.clone();
            let submitted = self
                .source()
                .keeping(&answers)
                .submit(
                    submission,
                    block.height,
                    block.time,
                    &mut overlay,
                    &mut stage,
                    &mut accounts,
                )
                .await?;
            let receipt = match submitted {
                Submitted::Stale(receipt) => receipt,
                Submitted::Carried { receipt, account } => {
                    let record = hook::Record {
                        height: block.height,
                        position: position as u32,
                        signer,
                        account,
                        target,
                        applied: matches!(receipt.outcome, Outcome::Applied { .. }),
                    };
                    self.source()
                        .keeping(&answers)
                        .tell(&mut hooks, &record, block.time, &mut overlay, &mut stage)
                        .await?;
                    self.meter.spend(hook_fuel);
                    records.push(record);
                    receipt
                }
            };
            let stands = matches!(receipt.outcome, Outcome::Applied { .. });
            let parked = self.outlasting.take_parked().filter(|_| stands);
            waits.extend(parked.map(|frame| (position, frame)));
            submissions.push(receipt);
            let spent = self
                .store
                .clock()
                .current()
                .duration_since(began)
                .unwrap_or_default();
            if slowest.is_none_or(|slowest| spent > slowest.spent) {
                slowest = Some(Slowest {
                    position: position as u32,
                    spent,
                });
            }
        }
        let framed = self.store.clock().current();
        self.source()
            .keeping(&answers)
            .tell_batched(
                &mut hooks,
                &records,
                block.height,
                block.time,
                &mut overlay,
                &mut stage,
            )
            .await?;
        let batched = self.store.clock().current();
        self.log_hooks(block.height, hooks);
        self.meter.open_step();
        let ran = self
            .source()
            .keeping(&answers)
            .run_scheduled(block.height, block.time, &mut overlay, &mut stage)
            .await?;
        let ran_at = self.store.clock().current();
        self.log_scheduler(block.height, ran.refusals);
        self.meter.open_step();
        self.source()
            .keeping(&answers)
            .expire_reads(block.height, block.time, &mut overlay, &mut stage)
            .await?;
        self.meter.open_step();
        self.source()
            .keeping(&answers)
            .settle_what_is_left(block.height, block.time, &mut overlay, &mut stage)
            .await?;
        let expired = self.store.clock().current();
        let epoch_length = self.epoch_length()?;
        let ends_an_epoch = (block.height + 1).is_multiple_of(epoch_length);
        if ends_an_epoch {
            let next_epoch = (block.height + 1) / epoch_length;
            self.record_epoch(next_epoch, block.height, block.time, &mut overlay, &stage)
                .await?;
            if self.loaded.metered_at(block.height) {
                self.adopt_settings(block.height, block.time, &mut overlay, &stage)
                    .await?;
            }
        }
        let stopped = self.code_stopped(&overlay)?;
        let ended = self.source().ended(&overlay)?;
        let executed = self.store.clock().current();
        let applied = self
            .commit(
                Tip {
                    height: block.height,
                    id: block.id,
                },
                overlay,
                stage,
                admissions,
                submissions,
                records,
            )
            .await
            .map(|(applied, commit)| {
                let applied = Applied {
                    unbegun,
                    waits,
                    ended,
                    ..applied
                };
                (applied, commit)
            });
        let committed = self.store.clock().current();
        let (applied, commit) = match applied {
            Ok((applied, commit)) => (Ok(applied), commit),
            Err(error) => (Err(error), Committing::default()),
        };
        self.spent = Spent {
            executing: executed.duration_since(started).unwrap_or_default(),
            execute: Executing {
                refreshing: refreshed.duration_since(started).unwrap_or_default(),
                hooking: hooked.duration_since(refreshed).unwrap_or_default(),
                framing: framed.duration_since(hooked).unwrap_or_default(),
                batching: batched.duration_since(framed).unwrap_or_default(),
                scheduling: ran_at.duration_since(batched).unwrap_or_default(),
                scheduled: ran.slowest,
                expiring: expired.duration_since(ran_at).unwrap_or_default(),
                recording: executed.duration_since(expired).unwrap_or_default(),
                inside: Arc::new(self.clock.take()),
            },
            committing: committed.duration_since(executed).unwrap_or_default(),
            commit,
            releasing: Duration::ZERO,
            slowest,
        };
        let applied = applied?;
        self.left_unbegun = !applied.unbegun.is_empty();
        self.settled = settled.after(&applied.writes);
        let view = self.store.view(Vec::new());
        self.protocol
            .advance(&view, block.height, ends_an_epoch, &applied.writes)?;
        self.loaded
            .meter_from(self.protocol.schedule.first(Version::Limits));
        self.protocol
            .reconcile(&view, block.height, || Ok(self.root()?.0))?;
        self.mark_released(&applied, stopped);
        self.spent.releasing = self
            .store
            .clock()
            .current()
            .duration_since(committed)
            .unwrap_or_default();
        self.tidier.wake();
        Ok(applied)
    }
}

impl<'a, E> Source<'a, E>
where
    E: Context + Spawner,
{
    pub fn place_of(&self, program: &str) -> Option<String> {
        self.loaded.places().of(program).map(str::to_owned)
    }

    fn sent(&self, submission: &Submission, height: u64) -> Work {
        let Submission {
            target, payload, ..
        } = submission;
        let purpose = match target.as_str() {
            carrier::PROGRAM => {
                let act = self.asked::<carrier::Act>(payload, height);
                Purpose::Kernel(act.map_or("unread", |act| act.role()))
            }
            bulk::PROGRAM => Purpose::Kernel("bulk"),
            _ => Purpose::op(payload),
        };
        Work {
            program: self.loaded.current(target, height).to_owned(),
            purpose,
        }
    }

    async fn submit(
        &self,
        submission: Submission,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        accounts: &mut Accounts,
    ) -> Result<Submitted> {
        let first_owed = self.next_owed(overlay)?;
        let (sent, began) = (self.sent(&submission, height), Instant::now());
        let submitted = self
            .submit_alone(submission, height, time, overlay, stage, accounts)
            .await?;
        self.framed(Came::Sent, sent, began.elapsed());
        match submitted {
            Submitted::Stale(receipt) => Ok(Submitted::Stale(receipt)),
            Submitted::Carried {
                mut receipt,
                account,
            } => {
                let settled = self
                    .settle(first_owed, height, time, overlay, stage)
                    .await?;
                receipt.nested.extend(settled);
                Ok(Submitted::Carried { receipt, account })
            }
        }
    }

    async fn submit_alone(
        &self,
        submission: Submission,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        accounts: &mut Accounts,
    ) -> Result<Submitted> {
        let id = submission.id();
        let view = self.committed.view(vec![&*overlay]);
        if let Err(refusal) = fresh(&view, submission.anchor, &id, height)? {
            return Ok(Submitted::Stale(rejected(&submission.target, refusal)));
        }
        if height < self.layout_from {
            let anchored = namespace::spent(submission.anchor.height, &id);
            overlay.set(SPENT, anchored, Vec::new());
        }
        overlay.set(LOCAL, id.to_vec(), Vec::new());
        let asked = abi::kernel::identity::Read::Account(submission.signer.clone());
        let account = match self
            .known(accounts, asked, height, time, overlay, stage)
            .await?
        {
            Ok(account) => account,
            Err(refusal) => {
                return Ok(Submitted::Carried {
                    receipt: rejected(&submission.target, refusal),
                    account: None,
                });
            }
        };
        let checkpoint = overlay.checkpoint();
        if self.reads_at(&submission.target, height) {
            let receipt = self
                .answer_read(
                    &submission.signer,
                    &submission.payload,
                    height,
                    time,
                    overlay,
                    stage,
                )
                .await?;
            if let Outcome::Rejected(_) = receipt.outcome {
                overlay.restore(checkpoint);
            }
            return Ok(Submitted::Carried { receipt, account });
        }
        if self.carries_at(&submission.target, height) {
            let receipt = match self.asked::<carrier::Act>(&submission.payload, height) {
                Err(refusal) => rejected(carrier::PROGRAM, refusal),
                Ok(act) => {
                    let carried = Carried {
                        act,
                        signer: submission.signer,
                        account,
                        client: submission.client,
                    };
                    self.carry(carried, height, time, overlay, stage).await?
                }
            };
            if let Outcome::Rejected(_) = receipt.outcome {
                overlay.restore(checkpoint);
            }
            return Ok(Submitted::Carried { receipt, account });
        }
        if self.bulks_at(&submission.target, height) {
            let receipt = match abi::decode::<bulk::Bulk>(&submission.payload) {
                Err(refusal) => rejected(bulk::PROGRAM, refusal),
                Ok(asked) => {
                    let bulked = Bulked {
                        bulk: asked,
                        signer: submission.signer,
                        account,
                        client: submission.client,
                    };
                    self.bulk(bulked, height, time, overlay, stage).await?
                }
            };
            if let Outcome::Rejected(_) = receipt.outcome {
                overlay.restore(checkpoint);
            }
            return Ok(Submitted::Carried { receipt, account });
        }
        let target = self.loaded.current(&submission.target, height).to_owned();
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: target.clone(),
            origin: Origin::External(submission.signer),
            // a key that holds no account still runs (identity's own
            // create is such a frame); it acts as no one
            sender: account.map(Principal::Account),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let receipt = self
            .run_from(
                submission.client,
                &target,
                ProgramCall::Execute(submission.payload),
                env,
                overlay,
                stage,
            )
            .await?;
        if let Outcome::Rejected(_) = receipt.outcome {
            overlay.restore(checkpoint);
        }
        Ok(Submitted::Carried { receipt, account })
    }

    fn hooks(&self, listed: &[ProgramId], height: u64, stage: &Stage) -> Result<Hooks> {
        let mut hooks = Hooks {
            programs: Vec::new(),
            batched: Vec::new(),
            tallies: BTreeMap::new(),
        };
        for program in listed {
            let module = self.loaded.module_at(program, height, self.blobs, stage)?;
            let Some(Ok(code)) = module else {
                continue;
            };
            let told = if code.exports(hook::BATCH_EXPORT) {
                &mut hooks.batched
            } else {
                &mut hooks.programs
            };
            if !told.contains(program) {
                told.push(program.clone());
            }
        }
        Ok(hooks)
    }

    async fn tell(
        &self,
        hooks: &mut Hooks,
        record: &hook::Record,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        for program in &hooks.programs {
            let began = Instant::now();
            self.tell_one(&mut hooks.tallies, program, record, time, overlay, stage)
                .await?;
            let work = Work {
                program: program.clone(),
                purpose: Purpose::Kernel("hook"),
            };
            self.framed(Came::Hook, work, began.elapsed());
        }
        Ok(())
    }

    async fn tell_batched(
        &self,
        hooks: &mut Hooks,
        records: &[hook::Record],
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        for program in &hooks.batched {
            let began = Instant::now();
            let call = ProgramCall::Hooks(records.to_vec());
            let work = Work::of(program, &call);
            let refused = self
                .call_hook(program, height, call, time, overlay, stage)
                .await?;
            hooks.tallies.entry(program.clone()).or_default();
            if let Some(refusal) = refused {
                tracing::debug!(
                    target: "ducktape::hook",
                    event = "hook_batch_refused",
                    hook = %program,
                    height,
                    records = records.len(),
                    reason = %refusal.reason,
                );
                for record in records {
                    self.tell_one(&mut hooks.tallies, program, record, time, overlay, stage)
                        .await?;
                }
            }
            self.framed(Came::Hook, work, began.elapsed());
        }
        Ok(())
    }

    async fn tell_one(
        &self,
        tallies: &mut BTreeMap<ProgramId, HookTally>,
        program: &str,
        record: &hook::Record,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        let call = ProgramCall::Hook(record.clone());
        let refused = self
            .call_hook(program, record.height, call, time, overlay, stage)
            .await?;
        let tally = tallies.entry(program.to_owned()).or_default();
        let Some(refusal) = refused else {
            return Ok(());
        };
        tracing::debug!(
            target: "ducktape::hook",
            event = "hook_refused",
            hook = %program,
            height = record.height,
            position = record.position,
            reason = %refusal.reason,
        );
        tally.refused += 1;
        tally.reason.get_or_insert(refusal.reason);
        Ok(())
    }

    async fn call_hook(
        &self,
        program: &str,
        height: u64,
        call: ProgramCall,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Option<Refusal>> {
        let told = match &call {
            ProgramCall::Hooks(records) => records.len() as u64,
            _ => 1,
        };
        let checkpoint = overlay.checkpoint();
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: program.to_owned(),
            origin: Origin::System,
            sender: Some(Principal::System),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let metered = self.loaded.frame_fuel();
        let fuel = metered.map(|_| HOOK_FUEL.saturating_mul(told));
        let mut frame = Frame {
            fuel: Allowance::of(fuel, None),
            first_item: 0,
            next_item: 0,
            client: None,
        };
        let invocation = Invocation { env, call };
        let (receipt, effects) = unit::execute(
            self.world(height, time),
            overlay,
            stage,
            &mut frame,
            program,
            None,
            invocation,
        )
        .await?;
        let sent_messages =
            !(effects.emitted.is_empty() && effects.calls.is_empty() && effects.resumes.is_empty());
        let refusal = match (receipt.outcome, sent_messages) {
            (Outcome::Rejected(refusal), _) => refusal,
            (Outcome::Applied { .. }, false) => return Ok(None),
            (Outcome::Applied { .. }, true) => {
                overlay.restore(checkpoint);
                Refusal::new(reason::UNSUPPORTED, "a hook sends no messages")
            }
        };
        Ok(Some(refusal))
    }

    /// The account the identity role says `program` runs as, for a frame
    /// it causes: asked on the frame's fuel.
    async fn account_of(
        &self,
        program: &str,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Sender> {
        let asked = abi::kernel::identity::Read::OfProgram(program.to_owned());
        let account = self
            .account(asked, height, time, overlay, stage, &mut frame.fuel)
            .await?;
        Ok(account.map(|account| account.map(Principal::Account)))
    }

    #[allow(clippy::too_many_arguments)]
    async fn own_sender(
        &self,
        program: &str,
        asked: bool,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Sender> {
        match asked {
            true => Box::pin(self.account_of(program, height, time, overlay, stage, frame)).await,
            false => Ok(Ok(None)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn sender(
        &self,
        program: &str,
        env: &Env,
        acting: Option<AccountNumber>,
        own: &Sender,
        overlay: &Overlay,
        stage: &Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Sender> {
        let Some(account) = acting else {
            return Ok(own.clone());
        };
        self.run_by(
            program, account, env.height, env.time, overlay, stage, frame,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_by(
        &self,
        program: &str,
        account: AccountNumber,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Sender> {
        let asked = abi::kernel::identity::Read::Runs {
            program: program.to_owned(),
            account,
        };
        let answered = self
            .account(asked, height, time, overlay, stage, &mut frame.fuel)
            .await?;
        Ok(answered.and_then(|answer| match answer {
            Some(number) if number == account => Ok(Some(Principal::Account(account))),
            _ => Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("{program} does not run account {account}"),
            )),
        }))
    }

    async fn known(
        &self,
        accounts: &mut Accounts,
        asked: abi::kernel::identity::Read,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<std::result::Result<Option<AccountNumber>, Refusal>> {
        let code = self.loaded.code(self.role(role::IDENTITY)?);
        let key = abi::encode(&asked);
        if let Some(known) = accounts.0.get(&key)
            && known.holds(code, overlay)
        {
            return Ok(known.reply.clone());
        }
        let writes_and_undos = overlay.writes_and_undos();
        let recorder = Recorder::default();
        let world = World {
            recorder: Some(&recorder),
            ..self.world(height, time)
        };
        let mut fuel = self.allowance();
        let reply = self
            .account_in(asked, world, overlay, stage, &mut fuel)
            .await?;
        let known = Asked {
            code,
            reply: reply.clone(),
            reads: recorder.into_reads(),
            writes_and_undos,
        };
        accounts.0.insert(key, known);
        Ok(reply)
    }

    /// The account the identity role says a frame acts as: the one a key
    /// holds (`Account`), or a program's own (`OfProgram`). The role's
    /// refusal, or a reply that is not its interface's, rejects the frame.
    async fn account(
        &self,
        asked: abi::kernel::identity::Read,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
        fuel: &mut Option<u64>,
    ) -> Result<std::result::Result<Option<AccountNumber>, Refusal>> {
        let world = self.world(height, time);
        self.account_in(asked, world, overlay, stage, fuel).await
    }

    async fn account_in<'w>(
        &'w self,
        asked: abi::kernel::identity::Read,
        world: World<'w, E>,
        overlay: &'w Overlay,
        stage: &'w Stage,
        fuel: &mut Option<u64>,
    ) -> Result<std::result::Result<Option<AccountNumber>, Refusal>> {
        let read = abi::kernel::Read::Identity(asked.clone());
        let reply = unit::kernel_read(world, vec![overlay], stage, read, fuel).await?;
        Ok(reply.and_then(|bytes| match abi::decode(&bytes) {
            Ok(kernel::identity::Reply::Account(account)) => Ok(account),
            Err(refusal) => Err(Refusal::new(
                reason::UNEXPECTED_REPLY,
                format!(
                    "the identity program answered {asked:?} with {}",
                    refusal.sentence
                ),
            )),
        }))
    }

    /// One frame: `program` runs `call` on the network's whole budget, and
    /// what it emits runs after it.
    async fn run(
        &self,
        program: &str,
        call: ProgramCall,
        env: Env,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        self.run_from(None, program, call, env, overlay, stage)
            .await
    }

    fn carries_at(&self, target: &str, height: u64) -> bool {
        target == carrier::PROGRAM && height >= self.carrier_from
    }

    fn bulks_at(&self, target: &str, height: u64) -> bool {
        target == bulk::PROGRAM && self.schedule.runs(height, Version::Bulk)
    }

    async fn bulk(
        &self,
        bulked: Bulked,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let mut frame = self.open_frame(bulked.client, overlay)?;
        let mut outputs = Vec::new();
        let mut nested = Vec::new();
        let mut refused = None;
        for step in bulked.bulk.steps {
            let index = outputs.len();
            let ran = match bulk::payload(&step, &outputs) {
                Err(refusal) => Run::finished(rejected(&step.target, refusal)),
                Ok(payload) => {
                    let target = self.loaded.current(&step.target, height).to_owned();
                    let env = Env {
                        network: self.network.to_vec(),
                        height,
                        time,
                        me: target.clone(),
                        origin: Origin::External(bulked.signer.clone()),
                        sender: bulked.account.map(Principal::Account),
                        roles: self.roles.clone(),
                        cause: Cause::Direct,
                    };
                    let call = ProgramCall::Execute(payload);
                    self.run_frame(
                        &target,
                        call,
                        env,
                        Waiter::Nobody,
                        overlay,
                        stage,
                        &mut frame,
                        0,
                    )
                    .await?
                }
            };
            let finished = matches!(ran.status, Status::Finished);
            match (&ran.receipt.outcome, finished) {
                (Outcome::Applied { output }, true) => outputs.push(output.clone()),
                (Outcome::Applied { .. }, false) => {
                    refused = Some(Refusal::new(
                        reason::UNSUPPORTED,
                        format!(
                            "step {index} waits on another program's answer, which a bulk does not hold"
                        ),
                    ));
                }
                (Outcome::Rejected(refusal), _) => {
                    refused = Some(Refusal::new(
                        refusal.reason.clone(),
                        format!("step {index}: {}", refusal.sentence),
                    ));
                }
            }
            nested.push(ran.receipt);
            if refused.is_some() {
                break;
            }
        }
        self.close_frame(overlay, &frame);
        let outcome = match refused {
            Some(refusal) => Outcome::Rejected(refusal),
            None => Outcome::Applied {
                output: abi::encode(&outputs),
            },
        };
        Ok(Receipt {
            program: bulk::PROGRAM.to_owned(),
            outcome,
            events: Vec::new(),
            nested,
        })
    }

    async fn carry(
        &self,
        carried: Carried,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let role = carried.act.role();
        let Some(program) = self.roles.get(role).cloned() else {
            let refusal = Refusal::new(
                reason::UNSUPPORTED,
                format!("no program fills the {role} role"),
            );
            return Ok(rejected(carrier::PROGRAM, refusal));
        };
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: program.clone(),
            origin: Origin::External(carried.signer),
            sender: carried.account.map(Principal::Account),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let call = ProgramCall::Carrier(carried.act);
        self.run_from(carried.client, &program, call, env, overlay, stage)
            .await
    }

    async fn run_from(
        &self,
        client: Option<String>,
        program: &str,
        call: ProgramCall,
        env: Env,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let mut fuel = self.allowance();
        self.run_on(&mut fuel, client, program, call, env, overlay, stage)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_on(
        &self,
        fuel: &mut Allowance<'a>,
        client: Option<String>,
        program: &str,
        call: ProgramCall,
        env: Env,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let mut frame = self.open_frame(client, overlay)?;
        std::mem::swap(&mut frame.fuel, fuel);
        let ran = self
            .run_frame(
                program,
                call,
                env,
                Waiter::Nobody,
                overlay,
                stage,
                &mut frame,
                0,
            )
            .await?;
        std::mem::swap(&mut frame.fuel, fuel);
        self.close_frame(overlay, &frame);
        Ok(ran.receipt)
    }

    pub(crate) fn allowance(&self) -> Allowance<'a> {
        Allowance::of(self.loaded.frame_fuel(), self.meter)
    }

    pub(crate) fn room(&self) -> bool {
        self.meter.is_none_or(Meter::room)
    }

    fn open_frame(&self, client: Option<String>, overlay: &Overlay) -> Result<Frame<'a>> {
        let view = self.committed.view(vec![overlay]);
        let next_item = parked::counter(&view, NETWORK, namespace::NEXT_ITEM)?;
        Ok(Frame {
            fuel: self.allowance(),
            first_item: next_item,
            next_item,
            client,
        })
    }

    fn close_frame(&self, overlay: &mut Overlay, frame: &Frame<'_>) {
        let emitted = frame.next_item != frame.first_item;
        if emitted {
            let next = frame.next_item.to_be_bytes().to_vec();
            overlay.set(NETWORK, namespace::NEXT_ITEM.to_vec(), next);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_frame(
        &self,
        program: &str,
        call: ProgramCall,
        env: Env,
        waiter: Waiter,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Run> {
        let deepest = deepest_nesting(self.measured_depth_from, env.height);
        if depth > deepest {
            let too_deep = Refusal::new(
                reason::CAPACITY,
                format!("messages nest deeper than {deepest}"),
            );
            return Ok(Run::finished(rejected(program, too_deep)));
        }
        let checkpoint = overlay.checkpoint();
        if let Some(asked) = gated(&call, &env)
            && let Err(refusal) =
                Box::pin(self.gate(program, asked, &env, overlay, stage, frame)).await?
        {
            overlay.restore(checkpoint);
            return Ok(Run::finished(rejected(program, refusal)));
        }
        let segment =
            Box::pin(self.segment(program, &env, None, call, overlay, stage, frame, depth)).await?;
        let refused = matches!(segment.receipt.outcome, Outcome::Rejected(_));
        if refused {
            overlay.restore(checkpoint);
        }
        let start = Start {
            frame: None,
            waiter,
            checkpoint,
        };
        Box::pin(self.follow(program, env, start, segment, overlay, stage, frame, depth)).await
    }

    async fn gate(
        &self,
        program: &str,
        asked: ProgramCall,
        env: &Env,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<std::result::Result<(), Refusal>> {
        let Some(checker) = self.roles.get(role::ACCESS).cloned() else {
            return Ok(Ok(()));
        };
        let world = self.world(env.height, env.time);
        let answered = unit::access(
            world,
            vec![&*overlay],
            &*stage,
            env.clone(),
            asked,
            &mut frame.fuel,
        )
        .await?;
        let needs = match answered.and_then(|bytes| needs_of(program, &bytes)) {
            Ok(needs) => needs,
            Err(refusal) => return Ok(Err(refusal)),
        };
        if needs.is_empty() {
            return Ok(Ok(()));
        }
        let check = abi::kernel::Ask::Access(abi::kernel::access::Ask::Check {
            program: program.to_owned(),
            actor: actor_of(env),
            needs,
        });
        let invocation = Invocation {
            env: Env {
                me: checker.clone(),
                origin: Origin::System,
                sender: Some(Principal::System),
                cause: Cause::Direct,
                ..env.clone()
            },
            call: unit::kernel_ask(check, world.kernel()),
        };
        let (receipt, effects) =
            unit::execute(world, overlay, stage, frame, &checker, None, invocation).await?;
        let unit::Effects {
            emitted,
            calls,
            resumes,
            deferred,
            parked,
            ..
        } = effects;
        let quiet = emitted.is_empty()
            && calls.is_empty()
            && resumes.is_empty()
            && !deferred
            && parked.is_none();
        match (receipt.outcome, quiet) {
            (Outcome::Rejected(refusal), _) => Ok(Err(refusal)),
            (Outcome::Applied { .. }, true) => Ok(Ok(())),
            (Outcome::Applied { .. }, false) => Ok(Err(Refusal::new(
                reason::UNSUPPORTED,
                format!("{checker} sends no message while it checks access"),
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn segment(
        &self,
        program: &str,
        env: &Env,
        suspended: Option<Suspended>,
        call: ProgramCall,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Segment> {
        let checkpoint = overlay.checkpoint();
        let invocation = Invocation {
            env: env.clone(),
            call,
        };
        let world = self.world(env.height, env.time);
        let (mut receipt, effects) = Box::pin(unit::execute(
            world, overlay, stage, frame, program, suspended, invocation,
        ))
        .await?;
        let unit::Effects {
            emitted,
            calls,
            resumes,
            deferred,
            parked,
            writes,
        } = effects;
        let guarded = Box::pin(self.guard(program, env, writes, overlay, stage, frame)).await?;
        if let Err(refusal) = guarded {
            overlay.restore(checkpoint);
            receipt.outcome = Outcome::Rejected(refusal);
            return Ok(Segment::finished(receipt));
        }
        let refused = Box::pin(self.deliver(
            program,
            env,
            emitted,
            &mut receipt,
            overlay,
            stage,
            frame,
            depth,
        ))
        .await?;
        if let Some(outcome) = refused {
            overlay.restore(checkpoint);
            receipt.outcome = outcome;
            return Ok(Segment::finished(receipt));
        }
        let owes = self.owes_at(env.height);
        for resumed in resumes {
            if owes {
                self.keep_answer(&resumed, env.height, overlay)?;
                continue;
            }
            let ran = Box::pin(self.resume_parked(
                resumed,
                env.height,
                env.time,
                overlay,
                stage,
                frame,
                depth + 1,
            ))
            .await?;
            receipt.nested.push(ran);
        }
        Ok(Segment {
            receipt,
            calls,
            deferred,
            parked,
        })
    }

    /// Asks the ownership role whether the run `program` just made stands,
    /// given the owned keys it wrote: one call however many there are, made
    /// once the run has returned and before anything it emitted is
    /// delivered. The call says who acted and what each key was before and
    /// after; the role decides, and its refusal undoes the run. A run that
    /// wrote no owned key makes no call, and a network that binds no
    /// ownership role guards nothing.
    async fn guard(
        &self,
        program: &str,
        env: &Env,
        writes: Vec<ownership::Write>,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<std::result::Result<(), Refusal>> {
        if writes.is_empty() {
            return Ok(Ok(()));
        }
        let Some(guardian) = self.roles.get(role::OWNERSHIP).cloned() else {
            return Ok(Ok(()));
        };
        let guard = ownership::Guard {
            program: program.to_owned(),
            origin: env.origin.clone(),
            sender: env.sender.clone(),
            writes,
        };
        let guard = abi::kernel::Ask::Ownership(abi::kernel::ownership::Ask::Guard(guard));
        let world = self.world(env.height, env.time);
        let invocation = Invocation {
            env: Env {
                me: guardian.clone(),
                origin: Origin::System,
                sender: Some(Principal::System),
                cause: Cause::Direct,
                ..env.clone()
            },
            call: unit::kernel_ask(guard, world.kernel()),
        };
        let (receipt, effects) =
            unit::execute(world, overlay, stage, frame, &guardian, None, invocation).await?;
        match (receipt.outcome, effects.quiet()) {
            (Outcome::Rejected(refusal), _) => Ok(Err(refusal)),
            (Outcome::Applied { .. }, true) => Ok(Ok(())),
            (Outcome::Applied { .. }, false) => Ok(Err(Refusal::new(
                reason::UNSUPPORTED,
                format!("{guardian} sends no message while it guards"),
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn deliver(
        &self,
        program: &str,
        env: &Env,
        emitted: Vec<Emitted>,
        receipt: &mut Receipt,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Option<Outcome>> {
        let (height, time) = (env.height, env.time);
        // the emitter's account, asked once for all its messages
        let as_itself = emitted.iter().any(Emitted::as_its_emitter);
        let emitter =
            Box::pin(self.own_sender(program, as_itself, height, time, overlay, stage, frame))
                .await?;
        for Emitted { item, message } in emitted {
            let sent_as = Box::pin(self.sender(
                program,
                env,
                message.acting,
                &emitter,
                overlay,
                stage,
                frame,
            ))
            .await?;
            let ran = match sent_as {
                Err(refusal) => Run::finished(rejected(&message.target, refusal)),
                Ok(sender) => {
                    let cause = Cause::Message(item.clone());
                    let target = self.loaded.current(&message.target, height).to_owned();
                    let env = self.env(&target, program, sender, cause, height, time);
                    let call = ProgramCall::Execute(message.payload);
                    let waiter = match message.reply {
                        true => Waiter::Reply {
                            emitter: program.to_owned(),
                            item: item.clone(),
                        },
                        false => Waiter::Nobody,
                    };
                    Box::pin(self.run_frame(
                        &target,
                        call,
                        env,
                        waiter,
                        overlay,
                        stage,
                        frame,
                        depth + 1,
                    ))
                    .await?
                }
            };
            let outcome = ran.receipt.outcome.clone();
            receipt.nested.push(ran.receipt);
            let waits = matches!(ran.status, Status::Parked);
            if waits {
                continue;
            }
            let refused = matches!(outcome, Outcome::Rejected(_));
            let outcome = match (refused, message.reply) {
                (false, false) => continue,
                (true, false) => outcome,
                (_, true) => {
                    let replied = Box::pin(self.complete(
                        program,
                        &message.target,
                        item,
                        outcome,
                        height,
                        time,
                        overlay,
                        stage,
                        frame,
                        depth + 1,
                    ))
                    .await?;
                    let outcome = replied.outcome.clone();
                    receipt.nested.push(replied);
                    match outcome {
                        Outcome::Applied { .. } => continue,
                        Outcome::Rejected(_) => outcome,
                    }
                }
            };
            return Ok(Some(outcome));
        }
        Ok(None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn complete(
        &self,
        emitter: &str,
        by: &str,
        item: ItemRef,
        outcome: Outcome,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Receipt> {
        let sender =
            match Box::pin(self.account_of(by, height, time, overlay, stage, frame)).await? {
                Err(refusal) => return Ok(rejected(emitter, refusal)),
                Ok(sender) => sender,
            };
        let cause = Cause::Completion { item, outcome };
        let env = self.env(emitter, by, sender, cause, height, time);
        let call = ProgramCall::Execute(Vec::new());
        let waiter = Waiter::Nobody;
        let ran =
            Box::pin(self.run_frame(emitter, call, env, waiter, overlay, stage, frame, depth))
                .await?;
        Ok(ran.receipt)
    }

    pub(crate) fn env(
        &self,
        me: &str,
        origin: &str,
        sender: Option<Principal>,
        cause: Cause,
        height: u64,
        time: u64,
    ) -> Env {
        Env {
            network: self.network.to_vec(),
            height,
            time,
            me: me.to_owned(),
            origin: Origin::Program(origin.to_owned()),
            sender,
            roles: self.roles.clone(),
            cause,
        }
    }
}

impl<E> Host<E>
where
    E: Context + Spawner,
{
    fn log_hooks(&mut self, height: u64, hooks: Hooks) {
        for (program, tally) in hooks.tallies {
            let Some(reason) = tally.reason else {
                self.hook_streaks.remove(&program);
                continue;
            };
            let blocks = self.hook_streaks.entry(program.clone()).or_default();
            *blocks += 1;
            let due = *blocks == 1 || blocks.is_multiple_of(STREAK_LOG_EVERY);
            if due {
                tracing::warn!(
                    target: "ducktape::hook",
                    event = "hook_refused",
                    hook = %program,
                    height,
                    frames = tally.refused,
                    blocks = *blocks,
                    reason = %reason,
                );
            }
        }
    }

    async fn refresh_programs(
        &mut self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<(Vec<Receipt>, Settled)> {
        self.reading = Some(Recorder::default());
        let reconciled = self.reconcile(height, time, overlay, stage).await;
        let reads = self.reading.take().map(Recorder::into_reads);
        let (receipts, lands) = reconciled?;
        let settled = match (lands, reads) {
            (Some(lands), Some(mut reads)) => {
                reads.whole(PROGRAMS);
                reads.point(NETWORK, namespace::ROLES);
                Settled::Until { lands, reads }
            }
            _ => Settled::Stale,
        };
        Ok((receipts, settled))
    }

    async fn reconcile(
        &mut self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<(Vec<Receipt>, Option<Option<u64>>)> {
        let asked = self
            .renames(&self.roles, height, time, overlay, stage)
            .await?;
        let (receipts, whole) = self
            .refresh_roster(asked.clone(), height, time, overlay, stage)
            .await?;
        let running = programs_of(&View::new(self.store.storage(), vec![&*overlay]))?;
        let answered = asked.is_ok();
        self.note_renames(asked.ok(), &running);
        let hooked = self.hooks_at(height, time, overlay, stage).await?;
        let lands = self
            .lands(height.saturating_add(1), time, overlay, stage)
            .await?;
        let read_whole = whole && answered && hooked.is_some();
        self.hooked = hooked.unwrap_or_default();
        let unprepared = unprepared_in(&View::new(self.store.storage(), vec![&*overlay]))?;
        let until = |lands: Option<u64>| match unprepared.is_empty() {
            true => Ok(lands),
            false => self.next_epoch(height).map(|epoch| {
                let lands = lands.map_or(epoch, |lands| lands.min(epoch));
                Some(lands)
            }),
        };
        let lands = lands.filter(|_| read_whole).map(until).transpose()?;
        Ok((receipts, lands))
    }

    /// The first block another set of validators may count the signatures of.
    fn next_epoch(&self, height: u64) -> Result<u64> {
        let length = self.epoch_length()?;
        Ok((height / length).saturating_add(1).saturating_mul(length))
    }

    async fn refresh_roster(
        &mut self,
        asked: std::result::Result<Vec<(ProgramId, ProgramId)>, Refusal>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<(Vec<Receipt>, bool)> {
        let tried = self.protocol.schedule.runs(height, Version::Trial);
        let told = self.protocol.schedule.runs(height, Version::Told);
        let before = View::new(self.store.storage(), vec![&*overlay]);
        let waited = waits_in(&before)?;
        let unsigned_before = unprepared_in(&before)?;
        let tells = told
            && (!waited.is_empty()
                || self.lands(height, time, overlay, stage).await? == Some(Some(height)));
        let read = self
            .roster(&self.roles, height, time, overlay, stage)
            .await?;
        let read = match (&asked, told) {
            (Err(refusal), true) => Err(refusal.clone()),
            _ => read,
        };
        let trial::Roster {
            mut entries,
            roles: named,
            as_one: sets,
        } = match read {
            Ok(roster) => roster,
            Err(refusal) => {
                self.log_roster(height, &refusal);
                if tells {
                    let refused = programs::Ask::Refused(refusal);
                    self.tell_programs(refused, height, time, overlay, stage)
                        .await?;
                }
                return Ok((Vec::new(), false));
            }
        };
        let roster = match sets.is_empty() {
            true => abi::encode(&entries),
            false => abi::encode(&(&entries, &sets)),
        };
        let roster: [u8; 32] = Sha256::digest(roster).into();
        let keeps_refusals = self.protocol.schedule.runs(height, Version::Bulk);
        let metered = self.loaded.metered_at(height);
        let moves_data = self.protocol.schedule.runs(height, Version::Upgraded);
        let refused = match keeps_refusals {
            true => unadmitted_in(&View::new(self.store.storage(), vec![&*overlay]))?,
            false => BTreeMap::new(),
        };
        let mut running = programs_of(&View::new(self.store.storage(), vec![&*overlay]))?;
        let mut receipts = Vec::new();
        let mut wanted = BTreeSet::new();
        let mut changed = Vec::new();
        let mut held = BTreeSet::new();
        let mut waiting = Vec::new();
        let mut accepted = Vec::new();
        let mut not_landed = Vec::new();
        let mut whole = true;
        let since = |program: &str| waited.get(program).copied().unwrap_or(height);
        let mut no_room = BTreeSet::new();
        let mut waits = Vec::new();
        let mut unsigned = BTreeMap::new();
        let asked = asked.unwrap_or_default();
        let (mut renames, unmade) = match told {
            true => trial::renames_due(asked, &running, &entries, self.loaded.places()),
            false => (renaming(asked, &running, &entries), Vec::new()),
        };
        for ((from, to), refusal) in unmade {
            self.log_rename(height, &from, &to, &refusal);
            not_landed.push((from.clone(), refusal));
            held.insert(from.clone());
            let stands_alone = running.contains_key(&to);
            if !stands_alone {
                held.insert(to.clone());
                waiting.push((to, from));
            }
        }
        renames.sort_by_key(|(_, to)| since(to));
        let oldest_code = waited
            .iter()
            .filter(|(program, _)| !renames.iter().any(|(_, to)| to == *program))
            .map(|(_, since)| *since)
            .min();
        for (from, to) in renames {
            let moves_a_role = trial::fills_a_role(&self.roles, &from);
            let its_turn = oldest_code.is_none_or(|oldest| since(&to) <= oldest);
            let begins = moves_a_role || (its_turn && self.meter.room());
            if !begins {
                no_room.insert(to.clone());
                waits.push(from.clone());
                held.extend([from.clone(), to.clone()]);
                waiting.push((to, from));
                continue;
            }
            let mark = overlay.checkpoint();
            let (told, refusal) = self
                .tell_rename((&from, &to), &running, height, time, overlay, stage)
                .await?;
            match refusal {
                None => {
                    self.rename_streaks.remove(&from);
                    accepted.push((from, to));
                }
                Some(refusal) => {
                    overlay.restore(mark);
                    self.log_rename(height, &from, &to, &refusal);
                    not_landed.push((from.clone(), refusal));
                    held.extend([from.clone(), to.clone()]);
                    waiting.push((to, from));
                    whole = false;
                }
            }
            receipts.extend(told);
        }
        let named = match tried {
            true => {
                let followed = trial::renamed(&self.roles, &accepted);
                self.roles = trial::renamed(&followed, &waiting);
                trial::renamed(&named, &waiting)
            }
            false => named,
        };
        let codes = trial::codes_named(&entries, &waiting);
        for (from, to) in accepted {
            self.rename(&from, &to, &mut running, overlay);
            if !self.source().owes_at(height) {
                changed.push((from.clone(), from, None));
            }
        }
        if metered {
            entries.sort_by_key(|entry| {
                let program = &entry.program;
                let fills_a_role = [&self.roles, &named]
                    .iter()
                    .any(|roles| trial::fills_a_role(roles, program));
                (!fills_a_role, since(program))
            });
        }
        if told {
            for (entry, refusal) in trial::unusable(&entries) {
                let told_as_a_rename = !held.insert(entry.program.clone());
                if !told_as_a_rename {
                    log_unadmitted(height, &entry, &refusal);
                    not_landed.push((entry.program, refusal));
                }
            }
        }
        let unprepared = Box::pin(self.unprepared(&entries, height, time, overlay, stage)).await?;
        for turn in as_one::turns(entries, &sets) {
            let entry = match <[programs::Entry; 1]>::try_from(turn) {
                Ok([entry]) => entry,
                Err(set) => {
                    let programs = set.iter().map(|entry| entry.program.clone());
                    wanted.extend(programs.filter(|program| !held.contains(program)));
                    let runs_as = |program: &ProgramId| trial::moved(program, &waiting);
                    let unnamed = set.iter().find_map(|entry| {
                        let program = runs_as(&entry.program);
                        let told = not_landed.iter().find(|(refused, _)| *refused == program);
                        told.map(|(_, refusal)| (entry.program.clone(), refusal.clone()))
                    });
                    let unmoved = set.iter().map(|entry| runs_as(&entry.program));
                    let unmoved = unmoved.filter(|program| waits.contains(program)).collect();
                    let asked = as_one::Asked {
                        set: &set,
                        roster,
                        named: &named,
                        running: &running,
                        refused: &refused,
                        unprepared: &unprepared,
                        held: &held,
                        unnamed,
                        unmoved,
                    };
                    let fate =
                        Box::pin(self.take_as_one(asked, height, time, overlay, stage)).await?;
                    let is_refused = |program: &ProgramId| {
                        let mut refused = fate.refused.iter();
                        refused.any(|(refused, _)| refused == program)
                    };
                    waits.retain(|program| !is_refused(program));
                    no_room.retain(|program| !is_refused(&runs_as(program)));
                    receipts.extend(fate.receipts);
                    changed.extend(fate.changed);
                    not_landed.extend(fate.refused);
                    waits.extend(fate.waits);
                    unsigned.extend(fate.unsigned);
                    no_room.extend(fate.no_room);
                    continue;
                }
            };
            let admissible = valid_program_id(&entry.program)
                && !wanted.contains(&entry.program)
                && !held.contains(&entry.program);
            if !admissible {
                continue;
            }
            let readable = self
                .unmetered()
                .readable_in(&entry.code, height, time, overlay, stage)
                .await?;
            let waits_for_its_code = !readable && !tried;
            if waits_for_its_code {
                whole = false;
                continue;
            }
            wanted.insert(entry.program.clone());
            let key = namespace::unadmitted(&entry.program);
            let kept = refused.get(&entry.program);
            let replaced = running.get(&entry.program);
            let already_runs = replaced == Some(&entry.code);
            if already_runs {
                let outlived = tried && kept.is_some();
                if outlived {
                    overlay.delete(NETWORK, key);
                }
                continue;
            }
            let swaps_untried = replaced.is_some() && !tried;
            if swaps_untried {
                receipts.push(self.swap(&entry, height, overlay, stage)?);
                changed.push((entry.program.clone(), entry.program, None));
                continue;
            }
            let decided_by = match tried {
                true => trial::decided_by(roster, &named, &self.roles, readable),
                false => roster,
            };
            let refused_by_the_same =
                kept.is_some_and(|kept| kept.code == entry.code && kept.roster == decided_by);
            if refused_by_the_same {
                not_landed.extend(kept.map(|kept| (entry.program.clone(), kept.refusal.clone())));
                continue;
            }
            let waits_for_signatures = readable && unprepared.contains(&entry.code);
            if waits_for_signatures {
                waits.push(entry.program.clone());
                unsigned.insert(entry.program, entry.code);
                continue;
            }
            if !self.meter.room() {
                waits.push(entry.program.clone());
                no_room.insert(entry.program);
                continue;
            }
            let parks_from = match moves_data {
                true => {
                    let parked = View::new(self.store.storage(), vec![&*overlay]);
                    Some(parked::next_frame(&parked)?)
                }
                false => None,
            };
            let (told, refusal) = match (readable, replaced) {
                (false, _) => trial::unreadable(&entry),
                (true, Some(from)) => {
                    Box::pin(self.upgrade(&entry, *from, &named, height, time, overlay, stage))
                        .await?
                }
                (true, None) => {
                    Box::pin(self.admission(&entry, height, time, overlay, stage)).await?
                }
            };
            receipts.extend(told);
            match (refusal, keeps_refusals) {
                (None, _) => {
                    self.admission_streaks.remove(&entry.program);
                    if kept.is_some() {
                        overlay.delete(NETWORK, key);
                    }
                    if replaced.is_some() {
                        let parked_as = self.source().parks_as(&entry.program, height).to_owned();
                        changed.push((entry.program, parked_as, parks_from));
                    }
                }
                (Some(refusal), false) => {
                    self.log_admission_streak(height, &entry, &refusal);
                    whole = false;
                }
                (Some(refusal), true) => {
                    log_unadmitted(height, &entry, &refusal);
                    not_landed.push((entry.program.clone(), refusal.clone()));
                    let unadmitted = namespace::Unadmitted {
                        code: entry.code,
                        roster: decided_by,
                        refusal,
                    };
                    overlay.set(NETWORK, key, abi::encode(&unadmitted));
                }
            }
        }
        whole = whole && no_room.is_empty();
        keep_waits(&waited, &no_room, height, overlay);
        keep_unprepared(&unsigned_before, &unsigned, overlay);
        let (roles, stayed) = match tried {
            true => {
                let taken = trial::Taken {
                    codes,
                    refused: if told { &not_landed } else { &[] },
                    waits: if told { &waits } else { &[] },
                };
                self.roles_that_answer(named, &taken, height, time, overlay, stage)
                    .await?
            }
            false => (named, Vec::new()),
        };
        match stayed.first() {
            None => self.roster_streak = 0,
            Some((_, refusal)) => {
                self.log_roster(height, refusal);
                whole = false;
            }
        }
        for program in refused.keys() {
            let left = !wanted.contains(program) && !held.contains(program);
            if left {
                overlay.delete(NETWORK, namespace::unadmitted(program));
            }
        }
        for program in running.keys() {
            let fills_a_role = tried && trial::fills_a_role(&roles, program);
            let unlisted = !wanted.contains(program) && !held.contains(program);
            let its_role_stayed = stayed
                .iter()
                .any(|(role, _)| roles.get(role) == Some(program));
            let its_role_waits = unlisted && fills_a_role && !its_role_stayed;
            if its_role_waits {
                waits.push(program.clone());
            }
            let dropped = unlisted && !fills_a_role;
            if dropped {
                overlay.delete(PROGRAMS, program.clone().into_bytes());
                if self.loaded.placed(program) {
                    overlay.delete(NETWORK, namespace::place(program));
                }
                if self.loaded.before(program).is_some() {
                    overlay.delete(NETWORK, namespace::before(program));
                }
                let parked_as = self.source().parks_as(program, height).to_owned();
                self.loaded.unload(program);
                changed.push((program.clone(), parked_as, None));
            }
        }
        self.fill_roles(roles, overlay)?;
        if metered {
            let parked = View::new(self.store.storage(), vec![&*overlay]);
            let below = parked::next_frame(&parked)?;
            for (program, parked_as, parks_from) in changed {
                let ends = namespace::Cancelling {
                    program,
                    below: parks_from.unwrap_or(below),
                };
                let key = namespace::cancelling(&parked_as);
                overlay.set(NETWORK, key, abi::encode(&ends));
            }
        } else {
            for (program, parked_as, _) in changed {
                let source = self.source();
                for frame in source.parked_frames(&parked_as, overlay)? {
                    let cancelled = source
                        .cancel_parked(&program, frame, height, time, overlay, stage)
                        .await?;
                    receipts.extend(cancelled);
                }
            }
        }
        let a_wait_ended = told && unsigned != unsigned_before;
        let tells = tells || a_wait_ended;
        if tells {
            let landed = programs::Ask::Landed {
                refused: not_landed,
                roles: stayed,
                waits,
            };
            self.tell_programs(landed, height, time, overlay, stage)
                .await?;
        }
        Ok((receipts, whole && !tells))
    }

    async fn cancel_changed(
        &self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Vec<Receipt>> {
        let mut receipts = Vec::new();
        if !self.loaded.metered_at(height) {
            return Ok(receipts);
        }
        let source = self.source();
        let changed = self
            .store
            .view(vec![&*overlay])
            .scan(NETWORK, &Scan::prefix(namespace::CANCELLING))?;
        for row in changed {
            let parked_as = program_id(row.key[namespace::CANCELLING.len()..].to_vec())?;
            let ends: namespace::Cancelling = abi::decode(&row.value).map_err(corrupt)?;
            let program = self.loaded.current(&ends.program, height).to_owned();
            let mut from = 0;
            while let Some(frame) = source
                .oldest_parked(&parked_as, from, overlay)?
                .filter(|frame| *frame < ends.below)
            {
                if !self.meter.room() {
                    return Ok(receipts);
                }
                from = frame + 1;
                let cancelled = source
                    .cancel_parked(&program, frame, height, time, overlay, stage)
                    .await?;
                receipts.extend(cancelled);
            }
            overlay.delete(NETWORK, row.key);
        }
        Ok(receipts)
    }

    fn fill_roles(&mut self, roles: Roles, overlay: &mut Overlay) -> Result<()> {
        let view = View::new(self.store.storage(), vec![&*overlay]);
        let running = programs_of(&view)?;
        let filled: Roles = roles
            .iter()
            .filter(|(role, program)| {
                role::REQUIRED.contains(role) || running.contains_key(*program)
            })
            .map(|(role, program)| (role, program.clone()))
            .collect();
        let recorded = roles_of(&view)?;
        if filled != recorded {
            overlay.set(NETWORK, namespace::ROLES.to_vec(), abi::encode(&filled));
        }
        self.roles = filled;
        Ok(())
    }

    fn log_roster(&mut self, height: u64, refusal: &Refusal) {
        self.roster_streak += 1;
        let blocks = self.roster_streak;
        let due = blocks == 1 || blocks.is_multiple_of(STREAK_LOG_EVERY);
        if due {
            tracing::warn!(
                target: "ducktape::programs",
                event = "roster_refused",
                height,
                blocks,
                reason = %refusal.reason,
                sentence = %refusal.sentence,
            );
        }
    }

    async fn hooks_at(
        &self,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<Option<Vec<ProgramId>>> {
        let reply = unit::kernel_read(
            self.world(height, time),
            vec![overlay],
            stage,
            abi::kernel::Read::Programs(abi::kernel::programs::Read::Hooks(height)),
            &mut self.unmetered().allowance(),
        )
        .await?;
        let decoded = reply.map(|bytes| abi::decode::<kernel::programs::Reply>(&bytes));
        Ok(match decoded {
            Ok(Ok(kernel::programs::Reply::Hooks(listed))) => Some(listed),
            _ => None,
        })
    }

    async fn lands(
        &self,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<Option<Option<u64>>> {
        let reply = unit::kernel_read(
            self.world(height, time),
            vec![overlay],
            stage,
            abi::kernel::Read::Programs(abi::kernel::programs::Read::Lands(height)),
            &mut self.unmetered().allowance(),
        )
        .await?;
        let decoded = reply.map(|bytes| abi::decode::<kernel::programs::Reply>(&bytes));
        Ok(match decoded {
            Ok(Ok(kernel::programs::Reply::Lands(lands))) => Some(lands),
            _ => None,
        })
    }

    fn rename(
        &mut self,
        from: &str,
        to: &str,
        running: &mut BTreeMap<ProgramId, BlobId>,
        overlay: &mut Overlay,
    ) {
        let place = self.loaded.place(from).to_owned();
        if let Some(code) = running.remove(from) {
            overlay.delete(PROGRAMS, from.as_bytes().to_vec());
            overlay.set(PROGRAMS, to.as_bytes().to_vec(), abi::encode(&code));
            running.insert(to.to_owned(), code);
        }
        if self.loaded.placed(from) {
            overlay.delete(NETWORK, namespace::place(from));
        }
        if let Some(before) = self.loaded.before(from) {
            overlay.delete(NETWORK, namespace::before(from));
            overlay.set(NETWORK, namespace::before(to), abi::encode(&before));
        }
        overlay.set(NETWORK, namespace::place(to), place.clone().into_bytes());
        self.loaded.rename(from, to.to_owned(), place);
    }

    fn log_admission_streak(&mut self, height: u64, entry: &programs::Entry, refusal: &Refusal) {
        let blocks = self
            .admission_streaks
            .entry(entry.program.clone())
            .or_default();
        *blocks += 1;
        let due = *blocks == 1 || blocks.is_multiple_of(STREAK_LOG_EVERY);
        if due {
            log_unadmitted(height, entry, refusal);
        }
    }

    fn log_rename(&mut self, height: u64, from: &str, to: &str, refusal: &Refusal) {
        let blocks = self.rename_streaks.entry(from.to_owned()).or_default();
        *blocks += 1;
        let due = *blocks == 1 || blocks.is_multiple_of(STREAK_LOG_EVERY);
        if due {
            tracing::warn!(
                target: "ducktape::programs",
                event = "rename_refused",
                height,
                from,
                to,
                blocks = *blocks,
                reason = %refusal.reason,
                sentence = %refusal.sentence,
            );
        }
    }

    async fn admit(
        &mut self,
        entry: &programs::Entry,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let compiled = match self.load(entry, height, stage)? {
            Ok(compiled) => compiled,
            Err(refusal) => return Ok(rejected(&entry.program, refusal)),
        };
        self.seat(entry, compiled, height);
        let mut fuel = self.allowance();
        let receipt = self
            .init(entry, &mut fuel, height, time, overlay, stage)
            .await?;
        drop(fuel);
        match &receipt.outcome {
            Outcome::Applied { .. } => self.keep_admitted(entry, overlay).await?,
            Outcome::Rejected(_) => self.loaded.unload(&entry.program),
        }
        Ok(receipt)
    }

    /// Gives `entry`'s program its new code, and the slot of the code it replaces. One that never
    /// ran gets the place its rows stand at.
    fn seat(&mut self, entry: &programs::Entry, compiled: Compiled, height: u64) -> Option<Slot> {
        let place = self.loaded.places().place_for(&entry.program, height);
        let runs = self.loaded.code(&entry.program).is_some();
        let placed = !runs && place != entry.program;
        let replaced = self
            .loaded
            .admit(entry.program.clone(), entry.code, compiled);
        if placed {
            self.loaded.set_place(entry.program.clone(), place);
        }
        replaced
    }

    async fn init<'h>(
        &'h self,
        entry: &programs::Entry,
        fuel: &mut Allowance<'h>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let env = Env {
            network: self.network.clone(),
            height,
            time,
            me: entry.program.clone(),
            origin: Origin::System,
            sender: Some(Principal::System),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let call = ProgramCall::Init(entry.params.clone());
        self.source()
            .run_on(fuel, None, &entry.program, call, env, overlay, stage)
            .await
    }

    /// `entry`'s program ran for the first time, and stays.
    async fn keep_admitted(
        &mut self,
        entry: &programs::Entry,
        overlay: &mut Overlay,
    ) -> Result<()> {
        let program = &entry.program;
        trial::runs(entry, overlay);
        let place = self.loaded.place(program).to_owned();
        if self.loaded.placed(program) {
            let row = namespace::place(program);
            overlay.set(NETWORK, row, place.clone().into_bytes());
        }
        self.store.add_program(&place).await?;
        Ok(())
    }

    async fn admission(
        &mut self,
        entry: &programs::Entry,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<(Vec<Receipt>, Option<Refusal>)> {
        let checkpoint = overlay.checkpoint();
        let mut fuel = self.allowance();
        let registered = self
            .register(&entry.program, &mut fuel, height, time, overlay, stage)
            .await?;
        drop(fuel);
        if let Some(refusal) = refused_with(&registered) {
            return Ok((vec![registered], Some(refusal)));
        }
        let admitted = self.admit(entry, height, time, overlay, stage).await?;
        let refusal = refused_with(&admitted);
        if refusal.is_some() {
            overlay.restore(checkpoint);
        }
        Ok((vec![registered, admitted], refusal))
    }

    /// Gives an admitted program its account: the identity role's
    /// `RegisterProgram`, run as the system. A refusal is the receipt's.
    async fn register<'h>(
        &'h self,
        program: &str,
        fuel: &mut Allowance<'h>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let op = abi::kernel::identity::Ask::RegisterProgram {
            program: program.to_owned(),
        };
        self.tell_identity(op, fuel, height, time, overlay, stage)
            .await
    }

    async fn tell_rename(
        &self,
        (from, to): (&str, &str),
        running: &BTreeMap<ProgramId, BlobId>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<trial::Landing> {
        let op = abi::kernel::identity::Ask::RenameProgram {
            from: from.to_owned(),
            to: to.to_owned(),
        };
        let account = self
            .tell_identity(op, &mut self.allowance(), height, time, overlay, stage)
            .await?;
        let refusal = refused_with(&account);
        let mut told = vec![account];
        let follows = refusal.is_none() && height >= self.renamed_from;
        if !follows {
            return Ok((told, refusal));
        }
        let (followers, refusal) = self
            .tell_renamed((from, to), running, height, time, overlay, stage)
            .await?;
        told.extend(followers);
        Ok((told, refusal))
    }

    fn followers(
        &self,
        running: &BTreeMap<ProgramId, BlobId>,
        height: u64,
        stage: &Stage,
    ) -> Result<Vec<ProgramId>> {
        let mut followers = Vec::new();
        for program in running.keys() {
            let module = self.loaded.module_at(program, height, &self.blobs, stage)?;
            let follows = matches!(module, Some(Ok(code)) if code.exports(rename::EXPORT));
            if follows {
                followers.push(program.clone());
            }
        }
        if self.loaded.metered_at(height) {
            followers.sort_by_key(|program| !trial::fills_a_role(&self.roles, program));
        }
        Ok(followers)
    }

    async fn tell_renamed(
        &self,
        (from, to): (&str, &str),
        running: &BTreeMap<ProgramId, BlobId>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<trial::Landing> {
        let any_refusal_holds = !self.protocol.schedule.runs(height, Version::Trial);
        let followers = self.followers(running, height, stage)?;
        let fills_a_role = |program: &str| trial::fills_a_role(&self.roles, program);
        let mut sharing = followers
            .iter()
            .filter(|program| !fills_a_role(program))
            .count() as u64;
        let mut shared = self.loaded.limits().map(|limits| limits.fuel);
        let mut receipts = Vec::new();
        for program in followers {
            let env = Env {
                network: self.network.clone(),
                height,
                time,
                me: program.clone(),
                origin: Origin::System,
                sender: Some(Principal::System),
                roles: self.roles.clone(),
                cause: Cause::Direct,
            };
            let call = ProgramCall::Renamed {
                from: from.to_owned(),
                to: to.to_owned(),
            };
            let rests_on_it = fills_a_role(&program);
            let part = shared.map(|left| left / sharing.max(1));
            let mut fuel = match (rests_on_it, part) {
                (false, Some(part)) => Allowance::of(Some(part), Some(&self.meter)),
                _ => self.allowance(),
            };
            let mark = overlay.checkpoint();
            let receipt = self
                .source()
                .run_on(&mut fuel, None, &program, call, env, overlay, stage)
                .await?;
            if !rests_on_it {
                let burned = part.unwrap_or(0).saturating_sub(fuel.unwrap_or(0));
                shared = shared.map(|left| left.saturating_sub(burned));
                sharing = sharing.saturating_sub(1);
            }
            let refusal = refused_with(&receipt);
            receipts.push(receipt);
            let holds = any_refusal_holds || rests_on_it;
            match (refusal, holds) {
                (None, _) => {}
                (Some(refusal), true) => return Ok((receipts, Some(refusal))),
                (Some(refusal), false) => {
                    overlay.restore(mark);
                    log_unfollowed(height, &program, (from, to), &refusal);
                }
            }
        }
        Ok((receipts, None))
    }

    async fn tell_identity<'h>(
        &'h self,
        op: abi::kernel::identity::Ask,
        fuel: &mut Allowance<'h>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let identity = self.role(role::IDENTITY)?;
        let env = Env {
            network: self.network.clone(),
            height,
            time,
            me: identity.clone(),
            origin: Origin::System,
            sender: Some(Principal::System),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        self.source()
            .run_on(
                fuel,
                None,
                identity,
                unit::kernel_ask(
                    abi::kernel::Ask::Identity(op),
                    self.world(height, time).kernel(),
                ),
                env,
                overlay,
                stage,
            )
            .await
    }

    fn swap(
        &mut self,
        entry: &programs::Entry,
        height: u64,
        overlay: &mut Overlay,
        stage: &Stage,
    ) -> Result<Receipt> {
        let compiled = match self.load(entry, height, stage)? {
            Ok(compiled) => compiled,
            Err(refusal) => return Ok(rejected(&entry.program, refusal)),
        };
        self.loaded
            .admit(entry.program.clone(), entry.code, compiled);
        Ok(trial::landed(entry, overlay))
    }

    fn load(
        &self,
        entry: &programs::Entry,
        height: u64,
        stage: &Stage,
    ) -> Result<std::result::Result<Compiled, Refusal>> {
        let layered = Layered {
            stage,
            blobs: &self.blobs,
        };
        let stat = layered.stat(&entry.code)?;
        let code = stat.ok_or(Error::BlobUnavailable(entry.code))?;
        if !self.prepares(height) {
            self.meter.spend(price::compiled(code.len));
        }
        let loaded = self.loaded.load(&layered, &entry.code, height)?;
        Ok(loaded
            .ok_or(Error::BlobUnavailable(entry.code))?
            .map_err(refusal_of))
    }

    pub fn is_run_by(&self, core: &str) -> Result<bool> {
        Ok(self.store.is_run_by(core)?)
    }

    pub fn runs_as(&self, core: &str) -> Result<()> {
        Ok(self.store.runs_as(core)?)
    }

    pub fn reads_stretches(&self, core: &str) -> Result<()> {
        Ok(self.store.reads_stretches(core)?)
    }

    pub fn stretches_read_since(&self) -> Result<Option<u64>> {
        Ok(self.store.stretches_read_since()?)
    }

    pub fn closes_to_cores_before_stretches(&self) -> Result<()> {
        Ok(self.store.closes_to_cores_before_stretches()?)
    }

    pub async fn pack_logs(&mut self) -> Result<()> {
        self.store.pack().await?;
        Ok(())
    }

    fn note_lacked(&self, writes: &Writes, told: &Told) -> Result<()> {
        let mut named = Vec::new();
        let mut unnamed = Vec::new();
        for (key, slot) in writes.programs.get(BLOBS).into_iter().flatten() {
            if stowed::names_no_blob(key) {
                continue;
            }
            let id = abi::decode::<BlobId>(key).map_err(corrupt)?;
            let expected = slot.as_deref().map(stowed::expects).transpose()?;
            match expected.unwrap_or(false) {
                true => named.push(id),
                false => unnamed.push(id),
            }
        }
        Ok(self.blobs.renamed(&named, &unnamed, told)?)
    }

    async fn commit(
        &mut self,
        tip: Tip,
        mut overlay: Overlay,
        mut stage: Stage,
        admissions: Vec<Receipt>,
        submissions: Vec<Receipt>,
        records: Vec<hook::Record>,
    ) -> Result<(Applied, Committing)> {
        let began = Instant::now();
        overlay.set(RECENT, namespace::height(tip.height), abi::encode(&tip.id));
        if tip.height >= self.layout_from {
            let row: Vec<u8> = overlay
                .range(LOCAL, b"", None, false)
                .flat_map(|(id, _)| id.iter().copied())
                .collect();
            if !row.is_empty() {
                overlay.set(SPENT, namespace::height(tip.height), row);
            }
        }
        if let Some(expired) = tip.height.checked_sub(ANCHOR_WINDOW) {
            self.forget(expired, &mut overlay)?;
        }
        for stamp in [namespace::INDEXED_AT, namespace::LACKED_AT] {
            overlay.set(LOCAL, stamp.to_vec(), namespace::height(tip.height));
        }
        unit::discard_unrostered(self.store.storage(), &overlay, &mut stage)?;
        let mut writes = overlay.into_writes();
        let local = std::mem::take(&mut writes.local);
        let committed = Writes {
            programs: writes.programs.clone(),
            local,
        };
        let named = self.blobs_in(&committed, true);
        self.blobs.retention().naming(named);
        let told = stage.told().clone();
        let prepared = Instant::now();
        let promoted = match stage.is_empty() {
            true => blob::Promoted::default(),
            false => self.blobs.promote(stage)?,
        };
        self.note_lacked(&writes, &told)?;
        let wrote = self.store.commit(tip.height, committed).await?;
        let stored = Instant::now();
        self.roles = roles_of(&self.store.view(Vec::new()))?;
        // a commitment outlives neither its program's drop nor an undone
        // admission: the root is over the programs a reopened node opens
        let running: BTreeSet<ProgramId> = programs_in(self.store.storage())?.into_iter().collect();
        let stale: Vec<ProgramId> = self
            .store
            .programs()
            .filter(|program| !running.contains(*program))
            .cloned()
            .collect();
        for program in stale {
            self.store.remove_program(&program).await?;
        }
        let applied = Applied {
            height: tip.height,
            admissions,
            submissions,
            unbegun: Vec::new(),
            waits: Vec::new(),
            ended: BTreeMap::new(),
            records,
            writes: Arc::new(writes),
            changed: wrote.changed.clone(),
            root: self.root()?,
            places: Arc::new(self.loaded.places().clone()),
        };
        let commit = Committing {
            preparing: prepared.duration_since(began),
            promoted,
            wrote,
            closing: stored.elapsed(),
        };
        Ok((applied, commit))
    }

    /// Marks the blobs of a fill that its state does not name, as a block marks what it releases.
    pub async fn mark_unnamed(&self, ids: &BTreeSet<BlobId>, time: u64) -> Result<()> {
        let unnamed = self.source().unnamed(ids, time).await?;
        self.blobs.retention().keep(&unnamed, self.height()?)?;
        self.tidier.wake();
        Ok(())
    }

    /// A block marks what it released, deletes nothing and waits for no deletion (orthory, engineering
    /// 15541, 19977 and 20030): a delete here is paid by every block. The store's own thread deletes,
    /// after it asks the state this block committed which of the marked blobs are still named.
    fn mark_released(&self, applied: &Applied, stopped: Vec<BlobId>) {
        let mut released = stopped;
        released.extend(self.blobs_in(&applied.writes, false));
        let retention = self.blobs.retention();
        if let Err(error) = retention.keep(&released, applied.height) {
            kept_on_disk("retention_unwritten", &error.to_string());
        }
        let claims_at = match self.roles.get(role::BLOBS) {
            None => None,
            Some(program) => match self.loaded.kept_at(program) {
                Some(place) => Some(place.to_owned()),
                None => return kept_on_disk("blobs_unplaced", program),
            },
        };
        let reads = self.store.storage().pinned();
        let stows = self.blobs.stows();
        if let Err(error) = stowed_by(&reads, claims_at.as_deref(), stows, applied) {
            kept_on_disk("stowed_unwritten", &error.to_string());
        }
        let stows = stows.clone();
        let names = move |ids: &[BlobId]| {
            named_in(&reads, claims_at.as_deref(), &stows, ids).map_err(|error| error.to_string())
        };
        retention.committed(applied.height, Arc::new(names));
    }

    /// The code a program ran, or ran just before, that this block replaces, renames or drops. The
    /// row a block writes no longer says which code it named before, so it is read from the state the
    /// block began at.
    fn code_stopped(&self, overlay: &Overlay) -> Result<Vec<BlobId>> {
        let began = self.store.view(Vec::new());
        let ran = overlay.range(PROGRAMS, b"", None, false);
        let ran = ran.map(|(program, _)| (PROGRAMS, program));
        let before = overlay
            .range(NETWORK, namespace::BEFORE, None, false)
            .map(|(row, _)| (NETWORK, row))
            .take_while(|(_, row)| row.starts_with(namespace::BEFORE));
        let mut stopped = Vec::new();
        for (space, row) in ran.chain(before) {
            let named = began.get(space, row)?;
            stopped.extend(named.and_then(|code| abi::decode::<BlobId>(&code).ok()));
        }
        Ok(stopped)
    }

    /// The blobs whose naming rows these writes put (`named`) or take away: the roster's and the blobs
    /// program's index's; and the code they set a program to run.
    fn blobs_in(&self, writes: &Writes, named: bool) -> BTreeSet<BlobId> {
        let mut ids = BTreeSet::new();
        for (key, _) in rows_in(writes, BLOBS, named) {
            if stowed::names_no_blob(key) {
                continue;
            }
            match abi::decode::<BlobId>(key) {
                Ok(id) => {
                    ids.insert(id);
                }
                Err(refusal) => kept_on_disk("roster_key", &refusal.sentence),
            }
        }
        let blobs = self.roles.get(role::BLOBS);
        if let Some(place) = blobs.and_then(|program| self.loaded.places().of(program)) {
            let claims = rows_in(writes, place, named);
            ids.extend(claims.filter_map(|(key, _)| blob::contract::index_blob(key)));
        }
        let running = rows_in(writes, PROGRAMS, named);
        ids.extend(running.filter_map(|(_, code)| abi::decode::<BlobId>(code.as_deref()?).ok()));
        ids
    }

    fn forget(&self, height: u64, overlay: &mut Overlay) -> Result<()> {
        let key = namespace::height(height);
        let (rows, ids) = {
            let view = self.store.view(vec![&*overlay]);
            if height < self.layout_from {
                let anchored = view.scan(SPENT, &Scan::prefix(&key))?;
                let ids: Vec<Vec<u8>> = anchored
                    .iter()
                    .map(|entry| entry.key[key.len()..].to_vec())
                    .collect();
                (anchored.into_iter().map(|entry| entry.key).collect(), ids)
            } else {
                match view.get(SPENT, &key)? {
                    Some(row) => (
                        vec![key.clone()],
                        namespace::ids(&row)?.map(<[u8]>::to_vec).collect(),
                    ),
                    None => (Vec::new(), Vec::new()),
                }
            }
        };
        for id in ids {
            overlay.delete(LOCAL, id);
        }
        for row in rows {
            overlay.delete(SPENT, row);
        }
        overlay.delete(RECENT, key);
        Ok(())
    }
}

struct Rebuilt {
    ids: usize,
    largest: usize,
}

fn rebuild_index(storage: &Storage, height: u64, most_bytes: usize) -> Result<Rebuilt> {
    storage.clear_local()?;
    let mut rebuilt = Rebuilt { ids: 0, largest: 0 };
    let mut batch: Vec<Vec<u8>> = Vec::new();
    for entry in storage.iter(SPENT, b"", None, false)? {
        let (key, row) = entry?;
        for id in namespace::carried(&key, &row)? {
            let past = (batch.len() + 1) * id.len() > most_bytes;
            if past {
                write_ids(storage, &mut batch, &mut rebuilt)?;
            }
            batch.push(id.to_vec());
        }
    }
    write_ids(storage, &mut batch, &mut rebuilt)?;
    let at = namespace::height(height);
    storage.write_local([(namespace::INDEXED_AT.to_vec(), Some(at))])?;
    Ok(rebuilt)
}

fn write_ids(storage: &Storage, batch: &mut Vec<Vec<u8>>, rebuilt: &mut Rebuilt) -> Result<()> {
    rebuilt.ids += batch.len();
    rebuilt.largest = rebuilt.largest.max(batch.len());
    let slots = batch.drain(..).map(|id| (id, Some(Vec::new())));
    Ok(storage.write_local(slots)?)
}

fn rows_in<'w>(
    writes: &'w Writes,
    place: &str,
    put: bool,
) -> impl Iterator<Item = (&'w Vec<u8>, &'w Option<Vec<u8>>)> + use<'w> {
    let rows = writes.programs.get(place).into_iter().flatten();
    rows.filter(move |(_, slot)| slot.is_some() == put)
}

/// Which of the blobs the state behind `reads` names: in the roster, in the index the blobs program
/// keeps at `claims_at`, or as the code a program runs or ran just before.
fn named_in(
    reads: &Reads,
    claims_at: Option<&str>,
    stows: &Stows,
    ids: &[BlobId],
) -> Result<BTreeSet<BlobId>> {
    let view = View::new(reads, Vec::new());
    let mut named: BTreeSet<BlobId> = programs_of(&view)?.into_values().collect();
    named.extend(before_in(&view)?.into_values());
    for id in ids {
        let roster = view.get(BLOBS, &namespace::blob(id))?;
        if let Some(roster) = roster {
            let let_go = match stowed::told(Some(&roster))?.filter(Stowed::unread) {
                Some(stowed) => stows.let_go(id, stowed.since)?,
                None => false,
            };
            if !let_go {
                named.insert(*id);
            }
            continue;
        }
        let Some(place) = claims_at else {
            continue;
        };
        let claims = Scan::prefix(blob::contract::index_prefix(id)).limit(1);
        let claimed = !view.scan(place, &claims)?.is_empty();
        if claimed {
            named.insert(*id);
        }
    }
    Ok(named)
}

/// Tells this node's own rows what the block's rosters say of the blobs no block reads.
fn stowed_by(
    reads: &Reads,
    blobs_at: Option<&str>,
    stows: &Stows,
    applied: &Applied,
) -> Result<()> {
    let view = View::new(reads, Vec::new());
    let stowing = match blobs_at {
        Some(place) => view.get(place, STOWING)?.is_some(),
        None => false,
    };
    if !stowing {
        return Ok(());
    }
    let mut told = Vec::new();
    for (key, roster) in applied.writes.programs.get(BLOBS).into_iter().flatten() {
        if stowed::names_no_blob(key) {
            continue;
        }
        let id = abi::decode::<BlobId>(key).map_err(corrupt)?;
        told.push((id, stowed::told(roster.as_deref())?));
    }
    Ok(stows.wrote(applied.height, &told)?)
}

fn kept_on_disk(reason: &'static str, error: &str) {
    tracing::warn!(
        target: "ducktape::blobs",
        event = "blob_unlink_failed",
        reason,
        error,
        "a blob its block released stays on disk; the block is applied"
    );
}

fn gated(call: &ProgramCall, env: &Env) -> Option<ProgramCall> {
    let completes = matches!(env.cause, Cause::Completion { .. });
    let by_the_system = env.origin == Origin::System;
    match completes || by_the_system {
        true => None,
        false => call.starts().map(abi::Starts::access),
    }
}

fn needs_of(program: &str, bytes: &[u8]) -> std::result::Result<Vec<access::Need>, Refusal> {
    abi::decode(bytes).map_err(|refusal| {
        Refusal::new(
            reason::UNEXPECTED_REPLY,
            format!(
                "{program} answered what its op touches with {}",
                refusal.sentence
            ),
        )
    })
}

fn actor_of(env: &Env) -> Vec<access::Party> {
    let account = match env.sender {
        Some(Principal::Account(number)) => Some(access::Party::Account(number)),
        Some(Principal::System) | None => None,
    };
    let program = match &env.origin {
        Origin::Program(program) => Some(access::Party::Program(program.clone())),
        Origin::External(_) | Origin::System => None,
    };
    account.into_iter().chain(program).collect()
}

/// A founding run's receipt, or the refusal that stops the founding.
fn founded(entry: &programs::Entry, receipt: Receipt) -> Result<Receipt> {
    match &receipt.outcome {
        Outcome::Applied { .. } => Ok(receipt),
        Outcome::Rejected(refusal) => Err(Error::Genesis {
            program: entry.program.clone(),
            refusal: refusal.clone(),
        }),
    }
}

fn put_code(overlay: &mut Overlay, stage: &mut Stage, code: &[u8]) -> BlobId {
    let id = stage
        .put(HashKind::Sha256, CODE_KIND, code)
        .expect("the code kind is one word");
    overlay.set(BLOBS, namespace::blob(&id), Vec::new());
    id
}

struct Carried {
    act: carrier::Act,
    signer: Vec<u8>,
    account: Option<AccountNumber>,
    client: Option<String>,
}

struct Bulked {
    bulk: bulk::Bulk,
    signer: Vec<u8>,
    account: Option<AccountNumber>,
    client: Option<String>,
}

pub(crate) fn rejected(program: &str, refusal: Refusal) -> Receipt {
    Receipt {
        program: program.to_owned(),
        outcome: Outcome::Rejected(refusal),
        events: Vec::new(),
        nested: Vec::new(),
    }
}

fn programs_in(storage: &Reads) -> Result<Vec<ProgramId>> {
    let places = places_of(&View::new(storage, Vec::new()))?;
    let mut programs: Vec<ProgramId> = RESERVED.map(str::to_owned).to_vec();
    for entry in storage.iter(PROGRAMS, b"", None, false)? {
        let (key, _) = entry?;
        let program = program_id(key)?;
        programs.push(places.place(&program).to_owned());
    }
    Ok(programs)
}

/// The programs the last committed block dropped from the roster.
fn dropped_in(storage: &Reads) -> Result<Vec<ProgramId>> {
    let live: BTreeSet<ProgramId> = programs_in(storage)?.into_iter().collect();
    let dropped: Vec<ProgramId> = storage
        .pending_deleted(PROGRAMS)?
        .into_iter()
        .map(program_id)
        .collect::<Result<_>>()?;
    Ok(dropped
        .into_iter()
        .filter(|program| !live.contains(program))
        .collect())
}

fn places_of(view: &View<'_>) -> Result<Places> {
    let rows = view.scan(NETWORK, &Scan::prefix(namespace::PLACES))?;
    let mut places = BTreeMap::new();
    for entry in rows {
        let id = entry.key.get(namespace::PLACES.len()..).unwrap_or_default();
        places.insert(program_id(id.to_vec())?, program_id(entry.value)?);
    }
    Ok(Places::new(places))
}

fn renaming(
    asked: Vec<(ProgramId, ProgramId)>,
    running: &BTreeMap<ProgramId, BlobId>,
    entries: &[programs::Entry],
) -> Vec<(ProgramId, ProgramId)> {
    let listed = |program: &str| entries.iter().any(|entry| entry.program == program);
    let mut froms = BTreeSet::new();
    let mut tos = BTreeSet::new();
    asked
        .into_iter()
        .filter(|(from, to)| {
            let runs = running.contains_key(from) && !running.contains_key(to);
            let moves = listed(to) && !listed(from) && valid_program_id(to);
            runs && moves && froms.insert(from.clone()) && tos.insert(to.clone())
        })
        .collect()
}

fn programs_of(view: &View<'_>) -> Result<BTreeMap<ProgramId, BlobId>> {
    view.scan(PROGRAMS, &Scan::prefix(b""))?
        .into_iter()
        .map(|entry| {
            Ok((
                program_id(entry.key)?,
                abi::decode(&entry.value).map_err(corrupt)?,
            ))
        })
        .collect()
}

fn waits_in(view: &View<'_>) -> Result<BTreeMap<ProgramId, u64>> {
    view.scan(NETWORK, &Scan::prefix(namespace::WAITING))?
        .into_iter()
        .map(|row| {
            let program = program_id(row.key[namespace::WAITING.len()..].to_vec())?;
            Ok((program, abi::decode(&row.value).map_err(corrupt)?))
        })
        .collect()
}

fn keep_waits(
    waited: &BTreeMap<ProgramId, u64>,
    waits: &BTreeSet<ProgramId>,
    height: u64,
    overlay: &mut Overlay,
) {
    for program in waited.keys().filter(|program| !waits.contains(*program)) {
        overlay.delete(NETWORK, namespace::waiting(program));
    }
    for program in waits
        .iter()
        .filter(|program| !waited.contains_key(*program))
    {
        overlay.set(NETWORK, namespace::waiting(program), abi::encode(&height));
    }
}

fn unprepared_in(view: &View<'_>) -> Result<BTreeMap<ProgramId, BlobId>> {
    view.scan(NETWORK, &Scan::prefix(namespace::UNPREPARED))?
        .into_iter()
        .map(|row| {
            let program = program_id(row.key[namespace::UNPREPARED.len()..].to_vec())?;
            Ok((program, abi::decode(&row.value).map_err(corrupt)?))
        })
        .collect()
}

fn keep_unprepared(
    before: &BTreeMap<ProgramId, BlobId>,
    now: &BTreeMap<ProgramId, BlobId>,
    overlay: &mut Overlay,
) {
    for program in before.keys().filter(|program| !now.contains_key(*program)) {
        overlay.delete(NETWORK, namespace::unprepared(program));
    }
    for (program, code) in now {
        if before.get(program) != Some(code) {
            overlay.set(NETWORK, namespace::unprepared(program), abi::encode(code));
        }
    }
}

fn program_id(key: Vec<u8>) -> Result<ProgramId> {
    String::from_utf8(key).map_err(|_| Error::Corrupt("a program key is not a string".into()))
}

fn fresh(
    view: &View<'_>,
    anchor: Tip,
    id: &SubmissionId,
    height: u64,
) -> Result<std::result::Result<(), Refusal>> {
    let recorded = view.get(RECENT, &namespace::height(anchor.height))?;
    let names_a_recent_block = anchor.anchors(height) && recorded == Some(abi::encode(&anchor.id));
    if !names_a_recent_block {
        return Ok(Err(Refusal::new(
            reason::ANCHOR,
            format!(
                "the frame's anchor is not one of the {ANCHOR_WINDOW} blocks before block {height}"
            ),
        )));
    }
    let carried = view.get(LOCAL, id)?.is_some();
    if carried {
        return Ok(Err(Refusal::new(
            reason::DUPLICATE,
            "a block already carried this frame",
        )));
    }
    Ok(Ok(()))
}

fn tidier_of<E: Context + Spawner>(store: &Store<E>, blobs: &Blobs) -> Result<Tidier> {
    let metrics = store.clock();
    let copied = metrics.counter(
        "blob_tidy_copied_bytes",
        "bytes the blob store's tidy rounds wrote into its copy segments",
    );
    let retired = metrics.counter(
        "blob_tidy_retired_segments",
        "segments the blob store's tidy rounds emptied and removed",
    );
    let rounds = metrics.histogram(
        "blob_tidy_round_seconds",
        "how long one blob store tidy round took, on its own thread",
        Buckets::NETWORK,
    );
    let tidier = Tidier::spawn(blobs.clone(), move |tidied, spent| {
        copied.inc_by(tidied.copied);
        retired.inc_by(tidied.retired);
        rounds.observe(spent.as_secs_f64());
    })?;
    Ok(tidier)
}

fn network_of(view: &View<'_>) -> Result<Vec<u8>> {
    view.get(NETWORK, namespace::ID)?
        .ok_or_else(|| Error::Corrupt("the network records no id".into()))
}

fn loaded(
    view: &View<'_>,
    height: u64,
    blobs: &Blobs,
    images: &Path,
    protocol: &protocol::Protocol,
) -> Result<Loaded> {
    let activations = protocol.activations()?;
    let mut loaded = Loaded::new(
        founded_limits(view)?,
        limits::recorded(view)?,
        Rulings {
            counted_depth_from: activations.counted_depth_from,
            metered_from: protocol.schedule.first(Version::Limits),
            follows_from: activations.follows_from,
            calls_follow_from: activations.calls_follow_from,
        },
        images.to_path_buf(),
    );
    sync_code(&mut loaded, view, height.saturating_add(1), blobs)?;
    Ok(loaded)
}

pub(crate) fn sync_code(
    loaded: &mut Loaded,
    view: &View<'_>,
    next: u64,
    blobs: &Blobs,
) -> Result<()> {
    loaded.set_limits(founded_limits(view)?, limits::recorded(view)?);
    let wanted = programs_of(view)?;
    loaded.set_places(places_of(view)?);
    loaded.sync(&wanted, &before_in(view)?, next, blobs)
}

pub(crate) fn runnable(loaded: &Loaded) -> Result<()> {
    match loaded.missing().first() {
        Some((_, code)) => Err(Error::BlobUnavailable(*code)),
        None => Ok(()),
    }
}

fn founded_limits(view: &View<'_>) -> Result<runtime::Limits> {
    match view.get(NETWORK, namespace::LIMITS)? {
        Some(bytes) => abi::decode(&bytes).map_err(corrupt),
        None => Ok(runtime::Limits::default()),
    }
}

fn block_time_ms_of(view: &View<'_>) -> Result<Option<NonZeroU64>> {
    view.get(NETWORK, namespace::BLOCK_TIME_MS)?
        .map(|bytes| abi::decode(&bytes).map_err(corrupt))
        .transpose()
}

pub(crate) fn bound<'r>(roles: &'r Roles, role: &str) -> Result<&'r ProgramId> {
    roles
        .get(role)
        .ok_or_else(|| Error::Unfilled { role: role.into() })
}

/// The roles table as `view` holds it.
pub(crate) fn roles_of(view: &View<'_>) -> Result<Roles> {
    let roles = view
        .get(NETWORK, namespace::ROLES)?
        .ok_or_else(|| Error::Corrupt("the network records no roles".into()))?;
    abi::decode(&roles).map_err(corrupt)
}

fn corrupt(refusal: Refusal) -> Error {
    Error::Corrupt(refusal.sentence)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use sha2::{Digest as _, Sha256};
    use state::{LOCAL, Storage, Writes};

    use abi::BlobId;
    use state::Overlay;

    use super::{Asked, ReadSet, SPENT, Settled, namespace, rebuild_index};

    #[test]
    fn an_asked_account_holds_until_a_program_it_read_is_written_or_its_code_changes() {
        let code = Some(BlobId::Sha256([1; 32]));
        let mut overlay = Overlay::default();
        overlay.set("probe", b"k".to_vec(), b"v".to_vec());
        let mut reads = ReadSet::default();
        reads.point("identity", b"signer");
        let asked = Asked {
            code,
            reply: Ok(Some(5)),
            reads,
            writes_and_undos: overlay.writes_and_undos(),
        };
        overlay.set("probe", b"k2".to_vec(), b"v".to_vec());
        assert!(asked.holds(code, &overlay));
        assert!(!asked.holds(Some(BlobId::Sha256([2; 32])), &overlay));
        let checkpoint = overlay.checkpoint();
        overlay.set("identity", b"other".to_vec(), b"v".to_vec());
        overlay.restore(checkpoint);
        assert!(!asked.holds(code, &overlay));
    }

    #[test]
    fn a_settled_roster_holds_until_its_landing_or_a_block_writes_what_its_reading_read() {
        let mut reads = ReadSet::default();
        reads.point("blobs", b"bundle");
        let settled = || Settled::Until {
            lands: Some(9),
            reads: reads.clone(),
        };
        let writes = |program: &str, key: &[u8]| Writes {
            programs: BTreeMap::from([(
                program.to_owned(),
                BTreeMap::from([(key.to_vec(), None)]),
            )]),
            local: BTreeMap::new(),
        };
        assert!(!settled().after(&writes("probe", b"k")).due(5));
        assert!(settled().after(&writes("probe", b"k")).due(9));
        assert!(settled().after(&writes("blobs", b"bundle")).due(5));
        assert!(Settled::Stale.after(&writes("probe", b"k")).due(5));
    }

    #[test]
    fn a_rebuild_writes_no_batch_past_its_bound_whatever_one_anchor_holds() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let id = |n: u32| -> [u8; 32] { Sha256::digest(n.to_be_bytes()).into() };
        let anchored = 0..1000;
        let carried = 1000..1010;
        let mut spent: BTreeMap<Vec<u8>, Option<Vec<u8>>> = anchored
            .clone()
            .map(|n| (namespace::spent(5, &id(n)), Some(Vec::new())))
            .collect();
        let row = carried.clone().flat_map(id).collect();
        spent.insert(namespace::height(7), Some(row));
        let writes = Writes {
            programs: BTreeMap::from([(SPENT.to_owned(), spent)]),
            local: BTreeMap::new(),
        };
        storage.commit(7, writes).unwrap();

        let block = 100 * size_of::<[u8; 32]>();
        let rebuilt = rebuild_index(&storage, 7, block).unwrap();
        assert_eq!(rebuilt.ids, 1010);
        assert_eq!(rebuilt.largest, 100);
        let indexed: Vec<Vec<u8>> = storage
            .iter(LOCAL, b"", None, false)
            .unwrap()
            .map(|entry| entry.unwrap().0)
            .filter(|key| key != namespace::INDEXED_AT)
            .collect();
        let mut expected: Vec<Vec<u8>> = anchored.chain(carried).map(|n| id(n).to_vec()).collect();
        expected.sort();
        assert_eq!(indexed, expected);
        assert_eq!(
            storage.get(LOCAL, namespace::INDEXED_AT).unwrap(),
            Some(namespace::height(7))
        );
    }
}
