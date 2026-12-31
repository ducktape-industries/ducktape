//! A program's authenticated state: its log of operations, the tree whose root the chain agrees
//! on, and the proofs and copies other nodes and clients take of it.
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::num::{NonZeroU16, NonZeroU64, NonZeroUsize};
use std::ops::Range;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use abi::{Entry, Root};
use commonware_codec::Encode as _;
use commonware_cryptography::sha256::Digest;
use commonware_parallel::Sequential;
use commonware_runtime::{
    Handle, ReadOptions, Spawner, Storage as Partitioned, buffer::paged::CacheRef,
};
use commonware_storage::{
    Context,
    journal::contiguous::variable,
    merkle::{self, Family as _, full, storage::Storage as _, verification},
};
use commonware_utils::range::NonEmptyRange;
use disk::Damage;
use futures::{FutureExt as _, Stream, TryStreamExt as _};
use sha2::Digest as _;
use state_proof::tree::Tree;

use crate::keys::Keys;
use crate::sync::{Proof, Source, SyncRequest, SyncResponse, SyncTarget};
use crate::{Cut, Error, Op, Receiving, Result, Slot, SyncFailure, damage};

mod active;
mod engine;
mod joined;
mod log;
mod pack;
mod packs;
mod reader;
mod rows;
mod touched;
pub(crate) mod unfinished;

pub(crate) use engine::Engine;
pub use engine::Files;
pub(crate) use engine::Log as OpLog;
pub(crate) use joined::{Begun, NewFiles, Partitions};
use packs::Stretch;
use reader::Reader;
use rows::Header;
pub use rows::{Index, Rows};
pub use touched::Touched;
pub(crate) use touched::Touches;

pub type Family = merkle::mmr::Family;
pub type Location = merkle::Location<Family>;

pub struct Serving<E: Context> {
    pub target: SyncTarget,
    reader: Reader<E>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpProof {
    pub location: u64,
    pub proof: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowAt {
    Written { value: Vec<u8>, proof: OpProof },
    Absent,
    Before(u64),
    Unheld,
}

#[derive(Clone, Copy)]
enum Wanted<'a> {
    Latest,
    Exactly(&'a [u8]),
    StartingWith(&'a [u8]),
}

enum Scanned {
    Found(u64, Option<Vec<u8>>),
    Exhausted,
    Before(u64),
}

impl<E: Context> Serving<E> {
    pub fn size(&self) -> u64 {
        self.bounds().end
    }

    pub fn bounds(&self) -> Range<u64> {
        self.reader.ops.bounds()
    }

    pub async fn pinned(&self) -> Result<Vec<Digest>> {
        self.pinned_at(self.target.range.start()).await
    }

    async fn pinned_at(&self, location: Location) -> Result<Vec<Digest>> {
        let nodes = Family::nodes_to_pin(location).map(async |position| {
            let node = self.reader.get_node(position).await?;
            node.ok_or(merkle::Error::ElementPruned(position))
        });
        Ok(futures::future::try_join_all(nodes).await?)
    }

    pub async fn ops(&self, from: u64, max: NonZeroU64) -> Result<Vec<Op>> {
        let (start, end) = (*self.target.range.start(), *self.target.range.end());
        let outside = from < start || from > end;
        if outside {
            return Err(Error::SyncRange {
                from,
                count: max.get(),
                start,
                end,
            });
        }
        let until = from.saturating_add(max.get()).min(end);
        self.read(from..until).await
    }

    async fn read(&self, range: Range<u64>) -> Result<Vec<Op>> {
        let positions: Vec<_> = range.collect();
        Ok(self.reader.ops.read_many(&positions).await?)
    }

    pub async fn replay(
        &self,
        range: Range<u64>,
    ) -> Result<impl Stream<Item = Result<Vec<Op>>> + Send> {
        let batches = self
            .reader
            .ops
            .replay(range, ReadOptions::default())
            .await?;
        Ok(batches.map_ok(|batch| batch.items).map_err(Error::from))
    }

    pub async fn prove(&self, size: Location, range: Range<Location>) -> Result<Proof> {
        let bounds = self.bounds();
        let held = bounds.start < *size && *size <= bounds.end;
        if !held {
            return Err(merkle::Error::RangeOutOfBounds(size).into());
        }
        let Op::Commit(_, floor) = self.reader.ops.read(*size - 1).await? else {
            return Err(Error::Sync(format!("no commit ends at size {size}")));
        };
        let inactive = Family::inactive_peaks(size, floor);
        let (tree, hasher) = (&self.reader, Tree::new());
        Ok(verification::historical_range_proof(&hasher, tree, size, range, inactive).await?)
    }

    async fn op(&self, location: u64) -> Result<Op> {
        let ops = self.read(location..location + 1).await?;
        ops.into_iter().next().ok_or_else(|| {
            Error::Corrupt(format!(
                "the op log is empty at {location} inside its bounds"
            ))
        })
    }
}

/// A program's op log as it is served, with the index naming where each key was last written.
pub struct Log<E: Context> {
    serving: Arc<Serving<E>>,
    index: Option<Index>,
}

/// What the index says of a key's newest write below a size.
enum Newest {
    At(u64, Op),
    Nowhere,
    Unsaid,
}

impl<E: Context> Clone for Log<E> {
    fn clone(&self) -> Log<E> {
        Log {
            serving: self.serving.clone(),
            index: self.index.clone(),
        }
    }
}

impl<E: Context> Log<E> {
    pub fn new(serving: Arc<Serving<E>>, index: Option<Index>) -> Log<E> {
        Log { serving, index }
    }

    pub fn size(&self) -> u64 {
        self.serving.size()
    }

    pub async fn op_proof(&self, size: u64, key: &[u8], value: &[u8]) -> Result<Option<OpProof>> {
        match self.row_at(size, key, Some(value), None, None).await? {
            RowAt::Written { proof, .. } => Ok(Some(proof)),
            RowAt::Absent | RowAt::Before(_) | RowAt::Unheld => Ok(None),
        }
    }

    pub async fn row_at(
        &self,
        size: u64,
        key: &[u8],
        value: Option<&[u8]>,
        before: Option<u64>,
        pages: Option<NonZeroU64>,
    ) -> Result<RowAt> {
        let wanted = value.map_or(Wanted::Latest, Wanted::Exactly);
        self.row_where(size, key, wanted, before, pages).await
    }

    pub async fn row_starting(
        &self,
        size: u64,
        key: &[u8],
        prefix: &[u8],
        before: Option<u64>,
        pages: Option<NonZeroU64>,
    ) -> Result<RowAt> {
        let wanted = Wanted::StartingWith(prefix);
        self.row_where(size, key, wanted, before, pages).await
    }

    async fn row_where(
        &self,
        size: u64,
        key: &[u8],
        wanted: Wanted<'_>,
        before: Option<u64>,
        pages: Option<NonZeroU64>,
    ) -> Result<RowAt> {
        let bounds = self.serving.bounds();
        let held = bounds.start < size && size <= bounds.end;
        if !held {
            return Ok(RowAt::Unheld);
        }
        let hashed = digest(key);
        let asked = before.map_or(size, |before| before.min(size));
        let end = match self.newest(size, &hashed).await? {
            Newest::At(location, op) => match touched(&op, &hashed, key, wanted).flatten() {
                Some(value) => {
                    return Ok(RowAt::Written {
                        value,
                        proof: self.proven(size, location).await?,
                    });
                }
                None => asked.min(location),
            },
            Newest::Nowhere if matches!(wanted, Wanted::Latest) => return Ok(RowAt::Absent),
            Newest::Nowhere | Newest::Unsaid => asked,
        };
        let scanned = self
            .scan(bounds.start, end, pages, |op| {
                touched(op, &hashed, key, wanted)
            })
            .await?;
        match scanned {
            Scanned::Found(location, Some(value)) => Ok(RowAt::Written {
                value,
                proof: self.proven(size, location).await?,
            }),
            Scanned::Found(_, None) | Scanned::Exhausted => Ok(RowAt::Absent),
            Scanned::Before(end) => Ok(RowAt::Before(end)),
        }
    }

    async fn newest(&self, size: u64, hashed: &Digest) -> Result<Newest> {
        let Some(index) = &self.index else {
            return Ok(Newest::Unsaid);
        };
        let Some(header) = index.header()? else {
            return Ok(Newest::Unsaid);
        };
        let Some(locations) = index.chain(active::prefix(hashed))? else {
            return Ok(Newest::Unsaid);
        };
        let behind = header.size < size;
        let moved_past = locations.iter().any(|location| *location >= size);
        let says_nothing_of_it = behind || moved_past;
        if says_nothing_of_it {
            return Ok(Newest::Unsaid);
        }
        let start = self.serving.bounds().start;
        let pruned = locations.iter().any(|location| *location < start);
        for location in locations.into_iter().filter(|location| *location >= start) {
            let op = self.serving.op(location).await?;
            let names_it = matches!(&op, Op::Update(name, _) if name == hashed);
            if names_it {
                return Ok(Newest::At(location, op));
            }
        }
        let says_every_key = header.size == size && !pruned;
        Ok(match says_every_key {
            true => Newest::Nowhere,
            false => Newest::Unsaid,
        })
    }

    async fn scan(
        &self,
        from: u64,
        mut end: u64,
        pages: Option<NonZeroU64>,
        touched: impl Fn(&Op) -> Option<Option<Vec<u8>>>,
    ) -> Result<Scanned> {
        let page = Tuning::default().sync_apply_batch.get();
        let mut left = pages.map(NonZeroU64::get);
        while end > from {
            if left == Some(0) {
                return Ok(Scanned::Before(end));
            }
            let start = end.saturating_sub(page).max(from);
            let ops = self.serving.read(start..end).await?;
            let found = (start..end)
                .rev()
                .zip(ops.iter().rev())
                .find_map(|(location, op)| Some((location, touched(op)?)));
            if let Some((location, row)) = found {
                return Ok(Scanned::Found(location, row));
            }
            end = start;
            left = left.map(|left| left - 1);
        }
        Ok(Scanned::Exhausted)
    }

    async fn proven(&self, size: u64, location: u64) -> Result<OpProof> {
        let start = Location::new(location);
        let proof = self
            .serving
            .prove(Location::new(size), start..start + 1)
            .await?;
        Ok(OpProof {
            location,
            proof: proof.encode().to_vec(),
        })
    }
}

impl<E: Context> Source for Serving<E> {
    type Error = Error;

    async fn serve(&self, request: SyncRequest) -> Result<SyncResponse> {
        let (size, start) = (request.size(), request.start());
        let count = request
            .max_ops()
            .get()
            .min(size.saturating_sub(*start).as_u64());
        let end = start.saturating_add(count);
        let proof = self.prove(size, start..end).await?;
        let mut operations = self.read(*start..*end).await?;
        match request {
            SyncRequest::Operations { .. } => Ok(SyncResponse::Operations { proof, operations }),
            SyncRequest::Boundary { .. } => Ok(SyncResponse::Boundary {
                proof,
                op: operations.swap_remove(0),
                pinned_nodes: self.pinned_at(start).await?,
            }),
        }
    }
}

fn touched(op: &Op, hashed: &Digest, key: &[u8], wanted: Wanted<'_>) -> Option<Option<Vec<u8>>> {
    let leaf = match op {
        Op::Update(digest, leaf) if digest == hashed => leaf,
        Op::Delete(digest) if digest == hashed => {
            return matches!(wanted, Wanted::Latest).then_some(None);
        }
        _ => return None,
    };
    let entry: Entry = abi::decode(leaf)
        .ok()
        .filter(|entry: &Entry| entry.key == key)?;
    let asked = match wanted {
        Wanted::Latest => true,
        Wanted::Exactly(value) => value == entry.value,
        Wanted::StartingWith(prefix) => entry.value.starts_with(prefix),
    };
    asked.then_some(Some(entry.value))
}

pub struct Tuning {
    pub items_per_blob: NonZeroU64,
    pub items_per_section: NonZeroU64,
    pub write_buffer: NonZeroUsize,
    pub replay_buffer: NonZeroUsize,
    pub page_size: NonZeroU16,
    pub page_cache_pages: NonZeroUsize,
    pub sync_apply_batch: NonZeroU64,
    pub packs_at_once: NonZeroUsize,
}

impl Default for Tuning {
    fn default() -> Tuning {
        const {
            Tuning {
                items_per_blob: NonZeroU64::new(4096).unwrap(),
                items_per_section: NonZeroU64::new(4096).unwrap(),
                write_buffer: NonZeroUsize::new(1024).unwrap(),
                replay_buffer: NonZeroUsize::new(1 << 20).unwrap(),
                page_size: NonZeroU16::new(128).unwrap(),
                page_cache_pages: NonZeroUsize::new(64).unwrap(),
                sync_apply_batch: NonZeroU64::new(1024).unwrap(),
                packs_at_once: NonZeroUsize::new(32).unwrap(),
            }
        }
    }
}

const COMMITMENT: &str = "commitment-";
const COPY: &str = "copied-";
const PACKS: &str = "packs";

pub fn partition_prefix(name: &str) -> String {
    format!("{COMMITMENT}{name}-")
}

const PARTITIONS: [&str; 9] = [
    "log_data",
    "log_offsets",
    "log_offsets-blobs",
    "log_offsets-metadata",
    "merkle-journal",
    "merkle-journal-blobs",
    "merkle-journal-metadata",
    "merkle-meta",
    PACKS,
];

const COPIED: [&str; 6] = [
    "log_data",
    "log_offsets",
    "log_offsets-blobs",
    "log_offsets-metadata",
    "merkle-meta",
    PACKS,
];

pub(crate) fn copy_prefix(name: &str) -> String {
    format!("{COPY}{name}-")
}

pub fn copy_of(partition: &str) -> Option<String> {
    let held = partition.strip_prefix(COMMITMENT)?;
    let is_taken_in = COPIED.iter().any(|kind| held.ends_with(kind));
    is_taken_in.then(|| format!("{COPY}{held}"))
}

pub fn holds_packs(partition: &str) -> bool {
    partition.starts_with(COMMITMENT) && partition.ends_with(PACKS)
}

pub(crate) async fn remove_copy(context: &impl Partitioned, name: &str) -> Result<()> {
    let prefix = copy_prefix(name);
    for partition in COPIED {
        removed(context, &format!("{prefix}{partition}")).await?;
    }
    Ok(())
}

async fn removed(context: &impl Partitioned, partition: &str) -> Result<()> {
    match context.remove(partition, None).await {
        Ok(()) | Err(commonware_runtime::Error::PartitionMissing(_)) => Ok(()),
        Err(error) => Err(runtime(error)),
    }
}

pub(crate) fn config(name: &str) -> engine::Config {
    config_under(&partition_prefix(name))
}

pub(crate) fn config_under(prefix: &str) -> engine::Config {
    let tuning = Tuning::default();
    let page_cache = CacheRef::new(tuning.page_size, tuning.page_cache_pages);
    engine::Config {
        nodes: full::Config {
            journal_partition: format!("{prefix}merkle-journal"),
            metadata_partition: format!("{prefix}merkle-meta"),
            items_per_blob: tuning.items_per_blob,
            write_buffer: tuning.write_buffer,
            replay_buffer: tuning.replay_buffer,
            strategy: Sequential,
            page_cache: page_cache.clone(),
        },
        log: log::Config {
            packs: format!("{prefix}{PACKS}"),
            journal: variable::Config {
                partition: format!("{prefix}log"),
                items_per_section: tuning.items_per_section,
                write_buffer: tuning.write_buffer,
                replay_buffer: tuning.replay_buffer,
                compression: None,
                codec_config: (),
                page_cache,
            },
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reopened {
    Persisted,
    Built,
    /// The log ends before the size the index was written at, which rests as it was.
    Short,
}

impl Reopened {
    pub fn name(self) -> &'static str {
        match self {
            Reopened::Persisted => "persisted",
            Reopened::Built => "built",
            Reopened::Short => "short",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Steps {
    pub merkleizing: Duration,
    pub applying: Duration,
    pub committing: Duration,
    pub pruning: Duration,
    pub persisting: Duration,
    pub serving: Duration,
}

impl Steps {
    pub fn named(&self) -> [(&'static str, Duration); 6] {
        [
            ("commitment_merkleize", self.merkleizing),
            ("commitment_apply", self.applying),
            ("commitment_commit", self.committing),
            ("commitment_prune", self.pruning),
            ("commitment_persist", self.persisting),
            ("commitment_reader", self.serving),
        ]
    }

    pub fn total(&self) -> Duration {
        self.named().into_iter().map(|(_, spent)| spent).sum()
    }
}

type Written = pack::Result<Vec<Stretch>>;

/// The thread that writes closed stretches of a commitment's log into packs, which ends with this.
struct Writer {
    written: Handle<Written>,
    enough: Arc<AtomicBool>,
}

impl Writer {
    async fn stopped(&mut self) -> std::result::Result<Written, commonware_runtime::Error> {
        self.enough.store(true, Ordering::Release);
        (&mut self.written).await
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.written.abort();
    }
}

/// Where a commitment is with packing the closed stretches of its log.
enum Packing {
    Idle,
    Running(Writer),
    /// A stretch could not be read or written, so the log stays as it is until it opens again.
    Failed,
}

/// A program's commitment in the runtime's storage, named for its store and
/// program. A sync cut short leaves its sign beside what it wrote: `open`
/// refuses that, and the next sync removes it and starts over, as it does
/// with a commitment of another chain. A store that owns the name destroys
/// it, then opens it empty.
pub struct Commitment<E>
where
    E: Context + Spawner,
{
    name: String,
    touches: Touches,
    engine: Option<Engine<E>>,
    serving: Arc<Serving<E>>,
    packing: Packing,
    closes: Mutex<VecDeque<u64>>,
    held: AtomicU64,
    kept_whole: AtomicBool,
}

impl<E> Commitment<E>
where
    E: Context + Spawner,
{
    /// Opens the commitment `name` as it was left, to be served or adopted by a store. It has no
    /// index, and takes no block.
    pub async fn open(context: E, name: &str) -> Result<Commitment<E>> {
        if unfinished::stands(&context, name).await? {
            return Err(Cut("a join stopped before it had all of the op log".into()).into());
        }
        Self::found(context, name).await
    }

    pub(crate) async fn found(context: E, name: &str) -> Result<Commitment<E>> {
        removed(&context, &format!("{}kept", partition_prefix(name))).await?;
        let engine = Engine::open(context, config(name)).await?;
        Self::over(name.to_owned(), engine).await
    }

    /// Opens the commitment `name` with its index in `rows`.
    pub async fn reopen(context: E, name: &str, rows: Rows) -> Result<(Commitment<E>, Reopened)> {
        let mut commitment = Self::open(context, name).await?;
        let reopened = commitment.index(rows).await?;
        Ok((commitment, reopened))
    }

    /// Keeps the index in `rows` from now on: over what they hold, taking in only the log past the
    /// size they were written at, or, when they hold none, built from the log.
    pub(crate) async fn index(&mut self, rows: Rows) -> Result<Reopened> {
        let header = rows.header()?;
        self.followed(rows, header, None).await
    }

    /// Has a store take in this commitment, `keys` in the one batch as `rows` at every step: what
    /// the log holds past `from`, where the rows still stand there, or else all of it.
    pub(crate) async fn adopt(
        &mut self,
        rows: Rows,
        keys: Keys,
        from: Option<u64>,
    ) -> Result<Reopened> {
        let header = rows.header()?.filter(|header| Some(header.size) == from);
        let reached = self.size()?;
        let header = header.filter(|header| header.size <= reached);
        self.followed(rows, header, Some(keys)).await
    }

    async fn followed(
        &mut self,
        rows: Rows,
        header: Option<Header>,
        keys: Option<Keys>,
    ) -> Result<Reopened> {
        let mut engine = self.taken()?;
        let reopened = engine.index(rows, header, keys).await?;
        self.engine = Some(engine);
        Ok(reopened)
    }

    /// The size this commitment's index had reached where its log ends before it.
    pub(crate) fn past(&self) -> Result<Option<u64>> {
        Ok(self.engine()?.past())
    }

    pub(crate) async fn over(name: String, engine: Engine<E>) -> Result<Self> {
        let (engine, serving) = served(engine).await?;
        Ok(Commitment {
            name,
            touches: engine.touches().clone(),
            engine: Some(engine),
            serving,
            packing: Packing::Idle,
            closes: Mutex::new(VecDeque::new()),
            kept_whole: AtomicBool::new(false),
            held: AtomicU64::new(u64::MAX),
        })
    }

    pub fn hold(&self, proven_closes: NonZeroUsize) -> Result<()> {
        let floor = self.floor()?;
        let mut closes = self.closes.lock().unwrap_or_else(PoisonError::into_inner);
        closes.push_back(floor);
        let kept = proven_closes.get().saturating_add(1);
        while closes.len() > kept {
            closes.pop_front();
        }
        let short = closes.len() < kept;
        if short && self.kept_whole.load(Ordering::Acquire) {
            return Ok(());
        }
        self.kept_whole.store(false, Ordering::Release);
        let oldest = closes.iter().copied().min().unwrap_or(floor);
        self.held.store(oldest, Ordering::Release);
        Ok(())
    }

    pub fn keep_until_held(&self) {
        self.kept_whole.store(true, Ordering::Release);
        self.held.store(0, Ordering::Release);
    }

    pub async fn destroy_named(context: &E, name: &str) -> Result<()> {
        let prefix = partition_prefix(name);
        for partition in PARTITIONS {
            removed(context, &format!("{prefix}{partition}")).await?;
        }
        unfinished::ends(context, name).await
    }

    pub(crate) async fn cut_back(context: &E, name: &str, at: u64) -> Result<()> {
        engine::cut_back(context, config(name).log, at).await
    }

    pub async fn destroy(mut self) -> Result<()> {
        if let Packing::Running(writer) = &mut self.packing {
            let _ = writer.stopped().await;
            self.packing = Packing::Idle;
        }
        self.into_files().await?.destroy().await
    }

    /// The commitment's open files, for a sync that goes on in them. The readers this commitment
    /// gave out keep the same files open, and the runtime opens no file twice.
    pub async fn into_files(mut self) -> Result<Files<E>> {
        if let Packing::Running(writer) = &mut self.packing {
            let written = writer.stopped().await;
            Box::pin(self.take_packs(written)).await?;
        }
        match self.engine {
            Some(engine) => Ok(engine.into_files()),
            None => Err(Error::Lost(self.name)),
        }
    }

    /// Syncs the commitment `name` to `target` from `source`, resuming what an earlier sync left
    /// whole.
    pub async fn sync_from<S: Source>(
        context: E,
        name: &str,
        target: SyncTarget,
        source: S,
    ) -> std::result::Result<Commitment<E>, SyncFailure<S::Error>> {
        Self::sync_over(context, name, &mut None, target, source).await
    }

    /// Syncs as [Self::sync_from] does, going on in `files` where they are given, and leaves in
    /// `files` what a source that failed cut short.
    pub async fn sync_over<S: Source>(
        context: E,
        name: &str,
        files: &mut Option<Files<E>>,
        target: SyncTarget,
        source: S,
    ) -> std::result::Result<Commitment<E>, SyncFailure<S::Error>> {
        let first = synced(context.child("sync"), name, files, &target, &source).await;
        let starts_over = match &first {
            Err(SyncFailure::State(error)) => {
                another_chains(error) || damage(error) != Damage::None
            }
            Ok(_) | Err(SyncFailure::Source(_)) => false,
        };
        if !starts_over {
            return first;
        }
        drop(first);
        drop(files.take());
        Self::destroy_named(&context, name).await?;
        synced(context.child("resync"), name, files, &target, &source).await
    }

    pub async fn receive(
        context: E,
        name: &str,
        files: Option<Files<E>>,
        target: SyncTarget,
    ) -> Result<Receiving<E>> {
        Receiving::open(context, name, files, target).await
    }

    fn engine(&self) -> Result<&Engine<E>> {
        self.engine
            .as_ref()
            .ok_or_else(|| Error::Lost(self.name.clone()))
    }

    pub fn root(&self) -> Result<Root> {
        Ok(Root(self.engine()?.root().0))
    }

    pub fn size(&self) -> Result<u64> {
        Ok(self.bounds()?.end)
    }

    pub fn bounds(&self) -> Result<Range<u64>> {
        Ok(self.engine()?.bounds())
    }

    pub fn floor(&self) -> Result<u64> {
        Ok(*self.engine()?.floor())
    }

    pub fn height(&self) -> Result<Option<u64>> {
        let metadata = self.engine()?.metadata();
        metadata.map(engine::height_of).transpose()
    }

    pub fn target(&self) -> Result<SyncTarget> {
        self.engine()?;
        Ok(self.serving.target.clone())
    }

    pub fn serving(&self) -> Arc<Serving<E>> {
        self.serving.clone()
    }

    pub(crate) fn partition_prefix(&self) -> String {
        partition_prefix(&self.name)
    }

    pub(crate) fn touches(&self) -> &Touches {
        &self.touches
    }

    pub fn log(&self) -> Log<E> {
        let index = self.engine.as_ref().and_then(Engine::rows);
        Log::new(self.serving(), index.map(Index::pinned))
    }

    pub async fn apply(&mut self, height: u64, writes: &BTreeMap<Vec<u8>, Slot>) -> Result<Steps> {
        self.apply_over(height, writes, None).await
    }

    pub(crate) async fn apply_over(
        &mut self,
        height: u64,
        writes: &BTreeMap<Vec<u8>, Slot>,
        stood: Option<&BTreeSet<Vec<u8>>>,
    ) -> Result<Steps> {
        let began = Instant::now();
        let stood: Option<BTreeSet<Digest>> =
            stood.map(|stood| stood.iter().map(|key| digest(key)).collect());
        let writes = writes.iter().map(|(key, slot)| {
            let leaf = slot.as_ref().map(|value| {
                abi::encode(&Entry {
                    key: key.clone(),
                    value: value.clone(),
                })
            });
            (digest(key), leaf)
        });
        let writes = writes.collect();
        let engine = self.engine()?;
        let planned = engine.plan(writes, stood.as_ref(), abi::encode(&height));
        let planned = planned.await?;
        let merkleized = Instant::now();
        let engine = self.taken()?.land(planned).await?;
        let applied = Instant::now();
        let mut engine = engine.settled().await?;
        let committed = Instant::now();
        engine.persist()?;
        let persisted = Instant::now();
        let engine = self.pruned(engine).await?;
        let pruned = Instant::now();
        let (engine, serving) = served(engine).await?;
        self.serving = serving;
        self.engine = Some(engine);
        Ok(Steps {
            merkleizing: merkleized.duration_since(began),
            applying: applied.duration_since(merkleized),
            committing: committed.duration_since(applied),
            persisting: persisted.duration_since(committed),
            pruning: pruned.duration_since(persisted),
            serving: pruned.elapsed(),
        })
    }

    pub(crate) fn in_packs(&self) -> bool {
        self.serving.reader.ops.packs().end().is_some()
    }

    pub(crate) fn unpacked(&self) -> bool {
        matches!(self.packing, Packing::Idle) && self.serving.reader.has_closed()
    }

    pub(crate) fn pack(&mut self, context: E) {
        let serving = self.serving.clone();
        let most = Tuning::default().packs_at_once.get();
        let enough = Arc::new(AtomicBool::new(false));
        let told = enough.clone();
        let thread = context.dedicated();
        let written = disk::cpus::computing(|| {
            thread.spawn(move |_| async move { serving.reader.pack(most, &told).await })
        });
        self.packing = Packing::Running(Writer { written, enough });
    }

    pub(crate) async fn packed(&mut self) -> Result<bool> {
        let Packing::Running(writer) = &mut self.packing else {
            return Ok(true);
        };
        let Some(written) = (&mut writer.written).now_or_never() else {
            return Ok(false);
        };
        Box::pin(self.take_packs(written)).await?;
        Ok(true)
    }

    async fn take_packs(
        &mut self,
        written: std::result::Result<Written, commonware_runtime::Error>,
    ) -> Result<()> {
        self.packing = Packing::Idle;
        let packed = match written.map_err(pack::runtime).flatten() {
            Ok(packed) => packed,
            Err(error) => return self.left_unpacked(error).await,
        };
        let packs = packed.len();
        let began = Instant::now();
        let engine = self.taken()?.adopt(packed).await?;
        let (engine, serving) = served(engine).await?;
        tracing::debug!(
            target: "ducktape::state",
            event = "commitment_packed",
            commitment = %self.name,
            packs,
            took_ms = began.elapsed().as_millis() as u64,
            from = engine.bounds().start,
            to = engine.bounds().end,
        );
        self.serving = serving;
        self.engine = Some(engine);
        Ok(())
    }

    async fn left_unpacked(&mut self, error: merkle::Error<Family>) -> Result<()> {
        tracing::error!(
            target: "ducktape::state",
            event = "commitment_pack_failed",
            commitment = %self.name,
            %error,
            "the node could not pack the older part of a program's op log; it keeps the log as it is, and tries again once it starts again"
        );
        self.packing = Packing::Failed;
        let engine = self.taken()?.without_strays().await?;
        self.engine = Some(engine);
        Ok(())
    }

    pub async fn sync(&mut self) -> Result<()> {
        self.engine = Some(self.taken()?.sync().await?);
        Ok(())
    }

    fn taken(&mut self) -> Result<Engine<E>> {
        self.engine
            .take()
            .ok_or_else(|| Error::Lost(self.name.clone()))
    }

    async fn pruned(&self, engine: Engine<E>) -> Result<Engine<E>> {
        let held = self.held.load(Ordering::Acquire);
        let floor = engine.floor().as_u64().min(held);
        let from = engine.bounds().start;
        let drops_nothing = engine.start_after(floor) <= from;
        let keeps_it = drops_nothing || matches!(self.packing, Packing::Running(_));
        if keeps_it {
            return Ok(engine);
        }
        let engine = engine.prune(floor).await?;
        tracing::debug!(
            target: "ducktape::state",
            event = "commitment_pruned",
            commitment = %self.name,
            floor,
            from,
            to = engine.bounds().start,
        );
        Ok(engine)
    }

    /// Every key and its value, all of them in memory.
    pub async fn entries(&self) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
        let mut leaves = HashMap::new();
        let mut read = pin!(self.serving.replay(self.floor()?..self.size()?).await?);
        while let Some(ops) = read.try_next().await? {
            for op in ops {
                match op {
                    Op::Update(name, leaf) => {
                        leaves.insert(name, leaf);
                    }
                    Op::Delete(name) => {
                        leaves.remove(&name);
                    }
                    Op::Commit(..) => {}
                }
            }
        }
        let entries = leaves.into_values().map(|leaf| {
            let entry: Entry =
                abi::decode(&leaf).map_err(|refusal| Error::Corrupt(refusal.sentence))?;
            Ok((entry.key, entry.value))
        });
        entries.collect()
    }
}

async fn served<E: Context>(engine: Engine<E>) -> Result<(Engine<E>, Arc<Serving<E>>)> {
    let (floor, end) = (engine.floor(), Location::new(engine.bounds().end));
    let range = NonEmptyRange::new(floor..end)
        .map_err(|_| Error::Corrupt("a commitment's floor is past its commit".into()))?;
    let target = SyncTarget {
        root: engine.root(),
        range,
    };
    let (engine, reader) = engine.reader().await?;
    Ok((engine, Arc::new(Serving { target, reader })))
}

async fn synced<E, S>(
    context: E,
    name: &str,
    files: &mut Option<Files<E>>,
    target: &SyncTarget,
    source: &S,
) -> std::result::Result<Commitment<E>, SyncFailure<S::Error>>
where
    E: Context + Spawner,
    S: Source,
{
    let mut receiving = Receiving::open(context, name, files.take(), target.clone()).await?;
    let (start, size) = (target.range.start(), target.range.end());
    let pinned = match receiving.kept_nodes().await? {
        Some(pinned) => pinned,
        None if *start == 0 => Vec::new(),
        None => {
            let request = SyncRequest::Boundary { size, start };
            let answer = match source.serve(request).await {
                Ok(answer) => answer,
                Err(error) => {
                    *files = Some(receiving.into_files());
                    return Err(SyncFailure::Source(error));
                }
            };
            match answer {
                SyncResponse::Boundary {
                    proof,
                    op,
                    pinned_nodes,
                } if target.pins(&proof, &op, &pinned_nodes) => {
                    if receiving.size() == *start {
                        receiving = receiving.append(&[op]).await?.sync().await?;
                    }
                    pinned_nodes
                }
                _ => return Err(unproven(start).into()),
            }
        }
    };
    while let Some(max_ops) = NonZeroU64::new(*size - receiving.size()) {
        let start = Location::new(receiving.size());
        let request = SyncRequest::Operations {
            size,
            start,
            max_ops,
        };
        let answer = match source.serve(request).await {
            Ok(answer) => answer,
            Err(error) => {
                *files = Some(receiving.into_files());
                return Err(SyncFailure::Source(error));
            }
        };
        let operations = match answer {
            SyncResponse::Operations { proof, operations }
                if target.proves(start, &proof, &operations) =>
            {
                operations
            }
            _ => return Err(unproven(start).into()),
        };
        receiving = receiving.append(&operations).await?.sync().await?;
    }
    Ok(receiving.finish_or(pinned, files).await?)
}

fn another_chains(error: &Error) -> bool {
    matches!(error, Error::RootMismatch { .. } | Error::Corrupt(_))
}

fn unproven(start: Location) -> Error {
    Error::Sync(format!(
        "the answer at {start} is not proven under the target's root"
    ))
}

fn runtime(error: commonware_runtime::Error) -> Error {
    pack::runtime(error).into()
}

pub fn digest(key: &[u8]) -> Digest {
    Digest(sha2::Sha256::digest(key).into())
}
