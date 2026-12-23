//! A program's authenticated state: its log of operations, the tree whose root the chain agrees
//! on, and the proofs and copies other nodes and clients take of it.
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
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
use commonware_runtime::{ReadOptions, Spawner, Storage as Partitioned, buffer::paged::CacheRef};
use commonware_storage::{
    Context,
    journal::{
        self,
        contiguous::{Contiguous as _, variable},
    },
    merkle::{self, Family as _, full, storage::Storage as _, verification},
};
use commonware_utils::range::NonEmptyRange;
use disk::Damage;
use futures::{Stream, TryStreamExt as _};
use sha2::Digest as _;
use state_proof::tree::Tree;

use crate::sync::{Proof, Source, SyncRequest, SyncResponse, SyncTarget};
use crate::{Error, Op, Receiving, Result, Slot, SyncFailure, damage};

mod active;
mod engine;
mod joined;
mod rows;

pub(crate) use engine::Engine;
pub use engine::Files;
use engine::Reader;
pub(crate) use joined::Joined;
use rows::Header;
pub use rows::{Index, Rows};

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
            let node = self.reader.tree.get_node(position).await?;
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
        let buffer = Tuning::default().replay_buffer;
        let batches = self
            .reader
            .ops
            .replay(range, buffer, ReadOptions::default())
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
        let (tree, hasher) = (&self.reader.tree, Tree::new());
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
            }
        }
    }
}

pub fn partition_prefix(name: &str) -> String {
    format!("commitment-{name}-")
}

const PARTITIONS: [&str; 8] = [
    "log_data",
    "log_offsets",
    "log_offsets-blobs",
    "log_offsets-metadata",
    "merkle-journal",
    "merkle-journal-blobs",
    "merkle-journal-metadata",
    "merkle-meta",
];

async fn removed(context: &impl Partitioned, partition: &str) -> Result<()> {
    match context.remove(partition, None).await {
        Ok(()) | Err(commonware_runtime::Error::PartitionMissing(_)) => Ok(()),
        Err(error) => Err(runtime(error)),
    }
}

pub(crate) fn config(name: &str) -> engine::Config {
    let tuning = Tuning::default();
    let prefix = partition_prefix(name);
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
        log: variable::Config {
            partition: format!("{prefix}log"),
            items_per_section: tuning.items_per_section,
            write_buffer: tuning.write_buffer,
            replay_buffer: tuning.replay_buffer,
            compression: None,
            codec_config: (),
            page_cache,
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

/// A program's commitment in the runtime's storage, named for its store and
/// program. A sync cut short leaves a log that starts past 0 with no merkle
/// over it. The next sync of the same chain resumes it, one
/// of another chain destroys it and starts over, and `open` cannot open it:
/// a store that owns the name destroys it, then opens it empty.
pub struct Commitment<E>
where
    E: Context + Spawner,
{
    name: String,
    engine: Option<Engine<E>>,
    serving: Arc<Serving<E>>,
    closes: Mutex<VecDeque<u64>>,
    held: AtomicU64,
    kept_whole: AtomicBool,
    rows: Option<(Rows, Header)>,
    recorded: u64,
}

impl<E> Commitment<E>
where
    E: Context + Spawner,
{
    /// Opens the commitment `name` as it was left, its index built from the log and held in
    /// memory alone until [Self::attach] writes it into rows.
    pub async fn open(context: E, name: &str) -> Result<Commitment<E>> {
        let engine = Engine::open(context, config(name), None).await?;
        Self::over(name.to_owned(), engine).await
    }

    /// Reopens the commitment `name`: over the index `rows` hold, replaying only the log past
    /// the size they were written at, or, when they hold none, building it from the log and
    /// writing it whole.
    pub async fn reopen(context: E, name: &str, rows: Rows) -> Result<(Commitment<E>, Reopened)> {
        removed(&context, &format!("{}kept", partition_prefix(name))).await?;
        let header = rows.header()?;
        let kept = header.map(|header| (rows.clone(), header));
        let opened = Engine::open(context.child("indexed"), config(name), kept).await;
        let mut engine = match opened {
            Err(Error::Index(why)) => {
                tracing::warn!(
                    target: "ducktape::state",
                    event = "commitment_index_unread",
                    commitment = name,
                    why,
                    "a commitment's index does not read; the node builds it again from the log"
                );
                Engine::open(context.child("unindexed"), config(name), None).await?
            }
            opened => opened?,
        };
        let recorded = header.map_or(0, |header| header.size);
        let short = engine.bounds().end < recorded;
        let (kept, reopened) = match header.filter(|_| engine.indexed()) {
            Some(header) => (Some(header), Reopened::Persisted),
            None if short => (None, Reopened::Short),
            None => (Some(engine.keep(&rows)?), Reopened::Built),
        };
        let mut commitment = Self::over(name.to_owned(), engine).await?;
        commitment.recorded = recorded;
        commitment.rows = kept.map(|header| (rows, header));
        Ok((commitment, reopened))
    }

    pub(crate) fn recorded(&self) -> u64 {
        self.recorded
    }

    /// Writes a commitment whose index lives in memory alone, as a sync leaves it, into `rows`,
    /// whole, and keeps it there from then on.
    pub fn attach(&mut self, rows: Rows) -> Result<()> {
        if self.rows.is_some() {
            return Ok(());
        }
        let engine = self
            .engine
            .as_mut()
            .ok_or_else(|| Error::Lost(self.name.clone()))?;
        let header = engine.keep(&rows)?;
        self.rows = Some((rows, header));
        Ok(())
    }

    pub(crate) async fn over(name: String, engine: Engine<E>) -> Result<Self> {
        let (engine, serving) = served(engine).await?;
        Ok(Commitment {
            name,
            engine: Some(engine),
            serving,
            closes: Mutex::new(VecDeque::new()),
            kept_whole: AtomicBool::new(false),
            held: AtomicU64::new(u64::MAX),
            rows: None,
            recorded: 0,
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
        Ok(())
    }

    pub(crate) async fn cut_back(context: &E, name: &str, at: u64) -> Result<()> {
        engine::cut_back(context, config(name).log, at).await
    }

    pub async fn destroy(self) -> Result<()> {
        self.into_files()?.destroy().await
    }

    /// The commitment's open files, for a sync that goes on in them. The readers this commitment
    /// gave out keep the same files open, and the runtime opens no file twice.
    pub fn into_files(self) -> Result<Files<E>> {
        match self.engine {
            Some(engine) => Ok(engine.into_files()),
            None => Err(Error::Lost(self.name)),
        }
    }

    /// Syncs the commitment `name` to `target` from `source`, resuming what an earlier sync left.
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

    pub fn log(&self) -> Log<E> {
        let index = self.rows.as_ref().map(|(rows, _)| rows.index().pinned());
        Log::new(self.serving(), index)
    }

    pub async fn apply(&mut self, height: u64, writes: &BTreeMap<Vec<u8>, Slot>) -> Result<Steps> {
        let began = Instant::now();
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
        let planned = self.engine()?.plan(writes, abi::encode(&height)).await?;
        let merkleized = Instant::now();
        let engine = self.taken()?.land(planned).await?;
        let applied = Instant::now();
        let mut engine = engine.settled().await?;
        let committed = Instant::now();
        if let Some((rows, last)) = &mut self.rows {
            let header = engine.header();
            rows.write(engine.take(last.size), header, *last)?;
            *last = header;
        }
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
        let section = Tuning::default().items_per_section.get();
        let drops_a_section = floor / section > from / section;
        if !drops_a_section {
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

    pub async fn entries(&self) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
        Ok(self
            .indexed()
            .await?
            .into_iter()
            .filter_map(|(key, slot)| slot.map(|value| (key, value)))
            .collect())
    }

    pub(crate) async fn indexed(&self) -> Result<BTreeMap<Vec<u8>, Slot>> {
        let from = self.floor()?;
        let (keys, _) = self.replay(from).await?;
        Ok(keys
            .into_iter()
            .filter(|(_, slot)| slot.is_some())
            .collect())
    }

    pub(crate) async fn changes(
        &self,
        from: u64,
    ) -> Result<Option<(BTreeMap<Vec<u8>, Slot>, HashSet<Digest>)>> {
        let bounds = self.bounds()?;
        let held = bounds.start <= from && from <= bounds.end;
        if !held {
            return Ok(None);
        }
        self.replay(from).await.map(Some)
    }

    pub(crate) async fn named(
        &self,
        index: &Index,
        end: u64,
        name: &Digest,
    ) -> Result<Option<Vec<u8>>> {
        let of_that_size = index.header()?.is_some_and(|header| header.size == end);
        if !of_that_size {
            return Ok(None);
        }
        let start = self.bounds()?.start;
        let locations = index.chain(active::prefix(name))?;
        for location in locations.unwrap_or_default() {
            let held = start <= location && location < end;
            if !held {
                continue;
            }
            let Op::Update(digest, leaf) = self.serving.op(location).await? else {
                continue;
            };
            if digest == *name {
                let entry: Entry =
                    abi::decode(&leaf).map_err(|refusal| Error::Corrupt(refusal.sentence))?;
                return Ok(Some(entry.key));
            }
        }
        Ok(None)
    }

    async fn replay(&self, from: u64) -> Result<(BTreeMap<Vec<u8>, Slot>, HashSet<Digest>)> {
        let end = self.size()?;
        let mut names: HashMap<Digest, Vec<u8>> = HashMap::new();
        let mut unnamed = HashSet::new();
        let mut keys = BTreeMap::new();
        let mut read = pin!(self.serving.replay(from..end).await?);
        while let Some(ops) = read.try_next().await? {
            for op in ops {
                match op {
                    Op::Update(name, leaf) => {
                        let entry: Entry = abi::decode(&leaf)
                            .map_err(|refusal| Error::Corrupt(refusal.sentence))?;
                        names.insert(name, entry.key.clone());
                        keys.insert(entry.key, Some(entry.value));
                    }
                    Op::Delete(name) => match names.get(&name) {
                        Some(key) => {
                            keys.insert(key.clone(), None);
                        }
                        None => {
                            unnamed.insert(name);
                        }
                    },
                    Op::Commit(..) => {}
                }
            }
        }
        Ok((keys, unnamed))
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
    journal::Error::from(error).into()
}

pub fn digest(key: &[u8]) -> Digest {
    Digest(sha2::Sha256::digest(key).into())
}
