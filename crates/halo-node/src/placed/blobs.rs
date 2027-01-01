//! The blobs a halo read of its node, kept as files so no later read asks for one again. One leaves
//! once no read took it for `BLOCKS_KEPT_UNREAD` blocks, as one the network let go of does, or as the
//! longest unread when all of them would outweigh the room the disk has left.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::io;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, PoisonError};

use abi::{Blob, BlobId, Refusal, reason};
use node_client::wire::{Head, Served};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::TARGET;

const FOLDER: &str = node_home::names::BLOBS_READ;
const BLOCKS_KEPT_UNREAD: u64 = 1024;

pub(crate) type Room = fn(&Path) -> io::Result<u64>;

#[derive(Clone)]
pub(crate) struct Blobs {
    folder: PathBuf,
    room: Room,
    kept_from_first_head: Arc<OnceLock<Kept>>,
}

struct Kept {
    folder: PathBuf,
    room: Room,
    index: Mutex<Index>,
    files_begun: AtomicU64,
    refused: Once,
}

#[derive(Default)]
struct Index {
    head: u64,
    files: BTreeMap<BlobId, File>,
    by_last_read: BTreeSet<(u64, BlobId)>,
    bytes: u64,
}

struct File {
    bytes: u64,
    last_read: u64,
}

impl Index {
    fn read(&mut self, id: &BlobId) -> bool {
        let Some(file) = self.files.get_mut(id) else {
            return false;
        };
        let was_read = std::mem::replace(&mut file.last_read, self.head);
        self.by_last_read.remove(&(was_read, *id));
        self.by_last_read.insert((self.head, *id));
        true
    }

    fn came(&mut self, id: BlobId, bytes: u64) {
        let came_before = self.read(&id);
        if came_before {
            return;
        }
        let last_read = self.head;
        self.files.insert(id, File { bytes, last_read });
        self.by_last_read.insert((last_read, id));
        self.bytes += bytes;
    }

    fn left(&mut self, id: &BlobId) -> Option<File> {
        let file = self.files.remove(id)?;
        self.by_last_read.remove(&(file.last_read, *id));
        self.bytes -= file.bytes;
        Some(file)
    }

    fn longest_unread(&self) -> Option<BlobId> {
        self.by_last_read.first().map(|(_, id)| *id)
    }

    fn overdue(&self) -> Option<BlobId> {
        let (last_read, id) = self.by_last_read.first()?;
        let is_overdue = last_read + BLOCKS_KEPT_UNREAD < self.head;
        is_overdue.then_some(*id)
    }
}

impl Blobs {
    pub(crate) fn kept_in(home: &Path, room: Room) -> Blobs {
        Blobs {
            folder: home.join(FOLDER),
            room,
            kept_from_first_head: Arc::default(),
        }
    }

    pub(crate) async fn read<F>(
        &self,
        ids: &[BlobId],
        ask: impl FnOnce(Vec<BlobId>) -> F,
    ) -> Result<Vec<Option<Blob>>, Refusal>
    where
        F: Future<Output = node_client::Result<Vec<Served>>>,
    {
        let (read, came) = self.read_or_asked(ids, ask).await?;
        drop(self.keep(came));
        Ok(read)
    }

    async fn read_or_asked<F>(
        &self,
        ids: &[BlobId],
        ask: impl FnOnce(Vec<BlobId>) -> F,
    ) -> Result<(Vec<Option<Blob>>, Vec<Framed>), Refusal>
    where
        F: Future<Output = node_client::Result<Vec<Served>>>,
    {
        let mut read = self.found(ids).await;
        let lacked: Vec<usize> = (0..ids.len()).filter(|&at| read[at].is_none()).collect();
        tracing::debug!(
            target: TARGET,
            event = "blobs_read",
            kept = ids.len() - lacked.len(),
            asked = lacked.len(),
            "the halo read blobs, those it did not keep from its node"
        );
        if lacked.is_empty() {
            return Ok((read, Vec::new()));
        }
        let asked: Vec<BlobId> = lacked.iter().map(|&at| ids[at]).collect();
        let served = ask(asked.clone()).await;
        let served = served.map_err(|error| unread(error.to_string()))?;
        let mut came = Vec::new();
        for (at, held) in lacked.into_iter().zip(held(&asked, served)?) {
            let Some((blob, framed)) = held else {
                continue;
            };
            read[at] = Some(blob);
            came.push(framed);
        }
        Ok((read, came))
    }

    async fn found(&self, ids: &[BlobId]) -> Vec<Option<Blob>> {
        let none = vec![None; ids.len()];
        let ids = ids.to_vec();
        let finding = self.on_disk(move |kept| ids.iter().map(|id| kept.found(id)).collect());
        finding.await.ok().flatten().unwrap_or(none)
    }

    fn keep(&self, came: Vec<Framed>) -> JoinHandle<Option<()>> {
        self.on_disk(move |kept| kept.keep(came))
    }

    pub(crate) async fn tended(&self, mut heads: watch::Receiver<Option<Head>>) {
        let first = heads.wait_for(Option::is_some).await.map(|head| *head);
        let Ok(Some(first)) = first else {
            return;
        };
        self.begin(first.height).await;
        while heads.changed().await.is_ok() {
            let Some(head) = *heads.borrow_and_update() else {
                continue;
            };
            let _ = self.on_disk(move |kept| kept.tend(head.height)).await;
        }
    }

    async fn begin(&self, head: u64) {
        let (folder, room) = (self.folder.clone(), self.room);
        let beginning = move || Kept::begun(folder, room, head);
        match tokio::task::spawn_blocking(beginning).await {
            Ok(Ok(begun)) => drop(self.kept_from_first_head.set(begun)),
            Ok(Err(error)) => unkept(&self.folder, &error),
            Err(_) => {}
        }
    }

    fn on_disk<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Kept) -> T + Send + 'static,
    ) -> JoinHandle<Option<T>> {
        let kept = self.kept_from_first_head.clone();
        tokio::task::spawn_blocking(move || kept.get().map(work))
    }
}

impl Kept {
    fn begun(folder: PathBuf, room: Room, head: u64) -> io::Result<Kept> {
        emptied(&folder)?;
        let index = Index {
            head,
            ..Index::default()
        };
        Ok(Kept {
            folder,
            room,
            index: Mutex::new(index),
            files_begun: AtomicU64::new(0),
            refused: Once::new(),
        })
    }

    fn index(&self) -> MutexGuard<'_, Index> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn file(&self, id: &BlobId) -> PathBuf {
        self.folder.join(blob::name_of(id))
    }

    fn found(&self, id: &BlobId) -> Option<Blob> {
        let is_kept = self.index().read(id);
        if !is_kept {
            return None;
        }
        let framed = disk::read_whole(&self.file(id)).map_err(|error| error.to_string());
        let why = match framed.and_then(|framed| named(id, &framed)) {
            Ok(blob) => return Some(blob),
            Err(why) => why,
        };
        let had_left = self.remove(id).is_none();
        if !had_left {
            tracing::warn!(
                target: TARGET,
                event = "kept_blob_damaged",
                blob = %blob::name_of(id),
                %why,
                "a blob the halo kept does not read as itself; the halo asks its node for it again"
            );
        }
        None
    }

    fn keep(&self, came: Vec<Framed>) {
        for Framed { id, bytes } in came {
            let has_room = self.makes_room_for(bytes.len() as u64);
            if !has_room {
                continue;
            }
            if let Err(error) = self.write(id, &bytes) {
                self.say_refused(&error);
                return;
            }
        }
    }

    fn write(&self, id: BlobId, framed: &[u8]) -> io::Result<()> {
        let begun = self.files_begun.fetch_add(1, Ordering::Relaxed);
        let arriving = self.folder.join(format!("{}.{begun}", blob::name_of(&id)));
        let written = fs::write(&arriving, framed).and_then(|()| {
            let mut index = self.index();
            fs::rename(&arriving, self.file(&id))?;
            index.came(id, framed.len() as u64);
            Ok(())
        });
        if written.is_err() {
            let _ = fs::remove_file(&arriving);
        }
        written
    }

    fn tend(&self, head: u64) {
        self.index().head = head;
        while let Some(overdue) = self.overdue() {
            self.remove(&overdue);
        }
        self.makes_room_for(0);
    }

    fn overdue(&self) -> Option<BlobId> {
        self.index().overdue()
    }

    fn makes_room_for(&self, more: u64) -> bool {
        let mut room = (self.room)(&self.folder).unwrap_or_else(|error| {
            self.say_refused(&error);
            0
        });
        let room_alone = room + self.index().bytes;
        let outweighs_alone = more > room_alone.saturating_sub(more);
        if outweighs_alone {
            return false;
        }
        loop {
            let (weight, longest_unread) = self.weight();
            let fits = weight + more <= room.saturating_sub(more);
            if fits {
                return true;
            }
            let Some(longest_unread) = longest_unread else {
                return false;
            };
            room += self.remove(&longest_unread).unwrap_or(0);
        }
    }

    fn weight(&self) -> (u64, Option<BlobId>) {
        let index = self.index();
        (index.bytes, index.longest_unread())
    }

    fn remove(&self, id: &BlobId) -> Option<u64> {
        let mut index = self.index();
        let file = index.left(id)?;
        if let Err(error) = gone(fs::remove_file(self.file(id))) {
            self.say_refused(&error);
        }
        Some(file.bytes)
    }

    fn say_refused(&self, error: &io::Error) {
        self.refused.call_once(|| unkept(&self.folder, error));
    }
}

fn unkept(folder: &Path, error: &io::Error) {
    tracing::warn!(
        target: TARGET,
        event = "blobs_unkept",
        folder = %folder.display(),
        %error,
        "the disk refused the halo a change to the blobs it keeps; the halo asks its node again for each it cannot keep"
    );
}

pub(crate) fn disk_room(folder: &Path) -> io::Result<u64> {
    let space = disk::space(folder)?;
    Ok(space.map_or(0, |space| space.available))
}

pub(crate) fn no_room(_: &Path) -> io::Result<u64> {
    Ok(0)
}

fn emptied(folder: &Path) -> io::Result<()> {
    gone(fs::remove_dir_all(folder))?;
    fs::DirBuilder::new().mode(0o700).create(folder)
}

fn gone(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

struct Framed {
    id: BlobId,
    bytes: Vec<u8>,
}

fn unread(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

fn held(ids: &[BlobId], served: Vec<Served>) -> Result<Vec<Option<(Blob, Framed)>>, Refusal> {
    if served.len() != ids.len() {
        let short = format!("{} blobs answered for {}", served.len(), ids.len());
        return Err(unread(short));
    }
    let held = ids.iter().zip(served).map(|(&id, served)| {
        let Some(bytes) = served.held()? else {
            return Ok(None);
        };
        let blob = named(&id, &bytes).map_err(unread)?;
        Ok(Some((blob, Framed { id, bytes })))
    });
    held.collect()
}

fn named(id: &BlobId, framed: &[u8]) -> Result<Blob, String> {
    let name = blob::name_of(id);
    let hashed = blob::id_of(id.kind(), framed).map_err(|_| format!("blob {name} collides"))?;
    if hashed != *id {
        return Err(format!("blob {name} hashes to another id"));
    }
    let (header, body) = blob::parse(framed).ok_or_else(|| format!("blob {name} is unframed"))?;
    Ok(Blob {
        kind: header.kind,
        body: body.to_vec(),
    })
}
