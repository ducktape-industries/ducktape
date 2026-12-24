// The node's blob store: zstd records in append-only segments, a blob over a segment as its own file
// of zstd frames, and older builds' one file per blob until a commit moves it in. Bytes are checked
// against their id once, as they are kept or moved in; a record's read checks only its checksums.

mod frames;
mod lacks;
mod pack;
#[cfg(test)]
mod packing_tests;
mod retention;
mod rows;
mod segments;
#[cfg(test)]
mod sweep_tests;
pub mod stows;
mod tidier;
mod unsettled;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(test, feature = "testkit"))]
use std::sync::mpsc;
use std::sync::{
    Arc, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak,
};
use std::time::{Duration, Instant};

use abi::{Blob, BlobHeader, BlobId, HashKind, Refusal, reason};
use disk::{Damage, table_damage, unreadable};
use tokio::sync::watch;

use crate::contract::Entry;
use crate::{Collision, Hasher, frame, header, id_of, is_kind, name_of, parse, parse_header};
use lacks::Lacks;
use rows::Writer;
use segments::{Copier, Flush, Hit, Left, Log, Plan, Round};
use stows::Stows;

use pack::Refitted;
pub use pack::{Packed, Packer};
use retention::Claim;
pub use retention::{Names, Retaining, Retention};
pub use tidier::{Tidied, Tidier};
pub use unsettled::{Listed, Unsettled};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("blob store io: {0}")]
    Io(#[from] std::io::Error),
    #[error("blob {0:?} is corrupt on disk: {1}")]
    Corrupt(BlobId, String),
    #[error("the bytes given for blob {0:?} do not hash to it")]
    Misnamed(BlobId),
    #[error(transparent)]
    Collision(#[from] Collision),
    #[error("blob index: {0}")]
    Index(fluent31::Error),
    #[error("blob index: a write broke off, and none lands until the store is opened again: {0}")]
    IndexBroken(String),
    #[error("the state a block committed does not say what it names: {0}")]
    Unread(String),
}

impl From<fluent31::Error> for Error {
    fn from(error: fluent31::Error) -> Error {
        Error::Index(error)
    }
}

impl Error {
    pub fn begins_again(&self) -> bool {
        let damage = index_error(self).map(table_damage);
        damage == Some(Damage::Found)
    }
}

fn index_error(error: &Error) -> Option<&fluent31::Error> {
    match error {
        Error::Index(error) => Some(error),
        Error::Io(_)
        | Error::Corrupt(..)
        | Error::Misnamed(_)
        | Error::Collision(_)
        | Error::IndexBroken(_)
        | Error::Unread(_) => None,
    }
}

fn reopened<T>(open: impl Fn() -> Result<T>) -> Result<T> {
    disk::reopened(open, index_error)
}

pub type Result<T> = std::result::Result<T, Error>;

pub const SEGMENT_BYTES: u64 = 16 << 20;
pub const FRAME_BYTES: u64 = 1 << 20;
/// How many released blobs one round of the sweep takes, and so how many a block that names one of
/// them again may wait for.
const SWEEP_PAGE: usize = 256;

const SEGMENTS: &str = "seg";
const FRAMED: &str = "big";
const HELD: &str = ".held";
const HEADS: &str = "heads";
const STAGING: &str = ".staging";
const PARTIAL: &str = ".partial";
const FRAMING: &str = ".framing";
const INDEX: &str = "index";
pub(crate) const HEADER_BYTES: u64 = 4 << 10;

static OPEN: Mutex<BTreeMap<PathBuf, Opened>> = Mutex::new(BTreeMap::new());

struct Opened {
    shared: Weak<Shared>,
    closed: Arc<OnceLock<()>>,
}

/// What a path holds of the store this process opened there last.
enum Standing {
    /// The store, still open.
    Open(Arc<Shared>),
    /// Its last holder has let go, and the thread it did so on is still closing it.
    Closing(Arc<OnceLock<()>>),
    /// Nothing: it has closed, or its directory was moved aside.
    Absent,
}

/// The lock of a store's directory, let go only once the rest of the store has closed.
struct DirLock {
    file: fs::File,
    closed: Arc<OnceLock<()>>,
}

impl Drop for DirLock {
    fn drop(&mut self) {
        at_a_close();
        let _ = self.file.unlock();
        let _ = self.closed.set(());
    }
}

impl Opened {
    fn standing(&self, dir: &Path) -> Standing {
        let Some(shared) = self.shared.upgrade() else {
            return match self.closed.get() {
                Some(()) => Standing::Absent,
                None => Standing::Closing(self.closed.clone()),
            };
        };
        match same_file(&shared.held.file, &dir.join(HELD)) {
            true => Standing::Open(shared),
            false => Standing::Absent,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Promoted {
    pub looking: Duration,
    pub encoding: Duration,
    pub large: Duration,
    pub writing: Duration,
    pub rolling: Duration,
    pub waiting: Duration,
    pub syncing: Duration,
}

/// Named blobs a store lacks, by id, and the last id it looked at while more may follow.
#[derive(Debug)]
pub struct LackedPage {
    pub ids: Vec<BlobId>,
    pub next: Option<BlobId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub segments: u64,
    pub segment_bytes: u64,
    pub live_bytes: u64,
    pub dead_bytes: u64,
    pub records: u64,
    pub framed_files: u64,
    pub framed_bytes: u64,
}

#[derive(Clone, Default)]
pub struct Stage {
    framed: imbl::OrdMap<BlobId, Arc<[u8]>>,
}

impl Stage {
    pub fn put(
        &mut self,
        hash: HashKind,
        kind: &str,
        body: &[u8],
    ) -> std::result::Result<BlobId, Refusal> {
        let framed = frame(kind, body)?;
        let id = id_of(hash, &framed)?;
        let unstaged = !self.framed.contains_key(&id);
        if unstaged {
            self.framed.insert(id, framed.into());
        }
        Ok(id)
    }

    pub fn get(&self, id: &BlobId) -> Option<&[u8]> {
        self.framed.get(id).map(|framed| &framed[..])
    }

    /// Adds a body read from a storage for one query; its reader checked it against its id.
    pub fn lend(&mut self, id: BlobId, framed: Vec<u8>) {
        self.framed.insert(id, framed.into());
    }

    pub fn retain(&mut self, keep: impl Fn(&BlobId) -> bool) {
        self.framed = self
            .framed
            .iter()
            .filter(|(id, _)| keep(id))
            .map(|(id, framed)| (*id, framed.clone()))
            .collect();
    }

    pub fn ids(&self) -> impl Iterator<Item = &BlobId> {
        self.framed.keys()
    }

    pub fn is_empty(&self) -> bool {
        self.framed.is_empty()
    }
}

#[derive(Clone, Copy, Debug)]
struct Sizes {
    segment: u64,
    frame: u64,
}

#[derive(Clone)]
pub struct Blobs {
    shared: Arc<Shared>,
}

/// The blobs kept each in a file of its own: how many, and their bytes, as they come and go.
#[derive(Clone, Copy, Default)]
struct FramedFiles {
    files: u64,
    bytes: u64,
}

impl FramedFiles {
    fn listed(dir: &Path) -> io::Result<FramedFiles> {
        let mut framed = FramedFiles::default();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let names_a_blob = entry.file_name().to_str().and_then(named).is_some();
            if names_a_blob {
                framed.came(entry.metadata()?.len());
            }
        }
        Ok(framed)
    }

    fn came(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }

    fn went(&mut self, bytes: u64) {
        self.files -= 1;
        self.bytes -= bytes;
    }
}

struct Shared {
    dir: PathBuf,
    retention: Retention,
    unsettled: Unsettled,
    stows: Arc<Stows>,
    sizes: Sizes,
    /// Whose turn at the log is next.
    turn: Mutex<()>,
    log: RwLock<Log>,
    lacks: Lacks,
    framed: Mutex<FramedFiles>,
    copier: Mutex<Copier>,
    moving: Mutex<Moving>,
    partials: AtomicU64,
    stored: watch::Sender<()>,
    held: DirLock,
    #[cfg(any(test, feature = "testkit"))]
    gate: Mutex<Option<Armed>>,
    #[cfg(any(test, feature = "testkit"))]
    sweep_gate: Mutex<Option<Armed>>,
    /// The room the disk has left, where a test says it.
    #[cfg(any(test, feature = "testkit"))]
    room: Mutex<Option<u64>>,
    #[cfg(test)]
    asking: Mutex<Option<mpsc::SyncSender<()>>>,
}

#[cfg(any(test, feature = "testkit"))]
struct Armed {
    reached: mpsc::SyncSender<()>,
    go: mpsc::Receiver<()>,
    on: std::thread::ThreadId,
}

#[cfg(any(test, feature = "testkit"))]
pub struct CopyGate {
    reached: mpsc::Receiver<()>,
    _go: mpsc::SyncSender<()>,
}

#[cfg(any(test, feature = "testkit"))]
impl CopyGate {
    pub fn reached(&self) {
        self.reached
            .recv()
            .expect("a round reaches the gate before the store lets go of it");
    }
}

#[derive(Default)]
struct Moving {
    listing: Option<fs::ReadDir>,
    ended: bool,
    waiting: Option<Legacy>,
}

struct Legacy {
    id: BlobId,
    path: PathBuf,
    len: u64,
}

struct Partial {
    path: PathBuf,
}

enum Moved {
    Logged(segments::Record),
    Framed(Partial),
}

enum Found<T> {
    Held(T),
    Legacy,
}

pub struct Reader {
    store: Blobs,
    len: u64,
    at: u64,
    ahead: Option<Vec<u8>>,
    pieces: Pieces,
}

enum Pieces {
    Whole(Vec<u8>),
    Legacy(fs::File),
    Frames(frames::Frames),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Unpacked {
    pub written: u64,
    pub unread: u64,
}

struct Unfit {
    logged: segments::Logged,
    framed: Vec<u8>,
    read: u64,
}

impl Blobs {
    pub fn open(dir: &Path) -> Result<Blobs> {
        let sizes = Sizes {
            segment: SEGMENT_BYTES,
            frame: FRAME_BYTES,
        };
        Blobs::sized(dir, sizes)
    }

    fn sized(dir: &Path, sizes: Sizes) -> Result<Blobs> {
        fs::create_dir_all(dir)?;
        let dir = fs::canonicalize(dir)?;
        let mut open = loop {
            let open = OPEN.lock().expect("the open stores are never poisoned");
            let standing = open
                .get(&dir)
                .map_or(Standing::Absent, |last| last.standing(&dir));
            match standing {
                Standing::Open(shared) => return Ok(Blobs { shared }),
                Standing::Closing(closed) => {
                    drop(open);
                    at_a_close();
                    closed.wait();
                }
                Standing::Absent => break open,
            }
        };
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(HELD))?;
        file.try_lock().map_err(|refused| match refused {
            fs::TryLockError::Error(error) => error,
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("another process holds the blob store at {}", dir.display()),
            ),
        })?;
        let closed = Arc::new(OnceLock::new());
        let held = DirLock {
            file,
            closed: closed.clone(),
        };
        let framing = dir.join(FRAMING);
        gone(fs::remove_dir_all(&framing))?;
        fs::create_dir_all(&framing)?;
        let (log, copier) = reopened(|| {
            Log::open(
                &dir.join(SEGMENTS),
                &dir.join(HEADS),
                &dir.join(FRAMED),
                &dir.join(INDEX),
                sizes.segment,
                sizes.frame,
            )
        })?;
        let retention = Retention::open(&dir)?;
        let unsettled = Unsettled::open(&dir)?;
        let stows = Arc::new(Stows::open(&dir)?);
        let shared = Arc::new(Shared {
            dir: dir.clone(),
            retention,
            unsettled,
            stows,
            sizes,
            turn: Mutex::default(),
            lacks: Lacks::new(log.index()),
            log: RwLock::new(log),
            framed: Mutex::new(FramedFiles::listed(&dir.join(FRAMED))?),
            copier: Mutex::new(copier),
            moving: Mutex::default(),
            partials: AtomicU64::new(0),
            held,
            stored: watch::Sender::new(()),
            #[cfg(any(test, feature = "testkit"))]
            gate: Mutex::default(),
            #[cfg(any(test, feature = "testkit"))]
            sweep_gate: Mutex::default(),
            #[cfg(any(test, feature = "testkit"))]
            room: Mutex::default(),
            #[cfg(test)]
            asking: Mutex::default(),
        });
        open.retain(|_, last| last.closed.get().is_none());
        let opened = Opened {
            shared: Arc::downgrade(&shared),
            closed,
        };
        open.insert(dir, opened);
        Ok(Blobs { shared })
    }

    /// The log alone, to change it. A block takes this lock, so no other thread may hold it across a
    /// disk write or a sync: every block would wait for that write.
    fn log(&self) -> RwLockWriteGuard<'_, Log> {
        let _turn = self.turn();
        self.shared
            .log
            .write()
            .expect("the blob log is never poisoned")
    }

    /// The log shared with every other reader: a lookup waits for a change, never for a lookup.
    fn reading(&self) -> RwLockReadGuard<'_, Log> {
        let _turn = self.turn();
        self.shared
            .log
            .read()
            .expect("the blob log is never poisoned")
    }

    /// Whoever waits for the log has the next turn at it: neither a stream of readers nor a thread
    /// that takes it row after row goes before a block that asked meanwhile.
    fn turn(&self) -> MutexGuard<'_, ()> {
        self.shared
            .turn
            .lock()
            .expect("the blob log's turn is never poisoned")
    }

    fn locked(&self, waiting: &mut Duration) -> RwLockWriteGuard<'_, Log> {
        self.waited(waiting, || self.log())
    }

    fn waited<G>(&self, waiting: &mut Duration, lock: impl FnOnce() -> G) -> G {
        let asked = Instant::now();
        #[cfg(test)]
        {
            let asking = self
                .shared
                .asking
                .lock()
                .expect("the lock probe is never poisoned")
                .take();
            if let Some(asking) = asking {
                let _ = asking.send(());
            }
        }
        let guard = lock();
        *waiting += asked.elapsed();
        guard
    }

    fn dir(&self) -> &Path {
        &self.shared.dir
    }

    pub fn link(&self, to: &Path) -> Result<()> {
        let appended = self.reading().appended();
        Blobs::linked(self.dir(), to, &appended)?;
        self.retention().fork_to(to)?;
        self.shared.unsettled.fork_to(to)?;
        self.shared.stows.fork_to(to)
    }

    fn linked(from: &Path, to: &Path, appended: &[PathBuf]) -> Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            let skipped = name.to_string_lossy().starts_with('.')
                || name == INDEX
                || name == retention::DIR
                || name == unsettled::DIR
                || name == stows::DIR;
            if skipped {
                continue;
            }
            let path = entry.path();
            let target = to.join(&name);
            if entry.file_type()?.is_dir() {
                Blobs::linked(&path, &target, appended)?;
                continue;
            }
            match appended.contains(&path) {
                true => fs::copy(&path, &target).map(drop)?,
                false => fs::hard_link(&path, &target)?,
            }
        }
        Ok(())
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn gate_copies(&self) -> CopyGate {
        armed(&self.shared.gate)
    }

    /// Stops the next page of the sweep once it has decided what leaves, before anything does.
    #[cfg(any(test, feature = "testkit"))]
    pub fn gate_sweeps(&self) -> CopyGate {
        armed(&self.shared.sweep_gate)
    }

    /// The store takes the disk to have this room left from here on.
    #[cfg(any(test, feature = "testkit"))]
    pub fn give_room(&self, bytes: u64) {
        *self.shared.room.lock().expect("a test holds the room") = Some(bytes);
    }

    /// The bytes the disk has left. Where the system does not say, holds keep whatever they ask.
    fn room(&self) -> Result<u64> {
        #[cfg(any(test, feature = "testkit"))]
        if let Some(given) = *self.shared.room.lock().expect("a test holds the room") {
            return Ok(given);
        }
        let space = disk::space(self.dir())?;
        Ok(space.map_or(u64::MAX, |space| space.available))
    }

    /// The bytes a blob takes on the disk, none once it is gone.
    fn weighs(&self, id: &BlobId) -> Result<u64> {
        if let Some(bytes) = self.reading().weighs(id)? {
            return Ok(bytes);
        }
        let framed = size_of(&self.framed_path(id))?;
        let file = framed.map_or_else(|| size_of(&self.legacy(id)), |len| Ok(Some(len)))?;
        Ok(file.unwrap_or(0))
    }

    fn copied(&self) {
        #[cfg(any(test, feature = "testkit"))]
        passed(&self.shared.gate);
    }

    fn decided(&self) {
        #[cfg(any(test, feature = "testkit"))]
        passed(&self.shared.sweep_gate);
    }

    fn legacy(&self, id: &BlobId) -> PathBuf {
        self.dir().join(name_of(id))
    }

    fn framed_path(&self, id: &BlobId) -> PathBuf {
        self.dir().join(FRAMED).join(name_of(id))
    }

    fn found(&self, id: &BlobId) -> Result<Option<Found<Hit>>> {
        self.found_by(id, || self.reading(), |log| log.hit(id))
    }

    fn known(&self, id: &BlobId) -> Result<Option<Found<BlobHeader>>> {
        self.found_by(id, || self.reading(), |log| log.header(id))
    }

    fn found_by<'a, T>(
        &'a self,
        id: &BlobId,
        mut lock: impl FnMut() -> RwLockReadGuard<'a, Log>,
        look: impl Fn(&Log) -> Result<Option<T>>,
    ) -> Result<Option<Found<T>>> {
        let held = look(&lock())?;
        if let Some(held) = held {
            return Ok(Some(Found::Held(held)));
        }
        if self.legacy(id).is_file() {
            return Ok(Some(Found::Legacy));
        }
        let held = look(&lock())?;
        Ok(held.map(Found::Held))
    }

    pub fn retention(&self) -> &Retention {
        &self.shared.retention
    }

    pub fn unsettled(&self) -> &Unsettled {
        &self.shared.unsettled
    }

    pub fn stows(&self) -> &Arc<Stows> {
        &self.shared.stows
    }

    pub fn has(&self, id: &BlobId) -> Result<bool> {
        Ok(here(self.known(id))?.is_some())
    }

    pub fn lacked_among(&self, after: Option<BlobId>, most: u64) -> Result<Option<LackedPage>> {
        let lacks = &self.shared.lacks;
        if !lacks.listed()? {
            return Ok(None);
        }
        let most = usize::try_from(most).unwrap_or(usize::MAX);
        let named = lacks.among(after.as_ref(), most)?;
        let next = named.last().copied().filter(|_| named.len() == most);
        let (came, ids) = self.held_among(&named)?;
        if !came.is_empty() {
            let turn = lacks.turn();
            let (kept, _) = self.kept_among(&came)?;
            turn.move_rows(&[], &kept)?;
        }
        Ok(Some(LackedPage { ids, next }))
    }

    fn held_among(&self, ids: &[BlobId]) -> Result<(Vec<BlobId>, Vec<BlobId>)> {
        let mut held = Vec::new();
        let mut lacked = Vec::new();
        for id in ids {
            match self.has(id)? {
                true => held.push(*id),
                false => lacked.push(*id),
            }
        }
        Ok((held, lacked))
    }

    fn kept_among(&self, ids: &[BlobId]) -> Result<(Vec<BlobId>, Vec<BlobId>)> {
        let (held, lacked) = self.held_among(ids)?;
        if !held.is_empty() {
            self.sync(Writer::Block)?;
        }
        Ok((held, lacked))
    }

    pub fn list_lacked(&self, lacked: &[BlobId]) -> Result<()> {
        self.sync(Writer::Block)?;
        self.shared.lacks.turn().list(lacked)
    }

    pub fn unlist_lacked(&self) -> Result<()> {
        self.shared.lacks.turn().unlist()
    }

    pub fn renamed(&self, named: &[BlobId], unnamed: &[BlobId]) -> Result<()> {
        let turn = self.shared.lacks.turn();
        let (_, lacked) = self.kept_among(named)?;
        let mut forgotten = Vec::new();
        for id in unnamed {
            if turn.holds(id)? {
                forgotten.push(*id);
            }
        }
        turn.move_rows(&lacked, &forgotten)
    }

    pub fn usage(&self) -> Result<Usage> {
        let mut usage = self.reading().usage()?;
        let framed = *self.framed_files();
        usage.framed_files = framed.files;
        usage.framed_bytes = framed.bytes;
        Ok(usage)
    }

    fn framed_files(&self) -> MutexGuard<'_, FramedFiles> {
        self.shared
            .framed
            .lock()
            .expect("the framed files' count is never poisoned")
    }

    fn frame(&self, id: &BlobId, partial: &Path) -> Result<()> {
        let path = self.framed_path(id);
        let replaced = size_of(&path)?;
        let bytes = fs::metadata(partial)?.len();
        fs::rename(partial, path)?;
        let mut framed = self.framed_files();
        if let Some(replaced) = replaced {
            framed.went(replaced);
        }
        framed.came(bytes);
        Ok(())
    }

    pub fn holds_named(&self, name: &str) -> Result<bool> {
        match named(name) {
            Some(id) => self.has(&id),
            None => Ok(false),
        }
    }

    pub fn write(&self, id: &BlobId, framed: &[u8]) -> Result<()> {
        let named = id_of(id.kind(), framed)? == *id;
        if !named {
            return Err(Error::Misnamed(*id));
        }
        if self.sound(id)? {
            self.log().undoom(id)?;
            return self.sync(Writer::Block);
        }
        self.keep(*id, framed)?;
        self.sync(Writer::Block)
    }

    fn keep(&self, id: BlobId, framed: &[u8]) -> Result<()> {
        let over = framed.len() as u64 > self.shared.sizes.segment;
        if over {
            let partial = self.framed_partial(id, framed, framed.len() as u64)?;
            return self.publish_framed(&mut self.log(), id, &partial);
        }
        let record = segments::record(id, framed, self.shared.sizes.frame)?;
        self.log().log(&record)
    }

    /// Deletes a page of what blocks marked released and no hold keeps, then of the oldest that holds
    /// do keep where all of it outweighs the room the disk has left; whether another page may be due.
    /// Holds are for others, who may be any number and never end, so the bound is this disk's own.
    fn sweep(&self) -> Result<bool> {
        let retention = self.retention();
        let freed = self.log().freed(SWEEP_PAGE);
        let due = retention.claim(SWEEP_PAGE, &freed)?;
        if due.map_or(Ok(false), |claim| self.let_go(claim))? {
            return Ok(true);
        }
        let weighed = retention.weigh(SWEEP_PAGE, |id| self.weighs(id))?;
        let outgrown = retention.claim_over(self.room()?, SWEEP_PAGE)?;
        let more = outgrown.map_or(Ok(false), |claim| self.let_go(claim))?;
        Ok(more || !weighed)
    }

    /// Deletes a claimed page; whether it was a full one. The state a block committed decides what goes,
    /// and the mark is only a hint: marks stay on blobs named again since, so deleting by the mark alone
    /// deletes blobs in use, and nothing brings them back. A blob another is stored as a delta of stays
    /// until the last such one goes, and then the state is asked again. A blob whose bytes read leaves
    /// the store here and nowhere else.
    fn let_go(&self, claim: Claim<'_>) -> Result<bool> {
        let (named, unnamed) = claim.asked()?;
        self.decided();
        for id in &named {
            self.log().undoom(id)?;
        }
        for (id, error) in self.remove_page(&unnamed)? {
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_unlink_failed",
                reason = "remove_failed",
                blob = ?id,
                %error,
                "a released blob stays on disk"
            );
        }
        let full = claim.len() == SWEEP_PAGE;
        claim.unmark()?;
        Ok(full)
    }

    #[cfg(test)]
    fn remove(&self, id: &BlobId) -> Result<()> {
        match self.remove_page(&[*id])?.pop() {
            Some((_, error)) => Err(error),
            None => Ok(()),
        }
    }

    /// Deletes these and returns once a stop brings none back: a file whose folder was not synced can
    /// return after its mark is dropped, and then nothing deletes it any more.
    fn remove_page(&self, ids: &[BlobId]) -> Result<Vec<(BlobId, Error)>> {
        let mut left = BTreeSet::new();
        let failed = ids
            .iter()
            .filter_map(|id| {
                let taken = self.take_out(id, &mut left);
                taken.err().map(|error| (*id, error))
            })
            .collect();
        for folder in &left {
            synced_dir(folder)?;
        }
        self.sync(Writer::Store)?;
        Ok(failed)
    }

    /// Takes a blob out of the log and removes the file it may have of its own, naming the folder that
    /// file `left`.
    fn take_out(&self, id: &BlobId, left: &mut BTreeSet<PathBuf>) -> Result<()> {
        let mut log = self.log();
        let framed = self.framed_path(id).is_file();
        let legacy = self.legacy(id);
        let only_legacy = !framed && !log.holds(id)? && legacy.is_file();
        log.bury(id)?;
        if only_legacy {
            log.bury_legacy(id)?;
        }
        let aside = match framed {
            true => Some(self.set_aside(id, &self.framed_path(id))?),
            false => None,
        };
        drop(log);
        if let Some(aside) = aside {
            left.insert(self.dir().join(FRAMED));
            gone(fs::remove_file(aside))?;
        }
        match fs::remove_file(legacy) {
            Ok(()) => {
                left.insert(self.dir().to_path_buf());
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Moves a framed file off its path under the log's lock, so the same blob written again meanwhile
    /// is not the file deleted; an open empties the folder it goes to.
    fn set_aside(&self, id: &BlobId, path: &Path) -> Result<PathBuf> {
        let aside = self.partial_path(id);
        if let Some(bytes) = size_of(path)? {
            fs::rename(path, &aside)?;
            let framed = path == self.framed_path(id);
            if framed {
                self.framed_files().went(bytes);
            }
        }
        Ok(aside)
    }

    fn partial_path(&self, id: &BlobId) -> PathBuf {
        let n = self.shared.partials.fetch_add(1, Ordering::Relaxed);
        self.dir()
            .join(FRAMING)
            .join(format!("{}.{n}{PARTIAL}", name_of(id)))
    }

    pub fn promote(&self, stage: Stage) -> Result<Promoted> {
        let mut promoted = Promoted::default();
        let mut records = Vec::new();
        let mut again = Vec::new();
        for (id, framed) in stage.framed {
            let waited_before = promoted.waiting;
            let looked = Instant::now();
            let held = here(self.found_by(
                &id,
                || self.waited(&mut promoted.waiting, || self.reading()),
                |log| log.header(&id),
            ))?
            .is_some();
            let waited = promoted.waiting - waited_before;
            promoted.looking += looked.elapsed().saturating_sub(waited);
            if held {
                again.push(id);
                continue;
            }
            let over = framed.len() as u64 > self.shared.sizes.segment;
            match over {
                true => self.promote_large(id, &framed, &mut promoted)?,
                false => {
                    let began = Instant::now();
                    records.push(segments::record(id, &framed, self.shared.sizes.frame)?);
                    promoted.encoding += began.elapsed();
                }
            }
        }
        let mut log = self.locked(&mut promoted.waiting);
        for id in &again {
            log.undoom(id)?;
        }
        log.rolled();
        let began = Instant::now();
        for record in &records {
            log.log(record)?;
        }
        let rolled = log.rolled();
        drop(log);
        promoted.writing += began.elapsed().saturating_sub(rolled);
        promoted.rolling += rolled;
        let flush = self.locked(&mut promoted.waiting).dirty(Writer::Block)?;
        let began = Instant::now();
        self.flush_dirty(flush)?;
        promoted.syncing += began.elapsed();
        Ok(promoted)
    }

    fn promote_large(&self, id: BlobId, framed: &[u8], promoted: &mut Promoted) -> Result<()> {
        let began = Instant::now();
        let partial = self.framed_partial(id, framed, framed.len() as u64)?;
        promoted.large += began.elapsed();
        let mut log = self.locked(&mut promoted.waiting);
        let began = Instant::now();
        self.publish_framed(&mut log, id, &partial)?;
        promoted.syncing += began.elapsed();
        Ok(())
    }

    pub fn tidy(&self) -> Result<Tidied> {
        let whole = self.shared.sizes.segment;
        let mut copier = self
            .shared
            .copier
            .lock()
            .expect("the copy stream is never poisoned");
        let worn = {
            let log = self.reading();
            let mut worn = log.worn(SWEEP_PAGE);
            worn.retain(|n| *n != log.active());
            worn
        };
        let into_worn = copier.active().is_some_and(|n| worn.contains(&n));
        if into_worn {
            copier.roll()?;
        }
        let (plans, batch) = {
            let mut moving = self
                .shared
                .moving
                .lock()
                .expect("the legacy listing is never poisoned");
            let waiting = moving.waiting.take_if(|_| !worn.is_empty());
            match waiting {
                Some(legacy) => (Vec::new(), vec![legacy]),
                None => {
                    let mut budget = whole;
                    let mut plans = Vec::new();
                    for n in worn {
                        if budget == 0 {
                            break;
                        }
                        let Some(plan) = self.plan(n, budget)? else {
                            continue;
                        };
                        planned();
                        budget = budget.saturating_sub(plan.bytes);
                        let leaves_records = !plan.drains;
                        plans.push(plan);
                        if leaves_records {
                            break;
                        }
                    }
                    let batch = self.legacy_batch(&mut moving, budget, whole)?;
                    (plans, batch)
                }
            }
        };
        let mut round = Round::default();
        let mut framed = Vec::new();
        let copied = self.copy(plans, batch, &mut copier, &mut round, &mut framed);
        let written = copier.appended();
        if let Err(error) = copied {
            self.log().strays(round, &mut copier)?;
            for (_, partial) in framed {
                let _ = fs::remove_file(&partial.path);
            }
            return Err(error);
        }
        self.copied();
        let landed = self.landed(round, &mut copier)?;
        let retired = landed.retired;
        let mut moved = landed.moved;
        let mut dropped = Vec::new();
        let mut published = Vec::new();
        for (legacy, partial) in framed {
            let mut log = self.log();
            let fresh = legacy.path.is_file() && !log.holds(&legacy.id)?;
            match fresh {
                true => {
                    self.frame(&legacy.id, &partial.path)?;
                    published.push(legacy.path);
                }
                false => {
                    dropped.push(partial.path);
                    if log.holds(&legacy.id)? {
                        log.leave(&legacy.path)?;
                        moved += 1;
                    }
                }
            }
        }
        self.sync(Writer::Store)?;
        drop(copier);
        self.clear_left()?;
        for path in dropped {
            gone(fs::remove_file(path))?;
        }
        if !published.is_empty() {
            synced_dir(&self.dir().join(FRAMED))?;
        }
        let moved = moved + published.len() as u64;
        for path in published {
            gone(fs::remove_file(path))?;
        }
        Ok(Tidied {
            copied: written,
            moved,
            retired,
        })
    }

    fn plan(&self, n: u64, budget: u64) -> Result<Option<Plan>> {
        let here = self.segment_here(n)?;
        if !here {
            return Ok(None);
        }
        Plan::read(&|| self.reading(), n, budget, self.shared.sizes.segment).map(Some)
    }

    fn segment_here(&self, n: u64) -> Result<bool> {
        let file = self.reading().file(n);
        match file {
            Ok(_) => Ok(true),
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                self.lose_segment(n)?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    fn lose_segment(&self, n: u64) -> Result<()> {
        tracing::error!(
            target: "ducktape::blobs",
            event = "blob_segment_gone",
            segment = n,
            "a blob segment's file is gone; the blobs it held are not here until they are given again"
        );
        let held = self.reading().held_in(n)?;
        for id in held {
            let record = self.reading().record_in(n, &id)?;
            if let Some((logged, _)) = record {
                self.lose_logged(&id, &logged)?;
            }
        }
        segments::retire(&|| self.log(), n)
    }

    fn copy(
        &self,
        plans: Vec<Plan>,
        batch: Vec<Legacy>,
        copier: &mut Copier,
        round: &mut Round,
        framed: &mut Vec<(Legacy, Partial)>,
    ) -> Result<()> {
        for plan in plans {
            plan.copy(copier, round)?;
        }
        for legacy in batch {
            match self.moved(&legacy) {
                Ok(Some(Moved::Logged(record))) => round.moved(copier, record, legacy.path)?,
                Ok(Some(Moved::Framed(partial))) => framed.push((legacy, partial)),
                Ok(None) | Err(Error::Corrupt(..) | Error::Collision(_)) => {}
                Err(error) => return Err(error),
            }
        }
        copier.sync()
    }

    fn sync(&self, by: Writer) -> Result<()> {
        let flush = self.log().dirty(by)?;
        self.flush_dirty(flush)
    }

    fn flush_dirty(&self, flush: Flush) -> Result<()> {
        let synced = synced_files(&flush.files, flush.made(), &self.dir().join(SEGMENTS));
        if let Err(error) = synced {
            flush.put_back();
            return Err(error);
        }
        self.log().synced(&flush);
        flush.write()?;
        self.shared.stored.send_replace(());
        Ok(())
    }

    /// Removes the files a flush left, a block's flush too: a block never removes one. A file goes only
    /// after the rows that stop naming it are synced: removed before that, a stop leaves an index that
    /// names bytes no disk holds.
    fn clear_left(&self) -> Result<()> {
        let left = self.log().removable()?;
        if left.is_empty() {
            return Ok(());
        }
        remove_left(&left)?;
        self.log().removed(left);
        Ok(())
    }

    fn framed_partial(&self, id: BlobId, source: impl io::Read, len: u64) -> Result<Partial> {
        let path = self.partial_path(&id);
        match frames::write(&path, id, source, len, self.shared.sizes.frame) {
            Ok(_) => Ok(Partial { path }),
            Err(error) => {
                let _ = fs::remove_file(&path);
                Err(error)
            }
        }
    }

    fn publish_framed(&self, log: &mut Log, id: BlobId, partial: &Partial) -> Result<()> {
        if log.holds(&id)? {
            return log.leave(&partial.path);
        }
        self.frame(&id, &partial.path)?;
        synced_dir(&self.dir().join(FRAMED))?;
        self.shared.stored.send_replace(());
        Ok(())
    }

    fn legacy_batch(&self, moving: &mut Moving, budget: u64, whole: u64) -> Result<Vec<Legacy>> {
        let mut batch = Vec::new();
        let mut bytes = 0u64;
        let fits = |bytes: u64, len: u64| bytes + len <= budget || (bytes == 0 && budget == whole);
        if let Some(waiting) = moving.waiting.take() {
            if !fits(bytes, waiting.len) {
                moving.waiting = Some(waiting);
                return Ok(batch);
            }
            bytes += waiting.len;
            batch.push(waiting);
        }
        while !moving.ended {
            if moving.listing.is_none() {
                moving.listing = Some(fs::read_dir(self.dir())?);
            }
            let next = moving.listing.as_mut().and_then(Iterator::next);
            let Some(entry) = next else {
                moving.ended = true;
                moving.listing = None;
                break;
            };
            let entry = entry?;
            let Some(id) = entry.file_name().to_str().and_then(named) else {
                continue;
            };
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if !meta.is_file() {
                continue;
            }
            let legacy = Legacy {
                id,
                path: entry.path(),
                len: meta.len(),
            };
            let over = !fits(bytes, legacy.len);
            if over {
                moving.waiting = Some(legacy);
                break;
            }
            bytes += legacy.len;
            batch.push(legacy);
        }
        Ok(batch)
    }

    fn moved(&self, legacy: &Legacy) -> Result<Option<Moved>> {
        let over = legacy.len > self.shared.sizes.segment;
        if over {
            let file = match fs::File::open(&legacy.path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            let partial = self.framed_partial(legacy.id, file, legacy.len)?;
            return Ok(Some(Moved::Framed(partial)));
        }
        let framed = match fs::read(&legacy.path) {
            Ok(framed) => framed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let framed = verified(&legacy.id, framed)?;
        let record = segments::legacy_record(legacy.id, &framed, self.shared.sizes.frame)?;
        Ok(Some(Moved::Logged(record)))
    }

    pub fn unpack(self) -> Result<Unpacked> {
        let ids = self.reading().ids()?;
        let mut unpacked = Unpacked::default();
        for id in ids {
            let framed = match self.framed_held(&id) {
                Ok(Some(framed)) => framed,
                Ok(None) => continue,
                Err(Error::Corrupt(..) | Error::Collision(_)) => {
                    unpacked.unread += 1;
                    continue;
                }
                Err(error) => return Err(error),
            };
            let partial = self.dir().join(format!("{}{PARTIAL}", name_of(&id)));
            let mut file = fs::File::create(&partial)?;
            file.write_all(&framed)?;
            file.sync_data()?;
            fs::rename(&partial, self.legacy(&id))?;
            unpacked.written += 1;
        }
        synced_dir(self.dir())?;
        gone(fs::remove_dir_all(self.dir().join(SEGMENTS)))?;
        gone(fs::remove_dir_all(self.dir().join(FRAMED)))?;
        gone(fs::remove_dir_all(self.dir().join(INDEX)))?;
        Ok(unpacked)
    }

    pub fn framed(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        let began = Instant::now();
        let framed = self.healed(|| self.framed_found(id));
        slow_read(id, "framed", began);
        framed
    }

    fn framed_found(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        match self.found(id)? {
            None => Ok(None),
            Some(Found::Held(hit)) => self.whole(id, hit, false),
            Some(Found::Legacy) => match legacy_framed(&self.legacy(id), id, false)? {
                Some(framed) => Ok(Some(framed)),
                None => self.framed_held(id),
            },
        }
    }

    pub fn framed_once(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        self.healed(|| self.framed_once_found(id))
    }

    fn framed_once_found(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        match self.found(id)? {
            None => Ok(None),
            Some(Found::Held(hit)) => self.whole(id, hit, true),
            Some(Found::Legacy) => match legacy_framed(&self.legacy(id), id, true)? {
                Some(framed) => Ok(Some(framed)),
                None => self.framed_held(id),
            },
        }
    }

    fn framed_held(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        let hit = self.reading().hit(id)?;
        match hit {
            None => Ok(None),
            Some(hit) => self.whole(id, hit, false),
        }
    }

    fn whole(&self, id: &BlobId, hit: Hit, once: bool) -> Result<Option<Vec<u8>>> {
        match hit {
            Hit::Logged {
                file,
                logged,
                kind,
                chain,
            } if logged.base().is_some() => {
                self.rebuilt(id, &file, &logged, &kind, &chain).map(Some)
            }
            Hit::Logged {
                file, logged, kind, ..
            } => segments::framed(&file, id, &logged, &kind, once).map(Some),
            Hit::Framed => frames::whole(&self.framed_path(id), id),
        }
    }

    pub fn get(&self, id: &BlobId) -> Result<Option<Blob>> {
        self.healed(|| {
            let Some(framed) = self.framed_found(id)? else {
                return Ok(None);
            };
            let (header, body) = parsed(id, &framed)?;
            Ok(Some(Blob {
                kind: header.kind,
                body: body.to_vec(),
            }))
        })
    }

    fn healed<T>(&self, read: impl Fn() -> Result<Option<T>>) -> Result<Option<T>> {
        loop {
            if let Some(answered) = self.undamaged(read())? {
                return Ok(answered);
            }
        }
    }

    fn undamaged<T>(&self, read: Result<T>) -> Result<Option<T>> {
        match read {
            Err(Error::Corrupt(id, why)) => {
                self.lose(&id, &why)?;
                Ok(None)
            }
            read => read.map(Some),
        }
    }

    fn sound(&self, id: &BlobId) -> Result<bool> {
        let Some(mut reader) = self.reader(id, 0)? else {
            return Ok(false);
        };
        loop {
            match reader.piece() {
                Ok(Some(_)) => {}
                Ok(None) => return Ok(true),
                Err(Error::Corrupt(..)) => return self.has(id),
                Err(error) => return Err(error),
            }
        }
    }

    fn lose(&self, id: &BlobId, why: &str) -> Result<()> {
        let record = self.reading().record(id)?;
        let lost = match record {
            Some(logged) => self.lose_record(id, &logged)?,
            None => {
                let framed = self.framed_path(id);
                let framed = self.lose_file(id, &framed, || frames::sound(&framed, id))?;
                let legacy = self.legacy(id);
                let legacy =
                    self.lose_file(id, &legacy, || legacy_framed(&legacy, id, false).map(drop))?;
                framed | legacy
            }
        };
        if lost {
            tracing::error!(target: "ducktape::blobs", event = "blob_damaged", id = %name_of(id), why, "a blob's bytes on this disk fail their checks; the blob is not here until it is given again");
            self.sync(Writer::Block)?;
        }
        Ok(())
    }

    fn lose_record(&self, id: &BlobId, logged: &segments::Logged) -> Result<bool> {
        let here = self.segment_here(logged.segment())?;
        if !here {
            return Ok(true);
        }
        let read = self.framed_held(id).and_then(|framed| match framed {
            Some(framed) => parsed(id, &framed).map(drop),
            None => Ok(()),
        });
        let bad = still_bad(read)?;
        match bad {
            true => self.lose_logged(id, logged),
            false => Ok(false),
        }
    }

    fn lose_logged(&self, id: &BlobId, logged: &segments::Logged) -> Result<bool> {
        let _turn = self.listed_as_lost(id)?;
        self.log().lose(id, logged)
    }

    fn listed_as_lost(&self, id: &BlobId) -> Result<lacks::Turn<'_>> {
        let turn = self.shared.lacks.turn();
        turn.move_rows(&[*id], &[])?;
        Ok(turn)
    }

    fn landed(&self, mut round: Round, copier: &mut Copier) -> Result<segments::Landed> {
        for (id, logged) in round.spoiled() {
            self.lose_logged(&id, &logged)?;
        }
        round.land(&|| self.log(), copier)
    }

    fn lose_file(
        &self,
        id: &BlobId,
        path: &Path,
        read: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let Some(file) = open_file(path)? else {
            return Ok(false);
        };
        let bad = still_bad(read())?;
        if !bad {
            return Ok(false);
        }
        let _turn = self.listed_as_lost(id)?;
        let mut log = self.log();
        let replaced = !same_file(&file, path);
        if replaced {
            return Ok(false);
        }
        let aside = self.set_aside(id, path)?;
        log.leave(&aside)?;
        log.told_lost(*id);
        Ok(true)
    }

    #[cfg(any(test, feature = "testkit"))]
    pub fn damage(&self, id: &BlobId) {
        let (path, end) = self.log().record_end(id);
        let mut bytes = fs::read(&path).expect("a held record's segment reads");
        bytes[end as usize - 1] ^= 1;
        fs::write(&path, bytes).expect("a segment takes a write");
    }

    pub fn stored(&self) -> watch::Receiver<()> {
        self.shared.stored.subscribe()
    }

    pub async fn lost(&self) -> BTreeSet<BlobId> {
        let losing = self.log().losing();
        loop {
            let notified = losing.notified();
            let lost = self.log().take_lost();
            if !lost.is_empty() {
                return lost;
            }
            notified.await;
        }
    }

    fn open_legacy(&self, id: &BlobId) -> Result<Option<(fs::File, BlobHeader, u64)>> {
        let file = match fs::File::open(self.legacy(id)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut reader = BufReader::new(file);
        let mut head = Vec::new();
        reader.read_until(0, &mut head)?;
        let ended_at_nul = head.last() == Some(&0);
        if !ended_at_nul {
            return Err(Error::Corrupt(*id, "the frame has no header".into()));
        }
        let header = parse_header(&head[..head.len() - 1])
            .ok_or_else(|| Error::Corrupt(*id, "the header does not parse".into()))?;
        let body_start = head.len() as u64;
        let file = reader.into_inner();
        let body_len = file.metadata()?.len() - body_start;
        let header_matches_body = header.len == body_len;
        if !header_matches_body {
            return Err(Error::Corrupt(
                *id,
                "the header length disagrees with the body".into(),
            ));
        }
        Ok(Some((file, header, body_start)))
    }

    pub fn stat(&self, id: &BlobId) -> Result<Option<BlobHeader>> {
        self.healed(|| self.stat_found(id))
    }

    fn stat_found(&self, id: &BlobId) -> Result<Option<BlobHeader>> {
        match self.known(id)? {
            None => Ok(None),
            Some(Found::Held(header)) => Ok(Some(header)),
            Some(Found::Legacy) => match self.open_legacy(id)? {
                Some((_, header, _)) => Ok(Some(header)),
                None => self.reading().header(id),
            },
        }
    }

    pub fn read(
        &self,
        id: &BlobId,
        offset: u64,
        len: u64,
        kept: &Decoded,
    ) -> Result<Option<Vec<u8>>> {
        let began = Instant::now();
        let read = self.healed(|| self.read_found(id, offset, len, kept));
        slow_read(id, "read", began);
        read
    }

    fn read_found(
        &self,
        id: &BlobId,
        offset: u64,
        len: u64,
        kept: &Decoded,
    ) -> Result<Option<Vec<u8>>> {
        match self.found(id)? {
            None => Ok(None),
            Some(Found::Held(hit)) => self.read_held(id, hit, offset, len, kept),
            Some(Found::Legacy) => match self.read_legacy(id, offset, len)? {
                Some(bytes) => Ok(Some(bytes)),
                None => {
                    let hit = self.reading().hit(id)?;
                    match hit {
                        None => Ok(None),
                        Some(hit) => self.read_held(id, hit, offset, len, kept),
                    }
                }
            },
        }
    }

    fn read_held(
        &self,
        id: &BlobId,
        hit: Hit,
        offset: u64,
        want: u64,
        kept: &Decoded,
    ) -> Result<Option<Vec<u8>>> {
        match hit {
            Hit::Logged {
                file,
                logged,
                kind,
                chain,
            } if logged.base().is_some() => {
                let framed = kept.piece(id, Piece::Whole, || {
                    self.rebuilt(id, &file, &logged, &kind, &chain)
                })?;
                let (header, body) = parsed(id, &framed)?;
                let (start, end) = window(header.len, offset, want);
                Ok(Some(body[start as usize..end as usize].to_vec()))
            }
            Hit::Logged {
                file, logged, kind, ..
            } => segments::range(&file, id, &logged, &kind, offset, want, kept).map(Some),
            Hit::Framed => frames::read(&self.framed_path(id), id, offset, want, kept),
        }
    }

    fn read_legacy(&self, id: &BlobId, offset: u64, len: u64) -> Result<Option<Vec<u8>>> {
        let Some((mut file, header, body_start)) = self.open_legacy(id)? else {
            return Ok(None);
        };
        let (start, end) = window(header.len, offset, len);
        file.seek(SeekFrom::Start(body_start + start))?;
        let mut bytes = vec![0u8; (end - start) as usize];
        file.read_exact(&mut bytes)?;
        Ok(Some(bytes))
    }

    pub fn size(&self, id: &BlobId) -> Result<Option<u64>> {
        let header = self.stat(id)?;
        Ok(header.map(|header| framed_len(&header.kind, header.len)))
    }

    pub fn reader(&self, id: &BlobId, offset: u64) -> Result<Option<Reader>> {
        self.healed(|| {
            let Some(mut reader) = self.reader_found(id, offset)? else {
                return Ok(None);
            };
            reader.ahead = reader.read()?;
            Ok(Some(reader))
        })
    }

    fn reader_found(&self, id: &BlobId, offset: u64) -> Result<Option<Reader>> {
        let pieces = match self.found(id)? {
            None => None,
            Some(Found::Held(hit)) => self.pieces(id, hit)?,
            Some(Found::Legacy) => match open_file(&self.legacy(id))? {
                Some(file) => Some(Pieces::Legacy(file)),
                None => {
                    let hit = self.reading().hit(id)?;
                    match hit {
                        None => None,
                        Some(hit) => self.pieces(id, hit)?,
                    }
                }
            },
        };
        let Some(pieces) = pieces else {
            return Ok(None);
        };
        Reader::at(self.clone(), pieces, offset).map(Some)
    }

    fn pieces(&self, id: &BlobId, hit: Hit) -> Result<Option<Pieces>> {
        match hit {
            Hit::Logged {
                file,
                logged,
                kind,
                chain,
            } if logged.base().is_some() => {
                let framed = self.rebuilt(id, &file, &logged, &kind, &chain)?;
                Ok(Some(Pieces::Whole(framed)))
            }
            Hit::Logged {
                file, logged, kind, ..
            } => {
                let framed = segments::framed(&file, id, &logged, &kind, true)?;
                Ok(Some(Pieces::Whole(framed)))
            }
            Hit::Framed => {
                let frames = frames::Frames::open(&self.framed_path(id), id)?;
                Ok(frames.map(Pieces::Frames))
            }
        }
    }

    fn rebuild(
        &self,
        id: &BlobId,
        file: &fs::File,
        logged: &segments::Logged,
        kind: &str,
        chain: &[segments::Link],
    ) -> Result<Vec<u8>> {
        let Some(base) = logged.base() else {
            return segments::framed(file, id, logged, kind, false);
        };
        let body = segments::delta_body(file, id, logged)?;
        let base_framed = self.based_on(id, base, chain)?;
        segments::undelta(id, kind, logged, &body, &base_framed)
    }

    fn based_on(&self, id: &BlobId, base: BlobId, chain: &[segments::Link]) -> Result<Vec<u8>> {
        let Some((link, rest)) = chain.split_first().filter(|(link, _)| link.id == base) else {
            return Err(Error::Corrupt(
                *id,
                format!(
                    "its delta base {} was not held when it was read, or lies past {} deltas",
                    name_of(&base),
                    pack::READ_DEPTH
                ),
            ));
        };
        self.rebuild(&link.id, &link.file, &link.logged, &link.kind, rest)
    }

    /// `id`'s frame as a pack's base: logged records only, as a pin requires.
    fn base_framed(&self, id: &BlobId) -> Result<Option<Arc<Vec<u8>>>> {
        let hit = self.reading().hit(id)?;
        let Some(Hit::Logged {
            file,
            logged,
            kind,
            chain,
        }) = hit
        else {
            return Ok(None);
        };
        let framed = self.rebuild(id, &file, &logged, &kind, &chain)?;
        Ok(Some(Arc::new(framed)))
    }

    fn rebuilt(
        &self,
        id: &BlobId,
        file: &fs::File,
        logged: &segments::Logged,
        kind: &str,
        chain: &[segments::Link],
    ) -> Result<Vec<u8>> {
        let began = Instant::now();
        let framed = self.rebuild(id, file, logged, kind, chain)?;
        let spent = began.elapsed();
        if spent >= SLOW_READ {
            tracing::info!(
                target: "ducktape::blobs",
                event = "blob_rebuilt_slow",
                id = %name_of(id),
                kind = kind,
                len = framed.len() as u64,
                depth = chain.len() as u64 + 1,
                spent_ms = spent.as_millis() as u64,
                "a read rebuilt a delta through its chain"
            );
        }
        Ok(framed)
    }

    fn refit(&self) -> Result<Refitted> {
        let mut copier = self
            .shared
            .copier
            .lock()
            .expect("the copy stream is never poisoned");
        let from = self.reading().judged()?;
        let mut reached = from;
        let page = self.reading().copied(&mut reached, pack::REFILL)?;
        if reached == from {
            return Ok(Refitted::default());
        }
        let mut round = Round::default();
        let mut whole = 0;
        let batch = self.refit_batch(&page.held, &mut copier, &mut round, &mut whole);
        let stopped = match batch.and_then(|stopped| copier.sync().map(|()| stopped)) {
            Ok(stopped) => stopped,
            Err(error) => {
                self.log().strays(round, &mut copier)?;
                return Err(error);
            }
        };
        self.copied();
        self.landed(round, &mut copier)?;
        self.log().judge_from(&stopped.unwrap_or(reached));
        self.sync(Writer::Store)?;
        drop(copier);
        Ok(Refitted {
            whole,
            more: stopped.is_some() || !page.ended,
        })
    }

    fn refit_batch(
        &self,
        held: &[(BlobId, segments::Cursor)],
        copier: &mut Copier,
        round: &mut Round,
        whole: &mut u64,
    ) -> Result<Option<segments::Cursor>> {
        let mut read = 0;
        for (id, past) in held {
            let Some(unfit) = self.unfit(id)? else {
                continue;
            };
            round.whole(copier, *id, unfit.logged, &unfit.framed)?;
            *whole += 1;
            read += unfit.read;
            if read >= pack::BUDGET {
                return Ok(Some(*past));
            }
        }
        Ok(None)
    }

    fn unfit(&self, id: &BlobId) -> Result<Option<Unfit>> {
        let record = self.reading().record(id)?;
        let delta = record.is_some_and(|logged| logged.base().is_some());
        if !delta {
            return Ok(None);
        }
        let hit = self.reading().hit(id);
        let Some(Some(Hit::Logged {
            file,
            logged,
            kind,
            chain,
        })) = self.undamaged(hit)?
        else {
            return Ok(None);
        };
        let under: u64 = chain.iter().map(|link| link.logged.len()).sum();
        let rebuilds = chain
            .last()
            .is_some_and(|link| link.logged.base().is_none());
        let fits = rebuilds && pack::Fit::default().takes(logged.len(), under);
        if fits {
            return Ok(None);
        }
        let framed = self.rebuild(id, &file, &logged, &kind, &chain);
        Ok(self.undamaged(framed)?.map(|framed| Unfit {
            logged,
            framed,
            read: logged.len() + under,
        }))
    }

    /// One bounded pass of packing: see `pack.rs`. Records it rewrites land as a tidy round's
    /// copies do, each only if its whole record and its base are both still held then.
    pub fn pack(&self, packer: &mut Packer) -> Result<Packed> {
        let mut packed = Packed::default();
        if packer.queue.is_empty() {
            let page = self.reading().packable(&mut packer.cursor, pack::REFILL)?;
            packer.exhausted = page.ended;
            packer.queue = page
                .held
                .into_iter()
                .map(|(id, _)| id)
                .filter(|id| !packer.seen.contains(id))
                .collect();
        }
        if packer.queue.is_empty() {
            packed.more = !packer.exhausted;
            return Ok(packed);
        }
        let mut copier = self
            .shared
            .copier
            .lock()
            .expect("the copy stream is never poisoned");
        let mut round = Round::default();
        let mut pinned = Vec::new();
        let batch = self.pack_batch(packer, &mut copier, &mut round, &mut pinned, &mut packed);
        if let Err(error) = batch.and_then(|()| copier.sync()) {
            let mut log = self.log();
            log.strays(round, &mut copier)?;
            log.unpin(&pinned);
            return Err(error);
        }
        self.copied();
        self.landed(round, &mut copier)?;
        self.log().unpin(&pinned);
        self.sync(Writer::Store)?;
        drop(copier);
        packed.more = !packer.queue.is_empty() || !packer.exhausted;
        Ok(packed)
    }

    /// Reads, fingerprints and maybe rewrites queued records up to the budget, pushing each delta
    /// into `round` and each base it pinned into `pinned`, which the caller releases however this
    /// ends.
    fn pack_batch(
        &self,
        packer: &mut Packer,
        copier: &mut Copier,
        round: &mut Round,
        pinned: &mut Vec<BlobId>,
        packed: &mut Packed,
    ) -> Result<()> {
        let mut bases: BTreeMap<BlobId, Arc<Vec<u8>>> = BTreeMap::new();
        let mut pending: BTreeMap<BlobId, BlobId> = BTreeMap::new();
        let budget = packer.budget.unwrap_or(pack::BUDGET);
        while packed.read < budget {
            let Some(id) = packer.queue.pop_front() else {
                break;
            };
            let hit = self.reading().hit(&id);
            let Some(Some(Hit::Logged {
                file,
                logged,
                kind,
                chain,
            })) = self.undamaged(hit)?
            else {
                continue;
            };
            let framed = self.rebuild(&id, &file, &logged, &kind, &chain);
            let Some(framed) = self.undamaged(framed)? else {
                continue;
            };
            packer.seen.insert(id);
            packed.read += framed.len() as u64;
            let prints = pack::prints(&kind, &framed);
            let whole = logged.base().is_none();
            let small = packer.fit.takes(framed.len() as u64, 0);
            let wanted = whole
                && small
                && framed.len() >= pack::MIN_LEN
                && self.reading().dependents(&id)? == 0;
            if wanted {
                let mut best: Option<(BlobId, Vec<u8>)> = None;
                for base in packer.candidates(&prints) {
                    let usable = {
                        let log = self.reading();
                        let mut at = base;
                        let mut ahead = segments::Rebuild::default();
                        while let Some(next) = pending.get(&at) {
                            ahead.depth += 1;
                            ahead.bytes += log.header(&at)?.map_or(0, |header| header.len);
                            at = *next;
                        }
                        let rebuilt = log.rebuild(&at, pack::PACK_DEPTH)?.is_some_and(|held| {
                            let shallow = ahead.depth + held.depth < pack::PACK_DEPTH;
                            let under = ahead.bytes + held.bytes;
                            shallow && packer.fit.takes(logged.len(), under)
                        });
                        base != id && rebuilt && !log.doomed(&base)?
                    };
                    if !usable {
                        continue;
                    }
                    if let std::collections::btree_map::Entry::Vacant(slot) = bases.entry(base) {
                        let framed = self.undamaged(self.base_framed(&base))?;
                        let Some(framed) = framed.flatten() else {
                            continue;
                        };
                        slot.insert(framed);
                    }
                    let base_framed = &bases[&base];
                    let same_kind =
                        parse(base_framed).is_some_and(|(header, _)| header.kind == kind);
                    if !same_kind {
                        continue;
                    }
                    let body = segments::delta(&framed, base_framed, pack::LEVEL)?;
                    let smaller = best
                        .as_ref()
                        .is_none_or(|(_, kept)| body.len() < kept.len());
                    if smaller {
                        best = Some((base, body));
                    }
                }
                if let Some((base, body)) = best {
                    let saves = (body.len() as u64) * 10 < logged.encoded() * 9;
                    let back = segments::undelta(&id, &kind, &logged, &body, &bases[&base]);
                    let exact = back.is_ok_and(|back| back == framed);
                    let held = saves && exact && self.log().pin(&base)?;
                    if held {
                        pinned.push(base);
                        packed.written += round.delta(copier, id, &kind, logged, &body, base)?;
                        pending.insert(id, base);
                        packed.replaced += logged.encoded();
                        packed.packed += 1;
                    }
                }
            }
            packer.remember(id, &prints);
            if bases.len() > 64 {
                bases.clear();
            }
        }
        Ok(())
    }

    pub fn staging(&self, id: &BlobId, upload: u64) -> Result<PathBuf> {
        let dir = self.dir().join(STAGING);
        fs::create_dir_all(&dir)?;
        Ok(dir.join(format!("{}.{upload}", name_of(id))))
    }

    pub fn clear_staging(&self) -> Result<()> {
        gone(fs::remove_dir_all(self.dir().join(STAGING)))
    }

    pub fn partial(&self, id: &BlobId) -> Result<PathBuf> {
        Ok(self.partials()?.join(name_of(id)))
    }

    pub fn partials(&self) -> Result<PathBuf> {
        let dir = self.dir().join(PARTIAL);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    pub fn adopt(&self, id: &BlobId, from: &Path) -> Result<()> {
        self.copy_in(id, from)?;
        self.copied();
        fs::remove_file(from)?;
        Ok(())
    }

    pub(crate) fn copy_in(&self, id: &BlobId, from: &Path) -> Result<()> {
        if self.sound(id)? {
            self.log().undoom(id)?;
            self.sync(Writer::Block)?;
        } else {
            let len = fs::metadata(from)?.len();
            let over = len > self.shared.sizes.segment;
            match over {
                true => {
                    let partial = self.framed_partial(*id, fs::File::open(from)?, len)?;
                    self.publish_framed(&mut self.log(), *id, &partial)?;
                }
                false => {
                    let record = segments::record(*id, &fs::read(from)?, self.shared.sizes.frame)?;
                    self.log().log(&record)?;
                    self.sync(Writer::Block)?;
                }
            }
        }
        Ok(())
    }
}

impl Reader {
    fn at(store: Blobs, mut pieces: Pieces, offset: u64) -> Result<Reader> {
        let len = match &mut pieces {
            Pieces::Whole(framed) => framed.len() as u64,
            Pieces::Legacy(file) => {
                let len = file.metadata()?.len();
                file.seek(SeekFrom::Start(offset.min(len)))?;
                len
            }
            Pieces::Frames(frames) => frames.framed_len(),
        };
        Ok(Reader {
            store,
            len,
            at: offset,
            ahead: None,
            pieces,
        })
    }

    pub fn framed_len(&self) -> u64 {
        self.len
    }

    pub fn piece(&mut self) -> Result<Option<Vec<u8>>> {
        if let Some(piece) = self.ahead.take() {
            return Ok(Some(piece));
        }
        let read = self.read();
        if let Err(Error::Corrupt(id, why)) = &read {
            self.store.lose(id, why)?;
        }
        read
    }

    fn read(&mut self) -> Result<Option<Vec<u8>>> {
        if self.at >= self.len {
            return Ok(None);
        }
        let piece = match &mut self.pieces {
            Pieces::Whole(framed) => framed.split_off(self.at as usize),
            Pieces::Legacy(file) => {
                let mut bytes = vec![0u8; (self.len - self.at).min(FRAME_BYTES) as usize];
                file.read_exact(&mut bytes)?;
                bytes
            }
            Pieces::Frames(frames) => frames.tail_at(self.at)?,
        };
        self.at += piece.len() as u64;
        Ok(Some(piece))
    }
}

#[cfg(any(test, feature = "testkit"))]
fn armed(gate: &Mutex<Option<Armed>>) -> CopyGate {
    let (reached, heard) = mpsc::sync_channel(1);
    let (go, wait) = mpsc::sync_channel(0);
    let armed = Armed {
        reached,
        go: wait,
        on: std::thread::current().id(),
    };
    *gate.lock().expect("a gate is never poisoned") = Some(armed);
    CopyGate {
        reached: heard,
        _go: go,
    }
}

#[cfg(any(test, feature = "testkit"))]
fn passed(gate: &Mutex<Option<Armed>>) {
    let armed = gate.lock().expect("a gate is never poisoned").take();
    let Some(armed) = armed else {
        return;
    };
    let elsewhere = armed.on != std::thread::current().id();
    assert!(
        elsewhere,
        "a round reached its gate on the thread that holds it, which can never let go"
    );
    let _ = armed.reached.send(());
    let _ = armed.go.recv();
}

fn framed_len(kind: &str, len: u64) -> u64 {
    header(kind, len).len() as u64 + len
}

fn parsed<'a>(id: &BlobId, framed: &'a [u8]) -> Result<(BlobHeader, &'a [u8])> {
    parse(framed).ok_or_else(|| Error::Corrupt(*id, "the frame does not parse".into()))
}

fn here<T>(found: Result<Option<T>>) -> Result<Option<T>> {
    match found {
        Err(Error::Corrupt(..)) => Ok(None),
        found => found,
    }
}

fn still_bad(read: Result<()>) -> Result<bool> {
    match read {
        Ok(()) => Ok(false),
        Err(Error::Corrupt(..)) => Ok(true),
        Err(error) => Err(error),
    }
}

fn stored<T>(id: &BlobId, read: io::Result<T>) -> Result<T> {
    read.map_err(|error| match unreadable(&error) {
        true => Error::Corrupt(*id, error.to_string()),
        false => error.into(),
    })
}

fn verified(id: &BlobId, framed: Vec<u8>) -> Result<Vec<u8>> {
    let named = id_of(id.kind(), &framed)? == *id;
    if !named {
        return Err(Error::Corrupt(
            *id,
            "its bytes do not hash to its id".into(),
        ));
    }
    Ok(framed)
}

fn legacy_framed(path: &Path, id: &BlobId, once: bool) -> Result<Option<Vec<u8>>> {
    let Some(mut file) = open_file(path)? else {
        return Ok(None);
    };
    if once {
        not_kept(&file, 0, 0)?;
    }
    let mut framed = Vec::new();
    stored(id, file.read_to_end(&mut framed))?;
    verified(id, framed).map(Some)
}

fn open_file(path: &Path) -> Result<Option<fs::File>> {
    match fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn remove_left(left: &[Left]) -> Result<()> {
    let mut dirs = std::collections::BTreeSet::new();
    for file in left {
        gone(fs::remove_file(&file.path))?;
        dirs.extend(file.path.parent());
    }
    for dir in dirs {
        synced_dir(dir)?;
    }
    Ok(())
}

fn gone(removed: io::Result<()>) -> Result<()> {
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn named(name: &str) -> Option<BlobId> {
    let bytes = unhex(name)?;
    let id: BlobId = abi::decode(&bytes).ok()?;
    let exact = name_of(&id) == name;
    exact.then_some(id)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(text.get(at..at + 2)?, 16).ok())
        .collect()
}

#[cfg(unix)]
fn read_at(file: &fs::File, bytes: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, at)
}

#[cfg(unix)]
fn write_at(file: &fs::File, bytes: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, bytes, at)
}

#[cfg(windows)]
fn read_at(file: &fs::File, mut bytes: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt as _;
    while !bytes.is_empty() {
        let read = file.seek_read(bytes, at)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut std::mem::take(&mut bytes)[read..];
        at += read as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn write_at(file: &fs::File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt as _;
    while !bytes.is_empty() {
        let written = file.seek_write(bytes, at)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        at += written as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(file: &fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (Ok(open), Ok(named)) = (file.metadata(), fs::metadata(path)) else {
        return false;
    };
    (open.dev(), open.ino()) == (named.dev(), named.ino())
}

#[cfg(not(unix))]
fn same_file(_: &fs::File, path: &Path) -> bool {
    path.is_file()
}

#[cfg(unix)]
fn synced_dir(dir: &Path) -> io::Result<()> {
    let folder = fs::File::open(dir)?;
    folder.sync_all()?;
    touched_disk(Some(&folder));
    Ok(())
}

#[cfg(not(unix))]
fn synced_dir(_: &Path) -> io::Result<()> {
    Ok(())
}

pub fn size_of(path: &Path) -> Result<Option<u64>> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(Some(metadata.len())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn file_entry(kind: &str, path: &Path) -> std::result::Result<Entry, Refusal> {
    if !is_kind(kind) {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "a blob kind is one non-empty word without spaces or NUL",
        ));
    }
    let unread = |error: std::io::Error| {
        Refusal::new(
            reason::NOT_FOUND,
            format!("{} does not read: {error}", path.display()),
        )
    };
    let mut file = fs::File::open(path).map_err(unread)?;
    let len = file.metadata().map_err(unread)?.len();
    let header = header(kind, len);
    let mut hasher = Hasher::new(HashKind::Sha256);
    hasher.update(&header);
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let read = file.read(&mut chunk).map_err(unread)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
    }
    Ok(Entry {
        id: hasher.finish()?,
        len: header.len() as u64 + len,
        kind: kind.to_owned(),
    })
}

pub fn names(path: &Path, id: &BlobId) -> Result<Option<BlobHeader>> {
    let mut file = BufReader::new(fs::File::open(path)?);
    let mut head = Vec::new();
    (&mut file).take(HEADER_BYTES).read_until(0, &mut head)?;
    let Some(header) = head.strip_suffix(&[0]).and_then(parse_header) else {
        return Ok(None);
    };
    let mut hasher = Hasher::new(id.kind());
    hasher.update(&head);
    let mut body = 0u64;
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
        body += read as u64;
    }
    let sized = body == header.len;
    let hashed = hasher.finish()? == *id;
    Ok((sized && hashed).then_some(header))
}

pub fn window(len: u64, offset: u64, want: u64) -> (u64, u64) {
    let start = offset.min(len);
    let end = offset.saturating_add(want).min(len);
    (start, end)
}

/// What one reader decoded of a blob: its whole frame, or one zstd frame of `size` bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece {
    Whole,
    Frame { size: u64, n: u64 },
}

/// The piece one reader decoded last, held while its next range falls in it.
#[derive(Default)]
pub struct Decoded {
    last: Mutex<Option<Held>>,
}

struct Held {
    id: BlobId,
    piece: Piece,
    decoded: Arc<Vec<u8>>,
}

impl Decoded {
    fn piece(
        &self,
        id: &BlobId,
        piece: Piece,
        decode: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Arc<Vec<u8>>> {
        let mut last = self
            .last
            .lock()
            .expect("a reader's decoded piece is never poisoned");
        let held = last
            .as_ref()
            .filter(|held| held.id == *id && held.piece == piece)
            .map(|held| held.decoded.clone());
        if let Some(decoded) = held {
            return Ok(decoded);
        }
        *last = None;
        let decoded = Arc::new(decode()?);
        *last = Some(Held {
            id: *id,
            piece,
            decoded: decoded.clone(),
        });
        Ok(decoded)
    }
}

pub struct Layered<'a> {
    pub stage: &'a Stage,
    pub blobs: &'a Blobs,
}

impl Layered<'_> {
    pub fn framed(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        if let Some(framed) = self.stage.get(id) {
            return Ok(Some(framed.to_vec()));
        }
        self.blobs.framed(id)
    }

    pub fn get(&self, id: &BlobId) -> Result<Option<Blob>> {
        let Some(framed) = self.stage.get(id) else {
            return self.blobs.get(id);
        };
        let (header, body) = staged(id, framed)?;
        Ok(Some(Blob {
            kind: header.kind,
            body: body.to_vec(),
        }))
    }

    pub fn stat(&self, id: &BlobId) -> Result<Option<BlobHeader>> {
        let Some(framed) = self.stage.get(id) else {
            return self.blobs.stat(id);
        };
        Ok(Some(staged(id, framed)?.0))
    }

    pub fn read(
        &self,
        id: &BlobId,
        offset: u64,
        len: u64,
        kept: &Decoded,
    ) -> Result<Option<Vec<u8>>> {
        let Some(framed) = self.stage.get(id) else {
            return self.blobs.read(id, offset, len, kept);
        };
        let (header, body) = staged(id, framed)?;
        let (start, end) = window(header.len, offset, len);
        Ok(Some(body[start as usize..end as usize].to_vec()))
    }
}

fn staged<'a>(id: &BlobId, framed: &'a [u8]) -> Result<(BlobHeader, &'a [u8])> {
    parse(framed).ok_or_else(|| Error::Corrupt(*id, "the staged frame does not parse".into()))
}

#[cfg(target_os = "linux")]
fn not_kept(file: &fs::File, offset: u64, len: u64) -> std::io::Result<()> {
    use rustix::fs::{Advice, fadvise};
    Ok(fadvise(
        file,
        offset,
        std::num::NonZeroU64::new(len),
        Advice::NoReuse,
    )?)
}

#[cfg(not(target_os = "linux"))]
fn not_kept(_: &fs::File, _: u64, _: u64) -> std::io::Result<()> {
    Ok(())
}

#[cfg(test)]
thread_local! {
    static INFLATED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static PLANNED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static ROWS_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static AT_A_CLOSE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
    static ON_DISK: std::cell::Cell<Option<OnDisk>> = const { std::cell::Cell::new(None) };
    static ON_LANDING: std::cell::Cell<Option<OnLanding>> = const { std::cell::Cell::new(None) };
    static ON_INDEX_READ: std::cell::Cell<Option<OnIndexRead>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn row_read() {
    ROWS_READ.with(|read| read.set(read.get() + 1));
}

#[cfg(not(test))]
fn row_read() {}

#[cfg(test)]
type OnDisk = Box<dyn FnMut(Option<&fs::File>)>;
#[cfg(test)]
type OnLanding = Box<dyn FnMut()>;
#[cfg(test)]
type OnIndexRead = Box<dyn FnMut()>;

/// Runs `told` at each disk write this thread makes: with a file it has just synced, or with none as
/// it is about to write the index.
#[cfg(test)]
fn on_disk(told: impl FnMut(Option<&fs::File>) + 'static) {
    ON_DISK.set(Some(Box::new(told)));
}

/// Runs `told` after each row a round of this thread lands.
#[cfg(test)]
fn on_landing(told: impl FnMut() + 'static) {
    ON_LANDING.set(Some(Box::new(told)));
}

#[cfg(test)]
fn touched_disk(file: Option<&fs::File>) {
    if let Some(mut told) = ON_DISK.take() {
        told(file);
        ON_DISK.set(Some(told));
    }
}

#[cfg(not(test))]
fn touched_disk(_: Option<&fs::File>) {}

#[cfg(test)]
fn landing() {
    if let Some(mut told) = ON_LANDING.take() {
        told();
        ON_LANDING.set(Some(told));
    }
}

#[cfg(not(test))]
fn landing() {}

fn index_writing() {
    touched_disk(None);
}

/// Runs `told` as this thread is about to read the index from the disk.
#[cfg(test)]
fn on_index_read(told: impl FnMut() + 'static) {
    ON_INDEX_READ.set(Some(Box::new(told)));
}

#[cfg(test)]
fn index_reading() {
    if let Some(mut told) = ON_INDEX_READ.take() {
        told();
        ON_INDEX_READ.set(Some(told));
    }
}

#[cfg(not(test))]
fn index_reading() {}

fn synced(file: &fs::File) -> io::Result<()> {
    file.sync_data()?;
    touched_disk(Some(file));
    Ok(())
}

#[cfg(test)]
fn at_a_close() {
    if let Some(probe) = AT_A_CLOSE.take() {
        probe();
    }
}

#[cfg(not(test))]
fn at_a_close() {}

#[cfg(test)]
fn planned() {
    PLANNED.with(|planned| planned.set(planned.get() + 1));
}

#[cfg(not(test))]
fn planned() {}

#[cfg(test)]
fn inflated(bytes: usize) {
    INFLATED.with(|inflated| inflated.set(inflated.get() + bytes as u64));
}

#[cfg(not(test))]
fn inflated(_: usize) {}

/// A read at least this long is logged with its blob, so a slow block names what it read.
fn synced_files(files: &[Arc<fs::File>], made: bool, dir: &Path) -> Result<()> {
    for file in files {
        synced(file)?;
    }
    if made {
        synced_dir(dir)?;
    }
    Ok(())
}

const SLOW_READ: Duration = Duration::from_millis(100);

fn slow_read(id: &BlobId, op: &str, began: Instant) {
    let spent = began.elapsed();
    if spent >= SLOW_READ {
        tracing::info!(
            target: "ducktape::blobs",
            event = "blob_read_slow",
            id = %name_of(id),
            op = op,
            spent_ms = spent.as_millis() as u64,
            "a blob read took longer than a tenth of a block"
        );
    }
}

#[cfg(test)]
mod tests {
    use abi::BlobHeader;

    use super::*;

    #[test]
    fn a_fork_keeps_but_never_shares_the_writable_blob_indexes() {
        let from = tempfile::tempdir().unwrap();
        let to = tempfile::tempdir().unwrap();
        let parent = Blobs::open(from.path()).unwrap();
        parent
            .unsettled()
            .settle(&[(1, true)].into(), None)
            .unwrap();
        parent.retention().hold_until(1, 5).unwrap();
        let id = crate::id_of(abi::HashKind::Sha256, b"released").unwrap();
        parent.retention().keep(&[id], 2).unwrap();
        let leaves_at = |blobs: &Blobs, height: u64| {
            let names = std::sync::Arc::new(|_: &[BlobId]| Ok(std::collections::BTreeSet::new()));
            blobs.retention().committed(height, names);
            blobs.retention().claim(1, &[]).unwrap().is_some()
        };
        parent.link(to.path()).unwrap();
        let child = Blobs::open(to.path()).unwrap();
        assert_eq!(child.unsettled().listed(), parent.unsettled().listed());
        assert!(!leaves_at(&child, 5));
        child
            .unsettled()
            .settle(&[(1, false)].into(), None)
            .unwrap();
        assert!(leaves_at(&child, 6));
        assert!(!leaves_at(&parent, 5));
        assert!(parent.unsettled().listed().numbers.contains(&1));
        drop(parent);
        let parent = Blobs::open(from.path()).unwrap();
        assert!(!leaves_at(&parent, 5));
        assert!(parent.unsettled().listed().numbers.contains(&1));
    }

    #[test]
    fn a_staged_blob_is_promoted_and_read_back_whole_or_by_range() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "page", b"0123456789").unwrap();
        let again = stage.put(HashKind::Sha256, "page", b"0123456789").unwrap();
        assert_eq!(id, again);
        assert!(!blobs.has(&id).unwrap());
        let layered = Layered {
            stage: &stage,
            blobs: &blobs,
        };
        assert_eq!(
            layered.framed(&id).unwrap().unwrap(),
            b"page 10\x000123456789"
        );
        let kept = Decoded::default();
        assert_eq!(layered.read(&id, 3, 4, &kept).unwrap().unwrap(), b"3456");
        assert_eq!(layered.stat(&id).unwrap().unwrap().len, 10);
        blobs.promote(stage).unwrap();
        assert!(blobs.has(&id).unwrap());
        assert_eq!(
            blobs.get(&id).unwrap().unwrap(),
            Blob {
                kind: "page".into(),
                body: b"0123456789".to_vec()
            }
        );
        assert_eq!(
            blobs.stat(&id).unwrap().unwrap(),
            BlobHeader {
                kind: "page".into(),
                len: 10
            }
        );
        assert_eq!(
            blobs.read(&id, 3, 4, &Decoded::default()).unwrap().unwrap(),
            b"3456"
        );
        assert_eq!(
            blobs
                .read(&id, 8, 100, &Decoded::default())
                .unwrap()
                .unwrap(),
            b"89"
        );
        assert_eq!(
            blobs
                .read(&id, 100, 1, &Decoded::default())
                .unwrap()
                .unwrap(),
            b""
        );
        assert_eq!(blobs.framed_once(&id).unwrap(), blobs.framed(&id).unwrap());
        assert_eq!(blobs.framed_once(&BlobId::Sha1([0; 20])).unwrap(), None);
        assert_eq!(blobs.get(&BlobId::Sha1([0; 20])).unwrap(), None);
        assert_eq!(blobs.stat(&BlobId::Sha1([0; 20])).unwrap(), None);
    }

    #[test]
    fn usage_counts_logged_records_and_framed_files_and_moves_a_removed_record_to_dead() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let empty = blobs.usage().unwrap();
        assert_eq!(
            (empty.records, empty.live_bytes, empty.dead_bytes),
            (0, 0, 0)
        );
        assert_eq!((empty.framed_files, empty.framed_bytes), (0, 0));
        let mut stage = Stage::default();
        let first = stage.put(HashKind::Sha256, "page", &text(1)).unwrap();
        stage.put(HashKind::Sha256, "page", &text(2)).unwrap();
        let big = stage
            .put(HashKind::Sha256, "part", &noise(SEGMENT_BYTES + 5, 3))
            .unwrap();
        blobs.promote(stage).unwrap();
        let framed = dir.path().join(FRAMED);
        let partial = format!("{}.0{PARTIAL}", name_of(&big));
        std::fs::write(framed.join(partial), noise(SEGMENT_BYTES, 4)).unwrap();
        std::fs::write(framed.join("stray"), b"not a blob").unwrap();
        let held = blobs.usage().unwrap();
        assert_eq!(held.records, 2);
        assert!(held.segments >= 1);
        assert!(held.live_bytes > 0);
        assert!(held.segment_bytes >= held.live_bytes);
        assert_eq!(held.dead_bytes, 0);
        assert_eq!(held.framed_files, 1);
        assert!(held.framed_bytes > SEGMENT_BYTES);
        std::fs::write(framed.join(name_of(&first)), b"written past the store").unwrap();
        assert_eq!(
            blobs.usage().unwrap(),
            held,
            "the framed files are counted as they come and go, not listed again"
        );
        std::fs::remove_file(framed.join(name_of(&first))).unwrap();
        blobs.remove(&first).unwrap();
        blobs.remove(&big).unwrap();
        let removed = blobs.usage().unwrap();
        assert_eq!(removed.records, 1);
        assert!(removed.live_bytes < held.live_bytes);
        let tombs = removed.segment_bytes - held.segment_bytes;
        assert!(tombs > 0);
        assert_eq!(
            removed.dead_bytes,
            held.live_bytes - removed.live_bytes + tombs
        );
        assert_eq!(removed.framed_files, 0);
        assert_eq!(removed.framed_bytes, 0);
    }

    #[test]
    fn a_store_says_which_named_blobs_it_lacks_once_it_was_told_them_and_until_each_comes() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let put = |stage: &mut Stage, i: u64| {
            let id = stage.put(HashKind::Sha256, "part", &text(i));
            id.unwrap()
        };
        let mut unkept = Stage::default();
        let ids: Vec<BlobId> = (0..4).map(|i| put(&mut unkept, i)).collect();
        blobs.renamed(&ids[..1], &[]).unwrap();
        let listed = |blobs: &Blobs| {
            let page = blobs.lacked_among(None, u64::MAX).unwrap();
            page.map(|page| page.ids)
        };
        assert_eq!(listed(&blobs), None, "nobody listed them all yet");
        blobs.list_lacked(&ids[1..3]).unwrap();
        let sorted = |ids: &[BlobId]| {
            let mut ids = ids.to_vec();
            ids.sort();
            Some(ids)
        };
        assert_eq!(listed(&blobs), sorted(&ids[..3]));
        let first = blobs.lacked_among(None, 2).unwrap().unwrap();
        let rest = blobs.lacked_among(first.next, 2).unwrap().unwrap();
        assert_eq!(first.next, first.ids.last().copied(), "a full page says where the next starts");
        assert_eq!(rest.next, None);
        assert_eq!(Some([first.ids, rest.ids].concat()), sorted(&ids[..3]));
        let mut came = Stage::default();
        put(&mut came, 0);
        put(&mut came, 3);
        blobs.promote(came).unwrap();
        blobs.renamed(&ids[3..], &ids[1..2]).unwrap();
        drop(blobs);
        let blobs = Blobs::open(dir.path()).unwrap();
        assert_eq!(listed(&blobs), sorted(&ids[2..3]), "one came, one is named no more");
        blobs.unlist_lacked().unwrap();
        assert_eq!(listed(&blobs), None);
        blobs.list_lacked(&[]).unwrap();
        assert_eq!(listed(&blobs), Some(Vec::new()));
    }

    #[test]
    fn a_blob_its_disk_lost_is_on_the_list_of_lacked_ones_until_it_is_given_again() {
        type Damage = fn(Blobs, &Path, &BlobId) -> Blobs;
        let a_record: Damage = |blobs, _, id| {
            blobs.damage(id);
            blobs
        };
        let its_segment: Damage = |blobs, dir, id| {
            let (segment, _) = blobs.log().record_end(id);
            drop(blobs);
            fs::remove_file(segment).unwrap();
            Blobs::open(dir).unwrap()
        };
        let a_file: Damage = |blobs, dir, id| {
            fs::write(dir.join(FRAMED).join(name_of(id)), b"cut").unwrap();
            blobs
        };
        let small = b"held".to_vec();
        let big = noise(SEGMENT_BYTES + 5, 3);
        let cases = [
            ("a record", &small, a_record),
            ("its segment", &small, its_segment),
            ("a file", &big, a_file),
        ];
        for (case, bytes, damage) in cases {
            let dir = tempfile::tempdir().unwrap();
            let blobs = Blobs::open(dir.path()).unwrap();
            let put = |blobs: &Blobs| {
                let mut stage = Stage::default();
                let id = stage.put(HashKind::Sha256, "part", bytes).unwrap();
                blobs.promote(stage).unwrap();
                id
            };
            let id = put(&blobs);
            blobs.list_lacked(&[]).unwrap();
            let blobs = damage(blobs, dir.path(), &id);
            assert_eq!(blobs.framed(&id).unwrap(), None, "{case}");
            drop(blobs);
            let blobs = Blobs::open(dir.path()).unwrap();
            let listed = || blobs.lacked_among(None, u64::MAX).unwrap().unwrap().ids;
            assert_eq!(listed(), [id], "{case}");
            assert_eq!(put(&blobs), id);
            assert!(listed().is_empty(), "{case}");
        }
    }

    #[test]
    fn a_removed_blob_is_gone_and_removing_it_again_is_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", b"gone").unwrap();
        blobs.promote(stage).unwrap();
        assert!(blobs.has(&id).unwrap());
        blobs.remove(&id).unwrap();
        assert!(!blobs.has(&id).unwrap());
        blobs.remove(&id).unwrap();
    }

    #[test]
    fn a_removed_blob_whose_own_file_is_damaged_leaves_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let big = noise(SEGMENT_BYTES + 5, 3);
        let id = stage.put(HashKind::Sha256, "part", &big).unwrap();
        blobs.promote(stage).unwrap();
        let file = dir.path().join(FRAMED).join(name_of(&id));
        fs::write(&file, b"cut").unwrap();
        assert!(!blobs.has(&id).unwrap());
        blobs.remove(&id).unwrap();
        assert!(!file.exists());
    }

    #[test]
    fn a_stage_keeps_only_what_survived() {
        let mut stage = Stage::default();
        let kept = stage.put(HashKind::Sha1, "blob", b"kept").unwrap();
        let dropped = stage.put(HashKind::Sha1, "blob", b"dropped").unwrap();
        stage.retain(|id| *id == kept);
        assert_eq!(stage.ids().copied().collect::<Vec<_>>(), vec![kept]);
        assert!(stage.get(&dropped).is_none());
    }

    fn every_file(dir: &Path) -> BTreeMap<PathBuf, u64> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![dir.to_path_buf()];
        while let Some(at) = dirs.pop() {
            for entry in fs::read_dir(&at).unwrap() {
                let entry = entry.unwrap();
                let meta = entry.metadata().unwrap();
                let rows = [INDEX, stows::DIR]
                    .iter()
                    .any(|dir| entry.file_name() == *dir);
                match meta.is_dir() {
                    true if !rows => dirs.push(entry.path()),
                    true => {}
                    false => {
                        files.insert(entry.path(), meta.len());
                    }
                }
            }
        }
        files
    }

    fn allocated(dir: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt as _;
        every_file(dir)
            .keys()
            .map(|path| fs::metadata(path).unwrap().blocks() * 512)
            .sum()
    }

    fn grown(
        before: &BTreeMap<PathBuf, u64>,
        after: &BTreeMap<PathBuf, u64>,
    ) -> (PathBuf, u64, u64) {
        let changed: Vec<(PathBuf, u64, u64)> = after
            .iter()
            .map(|(path, len)| (path.clone(), before.get(path).copied().unwrap_or(0), *len))
            .filter(|(_, was, now)| was != now)
            .collect();
        assert_eq!(changed.len(), 1, "one file took the write: {changed:?}");
        changed.into_iter().next().unwrap()
    }

    fn noise(len: u64, seed: u64) -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    fn text(i: u64) -> Vec<u8> {
        format!(
            "{i:08} {}",
            "a blob of text that compresses well ".repeat(56)
        )
        .into_bytes()
    }

    /// Rounds until one retires nothing: the segment blocks append to stays, however worn.
    fn tidied(blobs: &Blobs) {
        while blobs.tidy().unwrap().retired > 0 {}
    }

    fn put_noise(blobs: &Blobs, len: u64, seed: u64) {
        let mut stage = Stage::default();
        stage
            .put(HashKind::Sha256, "part", &noise(len, seed))
            .unwrap();
        blobs.promote(stage).unwrap();
    }

    #[test]
    fn small_blobs_take_less_room_than_their_frames_and_give_it_back_once_released() {
        let dir = tempfile::tempdir().unwrap();
        let sizes = Sizes {
            segment: 32 << 10,
            frame: FRAME_BYTES,
        };
        let blobs = Blobs::sized(dir.path(), sizes).unwrap();
        let mut stage = Stage::default();
        let ids: Vec<BlobId> = (0..1000)
            .map(|i| stage.put(HashKind::Sha256, "page", &text(i)).unwrap())
            .collect();
        let framed: u64 = (0..1000)
            .map(|i| frame("page", &text(i)).unwrap().len() as u64)
            .sum();
        blobs.promote(stage).unwrap();
        blobs.tidy().unwrap();
        let held = allocated(dir.path());
        assert!(
            held < framed,
            "{held} bytes on disk hold {framed} framed bytes"
        );

        for id in &ids[100..] {
            blobs.remove(id).unwrap();
        }
        blobs.promote(Stage::default()).unwrap();
        tidied(&blobs);
        put_noise(&blobs, 300, 0);
        tidied(&blobs);
        let kept = allocated(dir.path());
        assert!(
            kept * 4 < held,
            "{kept} bytes stay of {held} once 900 of 1000 blobs are released"
        );
        let reads = |blobs: &Blobs| {
            for (i, id) in ids.iter().enumerate() {
                let body = blobs.get(id).unwrap().map(|blob| blob.body);
                let want = (i < 100).then(|| text(i as u64));
                assert_eq!(body, want, "blob {i}");
            }
        };
        reads(&blobs);
        drop(blobs);
        reads(&Blobs::sized(dir.path(), sizes).unwrap());
    }

    #[test]
    fn a_store_cut_in_its_last_write_reopens_with_every_earlier_blob_and_without_the_cut_one() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let page = stage.put(HashKind::Sha256, "page", &text(1)).unwrap();
        let object = stage.put(HashKind::Sha1, "blob", &noise(5000, 2)).unwrap();
        blobs.promote(stage).unwrap();
        let before = every_file(dir.path());
        let framed = frame("page", &noise(5000, 3)).unwrap();
        let cut = id_of(HashKind::Sha256, &framed).unwrap();
        let record = segments::record(cut, &framed, blobs.shared.sizes.frame).unwrap();
        blobs.log().log(&record).unwrap();
        let (file, was, now) = grown(&before, &every_file(dir.path()));
        drop(blobs);
        fs::OpenOptions::new()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(was + (now - was) / 2)
            .unwrap();

        let blobs = Blobs::open(dir.path()).unwrap();
        assert!(
            !blobs.has(&cut).unwrap(),
            "the blob whose write was cut is absent"
        );
        assert_eq!(blobs.get(&cut).unwrap(), None);
        assert_eq!(blobs.get(&page).unwrap().unwrap().body, text(1));
        assert_eq!(blobs.get(&object).unwrap().unwrap().body, noise(5000, 2));
        let mut stage = Stage::default();
        let after = stage.put(HashKind::Sha256, "page", &text(4)).unwrap();
        blobs.promote(stage).unwrap();
        drop(blobs);

        let blobs = Blobs::open(dir.path()).unwrap();
        assert_eq!(blobs.get(&after).unwrap().unwrap().body, text(4));
        assert_eq!(blobs.get(&object).unwrap().unwrap().body, noise(5000, 2));
        assert!(!blobs.has(&cut).unwrap());
    }

    #[test]
    fn a_blob_whose_stored_bytes_flipped_is_not_here_until_good_bytes_bring_it_back() {
        type Finds = fn(&Blobs, &BlobId) -> bool;
        let finds: [(&str, Finds); 5] = [
            ("get", |blobs, id| blobs.get(id).unwrap().is_some()),
            ("framed", |blobs, id| blobs.framed(id).unwrap().is_some()),
            ("framed_once", |blobs, id| {
                blobs.framed_once(id).unwrap().is_some()
            }),
            ("read", |blobs, id| {
                let read = blobs.read(id, 0, 8, &Decoded::default());
                read.unwrap().is_some()
            }),
            ("reader", |blobs, id| blobs.reader(id, 0).unwrap().is_some()),
        ];
        for (how, finds) in finds {
            let dir = tempfile::tempdir().unwrap();
            let blobs = Blobs::open(dir.path()).unwrap();
            let before = every_file(dir.path());
            let framed = frame("page", &text(7)).unwrap();
            let id = id_of(HashKind::Sha256, &framed).unwrap();
            blobs.write(&id, &framed).unwrap();
            let (file, _, now) = grown(&before, &every_file(dir.path()));
            flip(&file, now - 1);

            assert!(!finds(&blobs, &id), "{how} finds the damage");
            assert!(!blobs.has(&id).unwrap(), "{how}: found damage is not here");
            assert_eq!(blobs.stat(&id).unwrap(), None);
            blobs.write(&id, &framed).unwrap();
            assert_eq!(blobs.framed(&id).unwrap(), Some(framed.clone()));
            drop(blobs);
            fs::remove_dir_all(dir.path().join(INDEX)).unwrap();
            let blobs = Blobs::open(dir.path()).unwrap();
            assert_eq!(blobs.framed(&id).unwrap(), Some(framed), "{how}");
        }
    }

    #[test]
    fn good_bytes_given_for_a_blob_whose_damage_no_read_found_replace_it() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let before = every_file(dir.path());
        let framed = frame("page", &text(7)).unwrap();
        let id = id_of(HashKind::Sha256, &framed).unwrap();
        blobs.write(&id, &framed).unwrap();
        let (file, _, now) = grown(&before, &every_file(dir.path()));
        flip(&file, now - 1);
        blobs.write(&id, &framed).unwrap();
        assert_eq!(blobs.framed(&id).unwrap(), Some(framed.clone()));

        let now = fs::metadata(&file).unwrap().len();
        flip(&file, now - 1);
        let given = dir.path().join("given");
        fs::write(&given, &framed).unwrap();
        blobs.adopt(&id, &given).unwrap();
        assert_eq!(blobs.framed(&id).unwrap(), Some(framed));
    }

    #[test]
    fn a_segment_cut_short_or_gone_loses_its_blobs_alone_across_a_reopen() {
        for gone in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            let (ids, ends) = put_each(&blobs, dir.path(), 30);
            drop(blobs);
            let oldest = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
            match gone {
                true => fs::remove_file(&oldest).unwrap(),
                false => fs::OpenOptions::new()
                    .write(true)
                    .open(&oldest)
                    .unwrap()
                    .set_len(ends[1] + 40)
                    .unwrap(),
            }

            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            assert_eq!(blobs.get(&ids[2]).unwrap(), None, "gone: {gone}");
            assert!(!blobs.has(&ids[2]).unwrap());
            assert_eq!(blobs.has(&ids[1]).unwrap(), !gone);
            assert_eq!(blobs.get(&ids[29]).unwrap().unwrap().body, noise(300, 29));
            let framed = frame("part", &noise(300, 2)).unwrap();
            blobs.write(&ids[2], &framed).unwrap();
            for _ in 0..3 {
                blobs.tidy().unwrap();
            }
            drop(blobs);
            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            assert_eq!(blobs.get(&ids[2]).unwrap().unwrap().body, noise(300, 2));
        }
    }

    #[test]
    fn a_store_whose_databases_are_damaged_opens_with_every_blob_its_segments_hold() {
        for name in [INDEX, retention::DIR, unsettled::DIR] {
            let dir = tempfile::tempdir().unwrap();
            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            let (ids, _) = put_each(&blobs, dir.path(), 30);
            blobs.retention().hold_until(1, 5).unwrap();
            blobs.unsettled().settle(&[(1, true)].into(), None).unwrap();
            drop(blobs);
            for entry in fs::read_dir(dir.path().join(name)).unwrap() {
                let path = entry.unwrap().path();
                if path.is_file() {
                    let len = fs::metadata(&path).unwrap().len();
                    fs::write(&path, vec![0xa5; len as usize]).unwrap();
                }
            }

            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            for (i, id) in ids.iter().enumerate() {
                let body = blobs.get(id).unwrap().map(|blob| blob.body);
                assert_eq!(body, Some(noise(300, i as u64)), "{name}: blob {i}");
            }
            let (more, _) = put_each(&blobs, dir.path(), 31);
            drop(blobs);
            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            assert_eq!(
                blobs.get(&more[30]).unwrap().unwrap().body,
                noise(300, 30),
                "{name}"
            );
        }
    }

    #[test]
    fn an_index_that_went_back_to_before_a_segment_is_laid_again_and_the_store_rolls_on() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        put_each(&blobs, dir.path(), 2);
        drop(blobs);
        let index = dir.path().join(INDEX);
        let earlier = tempfile::tempdir().unwrap();
        for file in every_file(&index).into_keys() {
            let kept = earlier.path().join(file.strip_prefix(&index).unwrap());
            fs::create_dir_all(kept.parent().unwrap()).unwrap();
            fs::copy(&file, kept).unwrap();
        }
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, _) = put_each(&blobs, dir.path(), 60);
        drop(blobs);
        fs::remove_dir_all(&index).unwrap();
        fs::rename(earlier.path(), &index).unwrap();

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        for (i, id) in ids.iter().enumerate() {
            let body = blobs.get(id).unwrap().map(|blob| blob.body);
            assert_eq!(body, Some(noise(300, i as u64)), "blob {i}");
        }
        let (more, _) = put_each(&blobs, dir.path(), 90);
        assert_eq!(
            blobs.get(&more[89]).unwrap().unwrap().body,
            noise(300, 89),
            "a segment is made after the ones held"
        );
    }

    #[test]
    fn a_damaged_index_never_reads_as_damage_of_what_opened_the_store() {
        let damaged = Error::from(fluent31::Error::Corruption("block crc mismatch".into()));
        assert!(std::error::Error::source(&damaged).is_none());
    }

    #[test]
    fn a_read_serves_the_bytes_its_store_kept_without_hashing_them_again() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let framed = frame("page", &text(7)).unwrap();
        let named = id_of(HashKind::Sha256, &framed).unwrap();
        let other = id_of(HashKind::Sha256, &frame("page", &text(8)).unwrap()).unwrap();
        let record = segments::record(other, &framed, blobs.shared.sizes.frame).unwrap();
        blobs.log().log(&record).unwrap();

        assert_ne!(named, other);
        assert_eq!(blobs.framed(&other).unwrap(), Some(framed.clone()));
        assert_eq!(
            blobs.read(&other, 0, 8, &Decoded::default()).unwrap(),
            Some(text(7)[..8].to_vec())
        );
    }

    #[test]
    fn a_write_whose_bytes_do_not_hash_to_its_id_is_refused_and_keeps_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let framed = frame("page", &text(7)).unwrap();
        let other = id_of(HashKind::Sha256, &frame("page", &text(8)).unwrap()).unwrap();

        let written = blobs.write(&other, &framed);

        assert!(
            matches!(written, Err(Error::Misnamed(id)) if id == other),
            "{written:?}"
        );
        assert!(!blobs.has(&other).unwrap());
        assert_eq!(blobs.framed(&other).unwrap(), None);
    }

    #[test]
    fn a_range_of_a_big_blob_reads_only_the_frames_it_covers() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(SEGMENT_BYTES + 3 * FRAME_BYTES + 77, 5);
        let head = header("part", body.len() as u64).len();
        let before = every_file(dir.path());
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        let (file, _, _) = grown(&before, &every_file(dir.path()));
        let mut bytes = fs::read(&file).unwrap();
        bytes[100] ^= 1;
        fs::write(&file, bytes).unwrap();

        let frame = FRAME_BYTES as usize;
        let inside = 8 * frame + 5;
        assert_eq!(
            blobs
                .read(&id, inside as u64, 4096, &Decoded::default())
                .unwrap()
                .unwrap(),
            body[inside..inside + 4096]
        );
        let across = 5 * frame - head - 10;
        assert_eq!(
            blobs
                .read(&id, across as u64, 20, &Decoded::default())
                .unwrap()
                .unwrap(),
            body[across..across + 20]
        );
        let end = body.len() - 10;
        assert_eq!(
            blobs
                .read(&id, end as u64, 100, &Decoded::default())
                .unwrap()
                .unwrap(),
            body[end..]
        );
        let first = blobs.read(&id, 0, 200, &Decoded::default()).unwrap();
        assert_eq!(
            first, None,
            "a range in the flipped first frame is not here"
        );
        assert!(!blobs.has(&id).unwrap());
        assert!(!file.exists(), "a big blob found damaged leaves no file");
        blobs.write(&id, &header_and(&body)).unwrap();
        assert_eq!(blobs.get(&id).unwrap().unwrap().body, body);
    }

    #[test]
    fn legacy_files_move_into_the_store_a_commit_at_a_time_while_every_read_answers() {
        let dir = tempfile::tempdir().unwrap();
        let bodies: Vec<(&str, Vec<u8>)> = vec![
            ("page", text(1)),
            ("blob", text(2)),
            ("page", text(3)),
            ("part", noise(9 << 20, 4)),
            ("part", noise(9 << 20, 5)),
        ];
        let ids: Vec<BlobId> = bodies
            .iter()
            .map(|(kind, body)| {
                let framed = frame(kind, body).unwrap();
                let id = id_of(HashKind::Sha256, &framed).unwrap();
                fs::write(dir.path().join(name_of(&id)), &framed).unwrap();
                id
            })
            .collect();
        let legacy = |dir: &Path| {
            ids.iter()
                .filter(|id| dir.join(name_of(id)).is_file())
                .count()
        };
        let reads = |blobs: &Blobs| {
            for (id, (kind, body)) in ids.iter().zip(&bodies) {
                let blob = blobs.get(id).unwrap().unwrap();
                assert_eq!((blob.kind.as_str(), &blob.body), (*kind, body));
                let header = blobs.stat(id).unwrap().unwrap();
                assert_eq!(
                    (header.kind.as_str(), header.len),
                    (*kind, body.len() as u64)
                );
                assert_eq!(
                    blobs.read(id, 1, 3, &Decoded::default()).unwrap().unwrap(),
                    body[1..4]
                );
            }
        };
        let blobs = Blobs::open(dir.path()).unwrap();
        reads(&blobs);

        let mut commits = 0;
        let mut left = legacy(dir.path());
        while left > 0 {
            blobs.promote(Stage::default()).unwrap();
            blobs.tidy().unwrap();
            commits += 1;
            let now = legacy(dir.path());
            assert!(
                now < left,
                "commit {commits} moved no legacy file: {now} left"
            );
            reads(&blobs);
            left = now;
        }
        assert_eq!(
            commits, 2,
            "18 MiB of legacy blobs move in two commits of at most {SEGMENT_BYTES} bytes"
        );
        drop(blobs);
        reads(&Blobs::open(dir.path()).unwrap());
    }

    fn header_and(body: &[u8]) -> Vec<u8> {
        frame("part", body).unwrap()
    }

    #[test]
    fn a_reader_that_meets_damage_part_way_ends_there_and_the_blob_is_not_here() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let framed = header_and(&noise(SEGMENT_BYTES + 3 * FRAME_BYTES, 5));
        let before = every_file(dir.path());
        let id = id_of(HashKind::Sha256, &framed).unwrap();
        blobs.write(&id, &framed).unwrap();
        let (file, _, now) = grown(&before, &every_file(dir.path()));
        flip(&file, now / 2);

        let mut reader = blobs.reader(&id, 0).unwrap().unwrap();
        let mut read = Vec::new();
        let ended = loop {
            match reader.piece() {
                Ok(Some(piece)) => read.extend(piece),
                Ok(None) => break None,
                Err(error) => break Some(error),
            }
        };
        assert!(matches!(ended, Some(Error::Corrupt(..))), "{ended:?}");
        assert!(framed.starts_with(&read), "nothing false was read");
        assert!(!blobs.has(&id).unwrap());
    }

    const SMALL: Sizes = Sizes {
        segment: 4096,
        frame: 512,
    };

    #[test]
    fn a_promote_names_a_large_blob_apart_from_records_and_a_held_blob_costs_only_its_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut stage = Stage::default();
        stage
            .put(HashKind::Sha256, "part", &noise(3 * 4096, 1))
            .unwrap();
        let large = blobs.promote(stage).unwrap();
        assert!(!large.large.is_zero(), "{large:?}");
        assert_eq!(large.encoding, Duration::ZERO, "{large:?}");
        let mut stage = Stage::default();
        stage.put(HashKind::Sha256, "part", &noise(300, 2)).unwrap();
        let small = blobs.promote(stage.clone()).unwrap();
        assert!(!small.encoding.is_zero(), "{small:?}");
        assert_eq!(small.large, Duration::ZERO, "{small:?}");
        let again = blobs.promote(stage).unwrap();
        assert_eq!(
            (again.large, again.encoding),
            (Duration::ZERO, Duration::ZERO),
            "{again:?}"
        );
    }

    #[test]
    fn a_promote_whose_records_cross_a_segment_charges_the_roll_apart_from_writing() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut stage = Stage::default();
        stage.put(HashKind::Sha256, "part", &noise(300, 4)).unwrap();
        let fits = blobs.promote(stage).unwrap();
        assert_eq!(fits.rolling, Duration::ZERO, "{fits:?}");
        let mut stage = Stage::default();
        for i in 0..20 {
            stage
                .put(HashKind::Sha256, "part", &noise(300, 10 + i))
                .unwrap();
        }
        let crossing = blobs.promote(stage).unwrap();
        assert!(!crossing.rolling.is_zero(), "{crossing:?}");
    }

    #[test]
    fn a_promote_charges_the_blob_log_lock_another_thread_holds_to_waiting() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (asking, asked) = mpsc::sync_channel(1);
        *blobs.shared.asking.lock().unwrap() = Some(asking);
        let mut stage = Stage::default();
        stage.put(HashKind::Sha256, "part", &noise(300, 3)).unwrap();
        let log = blobs.log();
        let (promoted, held) = std::thread::scope(|scope| {
            let promoting = scope.spawn(|| blobs.promote(stage).unwrap());
            asked.recv().unwrap();
            let held_from = Instant::now();
            let held = held_from.elapsed();
            drop(log);
            (promoting.join().unwrap(), held)
        });
        assert!(promoted.waiting >= held, "{promoted:?} held {held:?}");
    }

    fn segment_bytes(dir: &Path) -> u64 {
        every_file(&dir.join(SEGMENTS)).values().sum()
    }

    #[test]
    fn an_open_drops_the_heads_an_older_build_kept_and_keeps_the_laid_mark() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, _) = put_each(&blobs, dir.path(), 30);
        drop(blobs);
        let heads = dir.path().join(HEADS);
        for name in ["1", "2", "3.part"] {
            fs::write(heads.join(name), b"segment heads 1\n").unwrap();
        }
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert!(ids.iter().all(|id| blobs.has(id).unwrap()));
        let left: Vec<_> = fs::read_dir(&heads)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["indexed"]);
        drop(blobs);
        fs::remove_dir_all(dir.path().join(INDEX)).unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert!(
            ids.iter().all(|id| blobs.has(id).unwrap()),
            "a lay scans the segments alone"
        );
    }

    #[test]
    fn a_store_an_older_build_opened_since_lays_its_index_again() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, _) = put_each(&blobs, dir.path(), 30);
        drop(blobs);
        let indexed = dir.path().join(HEADS).join("indexed");
        assert!(indexed.is_file());
        fs::remove_file(&indexed).unwrap();
        fs::remove_file(dir.path().join(SEGMENTS).join(format!("{:020}", 1))).unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert!(
            !blobs.has(&ids[0]).unwrap(),
            "the index is laid from the segments left, not read back"
        );
        assert_eq!(blobs.get(&ids[29]).unwrap().unwrap().body, noise(300, 29));
        assert!(indexed.is_file());
    }

    #[test]
    fn an_index_of_another_layout_is_laid_again_from_the_segments() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, _) = put_each(&blobs, dir.path(), 30);
        drop(blobs);
        let mut rows = rows::Rows::open(&dir.path().join(INDEX), b'z').unwrap();
        rows.put(b"m".to_vec(), b"another".to_vec());
        rows.put(b"n".to_vec(), b"of another shape".to_vec());
        rows.write_now().unwrap();
        drop(rows);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert!(ids.iter().all(|id| blobs.has(id).unwrap()));
        assert_eq!(blobs.get(&ids[29]).unwrap().unwrap().body, noise(300, 29));
    }

    #[test]
    fn a_reopen_reads_no_byte_of_a_sealed_segment_its_index_covers() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, ends) = put_each(&blobs, dir.path(), 30);
        drop(blobs);
        let oldest = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
        assert!(
            fs::metadata(&oldest).unwrap().len() < *ends.last().unwrap(),
            "the first segment is sealed"
        );
        flip(&oldest, ends[0] + 6);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert!(
            blobs.has(&ids[1]).unwrap(),
            "the open read none of the sealed segment"
        );
        assert_eq!(
            blobs.get(&ids[1]).unwrap(),
            None,
            "the read that covers the flipped byte finds it"
        );
        assert_eq!(blobs.get(&ids[2]).unwrap().unwrap().body, noise(300, 2));
    }

    #[test]
    fn a_release_holds_across_reopens_while_segments_roll_and_compact() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut ids = Vec::new();
        for i in 0..40 {
            let mut stage = Stage::default();
            ids.push(stage.put(HashKind::Sha256, "part", &noise(300, i)).unwrap());
            blobs.promote(stage).unwrap();
        }
        let segments = every_file(&dir.path().join(SEGMENTS)).len();
        assert!(
            segments > 2,
            "40 records of 300 bytes roll 4 KiB segments: {segments}"
        );
        for (i, id) in ids.iter().enumerate() {
            if i % 4 != 0 {
                blobs.remove(id).unwrap();
            }
        }
        blobs.promote(Stage::default()).unwrap();
        let reads = |blobs: &Blobs, again: bool| {
            for (i, id) in ids.iter().enumerate() {
                let kept = i % 4 == 0 || (again && i == 1);
                let want = kept.then(|| noise(300, i as u64));
                assert_eq!(
                    blobs.get(id).unwrap().map(|blob| blob.body),
                    want,
                    "blob {i}"
                );
            }
        };
        reads(&blobs, false);
        drop(blobs);

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        reads(&blobs, false);
        let before = segment_bytes(dir.path());
        blobs.tidy().unwrap();
        let after = segment_bytes(dir.path());
        assert!(
            after < before,
            "compaction gave back bytes: {before} then {after}"
        );
        reads(&blobs, false);
        let mut stage = Stage::default();
        assert_eq!(
            stage.put(HashKind::Sha256, "part", &noise(300, 1)).unwrap(),
            ids[1]
        );
        blobs.promote(stage).unwrap();
        reads(&blobs, true);
        drop(blobs);

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        reads(&blobs, true);
        blobs.tidy().unwrap();
        drop(blobs);
        reads(&Blobs::sized(dir.path(), SMALL).unwrap(), true);
    }

    #[test]
    fn a_reader_of_a_big_blob_reads_it_frame_by_frame_after_the_blob_is_released() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let body = noise(10_000, 9);
        let framed = frame("part", &body).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        assert!(dir.path().join(FRAMED).join(name_of(&id)).is_file());
        let mut reader = blobs.reader(&id, 700).unwrap().unwrap();
        assert_eq!(reader.framed_len(), framed.len() as u64);
        blobs.remove(&id).unwrap();
        assert!(!blobs.has(&id).unwrap());
        assert!(blobs.reader(&id, 0).unwrap().is_none());

        let mut read = Vec::new();
        let mut pieces = 0;
        while let Some(piece) = reader.piece().unwrap() {
            read.extend(piece);
            pieces += 1;
        }
        assert_eq!(read, framed[700..]);
        assert_eq!(pieces, framed.len().div_ceil(512) - 1, "one piece a frame");
    }

    #[test]
    fn a_reader_of_a_small_blob_reads_from_its_offset() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha1, "blob", &text(3)).unwrap();
        blobs.promote(stage).unwrap();
        let framed = frame("blob", &text(3)).unwrap();
        let mut reader = blobs.reader(&id, 10).unwrap().unwrap();
        assert_eq!(reader.framed_len(), framed.len() as u64);
        assert_eq!(reader.piece().unwrap().unwrap(), framed[10..]);
        assert_eq!(reader.piece().unwrap(), None);
        assert_eq!(blobs.size(&id).unwrap(), Some(framed.len() as u64));
    }

    #[test]
    fn a_legacy_file_over_a_segment_moves_into_frames_and_a_copy_a_crash_left_is_unlinked() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut stage = Stage::default();
        let twice = stage.put(HashKind::Sha256, "page", &text(6)).unwrap();
        blobs.promote(stage).unwrap();
        drop(blobs);
        let bodies = [noise(10_000, 7), text(5), text(6)];
        let ids: Vec<BlobId> = bodies
            .iter()
            .enumerate()
            .map(|(i, body)| {
                let framed = frame("page", body).unwrap();
                let id = id_of(HashKind::Sha256, &framed).unwrap();
                if i != 0 {
                    fs::write(dir.path().join(name_of(&id)), &framed).unwrap();
                }
                id
            })
            .collect();
        assert_eq!(ids[2], twice);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert_eq!(blobs.tidy().unwrap().moved, 2);
        assert!(!blobs.log().worn(usize::MAX).is_empty());
        drop(blobs);
        fs::write(
            dir.path().join(name_of(&ids[0])),
            frame("page", &bodies[0]).unwrap(),
        )
        .unwrap();
        let left = || {
            ids.iter()
                .filter(|id| dir.path().join(name_of(id)).is_file())
                .count()
        };
        let reads = |blobs: &Blobs| {
            for (id, body) in ids.iter().zip(&bodies) {
                assert_eq!(blobs.get(id).unwrap().unwrap().body, *body);
                assert_eq!(
                    blobs
                        .read(id, 5000, 3, &Decoded::default())
                        .unwrap()
                        .unwrap(),
                    body.get(5000..5003).unwrap_or_default()
                );
            }
        };

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (extra, _) = put_each(&blobs, dir.path(), 60);
        for (i, id) in extra.iter().enumerate() {
            if !i.is_multiple_of(3) {
                blobs.remove(id).unwrap();
            }
        }
        reads(&blobs);
        assert_eq!(left(), 1);
        let first = blobs.tidy().unwrap();
        assert!(first.copied > 0, "compaction gets the first round");
        assert_eq!(first.moved, 0);
        let worn = blobs.log().worn(usize::MAX);
        assert!(!worn.is_empty(), "more compaction is pending");
        reads(&blobs);

        let second = blobs.tidy().unwrap();
        assert_eq!(second.copied, 0, "the waiting file gets its own round");
        assert_eq!(second.retired, 0);
        assert_eq!(second.moved, 1, "the big file moves within two rounds");
        assert_eq!(left(), 0);
        assert_eq!(
            blobs.log().worn(usize::MAX),
            worn,
            "compaction waits for its turn"
        );
        reads(&blobs);

        let third = blobs.tidy().unwrap();
        assert!(third.copied > 0, "compaction resumes after the file moves");
        assert_eq!(third.moved, 0);
        reads(&blobs);
        for (i, id) in extra.iter().enumerate() {
            let want = i.is_multiple_of(3).then(|| noise(300, i as u64));
            assert_eq!(blobs.get(id).unwrap().map(|blob| blob.body), want);
        }
        assert!(dir.path().join(FRAMED).join(name_of(&ids[0])).is_file());
        drop(blobs);
        reads(&Blobs::sized(dir.path(), SMALL).unwrap());
    }

    #[test]
    fn unpack_writes_every_blob_back_as_the_one_file_an_older_build_reads() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let bodies = [text(1), noise(3000, 2), noise(10_000, 3)];
        let mut stage = Stage::default();
        let ids: Vec<BlobId> = bodies
            .iter()
            .map(|body| stage.put(HashKind::Sha256, "part", body).unwrap())
            .collect();
        blobs.promote(stage).unwrap();
        assert!(dir.path().join(FRAMED).join(name_of(&ids[2])).is_file());

        let unpacked = blobs.unpack().unwrap();
        assert_eq!(
            unpacked,
            Unpacked {
                written: 3,
                unread: 0
            }
        );
        for (id, body) in ids.iter().zip(&bodies) {
            let file = fs::read(dir.path().join(name_of(id))).unwrap();
            assert_eq!(file, frame("part", body).unwrap());
        }
        assert!(!dir.path().join(SEGMENTS).exists());
        assert!(!dir.path().join(FRAMED).exists());
        assert!(!dir.path().join(INDEX).exists());
        let reopened = Blobs::sized(dir.path(), SMALL).unwrap();
        for (id, body) in ids.iter().zip(&bodies) {
            assert_eq!(reopened.get(id).unwrap().unwrap().body, *body);
        }
    }

    fn appended(before: &BTreeMap<PathBuf, u64>, after: &BTreeMap<PathBuf, u64>) -> u64 {
        after
            .iter()
            .map(|(path, len)| len.saturating_sub(before.get(path).copied().unwrap_or(0)))
            .sum()
    }

    #[test]
    fn a_tidy_copies_at_most_a_segment_of_bytes_and_the_next_ones_finish_the_job() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut ids = Vec::new();
        for i in 0..60 {
            let mut stage = Stage::default();
            ids.push(stage.put(HashKind::Sha256, "part", &noise(300, i)).unwrap());
            blobs.promote(stage).unwrap();
        }
        let kept = |i: usize| i.is_multiple_of(3);
        for (i, id) in ids.iter().enumerate() {
            if !kept(i) {
                blobs.remove(id).unwrap();
            }
        }
        blobs.promote(Stage::default()).unwrap();
        let before = every_file(&dir.path().join(SEGMENTS));
        blobs.tidy().unwrap();
        let after = every_file(&dir.path().join(SEGMENTS));
        let copied = appended(&before, &after);
        assert!(
            copied <= SMALL.segment,
            "one tidy copied {copied} bytes, past a segment of {}",
            SMALL.segment
        );
        let reads = |blobs: &Blobs| {
            for (i, id) in ids.iter().enumerate() {
                let want = kept(i).then(|| noise(300, i as u64));
                assert_eq!(
                    blobs.get(id).unwrap().map(|blob| blob.body),
                    want,
                    "blob {i}"
                );
            }
        };
        reads(&blobs);
        let held = segment_bytes(dir.path());
        tidied(&blobs);
        put_noise(&blobs, 300, 1000);
        tidied(&blobs);
        reads(&blobs);
        let left = segment_bytes(dir.path());
        assert!(
            left * 2 < held,
            "{left} bytes stay of {held} once the tidies end"
        );
        drop(blobs);
        reads(&Blobs::sized(dir.path(), SMALL).unwrap());
    }

    #[test]
    fn a_segment_with_bytes_that_do_not_read_is_kept_and_what_it_held_before_them_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut ids = Vec::new();
        let mut first = 0;
        for i in 0..30 {
            let mut stage = Stage::default();
            ids.push(stage.put(HashKind::Sha256, "part", &noise(300, i)).unwrap());
            blobs.promote(stage).unwrap();
            if i == 0 {
                first = segment_bytes(dir.path());
            }
        }
        drop(blobs);
        let oldest = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
        let mut bytes = fs::read(&oldest).unwrap();
        bytes[first as usize + 6] ^= 1;
        fs::write(&oldest, bytes).unwrap();
        fs::remove_dir_all(dir.path().join(INDEX)).unwrap();

        for _ in 0..2 {
            let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
            for _ in 0..3 {
                blobs.tidy().unwrap();
            }
            assert!(
                oldest.is_file(),
                "the segment whose bytes do not read is kept"
            );
            assert_eq!(blobs.get(&ids[0]).unwrap().unwrap().body, noise(300, 0));
            assert!(
                !blobs.has(&ids[1]).unwrap(),
                "the record whose head flipped is not indexed"
            );
            let last = ids.len() - 1;
            assert_eq!(
                blobs.get(&ids[last]).unwrap().unwrap().body,
                noise(300, last as u64)
            );
        }
    }

    fn put_each(blobs: &Blobs, dir: &Path, count: u64) -> (Vec<BlobId>, Vec<u64>) {
        let mut ids = Vec::new();
        let mut ends = Vec::new();
        for i in 0..count {
            let mut stage = Stage::default();
            ids.push(stage.put(HashKind::Sha256, "part", &noise(300, i)).unwrap());
            blobs.promote(stage).unwrap();
            ends.push(segment_bytes(dir));
        }
        (ids, ends)
    }

    fn flip(path: &Path, at: u64) {
        let mut bytes = fs::read(path).unwrap();
        bytes[at as usize] ^= 1;
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_record_that_does_not_read_mid_newest_segment_keeps_every_whole_record_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, ends) = put_each(&blobs, dir.path(), 5);
        drop(blobs);
        let newest = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
        let len = fs::metadata(&newest).unwrap().len();
        assert_eq!(len, ends[4], "five records fit the one segment");
        flip(&newest, ends[1] + 6);
        fs::remove_dir_all(dir.path().join(INDEX)).unwrap();

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert_eq!(fs::metadata(&newest).unwrap().len(), len, "nothing is cut");
        for i in [0, 1, 3, 4] {
            let body = blobs.get(&ids[i]).unwrap().map(|blob| blob.body);
            assert_eq!(body, Some(noise(300, i as u64)), "blob {i}");
        }
        assert!(
            !blobs.has(&ids[2]).unwrap(),
            "the record whose head flipped is not indexed"
        );
        let mut stage = Stage::default();
        let later = stage.put(HashKind::Sha256, "page", &text(9)).unwrap();
        blobs.promote(stage).unwrap();
        blobs.tidy().unwrap();
        drop(blobs);

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert_eq!(blobs.get(&later).unwrap().unwrap().body, text(9));
        assert_eq!(blobs.get(&ids[4]).unwrap().unwrap().body, noise(300, 4));
        assert_eq!(fs::metadata(&newest).unwrap().len(), len);
    }

    #[test]
    fn a_record_a_tidy_finds_damaged_is_not_here_and_its_segment_goes() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let (ids, ends) = put_each(&blobs, dir.path(), 30);
        for (i, id) in ids.iter().enumerate() {
            if i != 1 {
                blobs.remove(id).unwrap();
            }
        }
        blobs.promote(Stage::default()).unwrap();
        drop(blobs);
        let oldest = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
        flip(&oldest, ends[1] - 1);

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        for _ in 0..3 {
            blobs.tidy().unwrap();
        }
        assert!(!blobs.has(&ids[1]).unwrap(), "found damage is not here");
        assert!(!oldest.is_file(), "nothing holds the segment any more");
        assert_eq!(blobs.log().indexed().disagreements, Vec::<String>::new());
    }

    #[test]
    fn a_record_whose_body_does_not_read_is_skipped_whole_and_nothing_inside_it_is_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let other = stage.put(HashKind::Sha256, "page", &text(1)).unwrap();
        blobs.promote(stage).unwrap();
        let mut head = vec![1u8];
        head.extend(abi::encode(&other));
        head.extend(1u64.to_le_bytes());
        head.extend(8u64.to_le_bytes());
        let mut tomb = (head.len() as u32).to_le_bytes().to_vec();
        tomb.extend(&head);
        let crc = crc32fast::hash(&tomb);
        tomb.extend(crc.to_le_bytes());
        let mut body = noise(1000, 3);
        body.extend(&tomb);
        body.extend(noise(1000, 4));
        let before = segment_bytes(dir.path());
        let mut stage = Stage::default();
        let carrier = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        let after = segment_bytes(dir.path());
        drop(blobs);
        let newest = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
        let stored = fs::read(&newest).unwrap();
        let carried = stored
            .windows(tomb.len())
            .position(|bytes| bytes == tomb.as_slice());
        assert!(
            carried.is_some_and(|at| (before..after).contains(&(at as u64))),
            "the carrier keeps a whole tombstone for the other blob in its stored bytes"
        );
        flip(&newest, after - 1);

        for _ in 0..2 {
            let blobs = Blobs::open(dir.path()).unwrap();
            blobs.tidy().unwrap();
            assert_eq!(blobs.get(&other).unwrap().unwrap().body, text(1));
            let read = blobs.get(&carrier);
            assert!(
                !matches!(read, Ok(Some(_))),
                "the record whose body does not read never reads as bytes"
            );
        }
    }

    #[test]
    fn a_store_whose_dir_was_moved_aside_while_open_is_not_the_store_opened_at_its_path() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("blobs");
        let old = Blobs::open(&dir).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "page", &text(8)).unwrap();
        old.promote(stage).unwrap();
        fs::rename(&dir, root.path().join("aside")).unwrap();
        let fresh = Blobs::open(&dir).unwrap();
        assert!(
            !fresh.has(&id).unwrap(),
            "a store opened at the path starts empty"
        );
        assert_eq!(old.get(&id).unwrap().unwrap().body, text(8));
        drop(old);
        let aside = Blobs::open(&root.path().join("aside")).unwrap();
        assert_eq!(aside.get(&id).unwrap().unwrap().body, text(8));
    }

    fn worn(dir: &Path) -> (Blobs, Vec<BlobId>) {
        let blobs = Blobs::sized(dir, SMALL).unwrap();
        let (ids, _) = put_each(&blobs, dir, 30);
        for (i, id) in ids.iter().enumerate() {
            if !i.is_multiple_of(3) {
                blobs.remove(id).unwrap();
            }
        }
        blobs.promote(Stage::default()).unwrap();
        (blobs, ids)
    }

    fn reads_kept(blobs: &Blobs, ids: &[BlobId], released: &[usize]) {
        for (i, id) in ids.iter().enumerate() {
            let kept = i.is_multiple_of(3) && !released.contains(&i);
            let want = kept.then(|| noise(300, i as u64));
            assert_eq!(
                blobs.get(id).unwrap().map(|blob| blob.body),
                want,
                "blob {i}"
            );
        }
    }

    fn held_mid_copy(blobs: &Blobs) -> (CopyGate, std::thread::JoinHandle<()>) {
        let gate = blobs.gate_copies();
        let tidier = blobs.clone();
        let round = std::thread::spawn(move || {
            tidier.tidy().unwrap();
        });
        gate.reached();
        (gate, round)
    }

    fn lock_is_free(blobs: &Blobs) -> bool {
        blobs.shared.log.try_write().is_ok()
    }

    fn copy_dir(from: &Path, to: &Path) {
        for path in every_file(from).into_keys() {
            let into = to.join(path.strip_prefix(from).unwrap());
            fs::create_dir_all(into.parent().unwrap()).unwrap();
            fs::copy(&path, &into).unwrap();
        }
    }

    fn newest(dir: &Path, magic: &[u8; 8]) -> Option<PathBuf> {
        every_file(&dir.join(SEGMENTS))
            .into_keys()
            .filter(|path| fs::read(path).unwrap().starts_with(magic))
            .max()
    }

    #[test]
    fn a_tidy_round_held_mid_copy_holds_no_lock_a_block_needs() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, ids) = worn(dir.path());
        let (gate, round) = held_mid_copy(&blobs);
        assert!(
            lock_is_free(&blobs),
            "a tidy round holds the store's lock while it copies"
        );
        let mut stage = Stage::default();
        let fresh = stage.put(HashKind::Sha256, "page", &text(5)).unwrap();
        blobs.promote(stage).unwrap();
        blobs.remove(&ids[3]).unwrap();
        blobs.promote(Stage::default()).unwrap();
        assert_eq!(blobs.get(&fresh).unwrap().unwrap().body, text(5));
        reads_kept(&blobs, &ids, &[3]);
        drop(gate);
        round.join().unwrap();

        reads_kept(&blobs, &ids, &[3]);
        assert_eq!(blobs.get(&fresh).unwrap().unwrap().body, text(5));
        drop(blobs);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        reads_kept(&blobs, &ids, &[3]);
        assert_eq!(blobs.get(&fresh).unwrap().unwrap().body, text(5));
    }

    #[test]
    fn a_blob_released_between_its_copy_and_the_land_stays_gone_after_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, ids) = worn(dir.path());
        let (gate, round) = held_mid_copy(&blobs);
        assert!(
            lock_is_free(&blobs),
            "a tidy round holds the store's lock while it copies"
        );
        blobs.remove(&ids[0]).unwrap();
        blobs.promote(Stage::default()).unwrap();
        let crashed = tempfile::tempdir().unwrap();
        copy_dir(dir.path(), crashed.path());
        drop(gate);
        round.join().unwrap();
        reads_kept(&blobs, &ids, &[0]);

        for _ in 0..2 {
            let reopened = Blobs::sized(crashed.path(), SMALL).unwrap();
            assert!(
                !reopened.has(&ids[0]).unwrap(),
                "a blob released while its copy waited to land is back after a crash"
            );
            reads_kept(&reopened, &ids, &[0]);
            for _ in 0..ids.len() {
                reopened.tidy().unwrap();
            }
        }
    }

    #[test]
    fn each_stream_cut_in_its_last_write_reopens_with_every_whole_record_before_the_cut() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, ids) = worn(dir.path());
        let (gate, round) = held_mid_copy(&blobs);
        assert!(
            newest(dir.path(), b"dtblobc1").is_some(),
            "a tidy round writes its copies to segments of their own"
        );
        let framed = frame("page", &text(6)).unwrap();
        let cut = id_of(HashKind::Sha256, &framed).unwrap();
        let record = segments::record(cut, &framed, blobs.shared.sizes.frame).unwrap();
        blobs.log().log(&record).unwrap();
        let crashed = tempfile::tempdir().unwrap();
        copy_dir(dir.path(), crashed.path());
        drop(gate);
        round.join().unwrap();

        let mut cuts = Vec::new();
        for magic in [b"dtblobs1", b"dtblobc1"] {
            let path = newest(crashed.path(), magic).unwrap();
            let &(at, size) = segments::heads(&path).last().unwrap();
            fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .unwrap()
                .set_len(at + size / 2)
                .unwrap();
            cuts.push((path, at));
        }
        let reopened = Blobs::sized(crashed.path(), SMALL).unwrap();
        for (path, at) in &cuts {
            assert_eq!(
                fs::metadata(path).unwrap().len(),
                *at,
                "{} is cut back to its last whole record",
                path.display()
            );
        }
        assert!(
            !reopened.has(&cut).unwrap(),
            "the blob whose write was cut is absent"
        );
        reads_kept(&reopened, &ids, &[]);
        let mut stage = Stage::default();
        let after = stage.put(HashKind::Sha256, "page", &text(7)).unwrap();
        reopened.promote(stage).unwrap();
        for _ in 0..ids.len() {
            reopened.tidy().unwrap();
        }
        drop(reopened);
        let reopened = Blobs::sized(crashed.path(), SMALL).unwrap();
        reads_kept(&reopened, &ids, &[]);
        assert_eq!(reopened.get(&after).unwrap().unwrap().body, text(7));
        assert!(!reopened.has(&cut).unwrap());
    }

    #[test]
    fn a_tidy_round_says_what_it_copied_moved_and_retired() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, ids) = worn(dir.path());
        let bodies = [text(11), text(12), text(13)];
        for body in &bodies {
            let framed = frame("page", body).unwrap();
            let id = id_of(HashKind::Sha256, &framed).unwrap();
            fs::write(dir.path().join(name_of(&id)), &framed).unwrap();
        }
        let before = every_file(&dir.path().join(SEGMENTS));
        let mut said = Tidied::default();
        for _ in 0..ids.len() + bodies.len() {
            let round = blobs.tidy().unwrap();
            said.copied += round.copied;
            said.moved += round.moved;
            said.retired += round.retired;
        }
        let after = every_file(&dir.path().join(SEGMENTS));
        let retired = before
            .keys()
            .filter(|path| !after.contains_key(*path))
            .count() as u64;
        let copied: u64 = after
            .iter()
            .filter(|(path, _)| fs::read(path).unwrap().starts_with(b"dtblobc1"))
            .map(|(path, len)| len - before.get(path).copied().unwrap_or(8))
            .sum();
        assert!(
            retired > 0 && copied > 0,
            "the rounds retired {retired} and copied {copied}"
        );
        assert_eq!(
            said,
            Tidied {
                copied,
                moved: bodies.len() as u64,
                retired
            }
        );
        reads_kept(&blobs, &ids, &[]);
    }

    #[test]
    fn a_store_opened_twice_in_a_process_is_one_store_and_holds_its_lock_until_the_last_drop() {
        let dir = tempfile::tempdir().unwrap();
        let first = Blobs::open(dir.path()).unwrap();
        let second = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "page", &text(2)).unwrap();
        first.promote(stage).unwrap();
        assert_eq!(second.get(&id).unwrap().unwrap().body, text(2));

        let held = fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join(HELD))
            .unwrap();
        assert!(matches!(held.try_lock(), Err(fs::TryLockError::WouldBlock)));
        drop(first);
        assert!(matches!(held.try_lock(), Err(fs::TryLockError::WouldBlock)));
        drop(second);
        held.try_lock().unwrap();
    }

    #[test]
    fn an_open_waits_for_the_store_another_thread_is_still_closing() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "page", &text(2)).unwrap();
        blobs.promote(stage).unwrap();
        let path = blobs.dir().to_path_buf();
        let (closing, reached) = mpsc::sync_channel(0);
        let (awaited, go) = mpsc::sync_channel::<()>(1);
        let last_holder = std::thread::spawn(move || {
            AT_A_CLOSE.set(Some(Box::new(move || {
                rows::Rows::open(&path.join(INDEX), b'z').unwrap();
                Retention::open(&path).unwrap();
                Unsettled::open(&path).unwrap();
                closing.send(()).unwrap();
                let _ = go.recv();
            })));
            drop(blobs);
        });
        reached
            .recv()
            .expect("every database of the store closes before its lock is let go");
        Blobs::open(other.path()).unwrap();
        AT_A_CLOSE.set(Some(Box::new(move || awaited.send(()).unwrap())));
        let reopened = Blobs::open(dir.path()).unwrap();
        last_holder.join().unwrap();
        assert_eq!(reopened.get(&id).unwrap().unwrap().body, text(2));
    }

    #[test]
    fn a_closed_store_opens_again_while_a_forked_child_still_has_its_lock_file() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let inherited = blobs.shared.held.file.try_clone().unwrap();
        drop(blobs);
        Blobs::open(dir.path()).unwrap();
        drop(inherited);
    }

    #[test]
    fn a_store_only_a_hold_still_has_is_the_one_opened_again_at_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let id = crate::id_of(HashKind::Sha256, b"released").unwrap();
        blobs.retention().keep(&[id], 2).unwrap();
        let hold = blobs.hold(1, u64::MAX);
        drop(blobs);
        let again = Blobs::open(dir.path()).unwrap();
        let names = Arc::new(|_: &[BlobId]| Ok(std::collections::BTreeSet::new()));
        again.retention().committed(2, names);
        assert!(again.retention().claim(1, &[]).unwrap().is_none());
        drop(hold);
        assert!(again.retention().claim(1, &[]).unwrap().is_some());
    }

    fn inflated_so_far() -> u64 {
        INFLATED.with(std::cell::Cell::get)
    }

    fn planned_so_far() -> u64 {
        PLANNED.with(std::cell::Cell::get)
    }

    fn segment_file(dir: &Path, n: u64) -> PathBuf {
        dir.join(SEGMENTS).join(format!("{n:020}"))
    }

    #[test]
    fn a_tidy_moves_a_needed_tomb_and_frees_it_once_the_put_it_names_is_retired() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let put = |seed: u64| {
            let mut stage = Stage::default();
            let id = stage
                .put(HashKind::Sha256, "part", &noise(300, seed))
                .unwrap();
            blobs.promote(stage).unwrap();
            id
        };
        let agrees = |blobs: &Blobs, when: &str| {
            let indexed = blobs.log().indexed();
            assert!(
                indexed.disagreements.is_empty(),
                "{when}: {:?}",
                indexed.disagreements
            );
        };
        let removed = put(1000);
        let first = blobs.log().segment_of(&removed).unwrap();
        let mut keepers = Vec::new();
        loop {
            let id = put(1001 + keepers.len() as u64);
            let rolled = blobs.log().segment_of(&id) != Some(first);
            keepers.push(id);
            if rolled {
                break;
            }
        }
        blobs.remove(&removed).unwrap();
        blobs.promote(Stage::default()).unwrap();
        let (tombed, targets) = blobs.log().tomb_of(&removed).unwrap();
        assert_ne!(tombed, first);
        assert_eq!(
            targets,
            vec![first],
            "the tomb names the segment its put still lies in"
        );
        let mut fillers = Vec::new();
        loop {
            let id = put(2000 + fillers.len() as u64);
            let rolled = blobs.log().segment_of(&id) != Some(tombed);
            fillers.push(id);
            if rolled {
                break;
            }
        }
        let in_the_tombs_segment = keepers.pop().unwrap();
        for id in fillers.iter().chain([&in_the_tombs_segment]) {
            blobs.remove(id).unwrap();
        }
        blobs.promote(Stage::default()).unwrap();
        agrees(&blobs, "worn");
        assert!(blobs.log().worn(usize::MAX).contains(&tombed));
        assert!(!blobs.log().worn(usize::MAX).contains(&first));
        let short = blobs.plan(tombed, 1).unwrap().unwrap();
        assert!(
            !short.drains,
            "a plan that leaves a needed tomb behind does not drain its segment"
        );

        blobs.tidy().unwrap();
        agrees(&blobs, "after the round that moves the tomb");
        let (moved, targets) = blobs.log().tomb_of(&removed).unwrap();
        assert_ne!(moved, tombed, "the round moved the needed tomb");
        assert_eq!(targets, vec![first]);
        assert!(
            !segment_file(dir.path(), tombed).exists(),
            "the segment the tomb left is retired"
        );
        assert_eq!(blobs.get(&removed).unwrap(), None);

        for id in &keepers {
            blobs.remove(id).unwrap();
        }
        blobs.promote(Stage::default()).unwrap();
        for round in 0..fillers.len() + keepers.len() {
            blobs.tidy().unwrap();
            agrees(&blobs, &format!("round {round}"));
        }
        assert!(
            !segment_file(dir.path(), first).exists(),
            "the segment the removed put lay in is retired"
        );
        let freed = blobs
            .log()
            .tomb_of(&removed)
            .is_none_or(|(_, targets)| targets.is_empty());
        assert!(freed, "the tomb names no segment once its put is retired");
        assert_eq!(blobs.get(&removed).unwrap(), None);
        drop(blobs);

        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        agrees(&blobs, "reopened");
        assert_eq!(blobs.get(&removed).unwrap(), None);
        for id in &keepers {
            assert_eq!(blobs.get(id).unwrap(), None);
        }
    }

    #[test]
    fn a_range_of_a_segment_record_inflates_only_the_frames_it_covers() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(5 * FRAME_BYTES + 77, 6);
        let head = header("part", body.len() as u64).len();
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        assert!(
            !blobs.framed_path(&id).is_file(),
            "a blob under a segment is a segment record"
        );
        let frame = FRAME_BYTES as usize;
        let ranges = [
            (3 * frame + 5, 6, 1),
            (2 * frame - head - 3, 6, 2),
            (body.len() - 10, 100, 1),
        ];
        for (at, want, frames) in ranges {
            let before = inflated_so_far();
            let read = blobs
                .read(&id, at as u64, want as u64, &Decoded::default())
                .unwrap()
                .unwrap();
            let spent = inflated_so_far() - before;
            assert_eq!(read, body[at..(at + want).min(body.len())]);
            assert!(
                spent <= frames * FRAME_BYTES,
                "a read of {want} bytes at {at} inflated {spent} bytes, past {frames} frames"
            );
        }
    }

    #[test]
    fn one_reader_decodes_a_whole_record_once_for_every_range_it_reads() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(100 << 10, 9);
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        let framed = framed_len("part", body.len() as u64);
        let kept = Decoded::default();
        let before = inflated_so_far();
        for at in [0, 4096, 50_000, body.len() - 9] {
            let read = blobs.read(&id, at as u64, 9, &kept).unwrap().unwrap();
            assert_eq!(read, body[at..at + 9]);
        }
        assert_eq!(
            inflated_so_far() - before,
            framed,
            "four ranges decode the record once"
        );
        let before = inflated_so_far();
        blobs.read(&id, 0, 9, &Decoded::default()).unwrap().unwrap();
        assert_eq!(
            inflated_so_far() - before,
            framed,
            "the next reader decodes it anew"
        );
    }

    #[test]
    fn one_reader_decodes_each_frame_of_a_record_once_for_every_range_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(3 * FRAME_BYTES + 77, 10);
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        let frame = FRAME_BYTES as usize;
        let kept = Decoded::default();
        let before = inflated_so_far();
        for at in [frame + 5, frame + 4096, frame + 70_000, 2 * frame - 100] {
            let read = blobs.read(&id, at as u64, 9, &kept).unwrap().unwrap();
            assert_eq!(read, body[at..at + 9]);
        }
        assert_eq!(
            inflated_so_far() - before,
            FRAME_BYTES,
            "four ranges in one frame decode it once"
        );
    }

    #[test]
    fn one_reader_decodes_each_frame_of_a_big_blob_once_for_every_range_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(SEGMENT_BYTES + 3 * FRAME_BYTES + 77, 11);
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        assert!(
            blobs.framed_path(&id).is_file(),
            "a blob past a segment is its own file of frames"
        );
        let frame = FRAME_BYTES as usize;
        let kept = Decoded::default();
        let before = inflated_so_far();
        for at in [
            8 * frame + 5,
            8 * frame + 4096,
            8 * frame + 70_000,
            9 * frame - 100,
        ] {
            let read = blobs.read(&id, at as u64, 9, &kept).unwrap().unwrap();
            assert_eq!(read, body[at..at + 9]);
        }
        assert_eq!(
            inflated_so_far() - before,
            FRAME_BYTES,
            "four ranges in one frame decode it once"
        );
    }

    #[test]
    fn a_reader_holds_only_the_piece_its_last_range_fell_in() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(3 * FRAME_BYTES + 77, 12);
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        let frame = FRAME_BYTES as usize;
        let kept = Decoded::default();
        for at in [frame + 5, 2 * frame + 5] {
            let read = blobs.read(&id, at as u64, 9, &kept).unwrap().unwrap();
            assert_eq!(read, body[at..at + 9]);
        }
        let held = kept
            .last
            .lock()
            .unwrap()
            .as_ref()
            .map(|held| (held.id, held.piece));
        let second = Piece::Frame {
            size: FRAME_BYTES,
            n: 2,
        };
        assert_eq!(
            held,
            Some((id, second)),
            "the reader let the first frame go"
        );
        let before = inflated_so_far();
        blobs
            .read(&id, frame as u64 + 5, 9, &kept)
            .unwrap()
            .unwrap();
        assert_eq!(
            inflated_so_far() - before,
            FRAME_BYTES,
            "a range back in a frame the reader left decodes it again"
        );
    }

    #[test]
    fn a_flipped_byte_in_one_frame_of_a_record_fails_only_the_ranges_that_cover_it() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let body = noise(3 * FRAME_BYTES, 8);
        let before = every_file(dir.path());
        let mut stage = Stage::default();
        let id = stage.put(HashKind::Sha256, "part", &body).unwrap();
        blobs.promote(stage).unwrap();
        let (file, _, now) = grown(&before, &every_file(dir.path()));
        flip(&file, now - 1);

        assert_eq!(
            blobs
                .read(&id, 5, 100, &Decoded::default())
                .unwrap()
                .unwrap(),
            body[5..105]
        );
        let end = body.len() as u64 - 100;
        let covering = blobs.read(&id, end, 100, &Decoded::default()).unwrap();
        assert_eq!(covering, None);
        assert_eq!(blobs.get(&id).unwrap(), None);
    }

    const OLDER: &str = "fixtures/segment-whole-records";

    fn older_bodies() -> [(&'static str, Vec<u8>); 2] {
        let ramp: Vec<u8> = (0..3 * FRAME_BYTES + 5).map(|i| (i % 251) as u8).collect();
        [("page", text(1)), ("part", ramp)]
    }

    fn older_ids() -> Vec<BlobId> {
        older_bodies()
            .iter()
            .map(|(kind, body)| id_of(HashKind::Sha256, &frame(kind, body).unwrap()).unwrap())
            .collect()
    }

    fn older_store() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let segments = dir.path().join(SEGMENTS);
        fs::create_dir_all(&segments).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join(OLDER);
        fs::copy(&fixture, segments.join(format!("{:020}", 1))).unwrap();
        dir
    }

    #[test]
    fn records_older_builds_wrote_read_back_whole_and_by_range() {
        let dir = older_store();
        let blobs = Blobs::open(dir.path()).unwrap();
        let bodies = older_bodies();
        for ((kind, body), id) in bodies.iter().zip(older_ids()) {
            let blob = blobs.get(&id).unwrap().unwrap();
            assert_eq!((blob.kind.as_str(), &blob.body), (*kind, body));
            let at = body.len() / 2;
            assert_eq!(
                blobs
                    .read(&id, at as u64, 9, &Decoded::default())
                    .unwrap()
                    .unwrap(),
                body[at..at + 9]
            );
        }
    }

    #[test]
    fn a_tidy_rewrites_records_older_builds_wrote_so_a_range_inflates_one_frame() {
        let dir = older_store();
        let blobs = Blobs::open(dir.path()).unwrap();
        let bodies = older_bodies();
        let ids = older_ids();
        let big = &bodies[1].1;
        let at = 2 * FRAME_BYTES as usize + 7;
        let range = |blobs: &Blobs| {
            let before = inflated_so_far();
            let read = blobs
                .read(&ids[1], at as u64, 6, &Decoded::default())
                .unwrap()
                .unwrap();
            assert_eq!(read, big[at..at + 6]);
            inflated_so_far() - before
        };
        let whole = framed_len("part", big.len() as u64);
        assert_eq!(
            range(&blobs),
            whole,
            "a record an older build wrote inflates whole until a tidy rewrites it"
        );
        put_noise(&blobs, SEGMENT_BYTES - 1024, 0);
        blobs.tidy().unwrap();
        let older = dir.path().join(SEGMENTS).join(format!("{:020}", 1));
        assert!(
            !older.exists(),
            "a tidy rewrites every record of the older segment and retires it"
        );
        let reads = |blobs: &Blobs| {
            for ((kind, body), id) in bodies.iter().zip(&ids) {
                let blob = blobs.get(id).unwrap().unwrap();
                assert_eq!((blob.kind.as_str(), &blob.body), (*kind, body));
            }
            let spent = range(blobs);
            assert!(
                spent <= FRAME_BYTES,
                "a range of a rewritten record inflated {spent} bytes"
            );
        };
        reads(&blobs);
        drop(blobs);
        reads(&Blobs::open(dir.path()).unwrap());
    }

    fn leb(bytes: &[u8]) -> Option<(u64, u64)> {
        let mut value = 0u64;
        for (index, byte) in bytes.iter().take(5).enumerate() {
            value |= u64::from(byte & 0x7f) << (7 * index);
            if byte & 0x80 == 0 {
                return Some((value, index as u64 + 1));
            }
        }
        None
    }

    fn counted(blobs: &Blobs, code: &BlobId, reads: &mut u64, offset: u64, len: u64) -> Vec<u8> {
        *reads += 1;
        blobs
            .read(code, offset, len, &Decoded::default())
            .unwrap()
            .unwrap()
    }

    fn source_of(blobs: &Blobs, code: &BlobId, reads: &mut u64) -> bool {
        let name = b"ducktape.source";
        if counted(blobs, code, reads, 0, 8) != b"\0asm\x01\0\0\0" {
            return false;
        }
        let mut offset = 8u64;
        loop {
            let head = counted(blobs, code, reads, offset, 6);
            let Some((&section, rest)) = head.split_first() else {
                return false;
            };
            let Some((size, used)) = leb(rest) else {
                return false;
            };
            let body = offset + 1 + used;
            let end = body + size;
            let custom = section == 0;
            if custom {
                let named = counted(blobs, code, reads, body, 5);
                let Some((length, used)) = leb(&named) else {
                    return false;
                };
                let at = body + used;
                let sized = length == name.len() as u64;
                let ours = sized && counted(blobs, code, reads, at, length) == name;
                if ours {
                    counted(blobs, code, reads, at + length, end - at - length);
                    return true;
                }
            }
            offset = end;
        }
    }

    fn worn_store(dir: &Path) -> (Blobs, Vec<(BlobId, Vec<u8>)>) {
        let blobs = Blobs::sized(dir, SMALL).unwrap();
        let mut put = Vec::new();
        for i in 0..120 {
            let mut stage = Stage::default();
            let bytes = noise(300, i);
            put.push((stage.put(HashKind::Sha256, "part", &bytes).unwrap(), bytes));
            blobs.promote(stage).unwrap();
        }
        let mut kept = Vec::new();
        for (i, (id, bytes)) in put.into_iter().enumerate() {
            match i.is_multiple_of(5) {
                true => kept.push((id, bytes)),
                false => {
                    blobs.remove(&id).unwrap();
                }
            }
        }
        blobs.promote(Stage::default()).unwrap();
        (blobs, kept)
    }

    /// A round on a thread of its own, once it waits for the rows an earlier flush has not written.
    fn tidying(blobs: &Blobs) -> std::thread::JoinHandle<Tidied> {
        let round = std::thread::spawn({
            let blobs = blobs.clone();
            move || blobs.tidy().unwrap()
        });
        while !blobs.log().waited() {
            std::thread::yield_now();
        }
        round
    }

    #[test]
    fn a_drained_segment_stays_until_the_rows_that_stop_naming_it_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, kept) = worn_store(dir.path());
        let syncing = blobs.log().dirty(Writer::Block).unwrap();
        let before = every_file(&dir.path().join(SEGMENTS));
        let round = tidying(&blobs);
        let during = every_file(&dir.path().join(SEGMENTS));
        assert!(
            before.keys().all(|path| during.contains_key(path)),
            "no drained segment goes while an earlier flush's rows are unwritten"
        );
        blobs.flush_dirty(syncing).unwrap();
        let tidied = round.join().unwrap();
        assert!(tidied.retired > 0, "the round drains worn segments");
        let after = every_file(&dir.path().join(SEGMENTS));
        let removed = before
            .keys()
            .filter(|path| !after.contains_key(*path))
            .count() as u64;
        assert_eq!(
            removed, tidied.retired,
            "the round's rows follow the earlier flush's, and what it drained goes"
        );
        for (id, bytes) in &kept {
            let read = blobs
                .read(id, 0, bytes.len() as u64, &Decoded::default())
                .unwrap();
            assert_eq!(read.as_ref(), Some(bytes));
        }
    }

    #[test]
    fn a_stop_before_the_rows_are_written_keeps_every_blob_a_drained_segment_held() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, kept) = worn_store(dir.path());
        let syncing = blobs.log().dirty(Writer::Block).unwrap();
        let round = tidying(&blobs);
        let stop = tempfile::tempdir().unwrap();
        copy_dir(dir.path(), stop.path());
        blobs.flush_dirty(syncing).unwrap();
        assert!(round.join().unwrap().retired > 0);
        let reopened = Blobs::sized(stop.path(), SMALL).unwrap();
        for (id, bytes) in &kept {
            assert!(reopened.has(id).unwrap());
            let read = reopened
                .read(id, 0, bytes.len() as u64, &Decoded::default())
                .unwrap();
            assert_eq!(read.as_ref(), Some(bytes));
        }
    }

    #[test]
    fn a_round_plans_no_segment_past_one_its_budget_leaves_records_in() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut ids = Vec::new();
        for i in 0..120 {
            let mut stage = Stage::default();
            ids.push(stage.put(HashKind::Sha256, "part", &noise(300, i)).unwrap());
            blobs.promote(stage).unwrap();
        }
        for (i, id) in ids.iter().enumerate() {
            if !i.is_multiple_of(5) {
                blobs.remove(id).unwrap();
            }
        }
        blobs.promote(Stage::default()).unwrap();
        let worn = blobs.log().worn(usize::MAX);
        assert!(worn.len() > 2, "removals wore several segments: {worn:?}");
        let first = blobs.plan(worn[0], 1).unwrap().unwrap();
        assert!(
            !first.drains,
            "a budget of one byte leaves the segment's records"
        );
        assert_eq!(first.bytes, 0);
        let whole = blobs.plan(worn[0], SMALL.segment).unwrap().unwrap();
        assert!(whole.drains, "a whole budget drains one worn segment");

        let worn = blobs.log().worn(usize::MAX).len() as u64;
        let before = every_file(&dir.path().join(SEGMENTS));
        let planned_before = planned_so_far();
        let tidied = blobs.tidy().unwrap();
        let planned = planned_so_far() - planned_before;
        let after = every_file(&dir.path().join(SEGMENTS));
        let retired = before
            .keys()
            .filter(|path| !after.contains_key(*path))
            .count() as u64;
        assert!(retired > 0, "a round retires the worn segments it drains");
        assert_eq!(tidied.retired, retired);
        assert_eq!(
            planned,
            retired + 1,
            "a round plans the segments it drains and the one its budget stops in, and no more"
        );
        assert!(
            planned < worn,
            "worn segments past the stop wait for the next round: {planned} of {worn}"
        );
        for _ in 0..ids.len() {
            blobs.tidy().unwrap();
        }
        for (i, id) in ids.iter().enumerate() {
            let want = i.is_multiple_of(5).then(|| noise(300, i as u64));
            assert_eq!(
                blobs.get(id).unwrap().map(|blob| blob.body),
                want,
                "blob {i}"
            );
        }
        drop(blobs);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        for (i, id) in ids.iter().enumerate() {
            let want = i.is_multiple_of(5).then(|| noise(300, i as u64));
            assert_eq!(
                blobs.get(id).unwrap().map(|blob| blob.body),
                want,
                "blob {i}"
            );
        }
    }

    #[test]
    fn a_round_takes_a_page_of_worn_segments_and_walks_no_row_of_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        let mut stage = Stage::default();
        let ids: Vec<BlobId> = (0..2 * SWEEP_PAGE as u64)
            .map(|i| {
                stage
                    .put(HashKind::Sha256, "part", &noise(3000, i))
                    .unwrap()
            })
            .collect();
        blobs.promote(stage).unwrap();
        blobs.remove_page(&ids).unwrap();
        let worn = blobs.log().worn(usize::MAX);
        assert!(worn.len() > SWEEP_PAGE, "each removal wore a segment");

        let walked = blobs.log().walks();
        assert_eq!(blobs.log().worn(SWEEP_PAGE), worn[..SWEEP_PAGE]);
        assert_eq!(
            blobs.log().walks(),
            walked,
            "a block waits for the lock this is read under"
        );
        let planned = planned_so_far();
        assert!(blobs.tidy().unwrap().retired > 0);
        assert!(
            planned_so_far() - planned <= SWEEP_PAGE as u64,
            "what a round does grows with no backlog"
        );

        let left = blobs.log().worn(usize::MAX);
        assert!(!left.is_empty());
        drop(blobs);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        assert_eq!(
            blobs.log().worn(usize::MAX),
            left,
            "an open knows every worn segment again"
        );
        for _ in 0..4 {
            blobs.tidy().unwrap();
        }
        assert_eq!(blobs.log().worn(usize::MAX), Vec::<u64>::new());
    }

    #[test]
    fn each_segment_lists_exactly_the_records_and_tombs_the_log_holds_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, ids) = worn(dir.path());
        let agrees = |blobs: &Blobs, when: &str| {
            let indexed = blobs.log().indexed();
            assert!(
                indexed.disagreements.is_empty(),
                "{when}: {:?}",
                indexed.disagreements
            );
            indexed
        };
        let first = agrees(&blobs, "worn");
        assert!(first.tombs > 0, "removals logged tombs");
        assert!(
            first.targets > 0,
            "a tomb names a segment its put still lies in"
        );
        for round in 0..ids.len() {
            blobs.tidy().unwrap();
            agrees(&blobs, &format!("after round {round}"));
        }
        let mut stage = Stage::default();
        stage.put(HashKind::Sha256, "page", &text(7)).unwrap();
        blobs.promote(stage).unwrap();
        blobs.remove(&ids[3]).unwrap();
        blobs.promote(Stage::default()).unwrap();
        agrees(&blobs, "after a put and a removal");
        drop(blobs);
        let blobs = Blobs::sized(dir.path(), SMALL).unwrap();
        agrees(&blobs, "reopened");
        for round in 0..ids.len() {
            blobs.tidy().unwrap();
            agrees(&blobs, &format!("after reopened round {round}"));
        }
    }

    const BENCH: Sizes = Sizes {
        segment: 1 << 20,
        frame: 64 << 10,
    };

    fn bench_dir() -> Option<PathBuf> {
        std::env::var_os("BLOB_BENCH_STORE").map(PathBuf::from)
    }

    fn bench_env(name: &str) -> Option<usize> {
        std::env::var(name).ok().map(|value| value.parse().unwrap())
    }

    #[cfg(target_os = "linux")]
    fn bench_place(cpu: Option<usize>, nice: i32) {
        if let Some(cpu) = cpu {
            let mut set = rustix::thread::CpuSet::new();
            set.set(cpu);
            rustix::thread::sched_setaffinity(None, &set).unwrap();
        }
        let thread = rustix::thread::gettid();
        rustix::process::setpriority_process(Some(thread), nice).unwrap();
    }

    #[cfg(not(target_os = "linux"))]
    fn bench_place(_: Option<usize>, _: i32) {}

    fn resident() -> u64 {
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let line = status
            .lines()
            .find(|line| line.starts_with("VmRSS:"))
            .unwrap();
        let kib: u64 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        kib << 10
    }

    #[test]
    #[ignore]
    fn bench_build_a_store_of_worn_segments() {
        let Some(dir) = bench_dir() else {
            return;
        };
        let held: u64 = std::env::var("BLOB_BENCH_HELD").unwrap().parse().unwrap();
        let blobs = Blobs::sized(&dir, BENCH).unwrap();
        let mut stage = Stage::default();
        for i in 0..3 * held {
            stage.put(HashKind::Sha256, "part", &noise(100, i)).unwrap();
        }
        let written: Vec<BlobId> = stage.ids().copied().collect();
        blobs.promote(stage).unwrap();
        for (i, id) in written.iter().enumerate() {
            if !i.is_multiple_of(3) {
                blobs.remove(id).unwrap();
            }
        }
        blobs.promote(Stage::default()).unwrap();
        let worn = blobs.log().worn(usize::MAX).len();
        println!("bench: built {held} held blobs over {worn} worn segments");
    }

    #[test]
    #[ignore]
    fn bench_one_tidy_round_beside_commits() {
        let Some(dir) = bench_dir() else {
            return;
        };
        let before = resident();
        let blobs = Blobs::sized(&dir, BENCH).unwrap();
        let grew = resident().saturating_sub(before);
        let held = blobs.log().ids().unwrap().len() as u64;
        let worn = blobs.log().worn(usize::MAX).len();
        let tidy_cpu = bench_env("BLOB_BENCH_TIDY_CPU");
        let commit_cpu = bench_env("BLOB_BENCH_COMMIT_CPU");
        let nice = bench_env("BLOB_BENCH_TIDY_NICE").unwrap_or(0) as i32;
        let spinners = bench_env("BLOB_BENCH_SPINNERS").unwrap_or(0);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let spinning: Vec<_> = (0..spinners)
            .map(|_| {
                let done = done.clone();
                std::thread::spawn(move || {
                    bench_place(tidy_cpu, 0);
                    while !done.load(Ordering::Relaxed) {
                        std::hint::spin_loop();
                    }
                })
            })
            .collect();
        let committing = std::thread::spawn({
            let (blobs, done) = (blobs.clone(), done.clone());
            move || {
                bench_place(commit_cpu, 0);
                let mut longest = std::time::Duration::ZERO;
                let mut commits = 0u64;
                while !done.load(Ordering::Relaxed) {
                    let mut stage = Stage::default();
                    stage.put(HashKind::Sha256, "page", &text(commits)).unwrap();
                    let began = std::time::Instant::now();
                    blobs.promote(stage).unwrap();
                    longest = longest.max(began.elapsed());
                    commits += 1;
                }
                (commits, longest)
            }
        });
        let tidying = std::thread::spawn({
            let blobs = blobs.clone();
            move || {
                bench_place(tidy_cpu, nice);
                let began = std::time::Instant::now();
                let tidied = blobs.tidy().unwrap();
                (tidied, began.elapsed())
            }
        });
        let (tidied, round) = tidying.join().unwrap();
        done.store(true, Ordering::Relaxed);
        let (commits, longest) = committing.join().unwrap();
        for spinner in spinning {
            spinner.join().unwrap();
        }
        println!(
            "bench: tidy on cpu {tidy_cpu:?} at nice {nice} beside {spinners} nice-0 spinners, \
             commits on cpu {commit_cpu:?}"
        );
        println!(
            "bench: {held} held, {worn} worn segments, opening grew resident memory {grew} bytes \
             ({} a held blob), one round {round:?} copied {} bytes and retired {}, {commits} \
             commits beside it, the longest {longest:?}",
            grew / held.max(1),
            tidied.copied,
            tidied.retired
        );
    }

    #[test]
    #[ignore]
    fn bench_a_source_section_read_from_each_code() {
        let Some(codes) = std::env::var_os("BLOB_BENCH_CODES") else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let mut ids = Vec::new();
        for entry in fs::read_dir(codes).unwrap() {
            let framed = fs::read(entry.unwrap().path()).unwrap();
            let (header, body) = parse(&framed).unwrap();
            ids.push(stage.put(HashKind::Sha256, &header.kind, body).unwrap());
        }
        blobs.promote(stage).unwrap();
        let mut reads = 0;
        let mut found = 0;
        let before = inflated_so_far();
        let began = std::time::Instant::now();
        for id in &ids {
            found += u64::from(source_of(&blobs, id, &mut reads));
        }
        let took = began.elapsed();
        println!(
            "bench: {} codes, {found} sources, {reads} ranged reads, {} bytes inflated, {took:?}",
            ids.len(),
            inflated_so_far() - before
        );
    }
}
