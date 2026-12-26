//! The app catalog of the release channel this node was built from: the channel's
//! `release.signed.json`, which the publisher's release key signs, names a programs pack by its
//! sha256, which the node downloads once into its workspace and offers, and the core a network may
//! move to. However many ask meanwhile, the channel is read and a pack downloaded once, for all.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use abi::Refusal;
use arc_swap::ArcSwapOption;
use serde::Deserialize;
use tokio::sync::watch;

use self::joined::Joined;
use super::Shelf;

mod joined;
mod offer;
mod signed;

pub use offer::Framed;

const PUBLISHER: &str = "https://dl.ducktape.industries";
const FOLDER: &str = "apps";
const CURRENT: &str = "current";
const PART: &str = ".part";
const RELEASE: &str = "release.signed.json";
const RELEASE_KEY: &str = "3721171804411e59328178ff23468bd7573b9c15c8dbaf6312b546112773da87";
const PACK_PREFIX: &str = "programs-";
const PACK_SUFFIX: &str = ".tar.zst";
const MB: u64 = 1_000_000;

pub fn published() -> String {
    match option_env!("DUCKTAPE_PUBLISHED") {
        Some(published) => published.to_owned(),
        None => format!("{}/ducktape", PUBLISHER),
    }
}

pub fn release_key() -> &'static str {
    option_env!("DUCKTAPE_RELEASE_KEY").unwrap_or(RELEASE_KEY)
}

#[derive(Deserialize)]
struct Release {
    pack: String,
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
    published: String,
    release_key: String,
    dir: PathBuf,
    kept: ArcSwapOption<Kept>,
    reads: Joined<Result<Arc<Release>, Refusal>>,
    named: Mutex<Option<String>>,
    attempts: AtomicU64,
    /// By its pack's name, or `CURRENT` for the one the disk held.
    shelves: Joined<Result<Arc<Shelf>, Refusal>>,
    taking: tokio::sync::Mutex<()>,
    fetch: watch::Sender<Fetch>,
}

impl Online {
    pub fn new(published: String, release_key: &str, workspace: &Path) -> Online {
        let dir = workspace.join(FOLDER);
        sweep_parts(&dir);
        Online(Arc::new(Inner {
            published: published.trim_end_matches('/').to_owned(),
            release_key: release_key.to_owned(),
            dir,
            kept: ArcSwapOption::empty(),
            reads: Joined::default(),
            named: Mutex::new(None),
            attempts: AtomicU64::new(0),
            shelves: Joined::default(),
            taking: tokio::sync::Mutex::new(()),
            fetch: watch::channel(Fetch::Reading).0,
        }))
    }

    pub fn release(&self) -> String {
        self.0.release()
    }

    pub fn fetch(&self) -> watch::Receiver<Fetch> {
        self.0.fetch.subscribe()
    }

    pub async fn newest(&self) -> Result<Arc<Shelf>, Refusal> {
        self.0.told(Fetch::Reading);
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
            let held = tokio::task::spawn_blocking(move || inner.held(unread));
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
        let installed = tokio::task::spawn_blocking(move || self.install(pack, sum));
        installed
            .await
            .map_err(|error| refused(error.to_string()))?
    }

    async fn placed(&self, pack: &str, sum: &str, sha256: &[u8; 32]) -> Result<(), Refusal> {
        let whole = crate::archive::unpacked(&self.dir, sum).is_some_and(|kept| kept == sum);
        if whole {
            return Ok(());
        }
        let url = format!("{}/{pack}", self.published);
        self.told(Fetch::Downloading { got: 0, of: None });
        let downloading = |got: u64, of: Option<u64>| {
            let of = of.map(|of| of / MB);
            self.told(Fetch::Downloading { got: got / MB, of });
        };
        let bytes = crate::archive::fetched(FOLDER, &url, sha256, downloading)
            .await
            .map_err(|error| refused(error.to_string()))?;
        self.told(Fetch::Unpacking);
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        let part = self.dir.join(format!("{sum}{PART}{attempt}"));
        let folder = self.dir.join(sum);
        crate::archive::unpacked_once(bytes, sum.to_owned(), part, folder)
            .await
            .map_err(|error| refused(error.to_string()))
    }

    fn install(&self, pack: String, sum: String) -> Result<Arc<Shelf>, Refusal> {
        if !self.names(&pack) {
            return self.moved_past(&pack);
        }
        let read = Shelf::read(&self.dir.join(&sum));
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
        let aside = self.set_aside(&sum);
        drop(named);
        for folder in aside {
            std::fs::remove_dir_all(folder).ok();
        }
        Ok(shelf)
    }

    fn held(&self, unread: Refusal) -> Result<Arc<Shelf>, Refusal> {
        let current = std::fs::read_to_string(self.dir.join(CURRENT)).ok();
        let Some(sum) = current.map(|sum| sum.trim().to_owned()) else {
            return Err(unread);
        };
        let whole = crate::archive::unpacked(&self.dir, &sum).is_some_and(|kept| kept == sum);
        if !whole {
            return Err(unread);
        }
        let shelf = Arc::new(Shelf::read(&self.dir.join(&sum)).map_err(unread_shelf)?);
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
        let Some(home) = self.dir.parent() else {
            return aside;
        };
        let Ok(active) = crate::founder::Open::pack(&crate::Workspace::at(home)) else {
            return aside;
        };
        let Ok(dir) = self.dir.canonicalize() else {
            return aside;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let superseded = entry.path().is_dir() && name != kept && !name.contains(PART);
            if !superseded {
                continue;
            }
            if active.as_ref() == Some(&dir.join(entry.file_name())) {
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

    fn release(&self) -> String {
        format!("{}/{RELEASE}", self.published)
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
        let url = self.release();
        let unread = |what: &str, error: &dyn std::fmt::Display| {
            refused(format!("the release channel's {url}: {what}: {error}"))
        };
        let unsent = |what: &str, error: reqwest::Error| unread(what, &error.without_url());
        let answer = reqwest::get(&url)
            .await
            .map_err(|error| unsent("not reached", error))?;
        let answer = answer
            .error_for_status()
            .map_err(|error| unsent("refused", error))?;
        let body = answer
            .bytes()
            .await
            .map_err(|error| unsent("cut short", error))?;
        let text = signed::opened(&body, &self.release_key)
            .map_err(|error| unread("does not read", &error))?;
        serde_json::from_str(&text).map_err(|error| unread("does not read", &error))
    }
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
