//! The app catalog of the release channel this node was built from: the channel's
//! `release.signed.json`, which the publisher's release key signs, names a programs pack by its
//! sha256, which the node downloads once into its workspace and offers, and the core a network may
//! move to. However many ask meanwhile, the channel is read and a pack downloaded once, for all.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use abi::Refusal;
use abi::role::halo::Coordinators;
use arc_swap::ArcSwapOption;
use node_home::release::{Channel, FILE as RELEASE};
use serde::Deserialize;
use tokio::sync::{OnceCell, watch};

use self::joined::Joined;
use super::Shelf;

mod joined;
mod offer;

pub use offer::Framed;

const FOLDER: &str = node_home::names::APPS;
const CURRENT: &str = "current";
const PART: &str = ".part";
/// What the name of a pack's folder ends with where its codes stand packed. An earlier core reads
/// them plain, in a folder named by the pack's sha256 alone, and takes no other for its own.
const PACKED: &str = ".packed";
const PACK_PREFIX: &str = "programs-";
const PACK_SUFFIX: &str = ".tar.zst";
const MB: u64 = 1_000_000;

#[derive(Deserialize)]
struct Release {
    pack: String,
    /// The text of a `coordinators.toml`, its pack's own. A computer that waits to be set up needs it before a pack is
    /// here, and a release from before it stood in one names nobody.
    #[serde(default)]
    coordinators: String,
    #[serde(flatten)]
    core: offer::Binaries,
}

struct Kept {
    pack: String,
    shelf: Arc<Shelf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fetch {
    Reading,
    Downloading { got: u64, of: Option<u64> },
    Unpacking,
}

#[derive(Clone)]
pub struct Online(Arc<Inner>);

struct Inner {
    channel: Channel,
    dir: PathBuf,
    kept: ArcSwapOption<Kept>,
    reads: Joined<Result<Arc<Release>, Refusal>>,
    named: Mutex<Option<String>>,
    attempts: AtomicU64,
    /// By its pack's name, or `CURRENT` for the one the disk held.
    shelves: Joined<Result<Arc<Shelf>, Refusal>>,
    settled: OnceCell<()>,
    taking: tokio::sync::Mutex<()>,
    fetch: watch::Sender<Fetch>,
}

impl Online {
    pub fn new(channel: Channel, workspace: &Path) -> Online {
        let dir = workspace.join(FOLDER);
        sweep_parts(&dir);
        Online(Arc::new(Inner {
            channel,
            dir,
            kept: ArcSwapOption::empty(),
            reads: Joined::default(),
            named: Mutex::new(None),
            attempts: AtomicU64::new(0),
            shelves: Joined::default(),
            settled: OnceCell::new(),
            taking: tokio::sync::Mutex::new(()),
            fetch: watch::channel(Fetch::Reading).0,
        }))
    }

    pub fn release(&self) -> String {
        self.0.channel.url()
    }

    pub fn fetch(&self) -> watch::Receiver<Fetch> {
        self.0.fetch.subscribe()
    }

    /// Packs the codes of the pack this node offers where an earlier core left them plain. It is done
    /// once, before a pack is read.
    pub async fn settled(&self) {
        let settling = || async {
            let inner = self.0.clone();
            let settled = disk::cpus::spawn_computing(move || inner.settle()).await;
            let settled = settled.unwrap_or_else(|error| Err(std::io::Error::other(error)));
            if let Err(error) = settled {
                tracing::warn!(target: "ducktape::catalog", event = "pack_left_plain", %error, "the programs pack this node offers keeps its codes plain; the next start packs them");
            }
        };
        self.0.settled.get_or_init(settling).await;
    }

    /// Whom a network founded from the release starts with, read without its pack.
    pub async fn coordinators(&self) -> Result<Coordinators, Refusal> {
        let release = self.0.read().await?;
        node_home::coordinators(&release.coordinators).map_err(|error| {
            let url = self.release();
            refused(format!("the coordinators {url} names do not read: {error}"))
        })
    }

    pub async fn newest(&self) -> Result<Arc<Shelf>, Refusal> {
        self.0.told(Fetch::Reading);
        self.settled().await;
        let pack = match self.0.read().await {
            Ok(release) => release.pack.clone(),
            Err(unread) => return self.held(unread).await,
        };
        if let Some(shelf) = self.0.kept_as(&pack) {
            return Ok(shelf);
        }
        let sha256 = pack_sum(&pack).ok_or_else(|| {
            refused(format!(
                "the release channel names the pack {pack}, which is not {PACK_PREFIX}<sha256>{PACK_SUFFIX}"
            ))
        })?;
        let shelved = self.0.clone().shelved(pack.clone(), sha256);
        self.0.shelves.join(&pack, shelved).await
    }

    pub async fn listed(&self) -> Result<Arc<Shelf>, Refusal> {
        match self.0.kept_shelf() {
            Some(shelf) => Ok(shelf),
            None => self.newest().await,
        }
    }

    async fn held(&self, unread: Refusal) -> Result<Arc<Shelf>, Refusal> {
        if let Some(shelf) = self.0.kept_shelf() {
            return Ok(shelf);
        }
        let inner = self.0.clone();
        let held = async move {
            let held = disk::cpus::spawn_computing(move || inner.held(unread));
            held.await.map_err(|error| refused(error.to_string()))?
        };
        self.0.shelves.join(CURRENT, held).await
    }
}

impl Inner {
    fn told(&self, fetch: Fetch) {
        self.fetch.send_if_modified(|now| {
            let moved = *now != fetch;
            *now = fetch;
            moved
        });
    }

    fn kept_shelf(&self) -> Option<Arc<Shelf>> {
        self.kept.load_full().map(|kept| kept.shelf.clone())
    }

    fn kept_as(&self, pack: &str) -> Option<Arc<Shelf>> {
        let kept = self.kept.load_full()?;
        let current = kept.pack == pack;
        current.then(|| kept.shelf.clone())
    }

    async fn shelved(
        self: Arc<Self>,
        pack: String,
        sha256: [u8; 32],
    ) -> Result<Arc<Shelf>, Refusal> {
        if let Some(shelf) = self.kept_as(&pack) {
            return Ok(shelf);
        }
        let sum = hex::encode(sha256);
        self.placed(&pack, &sum, &sha256).await?;
        let installed = disk::cpus::spawn_computing(move || self.install(pack, sum));
        installed
            .await
            .map_err(|error| refused(error.to_string()))?
    }

    async fn placed(&self, pack: &str, sum: &str, sha256: &[u8; 32]) -> Result<(), Refusal> {
        if self.folder_of(sum).is_some() {
            return Ok(());
        }
        let url = format!("{}/{pack}", self.channel.at());
        self.told(Fetch::Downloading { got: 0, of: None });
        let downloading = |got: u64, of: Option<u64>| {
            let of = of.map(|of| of / MB);
            self.told(Fetch::Downloading { got: got / MB, of });
        };
        let bytes = crate::archive::fetched(&self.channel, FOLDER, &url, sha256, downloading)
            .await
            .map_err(|error| refused(error.to_string()))?;
        self.told(Fetch::Unpacking);
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        let part = self.dir.join(format!("{sum}{PART}{attempt}"));
        let folder = self.dir.join(format!("{sum}{PACKED}"));
        let sum = sum.to_owned();
        let unpacking = move || unpack(&bytes, &sum, &part, &folder);
        disk::cpus::spawn_computing(unpacking)
            .await
            .map_err(|error| refused(error.to_string()))?
            .map_err(|error| refused(error.to_string()))
    }

    /// The name of the folder that holds the pack `sum` whole.
    fn folder_of(&self, sum: &str) -> Option<String> {
        let whole = |folder: &String| {
            let kept = crate::archive::unpacked(&self.dir, folder);
            kept.is_some_and(|kept| kept == sum)
        };
        [format!("{sum}{PACKED}"), sum.to_owned()]
            .into_iter()
            .find(whole)
    }

    fn current(&self) -> Option<String> {
        let current = std::fs::read_to_string(self.dir.join(CURRENT)).ok()?;
        Some(current.trim().to_owned())
    }

    /// The folder is renamed first: from then on it is one whose codes stand plain or packed, so a
    /// stop leaves it whole and the next start goes on.
    fn settle(&self) -> std::io::Result<()> {
        let Some(sum) = self.current() else {
            return Ok(());
        };
        let Some(folder) = self.folder_of(&sum).map(|name| self.dir.join(name)) else {
            return Ok(());
        };
        let founds = self
            .founded_from()
            .is_none_or(|active| active.is_some_and(|active| is_same(&active, &folder)));
        if founds {
            return Ok(());
        }
        let packed = self.dir.join(format!("{sum}{PACKED}"));
        let is_plain = folder != packed;
        if is_plain {
            std::fs::remove_dir_all(&packed).ok();
            std::fs::rename(&folder, &packed)?;
        }
        crate::pack::pack(&packed)
    }

    /// The folder an open founding reads, or none where that is not known.
    fn founded_from(&self) -> Option<Option<PathBuf>> {
        let home = self.dir.parent()?;
        crate::founder::Open::pack(&crate::Workspace::at(home)).ok()
    }

    fn install(&self, pack: String, sum: String) -> Result<Arc<Shelf>, Refusal> {
        if !self.names(&pack) {
            return self.moved_past(&pack);
        }
        let folder = self.folder_of(&sum).unwrap_or_else(|| sum.clone());
        let read = Shelf::read(&self.dir.join(&folder));
        let named = self.named.lock().unwrap_or_else(PoisonError::into_inner);
        let latest = named.as_deref() == Some(pack.as_str());
        if !latest {
            drop(named);
            return self.moved_past(&pack);
        }
        let shelf = Arc::new(read.map_err(unread_shelf)?);
        self.mark_current(&sum).map_err(unread_shelf)?;
        let kept = Kept {
            pack,
            shelf: shelf.clone(),
        };
        self.kept.store(Some(Arc::new(kept)));
        let aside = self.set_aside(&folder);
        drop(named);
        for folder in aside {
            std::fs::remove_dir_all(folder).ok();
        }
        Ok(shelf)
    }

    fn held(&self, unread: Refusal) -> Result<Arc<Shelf>, Refusal> {
        let Some(sum) = self.current() else {
            return Err(unread);
        };
        let Some(folder) = self.folder_of(&sum) else {
            return Err(unread);
        };
        let shelf = Arc::new(Shelf::read(&self.dir.join(folder)).map_err(unread_shelf)?);
        let _named = self.named.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = self.kept_shelf() {
            return Ok(kept);
        }
        let kept = Kept {
            pack: format!("{PACK_PREFIX}{sum}{PACK_SUFFIX}"),
            shelf: shelf.clone(),
        };
        self.kept.store(Some(Arc::new(kept)));
        Ok(shelf)
    }

    fn names(&self, pack: &str) -> bool {
        let named = self.named.lock().unwrap_or_else(PoisonError::into_inner);
        named.as_deref() == Some(pack)
    }

    fn moved_past(&self, pack: &str) -> Result<Arc<Shelf>, Refusal> {
        self.kept_shelf().ok_or_else(|| {
            refused(format!(
                "the release channel moved past {pack} while it was placed: list it again"
            ))
        })
    }

    fn mark_current(&self, sum: &str) -> crate::Result<()> {
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        let marking = self.dir.join(format!("{CURRENT}{PART}{attempt}"));
        std::fs::write(&marking, sum)?;
        std::fs::rename(&marking, self.dir.join(CURRENT))?;
        Ok(())
    }

    fn set_aside(&self, kept: &str) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut aside = Vec::new();
        let Some(active) = self.founded_from() else {
            return aside;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let superseded = entry.path().is_dir() && name != kept && !name.contains(PART);
            if !superseded {
                continue;
            }
            let founds = active
                .as_deref()
                .is_some_and(|active| is_same(active, &entry.path()));
            if founds {
                continue;
            }
            let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
            let gone = self.dir.join(format!("{name}{PART}{attempt}"));
            if std::fs::rename(entry.path(), &gone).is_ok() {
                aside.push(gone);
            }
        }
        aside
    }

    async fn read(self: &Arc<Self>) -> Result<Arc<Release>, Refusal> {
        let inner = self.clone();
        let reading = async move {
            let release = inner.released().await?;
            let mut named = inner.named.lock().unwrap_or_else(PoisonError::into_inner);
            *named = Some(release.pack.clone());
            Ok(Arc::new(release))
        };
        self.reads.join(RELEASE, reading).await
    }

    async fn released(&self) -> Result<Release, Refusal> {
        let signed = self.channel.signed().await;
        let signed = signed.map_err(|why| refused(format!("the release channel's {why}")))?;
        serde_json::from_str(&signed.manifest).map_err(|error| {
            let url = self.channel.url();
            refused(format!(
                "the release channel's {url}: does not read: {error}"
            ))
        })
    }
}

/// Unpacks a pack with its codes packed, whole and once.
fn unpack(archive: &[u8], sum: &str, part: &Path, folder: &Path) -> crate::Result<()> {
    let packed = |part: &Path| {
        let packed = crate::pack::pack(part);
        packed.map_err(|error| node_home::Error::Setup(format!("{}: {error}", part.display())))
    };
    Ok(crate::archive::unpack_once(
        archive, sum, part, folder, packed,
    )?)
}

fn is_same(one: &Path, other: &Path) -> bool {
    let (one, other) = (one.canonicalize(), other.canonicalize());
    one.is_ok_and(|one| other.is_ok_and(|other| one == other))
}

fn sweep_parts(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let part = entry.file_name().to_string_lossy().contains(PART);
        if part {
            std::fs::remove_dir_all(entry.path())
                .or_else(|_| std::fs::remove_file(entry.path()))
                .ok();
        }
    }
}

fn pack_sum(pack: &str) -> Option<[u8; 32]> {
    let sum = pack.strip_prefix(PACK_PREFIX)?.strip_suffix(PACK_SUFFIX)?;
    hex::decode(sum).ok()?.try_into().ok()
}

fn unread_shelf(error: crate::Error) -> Refusal {
    refused(error.to_string())
}

fn refused(sentence: String) -> Refusal {
    Refusal::new(abi::reason::NOT_FOUND, sentence)
}

#[cfg(test)]
mod tests;
