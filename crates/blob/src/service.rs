// How a node gathers every bundle the blobs program records, serves blobs to members over
// halo and receipts what it holds. noded starts it, tells it each applied block and asks it
// for a blob it lacks, from the members and then from a source it names.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use abi::{BlobId, Refusal, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Halo, Inbound, Links, Medium, Paced, Seated, Streams};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::sync::{Notify, Semaphore, watch};
use tokio::task::{AbortHandle, JoinSet};

use crate::contract::storage::{COPIES, Page, STANDINGS, STORAGES, STOWING};
use crate::contract::{Bundle, Entry, Op, bundle_of};
use crate::{Blobs, Error, LeftStaged, Named, PIECE_BYTES, SEGMENT_BYTES, names, size_of};

mod bundles;
mod fetching;
mod filling;
mod order;
mod stored;
mod stowing;
mod transfers;
mod wants;
pub use fetching::Fetching;
use fetching::held;
use filling::{Filled, Filling, misnamed};
use order::asked_in_turn;
pub use stored::{Kinded, Places, Walked};
use stowing::Stowing;
use transfers::{Outcome, TransferFailure, TransferLog};
pub use transfers::{TransferCounts, Transfers};
use wants::{Missed, Wake, Wants};

const BACKLOG: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero");
const SERVING: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero");
const GATHERERS: NonZeroUsize = NonZeroUsize::new(4).expect("nonzero");

pub fn most_gathered(entries: &[Entry]) -> u64 {
    let pieces = entries.iter().map(|entry| entry.len.min(PIECE_BYTES));
    pieces.max().unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub backlog: NonZeroUsize,
    pub serving: NonZeroUsize,
    pub gatherers: NonZeroUsize,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            backlog: BACKLOG,
            serving: SERVING,
            gatherers: GATHERERS,
        }
    }
}

/// What a validator's node says to the blobs program by its own key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Says {
    Receipt(u64),
    Stow(Page),
}

impl From<Says> for Op {
    fn from(says: Says) -> Op {
        match says {
            Says::Receipt(bundle) => Op::Receipt { bundle },
            Says::Stow(page) => Op::Stow { page },
        }
    }
}

/// What this node owes to say, and the frame it sent that says it, if one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub says: Says,
    pub posted: Option<Vec<u8>>,
}

#[derive(Debug, BorshSerialize, BorshDeserialize)]
struct Ask {
    id: BlobId,
    offset: u64,
}

#[derive(Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
enum Answer {
    Have { len: u64 },
    Lacks,
}

const ANSWER_BYTES: usize = std::mem::size_of::<u8>() + std::mem::size_of::<u64>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Local {
    Matches,
    Mismatched,
    Absent,
}

struct Open {
    bundle: Bundle,
    posted: Option<Vec<u8>>,
    /// The blobs of the bundle this node does not hold yet.
    missing: BTreeSet<BlobId>,
}

struct SentBy {
    key: PublicKey,
    carried_until: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanting {
    /// No open bundle wants the blob.
    Unwanted,
    /// The adopter took the want and ends it.
    Adopting,
    /// A gatherer's round holds the want and ends it.
    Pulling,
}

#[derive(Default)]
struct State {
    open: BTreeMap<u64, Open>,
    /// The open bundles each blob this node lacks holds open.
    awaiting: HashMap<BlobId, BTreeSet<u64>>,
    naming: HashMap<BlobId, BTreeSet<u64>>,
    /// Awaited blobs that landed since the last look, each told to `arrivals`.
    arrived: BTreeSet<BlobId>,
    arrivals: Arc<Notify>,
    wanted: Wants,
    senders: HashMap<BlobId, SentBy>,
    touched: BTreeSet<u64>,
    looked: Option<u64>,
}

struct Owner {
    generation: u64,
    class: Class,
    ended: watch::Sender<()>,
}

#[derive(Default)]
struct Pulls {
    owners: HashMap<BlobId, Owner>,
    live: HashSet<u64>,
    generations: u64,
}

struct Owning<M: Medium> {
    inner: Arc<Inner<M>>,
    id: BlobId,
    generation: u64,
    superseded: watch::Receiver<()>,
}

impl<M: Medium> Drop for Owning<M> {
    fn drop(&mut self) {
        let mut pulls = self.inner.pulls();
        pulls.live.remove(&self.generation);
        let mine = pulls
            .owners
            .get(&self.id)
            .is_some_and(|owner| owner.generation == self.generation);
        if mine {
            pulls.owners.remove(&self.id);
        }
    }
}

enum Turn<M: Medium> {
    Mine(Owning<M>),
    Joined(watch::Receiver<()>),
}

enum Pulled {
    Landed,
    Superseded,
}

/// Where one pull from a member stands after a transfer.
enum Step {
    /// The blob landed.
    Landed,
    /// Another pull took the blob over.
    Superseded,
    /// The transfer failed after the partial grew: the next ask resumes from it.
    Grew,
    /// The transfer failed and the pull removed the partial: the next ask starts from offset 0.
    Cleared(&'static str),
}

impl From<Pulled> for Step {
    fn from(pulled: Pulled) -> Step {
        match pulled {
            Pulled::Landed => Step::Landed,
            Pulled::Superseded => Step::Superseded,
        }
    }
}

/// Why a member did not give a blob in one pull.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Miss {
    /// The member answered, and what it answered does not land the blob here.
    Refused(&'static str),
    /// The member gave no answer: its stream did not open, or broke before the blob was whole.
    Unasked(&'static str),
    /// The member serves no blobs: nothing there binds their lane.
    Unbound,
    /// This node could not read or write its own files.
    Unstored(&'static str),
}

impl Miss {
    fn reason(self) -> &'static str {
        match self {
            Miss::Refused(reason) => reason,
            Miss::Unasked(reason) => reason,
            Miss::Unbound => "unbound",
            Miss::Unstored(reason) => reason,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Kept {
    Landed,
    Elsewhere,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Fetched {
    Landed,
    Unheld,
}

pub trait Source {
    fn blob(
        &self,
        id: BlobId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, &'static str>> + Send;

    fn moves(&self) -> watch::Receiver<u64>;
}

pub enum Nowhere {}

impl Source for Nowhere {
    async fn blob(&self, _: BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        match *self {}
    }

    fn moves(&self) -> watch::Receiver<u64> {
        match *self {}
    }
}

enum Sourced {
    /// The source's bytes landed.
    Given,
    /// Another pull landed the blob meanwhile.
    Elsewhere,
    /// The source answered that it lacks the blob.
    Lacks,
}

struct Inner<M: Medium> {
    halo: Arc<Halo<M>>,
    lane: Streams<M>,
    store: Blobs,
    places: OnceLock<Arc<dyn Places>>,
    stowing: Stowing,
    state: Mutex<State>,
    work: Notify,
    pulls: Mutex<Pulls>,
    uploads: AtomicU64,
    staged_uploads: Mutex<Uploads>,
    adopting: Adopting,
    parted_puts: Mutex<HashMap<[u8; 32], PartedPut>>,
    applied: watch::Sender<u64>,
    landed: watch::Sender<u64>,
    transfers: TransferLog,
    #[cfg(test)]
    unstaged: Unstaged,
}

#[cfg(test)]
struct Unstaged {
    gate: Mutex<()>,
    at: watch::Sender<u64>,
}

/// The bytes a put brings for one blob, in a file of their own. They stay until no block can land
/// the put, whatever the store holds: it may let go of the same blob before the put lands. They
/// outlive the process too: the put was taken, and no one sends them again.
struct Upload {
    last_landing: u64,
    file: Arc<Temp>,
}

type Uploads = HashMap<BlobId, BTreeMap<u64, Upload>>;

pub struct Service<M: Medium = Arc<Links>> {
    inner: Arc<Inner<M>>,
    tasks: Vec<AbortHandle>,
}

impl<M: Medium> Drop for Service<M> {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

impl<M: Medium> Service<M> {
    pub fn start(
        halo: Arc<Halo<M>>,
        store: Blobs,
        bundles: impl IntoIterator<Item = (u64, Bundle)>,
        config: Config,
    ) -> crate::Result<Service<M>> {
        let left_staged = store.left_staged()?;
        let uploads_before = left_staged.iter().map(|left| left.upload + 1).max();
        let generations = leftovers(&store, &store.partials()?)?;
        let lane = halo
            .plane()
            .streams(crate::contract::LANE, config.backlog.get())
            .map_err(|taken| std::io::Error::new(std::io::ErrorKind::AddrInUse, taken))?;
        let inner = Arc::new(Inner {
            halo,
            lane,
            store,
            places: OnceLock::new(),
            stowing: Stowing::default(),
            state: Mutex::default(),
            work: Notify::new(),
            pulls: Mutex::new(Pulls {
                generations,
                ..Pulls::default()
            }),
            uploads: AtomicU64::new(uploads_before.unwrap_or(0)),
            staged_uploads: Mutex::default(),
            adopting: Adopting::default(),
            parted_puts: Mutex::default(),
            applied: watch::Sender::new(0),
            landed: watch::Sender::new(0),
            transfers: TransferLog::default(),
            #[cfg(test)]
            unstaged: Unstaged {
                gate: Mutex::default(),
                at: watch::Sender::new(0),
            },
        });
        inner.record_all(bundles);
        let listed = inner.store.unsettled().listed();
        inner.state().looked = listed.looked;
        inner.state().touched.extend(listed.numbers);
        let tally = inner.state().tally();
        tracing::info!(target: "ducktape::blob", event = "blob_bundles_open", open = tally.open, lacking = tally.lacking, unheld_lacking = tally.unheld, blobs_lacking = tally.blobs, "the bundles this node still gathers or receipts as it starts");
        if !left_staged.is_empty() {
            let inner = inner.clone();
            disk::cpus::spawn_computing(move || inner.stage_again(left_staged));
        }
        let heard = heard(&inner);
        let mut tasks = vec![
            tokio::spawn(serving(inner.clone(), config.serving)).abort_handle(),
            tokio::spawn(waking(inner.clone(), heard)).abort_handle(),
            tokio::spawn(unstaging(inner.clone(), inner.applied.subscribe())).abort_handle(),
            tokio::spawn(stowing::weighing(inner.clone())).abort_handle(),
        ];
        for _ in 0..config.gatherers.get() {
            tasks.push(tokio::spawn(gathering(inner.clone())).abort_handle());
        }
        Ok(Service { inner, tasks })
    }

    /// Tells the service where to read what the network's state says of the bodies no block reads.
    pub fn place(&self, places: Arc<dyn Places>) {
        let first = self.inner.places.set(places).is_ok();
        if first {
            self.inner.wake(&Wake::Storages);
            self.inner.stowing.anew();
        }
    }

    /// The framed body of a blob no block reads: from a storage and kept nowhere here, or from a
    /// member where this node is to have it and has not. None for one that members keep.
    pub async fn stored(&self, id: BlobId) -> Result<Option<Vec<u8>>, Refusal> {
        self.inner.from_elsewhere(id, Class::Client).await
    }

    pub fn transfers(&self) -> Transfers {
        self.inner.transfers.read()
    }

    pub fn applied(
        &self,
        height: u64,
        writes: &BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    ) -> crate::Result<Vec<Due>> {
        let mut bundles = Vec::new();
        for (key, value) in writes {
            let Some(n) = bundle_of(key) else {
                continue;
            };
            let Some(bytes) = value.as_deref() else {
                self.inner.state().forget(n);
                continue;
            };
            let Ok(bundle) = abi::decode::<Bundle>(bytes) else {
                continue;
            };
            bundles.push((n, bundle));
        }
        self.inner.record_all(bundles);
        let wrote = |row: &[u8]| writes.keys().any(|key| key.starts_with(row));
        let rule_changed = wrote(STORAGES) || wrote(COPIES);
        let page_stowed = wrote(STOWING);
        let found_otherwise = self.inner.heard_pages(writes);
        if rule_changed {
            self.inner.store.stows().review()?;
        }
        if page_stowed {
            self.inner.stowing.moved();
        }
        let storages_changed = rule_changed || wrote(STANDINGS);
        if storages_changed {
            self.inner.wake(&Wake::Storages);
        }
        let stirred = self.inner.store.stows().stirred();
        if storages_changed || page_stowed || found_otherwise || stirred {
            self.inner.stowing.anew();
        }
        self.settled(height)
    }

    pub fn readopted(&self, height: u64, bundles: Vec<(u64, Bundle)>) -> crate::Result<Vec<Due>> {
        let recorded: BTreeSet<u64> = bundles.iter().map(|(n, _)| *n).collect();
        self.inner.state().keep_only(&recorded);
        self.inner.record_all(bundles);
        self.settled(height)
    }

    pub fn unlooked(&self) -> u64 {
        self.inner.state().looked.map_or(0, |looked| looked + 1)
    }

    pub fn look(&self, n: u64, bundle: Option<Bundle>) {
        self.inner.record_all(bundle.map(|bundle| (n, bundle)));
        self.inner.state().looked = Some(n);
    }

    pub fn open(&self) -> Vec<u64> {
        self.inner.state().open.keys().copied().collect()
    }

    fn settled(&self, height: u64) -> crate::Result<Vec<Due>> {
        self.inner.unsent(height);
        self.inner.applied.send_replace(height);
        let due = self.inner.due();
        let touched = self.inner.state().touched();
        let looked = self.inner.state().looked;
        self.inner.store.unsettled().settle(&touched, looked)?;
        Ok(due)
    }

    pub fn sent(
        &self,
        ids: impl IntoIterator<Item = BlobId>,
        from: &PublicKey,
        carried_until: u64,
    ) {
        let ids: Vec<BlobId> = ids.into_iter().collect();
        let mut state = self.inner.state();
        for id in &ids {
            let sender = SentBy {
                key: from.clone(),
                carried_until,
            };
            state.senders.insert(*id, sender);
        }
        let due = state.wanted.named(&ids);
        drop(state);
        if due {
            self.inner.work.notify_waiters();
        }
    }

    /// Told each time a blob an open bundle awaits lands, for whoever then asks `owed`.
    pub fn arrivals(&self) -> Arc<Notify> {
        self.inner.state().arrivals.clone()
    }

    /// The receipts this node owes for the bundles made whole since the last look. A bundle is held only as
    /// its receipts are on the chain, so whoever put it waits as long as they do.
    pub fn owed(&self) -> Vec<Due> {
        let whole = self.inner.look_at_landed();
        if whole.is_empty() {
            return Vec::new();
        }
        let (me, validators) = self.inner.seats();
        let owed = self.inner.state().settle(whole, &me, &validators);
        self.inner.receipts(owed)
    }

    pub fn posted(&self, says: &Says, frame: Vec<u8>) {
        self.inner.posted(says, frame);
    }

    pub fn posts(&self) -> Posts<M> {
        Posts {
            inner: self.inner.clone(),
        }
    }

    pub fn heard(&self) -> NetworkHeard<M> {
        NetworkHeard {
            inner: Arc::downgrade(&self.inner),
        }
    }

    pub fn fetch(&self, id: BlobId, class: Class) -> Fetching<'_, Nowhere, M> {
        Fetching::begun(&self.inner, id, class, None)
    }

    pub fn wanted(&self) -> Result<Vec<BlobId>, Error> {
        let wanted: Vec<BlobId> = self.inner.state().wanted.ids().copied().collect();
        let mut lacking = Vec::new();
        for id in wanted {
            if !self.inner.store.has(&id)? {
                lacking.push(id);
            }
        }
        Ok(lacking)
    }

    pub fn bundled(&self, id: &BlobId) -> Result<Vec<BlobId>, Error> {
        let mut seen = BTreeSet::new();
        let named: Vec<BlobId> = self
            .inner
            .state()
            .naming(id)
            .flat_map(|(open, _)| open.bundle.blobs.iter().map(|entry| entry.id))
            .filter(|named| seen.insert(*named))
            .collect();
        let mut lacking = Vec::new();
        for id in named {
            if !self.inner.store.has(&id)? {
                lacking.push(id);
            }
        }
        Ok(lacking)
    }

    pub fn fetch_or<'a, S: Source>(
        &'a self,
        id: BlobId,
        class: Class,
        source: Option<&'a S>,
    ) -> Fetching<'a, S, M> {
        Fetching::begun(&self.inner, id, class, source)
    }

    pub async fn fetch_held(&self, id: BlobId, class: Class) -> Fetched {
        self.fetch(id, class).next().await
    }

    pub async fn seek(&self, id: BlobId) -> bool {
        self.inner.seek(id).await
    }

    pub fn opened(&self, id: &BlobId) -> bool {
        self.inner.state().naming.contains_key(id)
    }

    /// Keeps a page of blobs in one write, begun at once, and answers how many this node lacked. A
    /// page with bytes that are not the blob they are named as is refused whole.
    pub fn land<Readable: FnOnce() + Send + 'static>(
        &self,
        page: Vec<(BlobId, Vec<u8>)>,
        named: Named,
        once_readable: Readable,
    ) -> impl Future<Output = crate::Result<usize>> + Send + use<Readable, M> {
        let inner = self.inner.clone();
        let landing = disk::cpus::spawn_computing(move || -> crate::Result<usize> {
            let landed = inner.store.land(page, named, once_readable)?;
            inner.came(&landed);
            Ok(landed.len())
        });
        async move { landing.await.map_err(std::io::Error::from)? }
    }

    pub async fn stage(
        &self,
        entries: &[Entry],
        body: &mut (impl AsyncRead + Unpin),
        last_landing: u64,
    ) -> Result<Staged<M>, Refusal> {
        let mut staging = Staging(Staged {
            inner: self.inner.clone(),
            uploads: Vec::new(),
        });
        let staged = {
            let staging_all =
                self.inner
                    .stage_all(entries, body, last_landing, &mut staging.0.uploads);
            tokio::select! {
                biased;
                () = reached(&self.inner.applied, last_landing) => Err(unlandable_put()),
                staged = staging_all => staged,
            }
        };
        staged?;
        Ok(Staged {
            inner: self.inner.clone(),
            uploads: std::mem::take(&mut staging.0.uploads),
        })
    }

    pub async fn stage_part(
        &self,
        put: [u8; 32],
        entries: &[Entry],
        from: u64,
        body: &mut (impl AsyncRead + Unpin),
        last_landing: u64,
    ) -> Result<Parted<M>, Refusal> {
        let total = entries
            .iter()
            .try_fold(0u64, |total, entry| total.checked_add(entry.len))
            .ok_or_else(|| {
                Refusal::new(
                    reason::INVALID_INPUT,
                    "the put names more bytes than a u64 counts",
                )
            })?;
        let names_no_bytes = total == 0;
        if names_no_bytes {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                "a put sent in parts names no bytes",
            ));
        }
        let PartWriter {
            upload,
            state,
            mut superseded,
        } = self.inner.part_writer(put, last_landing);
        let mut state = state.lock_owned().await;
        if let Some(settled) = state.settled.clone() {
            return Ok(Parted::Taken(settled));
        }
        let held = state.held();
        let bytes_left = held < total;
        let starts_where_held = from == held;
        let starts_elsewhere = bytes_left && !starts_where_held;
        if starts_elsewhere {
            return Ok(Parted::Held(held));
        }
        let received = self
            .inner
            .receive(&mut state, entries, body, last_landing, &mut superseded)
            .await;
        match received {
            Received::Whole => {
                let uploads = std::mem::take(&mut state.uploads);
                Ok(Parted::Whole {
                    staged: Staged {
                        inner: self.inner.clone(),
                        uploads,
                    },
                    settling: Settling { state },
                })
            }
            Received::Paused => Ok(Parted::Held(state.held())),
            Received::Refused(refusal) => Err(refusal),
            Received::Unnamed(refusal) => {
                self.inner.unpart(&put, upload);
                let uploads = std::mem::take(&mut state.uploads);
                Staged {
                    inner: self.inner.clone(),
                    uploads,
                }
                .refused();
                Err(refusal)
            }
        }
    }

    pub fn store(&self) -> &Blobs {
        &self.inner.store
    }

    pub fn landed(&self) -> watch::Receiver<u64> {
        self.inner.landed.subscribe()
    }
}

pub enum Parted<M: Medium = Arc<Links>> {
    Held(u64),
    Whole {
        staged: Staged<M>,
        settling: Settling,
    },
    Taken(Result<(), Refusal>),
}

#[derive(Default)]
struct PartState {
    staged_bytes: u64,
    next_entry: usize,
    filling: Option<Filling>,
    uploads: Vec<(BlobId, u64)>,
    settled: Option<Result<(), Refusal>>,
}

impl PartState {
    fn held(&self) -> u64 {
        let filled = self.filling.as_ref().map_or(0, Filling::written);
        self.staged_bytes + filled
    }
}

enum Received {
    /// Every entry the put names is staged.
    Whole,
    /// The part stopped before the put was whole; what arrived is held.
    Paused,
    /// The part is refused; the put keeps what it holds.
    Refused(Refusal),
    /// An entry's bytes are not the blob the put names; the put is dropped.
    Unnamed(Refusal),
}

enum PartFill {
    /// The entry has every byte it names.
    Full(Filling),
    /// The body ended or was cut, or another request took the put over; what arrived is written.
    Paused(Filling),
    /// The put's last landing block passed.
    Unlandable,
    /// The bytes could not be written; the filling entry is dropped.
    Unwritten(Refusal),
}

pub struct Settling {
    state: tokio::sync::OwnedMutexGuard<PartState>,
}

impl Settling {
    pub fn settle(mut self, submitted: Result<(), Refusal>) {
        self.state.settled = Some(submitted);
    }
}

impl Drop for Settling {
    fn drop(&mut self) {
        self.state.settled.get_or_insert_with(|| Err(unsettled()));
    }
}

fn unsettled() -> Refusal {
    Refusal::new(
        reason::NOT_FOUND,
        "the node stopped submitting the put before it knew whether the put was taken",
    )
}

struct PartedPut {
    upload: u64,
    last_landing: u64,
    state: Arc<tokio::sync::Mutex<PartState>>,
    writer: watch::Sender<()>,
}

struct PartWriter {
    upload: u64,
    state: Arc<tokio::sync::Mutex<PartState>>,
    superseded: watch::Receiver<()>,
}

pub struct Staged<M: Medium = Arc<Links>> {
    inner: Arc<Inner<M>>,
    uploads: Vec<(BlobId, u64)>,
}

impl<M: Medium> Staged<M> {
    pub fn refused(self) {
        self.unclaim();
    }

    fn unclaim(&self) {
        for (id, upload) in &self.uploads {
            self.inner.unclaim(id, *upload);
        }
    }
}

struct Staging<M: Medium>(Staged<M>);

/// Answers once this node applied the block at `height`.
async fn reached(applied: &watch::Sender<u64>, height: u64) {
    let mut applied = applied.subscribe();
    let _ = applied.wait_for(|applied| *applied >= height).await;
}

impl<M: Medium> Drop for Staging<M> {
    fn drop(&mut self) {
        self.0.unclaim();
    }
}

struct Temp {
    path: PathBuf,
}

impl Temp {
    fn opened(&self, written: u64) -> std::io::Result<std::fs::File> {
        match written {
            0 => std::fs::File::create(&self.path),
            _ => {
                let mut opening = std::fs::OpenOptions::new();
                opening.append(true).open(&self.path)
            }
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let Err(error) = std::fs::remove_file(&self.path) else {
            return;
        };
        if error.kind() == std::io::ErrorKind::NotFound {
            return;
        }
        tracing::warn!(target: "ducktape::blob", event = "blob_unstaged", file = %self.path.display(), %error, reason = "staging_unremoved", "a staged upload no put waits for any more could not be removed");
    }
}

#[derive(Clone)]
pub struct Posts<M: Medium = Arc<Links>> {
    inner: Arc<Inner<M>>,
}

impl<M: Medium> Posts<M> {
    pub fn posted(&self, says: &Says, frame: Vec<u8>) {
        self.inner.posted(says, frame);
    }
}

/// Tells the service that this node still hears its network, as each block it finalizes or votes on
/// says, or each its source passes where it stands still itself. What a member that holds its link,
/// a storage or the source failed to answer is asked for again then: nothing of theirs need ever
/// change.
#[derive(Clone)]
pub struct NetworkHeard<M: Medium = Arc<Links>> {
    inner: Weak<Inner<M>>,
}

impl<M: Medium> NetworkHeard<M> {
    pub fn went_on(&self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.went_on();
        }
    }
}

fn unread(error: std::io::Error) -> Refusal {
    Refusal::new(
        reason::INVALID_INPUT,
        format!("the upload could not be read: {error}"),
    )
}

fn unstored(error: impl std::fmt::Display) -> Refusal {
    Refusal::new(
        reason::NOT_FOUND,
        format!("the node could not stage the upload: {error}"),
    )
}

async fn closed(pulling: &mut watch::Receiver<()>) {
    while pulling.changed().await.is_ok() {}
}

async fn unless_superseded<T>(
    superseded: &mut watch::Receiver<()>,
    work: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = closed(superseded) => None,
        done = work => Some(done),
    }
}

fn leftovers(store: &Blobs, partials: &Path) -> std::io::Result<u64> {
    let mut highest = 0;
    for entry in std::fs::read_dir(partials)? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(name) = file.to_str() else {
            continue;
        };
        let numbered = name
            .rsplit_once('.')
            .and_then(|(stem, n)| Some((stem, n.parse::<u64>().ok()?)));
        let stem = match numbered {
            Some((stem, generation)) => {
                highest = highest.max(generation);
                stem
            }
            None => name,
        };
        if matches!(store.holds_named(stem), Ok(true)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(highest)
}

fn generation_path(partial: &Path, generation: u64) -> PathBuf {
    let mut name = partial.as_os_str().to_owned();
    name.push(format!(".{generation}"));
    PathBuf::from(name)
}

/// What the store holds of entry, without adopting a staged upload: a stat, never a copy.
fn held_here(store: &Blobs, entry: &Entry) -> Local {
    let Ok(Some(header)) = store.stat(&entry.id) else {
        return Local::Absent;
    };
    let size = store.size(&entry.id).ok().flatten();
    let sized = size == Some(entry.len);
    let kinded = header.kind == entry.kind;
    if sized && kinded {
        return Local::Matches;
    }
    Local::Mismatched
}

/// The ids an adopter is copying into the store now. A second adopter of one waits for the
/// first's outcome, so an adopt answers true only once the blob is adopted or nothing is
/// staged for it; the block thread never waits here.
#[derive(Default)]
struct Adopting {
    ids: Mutex<HashSet<BlobId>>,
    ended: Condvar,
}

impl Adopting {
    fn begin(&self, id: BlobId) -> AdoptTurn<'_> {
        let mut ids = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        while ids.contains(&id) {
            ids = self.ended.wait(ids).unwrap_or_else(PoisonError::into_inner);
        }
        ids.insert(id);
        AdoptTurn { adopting: self, id }
    }
}

struct AdoptTurn<'a> {
    adopting: &'a Adopting,
    id: BlobId,
}

impl Drop for AdoptTurn<'_> {
    fn drop(&mut self) {
        let mut ids = self
            .adopting
            .ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        ids.remove(&self.id);
        drop(ids);
        self.adopting.ended.notify_all();
    }
}

/// Copies the upload staged for id into the store with no lock held, and leaves it staged. One
/// adopter of id runs at a time (adopting); nothing to copy is adopted too.
fn adopt_unlocked(
    store: &Blobs,
    staged_uploads: &Mutex<Uploads>,
    adopting: &Adopting,
    id: &BlobId,
    copy: impl FnOnce(&Path) -> bool,
) -> bool {
    let _turn = adopting.begin(*id);
    copy_staged(store, staged_uploads, id, copy)
}

/// Whether a blob is held once whoever has its turn copied in what is staged for it, if anything is.
fn copy_staged(
    store: &Blobs,
    staged_uploads: &Mutex<Uploads>,
    id: &BlobId,
    copy: impl FnOnce(&Path) -> bool,
) -> bool {
    if matches!(store.has(id), Ok(true)) {
        return true;
    }
    let staged = {
        let uploads = staged_uploads
            .lock()
            .expect("the staged uploads lock is never poisoned");
        let newest = uploads.get(id).and_then(BTreeMap::last_key_value);
        newest.map(|(_, upload)| upload.file.clone())
    };
    match staged {
        Some(file) => copy(&file.path),
        None => true,
    }
}

fn staged_asked(meta: &[u8], staged: &Uploads) -> Option<BlobId> {
    let ask = abi::decode::<Ask>(meta).ok()?;
    staged.contains_key(&ask.id).then_some(ask.id)
}

/// Takes out each upload whose put can no longer land after height, but for the blobs an open
/// bundle awaits: that put landed, and the gatherer adopts its upload.
fn unlandable(staged: &mut Uploads, height: u64, awaited: impl Fn(&BlobId) -> bool) -> Vec<Upload> {
    let mut spent = Vec::new();
    staged.retain(|id, uploads| {
        if awaited(id) {
            return true;
        }
        let (landable, past): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(uploads)
            .into_iter()
            .partition(|(_, upload)| upload.last_landing > height);
        spent.extend(past.into_values());
        *uploads = landable;
        !uploads.is_empty()
    });
    spent
}

fn seed(partial: &Path, generation: u64, live: &HashSet<u64>) -> std::io::Result<PathBuf> {
    let mine = generation_path(partial, generation);
    let named = partial.file_name().and_then(|name| name.to_str());
    let (Some(dir), Some(name)) = (partial.parent(), named) else {
        return Ok(mine);
    };
    let mut older = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let file = entry.file_name();
        let Some(rest) = file.to_str().and_then(|file| file.strip_prefix(name)) else {
            continue;
        };
        let owner = match rest {
            "" => None,
            rest => match rest.strip_prefix('.').and_then(|n| n.parse::<u64>().ok()) {
                Some(owner) if owner < generation => Some(owner),
                _ => continue,
            },
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        older.push((meta.len(), owner, entry.path()));
    }
    older.sort_by_key(|(len, ..)| std::cmp::Reverse(*len));
    let written = |owner: Option<u64>| owner.is_some_and(|owner| live.contains(&owner));
    let mut seeded = false;
    for (_, owner, path) in older {
        if !seeded {
            let taken = match written(owner) {
                true => std::fs::copy(&path, &mine).map(drop),
                false => std::fs::rename(&path, &mine),
            };
            match taken {
                Ok(()) => {
                    seeded = true;
                    continue;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
        if !written(owner) {
            let _ = std::fs::remove_file(path);
        }
    }
    Ok(mine)
}

impl<M: Medium> Drop for Inner<M> {
    fn drop(&mut self) {
        let staged = self
            .staged_uploads
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner);
        let uploads = std::mem::take(staged);
        for left_for_the_next_start in uploads.into_values().flat_map(BTreeMap::into_values) {
            std::mem::forget(left_for_the_next_start);
        }
    }
}

impl<M: Medium> Inner<M> {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .expect("the blob state lock is never poisoned")
    }

    fn posted(&self, says: &Says, frame: Vec<u8>) {
        match says {
            Says::Receipt(bundle) => {
                if let Some(open) = self.state().open.get_mut(bundle) {
                    open.posted = Some(frame);
                }
            }
            Says::Stow(page) => self.stowing.posted(page, frame),
        }
    }

    fn local(&self, entry: &Entry) -> Local {
        match held_here(&self.store, entry) {
            Local::Absent if self.unread(&entry.id) => Local::Matches,
            local => local,
        }
    }

    /// Adopts the upload staged for id, off the block thread.
    fn adopt_staged(&self, id: &BlobId) -> bool {
        let copy = |staged: &Path| self.store.copy_in(id, staged).is_ok();
        adopt_unlocked(&self.store, &self.staged_uploads, &self.adopting, id, copy)
    }

    fn staged_uploads(&self) -> MutexGuard<'_, Uploads> {
        self.staged_uploads
            .lock()
            .expect("the staged uploads lock is never poisoned")
    }

    fn parted_puts(&self) -> MutexGuard<'_, HashMap<[u8; 32], PartedPut>> {
        self.parted_puts
            .lock()
            .expect("the parted puts lock is never poisoned")
    }

    fn part_writer(&self, put: [u8; 32], last_landing: u64) -> PartWriter {
        let mut parted_puts = self.parted_puts();
        let (writer, superseded) = watch::channel(());
        let parted = parted_puts.entry(put).or_insert_with(|| PartedPut {
            upload: self.uploads.fetch_add(1, Ordering::Relaxed),
            last_landing,
            state: Arc::default(),
            writer: watch::Sender::new(()),
        });
        parted.writer = writer;
        PartWriter {
            upload: parted.upload,
            state: parted.state.clone(),
            superseded,
        }
    }

    fn unpart(&self, put: &[u8; 32], upload: u64) {
        let mut parted_puts = self.parted_puts();
        let ours = parted_puts
            .get(put)
            .is_some_and(|parted| parted.upload == upload);
        if ours {
            parted_puts.remove(put);
        }
    }

    fn stage_again(self: &Arc<Self>, left: Vec<LeftStaged>) {
        let found = left.len();
        let mut whole = 0;
        for LeftStaged {
            id,
            last_landing,
            upload,
            path,
        } in left
        {
            let file = Temp { path };
            let Ok(Some(_)) = names(&file.path, &id) else {
                continue;
            };
            whole += 1;
            self.claim(id, upload, last_landing, file);
        }
        tracing::info!(target: "ducktape::blob", event = "blob_uploads_staged_again", found, whole, "the uploads this node had staged as it stopped; each whole one waits for its put again");
    }

    fn claim(self: &Arc<Self>, id: BlobId, upload: u64, last_landing: u64, file: Temp) {
        let staged = Upload {
            last_landing,
            file: Arc::new(file),
        };
        self.staged_uploads()
            .entry(id)
            .or_default()
            .insert(upload, staged);
        self.adopt_for_their_wants(BTreeSet::from([id]));
        let fetch_due = self.state().wanted.staged(&id);
        if fetch_due {
            self.work.notify_waiters();
        }
    }

    fn unclaim(&self, id: &BlobId, upload: u64) {
        let mut staged_uploads = self.staged_uploads();
        let Some(uploads) = staged_uploads.get_mut(id) else {
            return;
        };
        let unclaimed = uploads.remove(&upload);
        if uploads.is_empty() {
            staged_uploads.remove(id);
        }
        drop(staged_uploads);
        drop(unclaimed);
    }

    /// Removes what no block after height can land, uploads and puts sent in parts. A block never
    /// waits for it: the files go with no lock held.
    fn unstage(&self, height: u64) {
        #[cfg(test)]
        let _gate = self.unstaged.gate.lock().unwrap();
        let staged: Vec<BlobId> = self.staged_uploads().keys().copied().collect();
        let awaited: HashSet<BlobId> = {
            let state = self.state();
            staged
                .into_iter()
                .filter(|id| state.awaiting.contains_key(id))
                .collect()
        };
        let spent = unlandable(&mut self.staged_uploads(), height, |id| {
            awaited.contains(id)
        });
        drop(spent);
        let unparted: Vec<([u8; 32], PartedPut)> = self
            .parted_puts()
            .extract_if(|_, parted| parted.last_landing <= height)
            .collect();
        drop(unparted);
        #[cfg(test)]
        self.unstaged.at.send_replace(height);
    }

    /// Records the bundles a block names and adopts what is staged of them all, on one thread.
    fn record_all(self: &Arc<Self>, bundles: impl IntoIterator<Item = (u64, Bundle)>) {
        let mut bundles = bundles.into_iter().peekable();
        if bundles.peek().is_none() {
            return;
        }
        let mut staged = BTreeSet::new();
        for (n, bundle) in bundles {
            staged.extend(self.record(n, bundle));
        }
        self.adopt_for_their_wants(staged);
        self.work.notify_waiters();
    }

    /// Answers the blobs it lacks that are staged here.
    fn record(&self, n: u64, bundle: Bundle) -> Vec<BlobId> {
        // A bundle recorded again (a receipt added, its custody held) names the same blobs:
        // what it lacks is known, so the store is not asked again.
        let known = self.state().lacking(n, &bundle);
        let mut absent = Vec::new();
        let missing = match known {
            Some(missing) => missing,
            None => {
                let mut missing = BTreeSet::new();
                for entry in &bundle.blobs {
                    let local = self.local(entry);
                    if local != Local::Matches {
                        missing.insert(entry.id);
                    }
                    if local == Local::Absent {
                        absent.push(entry.clone());
                    }
                }
                missing
            }
        };
        let absent_ids: Vec<BlobId> = absent.iter().map(|entry| entry.id).collect();
        let named: Vec<BlobId> = bundle.blobs.iter().map(|entry| entry.id).collect();
        let mut state = self.state();
        for entry in &absent {
            state.wanted.want(entry.id, entry.clone());
        }
        state.track(n, bundle, missing);
        state.wanted.named(&named);
        drop(state);
        self.look_again(&absent);
        self.staged_among(&absent_ids)
    }

    /// A landing tells only the bundles that await its blob by then, so one between a bundle's look
    /// at the store and its saying what it awaits told nobody.
    fn look_again(&self, absent: &[Entry]) {
        for entry in absent {
            if self.local(entry) == Local::Matches {
                self.state().arrived(entry.id);
            }
        }
    }

    fn came(&self, landed: &[BlobId]) {
        if landed.is_empty() {
            return;
        }
        let mut state = self.state();
        for id in landed {
            state.arrived(*id);
        }
        drop(state);
        self.landed
            .send_modify(|before| *before += landed.len() as u64);
    }

    fn staged_among(&self, ids: &[BlobId]) -> Vec<BlobId> {
        let staged_uploads = self.staged_uploads();
        ids.iter()
            .copied()
            .filter(|id| staged_uploads.contains_key(id))
            .collect()
    }

    /// Adopts what is staged for ids off the block thread, on one thread however many they are: what a
    /// block names never decides how many threads run beside it, on the CPUs its own threads have.
    fn adopt_for_their_wants(self: &Arc<Self>, ids: BTreeSet<BlobId>) {
        let wanting: BTreeMap<BlobId, Wanting> = {
            let mut state = self.state();
            let taken = ids.into_iter().map(|id| (id, state.wanted.adopt(&id)));
            taken
                .filter(|(_, wanting)| *wanting != Wanting::Unwanted)
                .collect()
        };
        if wanting.is_empty() {
            return;
        }
        let inner = self.clone();
        disk::cpus::spawn_computing(move || inner.adopt_wanted(&wanting));
    }

    fn adopt_wanted(&self, wanting: &BTreeMap<BlobId, Wanting>) {
        let mut left = wanting.iter().peekable();
        while left.peek().is_some() {
            for (id, wanting, adopted) in self.adopt_page(&mut left) {
                let held = adopted && matches!(self.store.has(id), Ok(true));
                match held {
                    true => self.landed_staged(id),
                    false => self.unadopted(id, wanting),
                }
            }
            self.work.notify_waiters();
        }
    }

    /// Adopts from ids a segment of bytes, or what is left, and syncs those together: a sync also writes
    /// whatever else is unsynced, so one for each blob would write a bundle over and over, and one for all of
    /// a large bundle would leave the block beside it that much to sync. Each keeps its turn until the sync,
    /// and all come in the order of their ids, so no two adopters wait for each other.
    fn adopt_page<'a>(
        &self,
        ids: &mut impl Iterator<Item = (&'a BlobId, &'a Wanting)>,
    ) -> Vec<(&'a BlobId, Wanting, bool)> {
        let mut turns = Vec::new();
        let mut page = Vec::new();
        let mut unsynced = 0;
        while unsynced < SEGMENT_BYTES
            && let Some((id, wanting)) = ids.next()
        {
            turns.push(self.adopting.begin(*id));
            let copied = copy_staged(&self.store, &self.staged_uploads, id, |staged| {
                let copied = self.store.copy_in_unsynced(id, staged);
                unsynced += copied.as_ref().copied().unwrap_or(0);
                copied.is_ok()
            });
            page.push((id, *wanting, copied));
        }
        let synced = unsynced == 0 || self.store.sync_copied().is_ok();
        page.into_iter()
            .map(|(id, wanting, copied)| (id, wanting, copied && synced))
            .collect()
    }

    fn unadopted(&self, id: &BlobId, wanting: Wanting) {
        match wanting {
            Wanting::Adopting => {
                self.state().wanted.unadopted(id);
            }
            Wanting::Pulling => {}
            Wanting::Unwanted => {}
        }
    }

    fn unsent(&self, height: u64) {
        let mut state = self.state();
        let State {
            wanted, senders, ..
        } = &mut *state;
        senders.retain(|id, sender| wanted.contains(id) || height < sender.carried_until);
    }

    /// This node's key and the validators'.
    fn seats(&self) -> (Vec<u8>, Vec<Vec<u8>>) {
        let me = self.halo.me().as_ref().to_vec();
        let validators = self.halo.members().validators();
        (
            me,
            validators.iter().map(|key| key.as_ref().to_vec()).collect(),
        )
    }

    /// Looks in the store for the blobs that landed since the last look, each for the open bundles that lack
    /// it: a bundle lacking a blob no one gives costs a look nothing. Answers the bundles that got one.
    fn look_at_landed(&self) -> BTreeSet<u64> {
        let landed = self.state().landed();
        let held: Vec<(u64, BlobId)> = landed
            .into_iter()
            .filter(|(_, entry)| self.local(entry) == Local::Matches)
            .map(|(n, entry)| (n, entry.id))
            .collect();
        let mut state = self.state();
        for (n, id) in &held {
            state.holds(*n, id);
        }
        held.into_iter().map(|(n, _)| n).collect()
    }

    /// Everything this node owes as a block is applied, said before or not: its page and its receipts.
    fn due(&self) -> Vec<Due> {
        self.look_at_landed();
        let (me, validators) = self.seats();
        let validates = validators.contains(&me);
        let page = validates.then(|| self.stowing.due(&validators)).flatten();
        let mut state = self.state();
        let open: BTreeSet<u64> = state.open.keys().copied().collect();
        let owed = state.settle(open, &me, &validators);
        drop(state);
        page.into_iter().chain(self.receipts(owed)).collect()
    }

    /// The receipts owed whose blobs the store still has. A bundle that lost one lacks it again.
    fn receipts(&self, owed: Vec<(u64, Due, Vec<Entry>)>) -> Vec<Due> {
        let mut due = Vec::new();
        let mut gone = Vec::new();
        for (n, owes, blobs) in owed {
            let lacking: Vec<(Entry, Local)> = blobs
                .into_iter()
                .map(|entry| {
                    let local = self.local(&entry);
                    (entry, local)
                })
                .filter(|(_, local)| *local != Local::Matches)
                .collect();
            match lacking.is_empty() {
                true => due.push(owes),
                false => gone.extend(lacking.into_iter().map(|(entry, local)| (n, entry, local))),
            }
        }
        if gone.is_empty() {
            return due;
        }
        let mut absent = Vec::new();
        let mut state = self.state();
        for (n, entry, local) in gone {
            state.lacks(n, entry.id);
            if local == Local::Absent {
                state.wanted.want(entry.id, entry.clone());
                absent.push(entry);
            }
        }
        drop(state);
        self.look_again(&absent);
        self.work.notify_waiters();
        due
    }

    fn wake(&self, wake: &Wake) {
        let due = self.state().wanted.wake(wake);
        if due {
            self.work.notify_waiters();
        }
    }

    fn went_on(&self) {
        self.stowing.went_on();
        let due = self.state().wanted.went_on();
        if due {
            self.work.notify_waiters();
        }
    }

    fn stored(&self) {
        let due = self.state().wanted.stored();
        if due {
            self.work.notify_waiters();
        }
    }

    fn lost(&self, ids: BTreeSet<BlobId>) {
        let declared: Vec<_> = ids.into_iter().map(|id| (id, self.declared(&id))).collect();
        let mut state = self.state();
        for (id, declared) in declared {
            state.wanted.lost(id, declared);
        }
        drop(state);
        self.work.notify_waiters();
    }

    fn landed_staged(&self, id: &BlobId) {
        self.gathered(id, Ok(()));
        self.landed.send_modify(|landed| *landed += 1);
    }

    fn gathered(&self, id: &BlobId, round: Result<(), Missed>) {
        let mut state = self.state();
        let Err(missed) = round else {
            state.wanted.remove(id);
            state.senders.remove(id);
            state.arrived(*id);
            return;
        };
        let rests = state.wanted.missed(id, missed);
        drop(state);
        let Some(missed) = rests else {
            self.work.notify_waiters();
            return;
        };
        if missed == Missed::Unstored {
            tracing::error!(target: "ducktape::blob", event = "blob_ungathered", ?id, reason = missed.reason(), "this node could not read or write its own blob files; it asks again once its store takes a write");
        }
    }

    fn sender(&self, id: &BlobId) -> Option<PublicKey> {
        Some(self.state().senders.get(id)?.key.clone())
    }

    fn declared(&self, id: &BlobId) -> Option<Entry> {
        let state = self.state();
        let (_, entry) = state.naming(id).next()?;
        Some(entry.clone())
    }

    fn unheld(&self, id: &BlobId) -> bool {
        let state = self.state();
        state.naming(id).any(|(open, _)| !open.bundle.held())
    }

    /// Asks the storages for a body no block reads, then each candidate member in turn until one
    /// gives the blob; failing that, the reason the round names.
    async fn round(
        self: &Arc<Self>,
        id: &BlobId,
        declared: Option<&Entry>,
        class: Class,
    ) -> Result<(), Missed> {
        let unopened = match self.given_by_storages(*id, class).await {
            Ok(Some(framed)) => {
                return match self.keep(*id, framed, class).await {
                    Ok(Kept::Landed | Kept::Elsewhere) => Ok(()),
                    Err(_) => Err(Missed::Unstored),
                };
            }
            Ok(None) => None,
            Err(unopened) => Some(unopened),
        };
        let round = self.round_of_members(id, declared, class).await;
        match unopened {
            Some(unopened) => round.map_err(|missed| unopened.missed(missed)),
            None => round,
        }
    }

    async fn round_of_members(
        self: &Arc<Self>,
        id: &BlobId,
        declared: Option<&Entry>,
        class: Class,
    ) -> Result<(), Missed> {
        if !self.lane.served() {
            return Err(Missed::Unlaned);
        }
        let me = self.halo.me();
        let sender = self.sender(id);
        let receipting = self.halo.members().validator(me) && class != Class::Critical;
        let sender_first = receipting && self.unheld(id);
        let mut unreached = BTreeMap::new();
        let mut may_yet_answer = false;
        let seated = self.halo.members().others(me);
        for peer in asked_in_turn(seated, sender.as_ref(), sender_first) {
            let offer_seen = self.state().wanted.offer_seen(&peer);
            let Err(miss) = self.pull(&peer, id, declared, class).await else {
                return Ok(());
            };
            tracing::debug!(target: "ducktape::blob", ?id, %peer, reason = miss.reason(), "a member did not give a blob");
            match miss {
                Miss::Refused(_) => {}
                Miss::Unasked(_) => {
                    may_yet_answer |= self.halo.holds_link(&peer);
                    unreached.insert(peer, offer_seen);
                }
                Miss::Unbound => {
                    let is_still_starting = self.halo.members().validator(&peer);
                    may_yet_answer |= is_still_starting;
                    unreached.insert(peer, offer_seen);
                }
                Miss::Unstored(_) => return Err(Missed::Unstored),
            }
        }
        Err(match (unreached.is_empty(), may_yet_answer) {
            (true, _) => Missed::Unheld,
            (false, false) => Missed::Unreached(unreached),
            (false, true) => Missed::Unanswered(unreached),
        })
    }

    async fn sourced(
        self: &Arc<Self>,
        id: BlobId,
        class: Class,
        source: &impl Source,
    ) -> Result<Sourced, &'static str> {
        let offered = tokio::select! {
            offered = source.blob(id) => offered?,
            () = held(&self.store, &id) => return Ok(Sourced::Elsewhere),
        };
        let Some(framed) = offered else {
            return Ok(Sourced::Lacks);
        };
        loop {
            match self.keep(id, framed.clone(), class).await? {
                Kept::Landed => return Ok(Sourced::Given),
                Kept::Elsewhere => {}
            }
            if self.store.has(&id).map_err(|_| "unread")? {
                return Ok(Sourced::Elsewhere);
            }
            let owner = self
                .pulls()
                .owners
                .get(&id)
                .map(|owner| owner.ended.subscribe());
            if let Some(mut pulling) = owner {
                tokio::select! {
                    () = closed(&mut pulling) => {}
                    () = held(&self.store, &id) => {}
                }
            }
        }
    }

    async fn seek(self: &Arc<Self>, id: BlobId) -> bool {
        match self.store.has(&id) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(error) => {
                tracing::error!(target: "ducktape::blob", event = "blob_index_unread", ?id, %error, "the blob index does not read, so the node does not seek the blob");
                return false;
            }
        }
        let declared = self.declared(&id);
        let fresh = self.state().wanted.sought(id, declared.clone());
        if !fresh {
            return false;
        }
        let round = self.round(&id, declared.as_ref(), Class::Client).await;
        let landed = round.is_ok();
        self.gathered(&id, round);
        landed
    }

    async fn adopt_asked(self: &Arc<Self>, meta: &[u8]) {
        let Some(id) = staged_asked(meta, &self.staged_uploads()) else {
            return;
        };
        let adopter = self.clone();
        let adopting = disk::cpus::spawn_computing(move || {
            if matches!(adopter.store.has(&id), Ok(true)) {
                return;
            }
            let held = adopter.adopt_staged(&id) && matches!(adopter.store.has(&id), Ok(true));
            if held {
                adopter.landed_staged(&id);
            }
        });
        let _ = adopting.await;
    }

    fn pulls(&self) -> MutexGuard<'_, Pulls> {
        self.pulls.lock().expect("the pull table is never poisoned")
    }

    fn turn(self: &Arc<Self>, id: &BlobId, class: Class) -> Turn<M> {
        let mut pulls = self.pulls();
        if let Some(owner) = pulls.owners.get(id)
            && owner.class <= class
        {
            return Turn::Joined(owner.ended.subscribe());
        }
        pulls.generations += 1;
        let generation = pulls.generations;
        let ended = watch::Sender::new(());
        let superseded = ended.subscribe();
        let owner = Owner {
            generation,
            class,
            ended,
        };
        pulls.owners.insert(*id, owner);
        pulls.live.insert(generation);
        Turn::Mine(Owning {
            inner: self.clone(),
            id: *id,
            generation,
            superseded,
        })
    }

    async fn seeded(&self, id: &BlobId, generation: u64) -> Result<PathBuf, &'static str> {
        let partial = self.store.partial(id).map_err(|_| "unwritten")?;
        let live = self.pulls().live.clone();
        let seeded = disk::cpus::spawn_computing(move || seed(&partial, generation, &live)).await;
        seeded.map_err(|_| "unwritten")?.map_err(|_| "unwritten")
    }

    async fn asked(
        &self,
        peer: &PublicKey,
        class: Class,
        ask: &Ask,
    ) -> Result<(Answer, Paced<M::Stream>), TransferFailure> {
        let opened = self.lane.open(peer, class, &abi::encode(ask)).await;
        let mut stream = opened.map_err(|error| unopened(&error))?;
        let answer = read_answer(&mut stream)
            .await
            .map_err(TransferFailure::Unanswered)?;
        Ok((answer, stream))
    }

    async fn pull(
        self: &Arc<Self>,
        peer: &PublicKey,
        id: &BlobId,
        declared: Option<&Entry>,
        class: Class,
    ) -> Result<(), Miss> {
        let mut started_over = false;
        loop {
            let owning = match self.turn(id, class) {
                Turn::Mine(owning) => owning,
                Turn::Joined(mut pulling) => {
                    closed(&mut pulling).await;
                    if self.store.has(id).map_err(|_| Miss::Unstored("unread"))? {
                        return Ok(());
                    }
                    continue;
                }
            };
            if self.store.has(id).map_err(|_| Miss::Unstored("unread"))? {
                return Ok(());
            }
            let work = tokio::spawn({
                let inner = self.clone();
                let peer = peer.clone();
                let declared = declared.cloned();
                async move { inner.owned(owning, &peer, declared.as_ref(), class).await }
            });
            match work.await.map_err(|_| Miss::Unstored("unwritten"))?? {
                Step::Landed => return Ok(()),
                Step::Superseded => {}
                Step::Grew => {}
                Step::Cleared(reason) => {
                    let cleared_after_starting_over = started_over;
                    if cleared_after_starting_over {
                        return Err(Miss::Refused(reason));
                    }
                    started_over = true;
                }
            }
        }
    }

    async fn owned(
        &self,
        mut owning: Owning<M>,
        peer: &PublicKey,
        declared: Option<&Entry>,
        class: Class,
    ) -> Result<Step, Miss> {
        let id = owning.id;
        let file = self
            .seeded(&id, owning.generation)
            .await
            .map_err(Miss::Unstored)?;
        let pulled = self.pulled(peer, &id, declared, class, &file, &mut owning.superseded);
        let pulled = pulled.await?;
        if let Step::Superseded = pulled {
            let _ = tokio::fs::remove_file(&file).await;
        }
        Ok(pulled)
    }

    async fn pulled(
        &self,
        peer: &PublicKey,
        id: &BlobId,
        declared: Option<&Entry>,
        class: Class,
        partial: &Path,
        superseded: &mut watch::Receiver<()>,
    ) -> Result<Step, Miss> {
        if self.store.has(id).map_err(|_| Miss::Unstored("unread"))? {
            return Ok(Step::Landed);
        }
        let offset = size_of(partial)
            .map_err(|_| Miss::Unstored("unread"))?
            .unwrap_or(0);
        let overrun = declared.is_some_and(|entry| offset > entry.len);
        if overrun {
            let _ = tokio::fs::remove_file(partial).await;
            return Ok(Step::Cleared("overrun"));
        }
        let ask = Ask { id: *id, offset };
        let attempt = self.transfers.fetching();
        let result = self
            .transferred(peer, &ask, declared, class, partial, superseded)
            .await;
        let outcome = match &result {
            Ok(Pulled::Landed) => Outcome::Completed,
            Ok(Pulled::Superseded) => Outcome::Superseded,
            Err(error) => error.outcome(),
        };
        attempt.finish(outcome);
        let miss = match result {
            Ok(pulled) => return Ok(pulled.into()),
            Err(failure) => failure.miss(),
        };
        let held = size_of(partial)
            .map_err(|_| Miss::Unstored("unread"))?
            .unwrap_or(0);
        match (miss, held.cmp(&offset)) {
            (Miss::Unstored(_) | Miss::Unbound, _) => Err(miss),
            (Miss::Refused(_) | Miss::Unasked(_), std::cmp::Ordering::Greater) => Ok(Step::Grew),
            (Miss::Refused(reason), std::cmp::Ordering::Less) => Ok(Step::Cleared(reason)),
            (Miss::Unasked(_), std::cmp::Ordering::Less) => Err(miss),
            (Miss::Refused(_) | Miss::Unasked(_), std::cmp::Ordering::Equal) => Err(miss),
        }
    }

    async fn transferred(
        &self,
        peer: &PublicKey,
        ask: &Ask,
        declared: Option<&Entry>,
        class: Class,
        partial: &Path,
        superseded: &mut watch::Receiver<()>,
    ) -> Result<Pulled, TransferFailure> {
        let id = &ask.id;
        let offset = ask.offset;
        let Some(asked) = unless_superseded(superseded, self.asked(peer, class, ask)).await else {
            return Ok(Pulled::Superseded);
        };
        let (answer, mut stream) = asked?;
        let Answer::Have { len } = answer else {
            return Err(TransferFailure::Unserved);
        };
        let sized = declared.is_none_or(|entry| entry.len == len);
        if !sized {
            return Err("missized".into());
        }
        if offset > len {
            let _ = tokio::fs::remove_file(partial).await;
            return Err("overrun".into());
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(partial)
            .await
            .map_err(|_| TransferFailure::Unstored("unwritten"))?;
        let streamed = streamed(&mut file, &mut stream, len - offset, superseded).await;
        let flushed = file.flush().await;
        drop(file);
        let whole = streamed?;
        flushed.map_err(|_| TransferFailure::Unstored("unwritten"))?;
        if !whole {
            return Ok(Pulled::Superseded);
        }
        let refused = match checked(partial, id, declared).await {
            Checked::Named => None,
            Checked::Misnamed => Some("misnamed"),
            Checked::Collision => Some("collision"),
        };
        if let Some(reason) = refused {
            let _ = tokio::fs::remove_file(partial).await;
            return Err(reason.into());
        }
        adopted(&self.store, id, partial)
            .await
            .map_err(TransferFailure::Unstored)?;
        self.came(&[*id]);
        Ok(Pulled::Landed)
    }

    async fn keep(
        self: &Arc<Self>,
        id: BlobId,
        framed: Vec<u8>,
        class: Class,
    ) -> Result<Kept, &'static str> {
        let Turn::Mine(mut owning) = self.turn(&id, class) else {
            return Ok(Kept::Elsewhere);
        };
        if self.store.has(&id).map_err(|_| "unread")? {
            return Ok(Kept::Elsewhere);
        }
        let partial = self.store.partial(&id).map_err(|_| "unwritten")?;
        let file = generation_path(&partial, owning.generation);
        let writing = tokio::fs::write(&file, &framed);
        let written = unless_superseded(&mut owning.superseded, writing).await;
        let kept = match written {
            None => Ok(Kept::Elsewhere),
            Some(Err(_)) => Err("unwritten"),
            Some(Ok(())) => self.landing(&id, &file, &owning.superseded).await,
        };
        let landed = kept == Ok(Kept::Landed);
        if !landed {
            let _ = tokio::fs::remove_file(&file).await;
        }
        kept
    }

    async fn landing(
        &self,
        id: &BlobId,
        file: &Path,
        superseded: &watch::Receiver<()>,
    ) -> Result<Kept, &'static str> {
        let refused = match checked(file, id, None).await {
            Checked::Named => None,
            Checked::Misnamed => Some("misnamed"),
            Checked::Collision => Some("collision"),
        };
        if let Some(reason) = refused {
            return Err(reason);
        }
        let taken_over = superseded.has_changed().is_err();
        if taken_over {
            return Ok(Kept::Elsewhere);
        }
        adopted(&self.store, id, file).await?;
        self.came(&[*id]);
        Ok(Kept::Landed)
    }

    async fn stage_all(
        self: &Arc<Self>,
        entries: &[Entry],
        body: &mut (impl AsyncRead + Unpin),
        last_landing: u64,
        uploads: &mut Vec<(BlobId, u64)>,
    ) -> Result<(), Refusal> {
        let mut piece = Vec::new();
        for entry in entries {
            let upload = self.stage(entry, body, &mut piece, last_landing).await?;
            uploads.push((entry.id, upload));
        }
        let mut past = [0u8; 1];
        let trailing = body.read(&mut past).await.map_err(unread)?;
        if trailing > 0 {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                "the upload carries bytes past the blobs its put names",
            ));
        }
        Ok(())
    }

    async fn stage(
        self: &Arc<Self>,
        entry: &Entry,
        body: &mut (impl AsyncRead + Unpin),
        piece: &mut Vec<u8>,
        last_landing: u64,
    ) -> Result<u64, Refusal> {
        let upload = self.uploads.fetch_add(1, Ordering::Relaxed);
        let mut filling = Filling::new(&self.store, entry, last_landing, upload)?;
        while filling.left() > 0 {
            let gathering = gathered(body, piece, filling.left());
            gathering.await.map_err(|_| misnamed(entry))?;
            filling = filling.fill(piece).await?;
        }
        self.staged_entry(filling, last_landing)
    }

    async fn receive(
        self: &Arc<Self>,
        state: &mut PartState,
        entries: &[Entry],
        body: &mut (impl AsyncRead + Unpin),
        last_landing: u64,
        superseded: &mut watch::Receiver<()>,
    ) -> Received {
        let every_entry_staged = state.next_entry == entries.len();
        if every_entry_staged {
            return Received::Whole;
        }
        let mut piece = Vec::new();
        while let Some(entry) = entries.get(state.next_entry) {
            let filling = match state.filling.take() {
                Some(filling) => filling,
                None => {
                    let upload = self.uploads.fetch_add(1, Ordering::Relaxed);
                    match Filling::new(&self.store, entry, last_landing, upload) {
                        Ok(filling) => filling,
                        Err(refusal) => return Received::Refused(refusal),
                    }
                }
            };
            let filled = fill_part(
                filling,
                body,
                &mut piece,
                &self.applied,
                last_landing,
                superseded,
            )
            .await;
            let filling = match filled {
                PartFill::Full(filling) => filling,
                PartFill::Paused(filling) => {
                    state.filling = Some(filling.paused());
                    return Received::Paused;
                }
                PartFill::Unlandable => return Received::Refused(unlandable_put()),
                PartFill::Unwritten(refusal) => return Received::Refused(refusal),
            };
            let upload = match self.staged_entry(filling, last_landing) {
                Ok(upload) => upload,
                Err(refusal) => return Received::Unnamed(refusal),
            };
            state.uploads.push((entry.id, upload));
            state.staged_bytes += entry.len;
            state.next_entry += 1;
        }
        let mut past = [0u8; 1];
        let trailing = match body.read(&mut past).await {
            Ok(trailing) => trailing,
            Err(error) => return Received::Refused(unread(error)),
        };
        let carries_more = trailing > 0;
        if carries_more {
            return Received::Refused(Refusal::new(
                reason::INVALID_INPUT,
                "the part carries bytes past the blobs its put names",
            ));
        }
        Received::Whole
    }

    fn staged_entry(self: &Arc<Self>, filling: Filling, last_landing: u64) -> Result<u64, Refusal> {
        let Filled { id, upload, temp } = filling.filled()?;
        self.claim(id, upload, last_landing, temp);
        Ok(upload)
    }
}

async fn gathered(
    line: &mut (impl AsyncRead + Unpin),
    piece: &mut Vec<u8>,
    left: u64,
) -> Result<(), &'static str> {
    let whole = left.min(PIECE_BYTES) as usize;
    piece.reserve_exact(whole.saturating_sub(piece.len()));
    while piece.len() < whole {
        let room = (whole - piece.len()) as u64;
        let read = (&mut *line).take(room).read_buf(piece).await;
        let ended = read.map_err(|_| "broken")? == 0;
        if ended {
            return Err("cut");
        }
    }
    Ok(())
}

async fn fill_part(
    mut filling: Filling,
    body: &mut (impl AsyncRead + Unpin),
    piece: &mut Vec<u8>,
    applied: &watch::Sender<u64>,
    last_landing: u64,
    superseded: &mut watch::Receiver<()>,
) -> PartFill {
    let landing = reached(applied, last_landing);
    tokio::pin!(landing);
    while filling.left() > 0 {
        let more_comes = tokio::select! {
            biased;
            () = &mut landing => return PartFill::Unlandable,
            () = closed(superseded) => false,
            gathered = gathered(body, piece, filling.left()) => gathered.is_ok(),
        };
        if !piece.is_empty() {
            filling = match filling.fill(piece).await {
                Ok(filling) => filling,
                Err(unwritten) => return PartFill::Unwritten(unwritten),
            };
        }
        if !more_comes {
            return PartFill::Paused(filling);
        }
    }
    PartFill::Full(filling)
}

fn unlandable_put() -> Refusal {
    Refusal::new(reason::ANCHOR, "the upload's put can no longer land")
}

async fn streamed(
    file: &mut tokio::fs::File,
    stream: &mut (impl AsyncRead + Unpin),
    mut left: u64,
    superseded: &mut watch::Receiver<()>,
) -> Result<bool, TransferFailure> {
    let mut piece = Vec::new();
    while left > 0 {
        let gathering = gathered(stream, &mut piece, left);
        let gathered = unless_superseded(superseded, gathering).await;
        file.write_all(&piece)
            .await
            .map_err(|_| TransferFailure::Unstored("unwritten"))?;
        left -= piece.len() as u64;
        piece.clear();
        let Some(gathered) = gathered else {
            return Ok(false);
        };
        gathered.map_err(TransferFailure::Unanswered)?;
    }
    Ok(true)
}

async fn adopted(store: &Blobs, id: &BlobId, file: &Path) -> Result<(), &'static str> {
    let (store, id, file) = (store.clone(), *id, file.to_path_buf());
    let adopted = disk::cpus::spawn_computing(move || store.adopt(&id, &file)).await;
    adopted.map_err(|_| "unwritten")?.map_err(|_| "unwritten")
}

enum Checked {
    Named,
    Misnamed,
    Collision,
}

async fn checked(path: &Path, id: &BlobId, declared: Option<&Entry>) -> Checked {
    let path = path.to_path_buf();
    let id = *id;
    let declared = declared.cloned();
    let checked = disk::cpus::spawn_computing(move || {
        let header = match names(&path, &id) {
            Ok(Some(header)) => header,
            Err(Error::Collision(_)) => return Checked::Collision,
            Ok(None)
            | Err(
                Error::Io(_)
                | Error::Corrupt(..)
                | Error::Misnamed(_)
                | Error::Index(_)
                | Error::IndexBroken(_)
                | Error::Unread(_)
                | Error::Replaced,
            ) => {
                return Checked::Misnamed;
            }
        };
        let Some(entry) = declared else {
            return Checked::Named;
        };
        let size = size_of(&path).ok().flatten();
        let matches_entry = size == Some(entry.len) && header.kind == entry.kind;
        match matches_entry {
            true => Checked::Named,
            false => Checked::Misnamed,
        }
    })
    .await;
    checked.unwrap_or(Checked::Misnamed)
}

async fn gathering<M: Medium>(inner: Arc<Inner<M>>) {
    loop {
        let notified = inner.work.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let next = inner.state().wanted.next();
        let Some((id, declared)) = next else {
            notified.await;
            continue;
        };
        let adopter = inner.clone();
        let held = disk::cpus::spawn_computing(move || {
            let unread = adopter.unread(&id);
            let adopted = !unread && adopter.adopt_staged(&id);
            unread || (adopted && matches!(adopter.store.has(&id), Ok(true)))
        });
        if held.await.unwrap_or(false) {
            inner.landed_staged(&id);
            continue;
        }
        let round = inner.round(&id, declared.as_ref(), Class::Member).await;
        inner.gathered(&id, round);
    }
}

struct Heard {
    members: watch::Receiver<()>,
    served: watch::Receiver<()>,
    offers: JoinSet<()>,
    stored: watch::Receiver<()>,
}

fn heard<M: Medium>(inner: &Arc<Inner<M>>) -> Heard {
    Heard {
        members: inner.halo.membership_changed(),
        served: inner.lane.served_changed(),
        offers: hearing_offers(inner),
        stored: inner.store.stored(),
    }
}

fn hearing_offers<M: Medium>(inner: &Arc<Inner<M>>) -> JoinSet<()> {
    let mut offers = JoinSet::new();
    for Seated { key: member, .. } in inner.halo.members().others(inner.halo.me()) {
        let mut link = inner.halo.link_changes(&member);
        let mut lanes = inner.halo.told_lanes(&member);
        let inner = inner.clone();
        offers.spawn(async move {
            loop {
                let changed = tokio::select! {
                    linked = link.changed() => linked,
                    told = lanes.changed() => told,
                };
                if changed.is_err() {
                    return;
                }
                inner.wake(&Wake::Member(&member));
            }
        });
    }
    offers
}

async fn waking<M: Medium>(inner: Arc<Inner<M>>, mut heard: Heard) {
    loop {
        let wake = tokio::select! {
            seated = heard.members.changed() => seated.map(|()| Wake::Members),
            served = heard.served.changed() => served.map(|()| Wake::Served),
            stored = heard.stored.changed() => match stored {
                Ok(()) => {
                    inner.stored();
                    continue;
                }
                Err(closed) => Err(closed),
            },
            lost = inner.store.lost() => {
                inner.lost(lost);
                continue;
            }
        };
        let Ok(wake) = wake else {
            return;
        };
        match &wake {
            Wake::Members => heard.offers = hearing_offers(&inner),
            Wake::Served | Wake::Storages | Wake::Member(_) => {}
        }
        inner.wake(&wake);
    }
}

async fn unstaging<M: Medium>(inner: Arc<Inner<M>>, mut applied: watch::Receiver<u64>) {
    while applied.changed().await.is_ok() {
        let height = *applied.borrow_and_update();
        let unstager = inner.clone();
        let _ = disk::cpus::spawn_computing(move || unstager.unstage(height)).await;
    }
}

async fn serving<M: Medium>(inner: Arc<Inner<M>>, serving: NonZeroUsize) {
    let serving = Arc::new(Semaphore::new(serving.get()));
    loop {
        let Ok(permit) = serving.clone().acquire_owned().await else {
            return;
        };
        let Some(inbound) = inner.lane.accept().await else {
            return;
        };
        let store = inner.store.clone();
        let attempt = inner.transfers.serving();
        let adopter = inner.clone();
        tokio::spawn(async move {
            let from = inbound.from.clone();
            adopter.adopt_asked(&inbound.meta).await;
            let answered = answer(&store, inbound, |id| adopter.passed_on(id)).await;
            let outcome = match &answered {
                Ok(()) => Outcome::Completed,
                Err(error) => error.outcome(),
            };
            attempt.finish(outcome);
            if let Err(reason) = answered {
                tracing::debug!(target: "ducktape::blob", %from, reason = reason.reason(), "the node did not give a blob");
            }
            drop(permit);
        });
    }
}

fn unopened(error: &halo::Error) -> TransferFailure {
    match error {
        halo::Error::Refused {
            reason: halo::Refusal::Unbound,
            ..
        } => TransferFailure::Unbound,
        _ => TransferFailure::Unanswered("unopened"),
    }
}

async fn read_answer<S: AsyncRead + Unpin>(stream: &mut S) -> Result<Answer, &'static str> {
    let len = stream.read_u32_le().await.map_err(|_| "cut")? as usize;
    if len > ANSWER_BYTES {
        return Err("malformed");
    }
    let mut bytes = vec![0; len];
    stream.read_exact(&mut bytes).await.map_err(|_| "cut")?;
    abi::decode(&bytes).map_err(|_| "malformed")
}

async fn write_answer<S: AsyncWrite + Unpin>(
    stream: &mut S,
    answer: &Answer,
) -> Result<(), &'static str> {
    let bytes = abi::encode(answer);
    stream
        .write_u32_le(bytes.len() as u32)
        .await
        .map_err(|_| "broken")?;
    stream.write_all(&bytes).await.map_err(|_| "broken")
}

async fn answer<S, F>(
    store: &Blobs,
    inbound: Inbound<S>,
    elsewhere: impl FnOnce(BlobId) -> F,
) -> Result<(), TransferFailure>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: Future<Output = Option<Vec<u8>>>,
{
    let Inbound {
        meta, mut stream, ..
    } = inbound;
    let ask: Ask = abi::decode(&meta).map_err(|_| "malformed")?;
    let (id, offset) = (ask.id, ask.offset);
    let reading = store.clone();
    let opened = disk::cpus::spawn_computing(move || reading.reader(&id, offset)).await;
    let opened = opened.map_err(|_| "unread")?.map_err(|_| "unread")?;
    let Some(mut reader) = opened else {
        return passed_on(&mut stream, offset, elsewhere(id).await).await;
    };
    let len = reader.framed_len();
    if offset > len {
        write_answer(&mut stream, &Answer::Lacks).await?;
        return Err(TransferFailure::OffsetPastEnd);
    }
    write_answer(&mut stream, &Answer::Have { len }).await?;
    loop {
        let read = disk::cpus::spawn_computing(move || {
            let piece = reader.piece();
            (piece, reader)
        });
        let (piece, back) = read.await.map_err(|_| "unread")?;
        reader = back;
        let Some(piece) = piece.map_err(|_| "unread")? else {
            break;
        };
        stream.write_all(&piece).await.map_err(|_| "broken")?;
    }
    stream
        .shutdown()
        .await
        .map_err(|_| TransferFailure::Failed("broken"))
}

/// Gives a member a body this node keeps none of, as it got it, or says it lacks it.
async fn passed_on<S: AsyncWrite + Unpin>(
    stream: &mut S,
    offset: u64,
    framed: Option<Vec<u8>>,
) -> Result<(), TransferFailure> {
    let Some(framed) = framed else {
        write_answer(stream, &Answer::Lacks).await?;
        return Err(TransferFailure::Unserved);
    };
    let len = framed.len() as u64;
    let rest = usize::try_from(offset).ok().and_then(|at| framed.get(at..));
    let Some(rest) = rest else {
        write_answer(stream, &Answer::Lacks).await?;
        return Err(TransferFailure::OffsetPastEnd);
    };
    write_answer(stream, &Answer::Have { len }).await?;
    stream.write_all(rest).await.map_err(|_| "broken")?;
    stream
        .shutdown()
        .await
        .map_err(|_| TransferFailure::Failed("broken"))
}

#[cfg(test)]
mod tests;
