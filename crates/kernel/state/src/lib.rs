mod behind;
mod commitment;
mod copied;
mod damage;
mod keys;
mod overlay;
mod place;
mod receiving;
mod storage;
mod sync;
mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use abi::{ProgramId, ProgramRoot, Root};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_runtime::Spawner;
use commonware_storage::Context;

use behind::Witness;
pub use behind::{Behind, Reached, cut_back};
pub use commitment::{
    Commitment, Family, Files, Index, Location, Log, OpProof, Reopened, RowAt, Rows, Serving,
    Steps, Touched, Tuning, copy_of, digest, holds_packs, partition_prefix,
};
pub use copied::taken_in;
pub use damage::damage;
use keys::Keys;
pub use overlay::{Checkpoint, Entry, Overlay, Slot};
pub use place::{commitments, copies, discard, unreadable};
pub use receiving::Receiving;
pub use state_proof::Op;
pub use storage::{
    Changed, Landed, OpenTo, RESERVED_PREFIX, Reads, Stood, Storage, Totals, reserved,
    valid_program_id,
};
pub use sync::{Proof, Source, SyncRequest, SyncResponse, SyncTarget};
pub use view::View;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("state storage: {0}")]
    Storage(#[from] fluent31::Error),
    #[error("state commitment: {0}")]
    Commitment(#[from] commonware_storage::merkle::Error<Family>),
    #[error("state sync: {0}")]
    Sync(String),
    #[error("the commitment of {0} was lost to a failed apply")]
    Lost(String),
    #[error("a commitment takes no block before a store opens or adopts it")]
    Unindexed,
    #[error("the task opening the commitment of {program} ended without opening it: {source}")]
    Unopened {
        program: ProgramId,
        #[source]
        source: commonware_runtime::Error,
    },
    #[error("the copy of {program}: {source}")]
    Copied {
        program: ProgramId,
        #[source]
        source: Box<Error>,
    },
    #[error("state is corrupt: {0}")]
    Corrupt(String),
    #[error("the disk lost some of what the node wrote: {0}")]
    Cut(#[from] Cut),
    #[error(transparent)]
    Behind(#[from] Behind),
    #[error("a commitment's index does not read: {0}; the next open builds it from the log")]
    Index(String),
    #[error("sync operations at {from}, count {count}, are outside {start}..{end}")]
    SyncRange {
        from: u64,
        count: u64,
        start: u64,
        end: u64,
    },
    #[error("sync stopped at {received}, before its target {end}")]
    IncompleteSync { received: u64, end: u64 },
    #[error("sync root {actual:?} differs from target {expected:?}")]
    RootMismatch { expected: Root, actual: Root },
}

pub type Result<T> = std::result::Result<T, Error>;

/// What a store held once and holds no more, told by its parts naming different ends.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Cut(String);

impl From<commonware_storage::journal::Error> for Error {
    fn from(error: commonware_storage::journal::Error) -> Error {
        Error::Commitment(error.into())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SyncFailure<X: std::error::Error + 'static> {
    #[error("the sync source failed: {0}")]
    Source(#[source] X),
    #[error(transparent)]
    State(#[from] Error),
}

pub const LOCAL: &str = "$local";

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Writes {
    pub programs: BTreeMap<ProgramId, BTreeMap<Vec<u8>, Slot>>,
    pub local: BTreeMap<Vec<u8>, Slot>,
}

impl Writes {
    pub fn is_empty(&self) -> bool {
        self.programs.is_empty() && self.local.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Pending {
    pub height: u64,
    pub programs: BTreeMap<ProgramId, BTreeSet<Vec<u8>>>,
}

impl stored::Stored for Pending {
    const RECORD: &'static str = "the pending row";
}

impl Pending {
    pub fn of(height: u64, writes: &Writes) -> Pending {
        Pending {
            height,
            programs: writes
                .programs
                .iter()
                .map(|(program, keys)| (program.clone(), keys.keys().cloned().collect()))
                .collect(),
        }
    }
}

pub fn commitment_name(store: &str, program: &str) -> String {
    format!(
        "{}-{}",
        abi::hex(store.as_bytes()),
        abi::hex(program.as_bytes())
    )
}

/// What a store that adopts again goes on from: how far each program's keys were adopted, and the
/// files its commitments hold open.
pub struct Adoption<E: Context> {
    adopted: BTreeMap<ProgramId, u64>,
    replaced: BTreeSet<ProgramId>,
    pub files: BTreeMap<ProgramId, Files<E>>,
}

impl<E: Context> Default for Adoption<E> {
    fn default() -> Adoption<E> {
        Adoption {
            adopted: BTreeMap::new(),
            replaced: BTreeSet::new(),
            files: BTreeMap::new(),
        }
    }
}

impl<E: Context> Adoption<E> {
    pub fn replaced(&self) -> &BTreeSet<ProgramId> {
        &self.replaced
    }
}

/// The index of every program's log, as the store held them at one height.
#[derive(Clone)]
pub struct Indexes {
    reads: Reads,
    name: String,
}

impl Indexes {
    pub fn of(&self, program: &str) -> Index {
        Index::of(&self.reads, &commitment_name(&self.name, program))
    }
}

pub struct Store<E>
where
    E: Context + Spawner,
{
    context: E,
    name: String,
    storage: Storage,
    commitments: BTreeMap<ProgramId, Commitment<E>>,
    witness: Witness,
}

impl<E> Store<E>
where
    E: Context + Spawner,
{
    pub async fn open(
        context: E,
        name: &str,
        storage: Storage,
        programs: impl IntoIterator<Item = ProgramId>,
    ) -> Result<Store<E>> {
        let mut store = Store {
            context,
            name: name.to_owned(),
            storage,
            commitments: BTreeMap::new(),
            witness: Witness::default(),
        };
        // only a founding opens a store with no committed height, and
        // nothing under its name is its own: a failed founding's or join's
        let fresh = store.storage.height()?.is_none();
        store.storage.forget_stale_totals()?;
        store.commitments = store
            .open_commitments(programs.into_iter().collect(), fresh)
            .await?;
        store.index_commitments().await?;
        store.reconcile().await?;
        store.whole()?;
        let in_packs = store.commitments.values().any(Commitment::in_packs);
        if in_packs {
            store.opens_only_to(OpenTo::ReadersOfPacks)?;
        }
        Ok(store)
    }

    fn reaches_its_logs(&self, at: u64) -> Result<()> {
        let mut behind = Behind {
            at,
            reached: at,
            programs: Vec::new(),
        };
        for (program, commitment) in &self.commitments {
            if let Some(ahead) = commitment.height()?.filter(|height| *height > at) {
                behind.reached = behind.reached.max(ahead);
                behind.programs.push(Reached {
                    program: program.clone(),
                    height: ahead,
                    root: commitment.root()?,
                });
            }
        }
        match behind.programs.is_empty() {
            true => Ok(()),
            false => Err(behind.into()),
        }
    }

    fn whole(&mut self) -> Result<()> {
        for (program, commitment) in &self.commitments {
            if let Some(reached) = commitment.past()? {
                let size = commitment.size()?;
                return Err(Error::Cut(Cut(format!(
                    "the op log of {program} ends at {size}, before the {reached} it had reached"
                ))));
            }
        }
        self.witness = Witness::read(&self.storage, &self.name)?;
        match self.storage.height()? {
            Some(at) => self.witnessed(at),
            None => Ok(()),
        }
    }

    fn witnessed(&mut self, at: u64) -> Result<()> {
        let commitments = &self.commitments;
        let root = |program: &ProgramId| commitments.get(program).map(Commitment::root).transpose();
        self.witness.holds(&self.storage, at, root)
    }

    async fn open_commitments(
        &self,
        programs: BTreeSet<ProgramId>,
        fresh: bool,
    ) -> Result<BTreeMap<ProgramId, Commitment<E>>> {
        let opening = programs.into_iter().map(|program| {
            let context = self.context(&program);
            let name = commitment_name(&self.name, &program);
            let rows = Rows::of(&self.storage, &name);
            let storage = self.storage.clone();
            let id = program.clone();
            let opened = async move {
                if fresh {
                    storage.recount(&id)?;
                }
                open_commitment(context, &id, &name, rows, fresh).await
            };
            (program, opened)
        });
        each(&self.context, opening).await
    }

    /// Takes each commitment's index on to the end of its log, once no log is known to end past the
    /// store's block. A store that refuses its logs has written nothing of what they hold past it,
    /// so they can still be cut back to that block.
    async fn index_commitments(&mut self) -> Result<()> {
        if let Some(at) = self.storage.height()? {
            self.reaches_its_logs(at)?;
        }
        let opened = std::mem::take(&mut self.commitments);
        let indexing = opened.into_iter().map(|(program, commitment)| {
            let rows = Rows::of(&self.storage, &commitment_name(&self.name, &program));
            let indexed = indexed(program.clone(), commitment, rows);
            (program, indexed)
        });
        self.commitments = each(&self.context, indexing).await?;
        Ok(())
    }

    pub async fn adopt_from(
        context: E,
        name: &str,
        storage: Storage,
        height: u64,
        commitments: BTreeMap<ProgramId, Commitment<E>>,
        adoption: &mut Adoption<E>,
    ) -> Result<Store<E>> {
        let started = Instant::now();
        let mut earlier = std::mem::take(&mut adoption.adopted);
        storage.unmark()?;
        if earlier.is_empty() {
            storage.empty()?;
        }
        let adopting = commitments.into_iter().map(|(program, commitment)| {
            let from = earlier.remove(&program);
            let rows = Rows::of(&storage, &commitment_name(name, &program));
            let adopted = adopted(storage.clone(), program.clone(), commitment, rows, from);
            (program, adopted)
        });
        let adopting: Vec<_> = adopting.collect();
        for program in earlier.keys() {
            storage.clear(program)?;
            Rows::of(&storage, &commitment_name(name, program)).clear()?;
        }
        let adopted = each(&context, adopting).await?;
        let mut adopted_now = adopted.values().map(|(commitment, _)| commitment);
        let open_to = match adopted_now.any(Commitment::in_packs) {
            true => OpenTo::ReadersOfPacks,
            false => OpenTo::Every,
        };
        storage.mark(height, open_to)?;
        let mut replaced: BTreeSet<ProgramId> = earlier.into_keys().collect();
        let mut commitments = BTreeMap::new();
        for (program, (commitment, reopened)) in adopted {
            if reopened != Reopened::Persisted {
                replaced.insert(program.clone());
            }
            commitments.insert(program, commitment);
        }
        tracing::info!(
            target: "ducktape::state",
            event = "state_adopted",
            height,
            programs = commitments.len(),
            rewritten = replaced.len(),
            elapsed_ms = started.elapsed().as_millis(),
            "the node wrote the synced commitments' keys into its store"
        );
        adoption.replaced = replaced;
        let mut store = Store {
            context,
            name: name.to_owned(),
            witness: Witness::read(&storage, name)?,
            storage,
            commitments,
        };
        store.witnessed(height)?;
        Ok(store)
    }

    /// Adds an admitted program's commitment, empty: what another chain, a
    /// failed join or a dropped program left under its id is none of its.
    pub async fn add_program(&mut self, program: &str) -> Result<()> {
        if self.commitments.contains_key(program) {
            return Ok(());
        }
        let name = commitment_name(&self.name, program);
        let rows = Rows::of(&self.storage, &name);
        let context = self.context(program);
        let opened = open_commitment(context, program, &name, rows.clone(), true).await?;
        let commitment = indexed(program.to_owned(), opened, rows).await?;
        self.storage.recount(program)?;
        self.commitments.insert(program.to_owned(), commitment);
        Ok(())
    }

    /// Removes a program's commitment and destroys what it holds on disk,
    /// its storage keys with it: a program that no longer runs carries no
    /// root, and one admitted again under the same id starts empty. A
    /// commitment this store did not open is destroyed by name: a node that
    /// died between a block's commit and this call left it there.
    pub async fn remove_program(&mut self, program: &str) -> Result<()> {
        self.storage.clear(program)?;
        Rows::of(&self.storage, &commitment_name(&self.name, program)).clear()?;
        match self.commitments.remove(program) {
            Some(commitment) => commitment.destroy().await?,
            None => {
                let name = commitment_name(&self.name, program);
                Commitment::destroy_named(&self.context, &name).await?
            }
        }
        Ok(())
    }

    fn context(&self, program: &str) -> E {
        self.context
            .child("program")
            .with_attribute("program", program)
    }

    async fn reconcile(&mut self) -> Result<()> {
        let Some(height) = self.storage.height()? else {
            return Ok(());
        };
        let Some(pending) = self.storage.pending()? else {
            return Ok(());
        };
        for (program, keys) in &pending.programs {
            let Some(commitment) = self.commitments.get_mut(program) else {
                continue;
            };
            let committed = commitment.height()?;
            let behind = committed.is_none_or(|committed| committed < height);
            if behind {
                let writes = self.storage.written(program, keys)?;
                Box::pin(commitment.apply(height, &writes)).await?;
            }
        }
        Ok(())
    }

    pub fn indexes(&self) -> Indexes {
        Indexes {
            reads: self.storage.pinned(),
            name: self.name.clone(),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    pub fn clock(&self) -> &E {
        &self.context
    }

    pub fn programs(&self) -> impl Iterator<Item = &ProgramId> {
        self.commitments.keys()
    }

    pub fn commitment(&self, program: &str) -> Option<&Commitment<E>> {
        self.commitments.get(program)
    }

    pub fn commitments(&self) -> impl Iterator<Item = (&ProgramId, &Commitment<E>)> {
        self.commitments.iter()
    }

    pub fn touched(&self) -> BTreeMap<String, Touched> {
        self.commitments
            .values()
            .map(|commitment| (commitment.partition_prefix(), commitment.touches().taken()))
            .collect()
    }

    pub fn forget_touched(&self) {
        for commitment in self.commitments.values() {
            commitment.touches().forget();
        }
    }

    pub fn into_parts(self) -> (Storage, BTreeMap<ProgramId, Commitment<E>>) {
        (self.storage, self.commitments)
    }

    pub async fn release(&mut self) -> Result<Adoption<E>> {
        let mut adoption = Adoption::default();
        for (program, commitment) in std::mem::take(&mut self.commitments) {
            let end = commitment.size()?;
            adoption.adopted.insert(program.clone(), end);
            let files = commitment.into_files().await?;
            adoption.files.insert(program, files);
        }
        Ok(adoption)
    }

    pub fn root(&self, program: &str) -> Result<Option<Root>> {
        self.commitments
            .get(program)
            .map(Commitment::root)
            .transpose()
    }

    pub fn roots(&self) -> Result<Vec<ProgramRoot>> {
        self.commitments
            .iter()
            .map(|(program, commitment)| {
                Ok(ProgramRoot {
                    program: program.clone(),
                    root: commitment.root()?,
                    size: commitment.size()?,
                })
            })
            .collect()
    }

    pub fn height(&self) -> Result<Option<u64>> {
        self.storage.height()
    }

    pub fn view<'a>(&'a self, layers: Vec<&'a Overlay>) -> View<'a> {
        View::new(&self.storage, layers)
    }

    pub fn pin(&self) -> Result<Pinned> {
        Ok(Pinned {
            reads: self.storage.pinned(),
            roots: self
                .roots()?
                .into_iter()
                .map(|program| (program.program.clone(), program))
                .collect(),
        })
    }

    pub async fn sync(&mut self) -> Result<()> {
        self.storage.flush()?;
        for commitment in self.commitments.values_mut() {
            commitment.sync().await?;
        }
        Ok(())
    }

    pub async fn close(&mut self, dropped: &[ProgramId]) -> Result<()> {
        self.reconcile().await?;
        for program in dropped {
            self.remove_program(program).await?;
        }
        self.sync().await?;
        self.storage.clear_pending()?;
        self.storage.flush()?;
        Ok(())
    }

    pub fn is_run_by(&self, core: &str) -> Result<bool> {
        self.storage.is_run_by(core)
    }

    pub fn runs_as(&self, core: &str) -> Result<()> {
        self.storage.runs_as(core)
    }

    /// Counts from here on that `core`, which caught up with its network, reads blocks in stretches.
    pub fn reads_stretches(&self, core: &str) -> Result<()> {
        self.storage.reads_stretches(core)
    }

    /// The height since which only cores that read finalized blocks in stretches worked here beside the
    /// network.
    pub fn stretches_read_since(&self) -> Result<Option<u64>> {
        self.storage.stretches_read_since()
    }

    /// Closes this store to a core from before stretches, which finds none of the blocks they hold and
    /// so nothing to go on from.
    pub fn closes_to_cores_before_stretches(&self) -> Result<()> {
        self.opens_only_to(OpenTo::ReadersOfStretches)
    }

    fn opens_only_to(&self, readers: OpenTo) -> Result<()> {
        let is_open_to_others = self.storage.open_to()? < readers;
        match self.storage.height()?.filter(|_| is_open_to_others) {
            Some(height) => self.storage.mark(height, readers),
            None => Ok(()),
        }
    }

    pub async fn pack(&mut self) -> Result<bool> {
        if !self.storage.may_pack()? {
            return Ok(false);
        }
        for commitment in self.commitments.values_mut() {
            let still_written = !commitment.packed().await?;
            if still_written {
                return Ok(true);
            }
        }
        if !self.commitments.values().any(Commitment::unpacked) {
            return Ok(false);
        }
        self.opens_only_to(OpenTo::ReadersOfPacks)?;
        let mut commitments = self.commitments.values_mut();
        if let Some(commitment) = commitments.find(|commitment| commitment.unpacked()) {
            commitment.pack(self.context.child("packing"));
        }
        Ok(true)
    }

    pub async fn commit(&mut self, height: u64, writes: Writes) -> Result<Wrote> {
        let unknown = writes
            .programs
            .keys()
            .find(|program| !self.commitments.contains_key(*program));
        if let Some(program) = unknown {
            return Err(Error::Corrupt(format!(
                "a write reached the unknown program {program}"
            )));
        }
        let began = Instant::now();
        let Landed {
            writes: written,
            stood,
            changed,
        } = self.storage.commit(height, writes)?;
        let stored = Instant::now();
        let keys = written.programs.values().map(BTreeMap::len).sum();
        let applies = self
            .commitments
            .iter_mut()
            .filter_map(|(program, commitment)| {
                let keys = written.programs.get(program)?;
                let stood = stood.get(program);
                Some(async move {
                    let steps = commitment.apply_over(height, keys, stood).await?;
                    Ok::<_, Error>((program, steps))
                })
            });
        let applied = futures::future::try_join_all(applies).await?;
        let slowest = applied
            .into_iter()
            .max_by_key(|(_, steps)| steps.total())
            .map(|(program, steps)| (program.clone(), steps));
        self.witnessed(height)?;
        Ok(Wrote {
            storing: stored.duration_since(began),
            commitments: stored.elapsed(),
            keys,
            slowest,
            stood: Arc::new(stood),
            changed: Arc::new(changed),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wrote {
    pub storing: Duration,
    pub commitments: Duration,
    pub keys: usize,
    pub slowest: Option<(ProgramId, Steps)>,
    pub stood: Arc<Stood>,
    pub changed: Arc<Changed>,
}

/// Runs each program's task on a thread of its own and waits for them all.
async fn each<E, T, F>(
    context: &E,
    tasks: impl IntoIterator<Item = (ProgramId, F)>,
) -> Result<BTreeMap<ProgramId, T>>
where
    E: Context + Spawner,
    T: Send + 'static,
    F: Future<Output = Result<T>> + Send + 'static,
{
    let running: Vec<_> = tasks
        .into_iter()
        .map(|(program, task)| {
            let thread = context.child("opening").dedicated();
            let on_the_heap = Box::pin(task);
            (program, thread.spawn(move |_| on_the_heap))
        })
        .collect();
    let mut outcomes = Vec::with_capacity(running.len());
    for (program, task) in running {
        let outcome = match task.await {
            Ok(outcome) => outcome,
            Err(source) => Err(Error::Unopened {
                program: program.clone(),
                source,
            }),
        };
        outcomes.push((program, outcome));
    }
    outcomes
        .into_iter()
        .map(|(program, outcome)| outcome.map(|opened| (program, opened)))
        .collect()
}

async fn adopted<E>(
    storage: Storage,
    program: ProgramId,
    mut commitment: Commitment<E>,
    rows: Rows,
    from: Option<u64>,
) -> Result<(Commitment<E>, Reopened)>
where
    E: Context + Spawner,
{
    let started = Instant::now();
    let keys = Keys::of(&storage, &program)?;
    let reopened = commitment.adopt(rows, keys, from).await?;
    let counted = storage.counted(&program)?;
    tracing::info!(
        target: "ducktape::state",
        event = "state_indexed",
        program = program.as_str(),
        whole = reopened != Reopened::Persisted,
        keys = counted.map(|totals| totals.keys),
        elapsed_ms = started.elapsed().as_millis(),
        "the node wrote a synced program's keys and their index into its store"
    );
    Ok((commitment, reopened))
}

async fn open_commitment<E>(
    context: E,
    program: &str,
    name: &str,
    rows: Rows,
    fresh: bool,
) -> Result<Commitment<E>>
where
    E: Context + Spawner,
{
    let clock = context.child("clock");
    let started = clock.current();
    if fresh {
        Commitment::destroy_named(&context, name).await?;
        rows.clear()?;
    }
    let commitment = Box::pin(Commitment::open(context, name)).await?;
    let elapsed = clock.current().duration_since(started).unwrap_or_default();
    tracing::info!(
        target: "ducktape::state",
        event = "commitment_opened",
        program,
        elapsed_ms = elapsed.as_millis(),
        "the node opened a program's commitment"
    );
    Ok(commitment)
}

async fn indexed<E>(
    program: ProgramId,
    mut commitment: Commitment<E>,
    rows: Rows,
) -> Result<Commitment<E>>
where
    E: Context + Spawner,
{
    let started = Instant::now();
    let reopened = Box::pin(commitment.index(rows)).await?;
    tracing::info!(
        target: "ducktape::state",
        event = "commitment_indexed",
        program = program.as_str(),
        index = reopened.name(),
        elapsed_ms = started.elapsed().as_millis(),
        "the node took a program's index on to the end of its log"
    );
    Ok(commitment)
}

#[derive(Clone)]
pub struct Pinned {
    reads: Reads,
    roots: BTreeMap<ProgramId, ProgramRoot>,
}

impl Pinned {
    pub fn reads(&self) -> &Reads {
        &self.reads
    }

    pub fn view<'a>(&'a self, layers: Vec<&'a Overlay>) -> View<'a> {
        View::new(&self.reads, layers)
    }

    pub fn height(&self) -> Result<Option<u64>> {
        self.reads.height()
    }

    pub fn root(&self, program: &str) -> Option<Root> {
        self.roots.get(program).map(|program| program.root)
    }

    pub fn roots(&self) -> Vec<ProgramRoot> {
        self.roots.values().cloned().collect()
    }
}

pub enum Committed<'a, E>
where
    E: Context + Spawner,
{
    Live(&'a Store<E>),
    Pinned(&'a Pinned),
}

impl<E> Clone for Committed<'_, E>
where
    E: Context + Spawner,
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<E> Copy for Committed<'_, E> where E: Context + Spawner {}

impl<'a, E> Committed<'a, E>
where
    E: Context + Spawner,
{
    pub fn view(self, layers: Vec<&'a Overlay>) -> View<'a> {
        View::new(self.reads(), layers)
    }

    pub fn reads(self) -> &'a Reads {
        match self {
            Committed::Live(store) => store.storage(),
            Committed::Pinned(pinned) => pinned.reads(),
        }
    }

    pub fn root(self, program: &str) -> Result<Option<Root>> {
        match self {
            Committed::Live(store) => store.root(program),
            Committed::Pinned(pinned) => Ok(pinned.root(program)),
        }
    }

    pub fn roots(self) -> Result<Vec<ProgramRoot>> {
        match self {
            Committed::Live(store) => store.roots(),
            Committed::Pinned(pinned) => Ok(pinned.roots()),
        }
    }
}
