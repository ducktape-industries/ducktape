mod behind;
mod commitment;
mod damage;
mod overlay;
mod place;
mod receiving;
mod storage;
mod sync;
mod view;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::{Duration, Instant};

use abi::{ProgramId, ProgramRoot, Root};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_runtime::{Clock, Spawner};
use commonware_storage::Context;

use behind::Witness;
pub use behind::{Behind, Reached, cut_back};
pub use commitment::{
    Commitment, Family, Files, Index, Location, Log, OpProof, Reopened, RowAt, Rows, Serving,
    Steps, Tuning, digest, partition_prefix,
};
pub use damage::damage;
pub use overlay::{Checkpoint, Entry, Overlay, Slot};
pub use place::{commitments, discard, unreadable};
pub use receiving::Receiving;
pub use state_proof::Op;
pub use storage::{RESERVED_PREFIX, Reads, Storage, Totals, reserved, valid_program_id};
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
    #[error("the task opening the commitment of {program} ended without opening it: {source}")]
    Unopened {
        program: ProgramId,
        #[source]
        source: commonware_runtime::Error,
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
    adopted: BTreeMap<ProgramId, Adopted>,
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

struct Adopted {
    end: u64,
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

async fn deleted_by_digest<E>(
    storage: &Storage,
    program: &str,
    earlier: &Index,
    end: u64,
    commitment: &Commitment<E>,
    unnamed: HashSet<commonware_cryptography::sha256::Digest>,
    keys: &mut BTreeMap<Vec<u8>, Slot>,
) -> Result<()>
where
    E: Context + Spawner,
{
    let mut unheld = HashSet::new();
    for name in unnamed {
        match commitment.named(earlier, end, &name).await? {
            Some(key) => {
                keys.entry(key).or_insert(None);
            }
            None => {
                unheld.insert(name);
            }
        }
    }
    if unheld.is_empty() {
        return Ok(());
    }
    for entry in storage.iter(program, b"", None, false)? {
        if unheld.is_empty() {
            break;
        }
        let (key, _) = entry?;
        let deleted = unheld.remove(&digest(&key));
        if deleted {
            keys.entry(key).or_insert(None);
        }
    }
    Ok(())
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
        store.storage.stamp_totals()?;
        Box::pin(store.reconcile()).await?;
        store.whole()?;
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
        if let Some(at) = self.storage.height()? {
            self.reaches_its_logs(at)?;
        }
        for (program, commitment) in &mut self.commitments {
            let (size, recorded) = (commitment.size()?, commitment.recorded());
            if size < recorded {
                return Err(Error::Cut(Cut(format!(
                    "the op log of {program} ends at {size}, before the {recorded} it had reached"
                ))));
            }
            let name = commitment_name(&self.name, program);
            commitment.attach(Rows::of(&self.storage, &name))?;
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
        let opening: Vec<_> = programs
            .into_iter()
            .map(|program| {
                let context = self.context(&program);
                let name = commitment_name(&self.name, &program);
                let rows = Rows::of(&self.storage, &name);
                let id = program.clone();
                let storage = self.storage.clone();
                let thread = self.context.child("opening").dedicated();
                let task = thread.spawn(move |clock| async move {
                    storage.count(&id)?;
                    open_commitment(&clock, context, &id, &name, rows, fresh).await
                });
                (program, task)
            })
            .collect();
        let mut outcomes = Vec::with_capacity(opening.len());
        for (program, task) in opening {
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
            .map(|(program, outcome)| outcome.map(|commitment| (program, commitment)))
            .collect()
    }

    pub async fn adopt(
        context: E,
        name: &str,
        storage: Storage,
        height: u64,
        commitments: BTreeMap<ProgramId, Commitment<E>>,
    ) -> Result<Store<E>> {
        let mut adoption = Adoption::default();
        Store::adopt_from(context, name, storage, height, commitments, &mut adoption).await
    }

    pub async fn adopt_from(
        context: E,
        name: &str,
        storage: Storage,
        height: u64,
        commitments: BTreeMap<ProgramId, Commitment<E>>,
        adoption: &mut Adoption<E>,
    ) -> Result<Store<E>> {
        let first = adoption.adopted.is_empty();
        let mut earlier = std::mem::take(&mut adoption.adopted);
        let started = Instant::now();
        let reads = commitments.iter().map(|(program, commitment)| {
            let end = earlier.remove(program).map(|adopted| adopted.end);
            let storage = &storage;
            let index = Index::of(storage, &commitment_name(name, program));
            async move {
                let changed = match end {
                    Some(end) => commitment
                        .changes(end)
                        .await?
                        .map(|(keys, unnamed)| (keys, unnamed, end)),
                    None => None,
                };
                let (keys, whole) = match changed {
                    Some((mut keys, unnamed, end)) => {
                        deleted_by_digest(
                            storage, program, &index, end, commitment, unnamed, &mut keys,
                        )
                        .await?;
                        (keys, false)
                    }
                    None => (commitment.indexed().await?, true),
                };
                if whole {
                    tracing::info!(
                        target: "ducktape::state",
                        event = "state_indexed",
                        program = program.as_str(),
                        keys = keys.len(),
                        "the node read every key of a synced program's commitment"
                    );
                }
                Ok::<_, Error>((program, keys, whole, commitment.size()?))
            }
        });
        let reads = futures::future::try_join_all(reads).await?;
        let read_ms = started.elapsed().as_millis();
        let mut writes = Writes::default();
        let mut replaced = BTreeSet::new();
        for (program, keys, whole, end) in reads {
            if whole {
                replaced.insert(program.clone());
            }
            writes.programs.insert(program.clone(), keys);
            adoption.adopted.insert(program.clone(), Adopted { end });
        }
        replaced.extend(earlier.into_keys());
        let keys: usize = writes.programs.values().map(BTreeMap::len).sum();
        for program in commitments.keys() {
            Rows::of(&storage, &commitment_name(name, program)).forget()?;
        }
        let installing = Instant::now();
        if first {
            storage.install(height, &writes)?;
        } else {
            storage.advance(height, &writes, &replaced)?;
        }
        tracing::info!(
            target: "ducktape::state",
            event = "state_adopted",
            height,
            programs = commitments.len(),
            keys,
            read_ms,
            install_ms = installing.elapsed().as_millis(),
            "the node wrote the synced commitments' keys into its store"
        );
        adoption.replaced = replaced;
        let mut commitments = commitments;
        for (program, commitment) in commitments.iter_mut() {
            storage.count(program)?;
            commitment.attach(Rows::of(&storage, &commitment_name(name, program)))?;
        }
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
        let commitment = open_commitment(
            &self.context,
            self.context(program),
            program,
            &name,
            rows,
            true,
        )
        .await?;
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
                commitment.apply(height, &writes).await?;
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

    pub fn into_parts(self) -> (Storage, BTreeMap<ProgramId, Commitment<E>>) {
        (self.storage, self.commitments)
    }

    pub fn release(&mut self) -> Result<Adoption<E>> {
        let mut adoption = Adoption::default();
        for (program, commitment) in std::mem::take(&mut self.commitments) {
            let end = commitment.size()?;
            adoption.adopted.insert(program.clone(), Adopted { end });
            adoption.files.insert(program, commitment.into_files()?);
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
        let keys = writes.programs.values().map(BTreeMap::len).sum();
        let began = Instant::now();
        self.storage.commit(height, &writes)?;
        let stored = Instant::now();
        let applies = self
            .commitments
            .iter_mut()
            .filter_map(|(program, commitment)| {
                let keys = writes.programs.get(program)?;
                Some(async move {
                    let steps = commitment.apply(height, keys).await?;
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
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wrote {
    pub storing: Duration,
    pub commitments: Duration,
    pub keys: usize,
    pub slowest: Option<(ProgramId, Steps)>,
}

async fn open_commitment<E>(
    clock: &impl Clock,
    context: E,
    program: &str,
    name: &str,
    rows: Rows,
    fresh: bool,
) -> Result<Commitment<E>>
where
    E: Context + Spawner,
{
    let started = clock.current();
    if fresh {
        Commitment::destroy_named(&context, name).await?;
        rows.clear()?;
    }
    let (commitment, reopened) = Box::pin(Commitment::reopen(context, name, rows)).await?;
    let elapsed = clock.current().duration_since(started).unwrap_or_default();
    tracing::info!(
        target: "ducktape::state",
        event = "commitment_opened",
        program,
        index = reopened.name(),
        elapsed_ms = elapsed.as_millis(),
        "the node opened a program's commitment"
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
