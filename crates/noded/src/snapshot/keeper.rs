// The thread that keeps a node's snapshots. It copies every commitment file once, beside the blocks,
// then lays each epoch's clones over the snapshot before and publishes it whole, so a snapshot costs
// what its epoch touched. It lends the newest to downloads and leaves the one a download reads alone.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use statesync::{Anchor, Head, Manifest};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{ANCHOR, MANIFEST, RUNTIME, Reflink, Refused};

const LAID: &str = ".laid";

pub(super) enum Event {
    Copy {
        height: u64,
        store: String,
        told: UnboundedSender<Told>,
    },
    CopyOne,
    Cut(Box<Cut>),
    Lend(oneshot::Sender<Option<Held>>),
    Returned(u64),
    Stop,
    #[cfg(test)]
    Settled(mpsc::Sender<()>),
}

/// What became of the copy the writer asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Told {
    Whole,
    Lost,
    Unsupported,
}

/// What an epoch touched, as the writer took it at the epoch's last block.
pub(super) struct Cut {
    pub(super) height: u64,
    pub(super) head: Head,
    pub(super) fresh: PathBuf,
    pub(super) cloned: Vec<PathBuf>,
    pub(super) gone: Vec<PathBuf>,
    pub(super) goes_on: Vec<String>,
}

impl Cut {
    fn goes_on(&self, partition: &OsStr) -> bool {
        let partition = partition.to_string_lossy();
        let mut prefixes = self.goes_on.iter();
        prefixes.any(|prefix| partition.starts_with(prefix.as_str()))
    }
}

#[derive(Clone)]
pub(super) struct Kept {
    pub(super) height: u64,
    pub(super) dir: PathBuf,
    pub(super) head: Head,
}

impl Kept {
    fn open(snapshots: &Path, height: u64) -> io::Result<Kept> {
        let dir = snapshots.join(height.to_string());
        let written = std::fs::read(dir.join(MANIFEST))?;
        let manifest: Manifest = abi::decode(&written)
            .map_err(|refusal| io::Error::new(io::ErrorKind::InvalidData, refusal.sentence))?;
        let its_own = manifest.tip.height == height;
        if !its_own {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("its manifest names height {}", manifest.tip.height),
            ));
        }
        let anchor: Anchor = abi::decode(&std::fs::read(dir.join(ANCHOR))?)
            .map_err(|refusal| io::Error::new(io::ErrorKind::InvalidData, refusal.sentence))?;
        Ok(Kept {
            height,
            dir,
            head: Head {
                tip: manifest.tip,
                anchor,
                targets: manifest.targets,
            },
        })
    }
}

/// A snapshot as one download reads it. Nothing in it changes until this is dropped.
pub(crate) struct Held {
    pub(super) kept: Kept,
    returned: mpsc::Sender<Event>,
}

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.returned.send(Event::Returned(self.kept.height));
    }
}

#[derive(Clone)]
pub(crate) struct Lender(mpsc::Sender<Event>);

impl Lender {
    pub(crate) async fn lent(&self) -> Option<Held> {
        let (asker, lent) = oneshot::channel();
        self.0.send(Event::Lend(asker)).ok()?;
        lent.await.ok().flatten()
    }
}

pub(crate) struct Keeper {
    events: mpsc::Sender<Event>,
    thread: Option<JoinHandle<()>>,
}

impl Keeper {
    pub(crate) fn start(dir: PathBuf, runtime: PathBuf, reflink: Reflink) -> io::Result<Keeper> {
        let (events, heard) = mpsc::channel();
        let keeping = Keeping {
            newest: adopted(&dir),
            dir,
            runtime,
            reflink,
            events: events.clone(),
            tree: Tree::None,
            told: None,
            readers: BTreeMap::new(),
        };
        let thread = std::thread::Builder::new()
            .name("snapshots".into())
            .spawn(move || keeping.run(heard))?;
        Ok(Keeper {
            events,
            thread: Some(thread),
        })
    }

    pub(crate) fn lender(&self) -> Lender {
        Lender(self.events.clone())
    }

    pub(super) fn send(&self, event: Event) {
        let _ = self.events.send(event);
    }
}

impl Drop for Keeper {
    fn drop(&mut self) {
        self.send(Event::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The files the next cut is laid over.
enum Tree {
    None,
    Copying(Copying),
    Laid,
    Newest,
}

struct Copying {
    height: u64,
    partitions: Vec<String>,
    files: Vec<PathBuf>,
}

enum Left {
    File(PathBuf),
    Partition(String),
    Nothing,
}

impl Copying {
    fn next(&mut self) -> Left {
        if let Some(file) = self.files.pop() {
            return Left::File(file);
        }
        self.partitions.pop().map_or(Left::Nothing, Left::Partition)
    }
}

struct Keeping {
    dir: PathBuf,
    runtime: PathBuf,
    reflink: Reflink,
    events: mpsc::Sender<Event>,
    newest: Option<Kept>,
    tree: Tree,
    told: Option<UnboundedSender<Told>>,
    readers: BTreeMap<u64, usize>,
}

impl Keeping {
    fn run(mut self, heard: mpsc::Receiver<Event>) {
        swept(&self.dir, self.newest.as_ref());
        while let Some(event) = self.next(&heard) {
            match event {
                Event::Copy {
                    height,
                    store,
                    told,
                } => self.copy(height, &store, told),
                Event::CopyOne => self.copy_one(),
                Event::Cut(cut) => self.cut(&cut),
                Event::Lend(asker) => self.lend(asker),
                Event::Returned(height) => self.returned(height),
                Event::Stop => return,
                #[cfg(test)]
                Event::Settled(done) => self.settled(done),
            }
        }
    }

    fn next(&self, heard: &mpsc::Receiver<Event>) -> Option<Event> {
        match self.tree {
            Tree::Copying(_) => match heard.try_recv() {
                Ok(event) => Some(event),
                Err(mpsc::TryRecvError::Empty) => Some(Event::CopyOne),
                Err(mpsc::TryRecvError::Disconnected) => None,
            },
            Tree::None | Tree::Laid | Tree::Newest => heard.recv().ok(),
        }
    }

    fn laid(&self) -> PathBuf {
        self.dir.join(LAID)
    }

    fn copy(&mut self, height: u64, store: &str, told: UnboundedSender<Told>) {
        self.told = Some(told);
        match self.copying(height, store) {
            Ok(copying) => self.tree = Tree::Copying(copying),
            Err(error) => self.lost(height, &error),
        }
    }

    fn copying(&self, height: u64, store: &str) -> io::Result<Copying> {
        let laid = self.laid();
        removed(&laid)?;
        std::fs::create_dir_all(laid.join(RUNTIME))?;
        Ok(Copying {
            height,
            partitions: state::commitments(&self.runtime, store)?,
            files: Vec::new(),
        })
    }

    fn copy_one(&mut self) {
        let to = self.laid().join(RUNTIME);
        let Tree::Copying(copying) = &mut self.tree else {
            return;
        };
        let height = copying.height;
        let copied = match copying.next() {
            Left::File(file) => {
                let there = cloned(&self.runtime.join(&file), &to.join(&file), self.reflink);
                there.map(|_| ())
            }
            Left::Partition(partition) => std::fs::create_dir(to.join(&partition))
                .and_then(|()| files_of(&self.runtime, &partition))
                .map(|files| copying.files = files)
                .map_err(Refused::from),
            Left::Nothing => {
                self.tree = Tree::Laid;
                return self.tell(Told::Whole);
            }
        };
        match copied {
            Ok(()) => {}
            Err(Refused::Failed(error)) => self.lost(height, &error),
            Err(Refused::Unsupported(error)) => self.unsupported(&error),
        }
    }

    fn cut(&mut self, cut: &Cut) {
        let based = match self.tree {
            Tree::Laid => Ok(()),
            Tree::Newest => self.taken_over(),
            Tree::None | Tree::Copying(_) => return forgotten(&cut.fresh),
        };
        let published = based
            .and_then(|()| laid_over(&self.laid().join(RUNTIME), cut))
            .and_then(|()| self.published(cut));
        forgotten(&cut.fresh);
        match published {
            Ok(()) => {
                self.tree = Tree::Newest;
                taken(cut);
            }
            Err(error) => self.lost(cut.height, &error),
        }
    }

    fn taken_over(&mut self) -> io::Result<()> {
        let laid = self.laid();
        let Some(newest) = self.newest.take() else {
            return Err(io::Error::other("the snapshot before it is gone"));
        };
        removed(&laid)?;
        let read = self.readers.contains_key(&newest.height);
        if !read {
            return std::fs::rename(&newest.dir, &laid);
        }
        let linked = linked(&newest.dir.join(RUNTIME), &laid.join(RUNTIME));
        self.newest = Some(newest);
        linked
    }

    fn published(&mut self, cut: &Cut) -> io::Result<()> {
        let laid = self.laid();
        std::fs::write(laid.join(MANIFEST), abi::encode(&cut.head.manifest()))?;
        std::fs::write(laid.join(ANCHOR), abi::encode(&cut.head.anchor))?;
        let dir = self.dir.join(cut.height.to_string());
        self.let_go();
        std::fs::rename(&laid, &dir)?;
        self.newest = Some(Kept {
            height: cut.height,
            dir,
            head: cut.head.clone(),
        });
        Ok(())
    }

    fn let_go(&mut self) {
        let newest = self.newest.take();
        let unread = newest.filter(|kept| !self.readers.contains_key(&kept.height));
        if let Some(kept) = unread {
            forgotten(&kept.dir);
        }
    }

    fn lend(&mut self, asker: oneshot::Sender<Option<Held>>) {
        let held = self.newest.as_ref().map(|kept| {
            *self.readers.entry(kept.height).or_default() += 1;
            Held {
                kept: kept.clone(),
                returned: self.events.clone(),
            }
        });
        let _ = asker.send(held);
    }

    fn returned(&mut self, height: u64) {
        let Some(readers) = self.readers.get_mut(&height) else {
            return;
        };
        *readers -= 1;
        if *readers > 0 {
            return;
        }
        self.readers.remove(&height);
        let newest = self.newest.as_ref().map(|kept| kept.height);
        if newest != Some(height) {
            forgotten(&self.dir.join(height.to_string()));
        }
    }

    fn lost(&mut self, height: u64, error: &io::Error) {
        super::failed(height, &error.to_string());
        self.tree = Tree::None;
        forgotten(&self.laid());
        self.tell(Told::Lost);
    }

    fn unsupported(&mut self, error: &io::Error) {
        tracing::info!(
            target: "ducktape::node",
            event = "snapshot_unsupported",
            %error,
            "this node's filesystem does not reflink, so the node makes no snapshots"
        );
        self.tree = Tree::None;
        self.let_go();
        forgotten(&self.laid());
        self.tell(Told::Unsupported);
    }

    fn tell(&self, told: Told) {
        if let Some(writer) = &self.told {
            let _ = writer.send(told);
        }
    }

    #[cfg(test)]
    fn settled(&mut self, done: mpsc::Sender<()>) {
        while matches!(self.tree, Tree::Copying(_)) {
            self.copy_one();
        }
        let _ = done.send(());
    }
}

pub(super) fn files_of(runtime: &Path, partition: &str) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(runtime.join(partition)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    entries
        .map(|entry| Ok(Path::new(partition).join(entry?.file_name())))
        .collect()
}

pub(super) fn cloned(from: &Path, to: &Path, reflink: Reflink) -> Result<bool, Refused> {
    let source = match File::open(from) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        source => source?,
    };
    let copy = File::create_new(to)?;
    reflink(&copy, &source)?;
    Ok(true)
}

fn laid_over(runtime: &Path, cut: &Cut) -> io::Result<()> {
    for entry in std::fs::read_dir(runtime)? {
        let entry = entry?;
        if !cut.goes_on(&entry.file_name()) {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    for file in &cut.gone {
        match std::fs::remove_file(runtime.join(file)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            Ok(()) | Err(_) => {}
        }
    }
    for (place, file) in cut.cloned.iter().enumerate() {
        let to = runtime.join(file);
        if let Some(partition) = to.parent() {
            std::fs::create_dir_all(partition)?;
        }
        std::fs::rename(cut.fresh.join(place.to_string()), to)?;
    }
    Ok(())
}

fn linked(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for partition in std::fs::read_dir(from)? {
        let partition = partition?;
        let to = to.join(partition.file_name());
        std::fs::create_dir(&to)?;
        for file in std::fs::read_dir(partition.path())? {
            let file = file?;
            std::fs::hard_link(file.path(), to.join(file.file_name()))?;
        }
    }
    Ok(())
}

fn adopted(dir: &Path) -> Option<Kept> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut heights: Vec<u64> = entries
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights
        .into_iter()
        .find_map(|height| match Kept::open(dir, height) {
            Ok(kept) => Some(kept),
            Err(error) => {
                unserved(height, &error);
                None
            }
        })
}

fn swept(dir: &Path, adopted: Option<&Kept>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(error) => return unremoved(dir, &error),
    };
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(error) => return unremoved(dir, &error),
        };
        let serves = adopted.is_some_and(|kept| kept.dir == path);
        if !serves {
            forgotten(&path);
        }
    }
}

pub(super) fn forgotten(path: &Path) {
    if let Err(error) = removed(path) {
        unremoved(path, &error);
    }
}

pub(super) fn removed(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn taken(cut: &Cut) {
    tracing::info!(
        target: "ducktape::node",
        event = "snapshot_taken",
        height = cut.height,
        cloned = cut.cloned.len(),
        removed = cut.gone.len(),
        "the node keeps and serves a snapshot of its commitments at an epoch's last block"
    );
}

fn unremoved(path: &Path, error: &io::Error) {
    tracing::warn!(
        target: "ducktape::node",
        event = "snapshot_unremoved",
        path = %path.display(),
        %error,
        reason = "snapshot_unremoved",
        "the node could not remove a snapshot nothing serves; its next start tries again"
    );
}

fn unserved(height: u64, error: &io::Error) {
    tracing::warn!(
        target: "ducktape::node",
        event = "snapshot_unserved",
        height,
        %error,
        reason = "snapshot_unread",
        "the node does not serve a snapshot whose manifest does not read as its own, and removes it"
    );
}
