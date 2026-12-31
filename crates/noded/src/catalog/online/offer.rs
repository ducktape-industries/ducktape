//! The core the release channel offers a network to move to: each platform's node and halo, which the
//! signed release names as the blobs a network keeps them as, taken onto this node's disk as asked.
//! The disk keeps those the release names now and the network does not hold, and no other.
use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use abi::protocol::{Input, Source};
use abi::{BlobId, Refusal};
use blob::contract::Entry;
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt as _};

use super::{Inner, Online, PART, refused};
use crate::wire::{CORE_KIND, CoreBinary, CorePlatform};

const TAKEN: &str = "core-";

/// Blobs as a network keeps them, one after another, read as they are put.
pub type Framed = Box<dyn AsyncRead + Send + Unpin>;

#[derive(Deserialize)]
pub(super) struct Binaries {
    commit: Option<String>,
    time: Option<u64>,
    #[serde(default)]
    binaries: BTreeMap<String, Binary>,
    #[serde(default)]
    halo: BTreeMap<String, Binary>,
    source: Option<BuiltFrom>,
}

/// What `ops/build-core.sh` said it built the binaries of, and where its code is.
#[derive(Clone, Deserialize)]
struct BuiltFrom {
    repository: String,
    inputs: BTreeMap<String, String>,
    executes: u64,
}

#[derive(Deserialize)]
struct Binary {
    url: String,
    sha256: String,
    size: u64,
    blob: Option<String>,
}

impl Binary {
    fn kept(&self) -> Option<CoreBinary> {
        let id = hex::decode(self.blob.as_ref()?).ok()?;
        Some(CoreBinary {
            blob: BlobId::Sha256(id.try_into().ok()?),
            len: self.size,
        })
    }
}

impl Binaries {
    fn platforms(&self) -> Vec<CorePlatform> {
        let platform = |(name, node): (&String, &Binary)| {
            Some(CorePlatform {
                name: name.clone(),
                node: node.kept()?,
                halo: self.halo.get(name)?.kept()?,
            })
        };
        self.binaries.iter().filter_map(platform).collect()
    }

    fn source(&self) -> Option<Source> {
        let commit = self
            .commit
            .as_deref()
            .and_then(node_home::adopted::commit)?;
        let BuiltFrom {
            repository,
            inputs,
            executes,
        } = self.source.clone()?;
        let inputs = inputs.into_iter();
        Some(Source {
            repository,
            commit,
            inputs: inputs.map(|(name, value)| Input { name, value }).collect(),
            executes,
        })
    }

    fn blobs(&self) -> Vec<BlobId> {
        let binaries = self.binaries.values().chain(self.halo.values());
        let kept = binaries.filter_map(Binary::kept);
        kept.map(|binary| binary.blob).collect()
    }

    fn named(&self, blob: &BlobId) -> Option<&Binary> {
        let mut binaries = self.binaries.values().chain(self.halo.values());
        binaries.find(|binary| binary.kept().is_some_and(|kept| kept.blob == *blob))
    }
}

/// The core a channel offers a node: none of its platforms where it is older than the node's own.
pub struct Offered {
    pub commit: Option<BlobId>,
    pub platforms: Vec<CorePlatform>,
}

impl Online {
    /// The channel's core for a node built at `built`, once each binary `take` names is on its disk or
    /// is the network's already, which `held` says of each blob it is asked for.
    pub async fn core<F, X>(
        &self,
        take: &[BlobId],
        built: Option<u64>,
        held: impl FnOnce(Vec<BlobId>) -> F,
    ) -> Result<Offered, X>
    where
        F: Future<Output = Result<Vec<bool>, X>>,
        X: From<Refusal>,
    {
        let release = self.0.read().await?;
        let core = &release.core;
        let named = core.blobs();
        let held = held(named.clone()).await?;
        let wanted: Vec<BlobId> = (named.into_iter().zip(held))
            .filter_map(|(blob, held)| (!held).then_some(blob))
            .collect();
        self.0.keeps_only(&wanted);
        for blob in take {
            let binary = core.named(blob).ok_or_else(|| {
                refused("the release channel offers another version by now: check again".to_owned())
            })?;
            if wanted.contains(blob) {
                self.0.take(blob, binary).await?;
            }
        }
        let goes_back = built.zip(core.time).is_none_or(|(own, its)| its < own);
        let platforms = match goes_back {
            true => Vec::new(),
            false => core.platforms(),
        };
        Ok(Offered {
            commit: core.commit.as_deref().and_then(node_home::adopted::commit),
            platforms,
        })
    }

    pub async fn core_source(&self) -> Result<Option<Source>, Refusal> {
        Ok(self.0.read().await?.core.source())
    }

    /// The binaries taken before, read off the disk as the blobs a network keeps them as.
    pub async fn framed_core(&self, asked: &[Entry]) -> Result<Framed, Refusal> {
        let mut framed: Framed = Box::new(tokio::io::empty());
        for wanted in asked {
            let path = self.0.taken(&wanted.id);
            let unread = |error: std::io::Error| {
                refused(format!(
                    "this node could not read what it took: {error}: check again"
                ))
            };
            let file = tokio::fs::File::open(&path).await.map_err(unread)?;
            let len = file.metadata().await.map_err(unread)?.len();
            let header = std::io::Cursor::new(blob::header(CORE_KIND, len));
            framed = Box::new(framed.chain(header).chain(file));
        }
        Ok(framed)
    }
}

impl Inner {
    fn taken(&self, blob: &BlobId) -> PathBuf {
        self.dir
            .join(format!("{TAKEN}{}", hex::encode(blob.digest())))
    }

    fn keeps_only(&self, wanted: &[BlobId]) {
        let wanted: Vec<PathBuf> = wanted.iter().map(|blob| self.taken(blob)).collect();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let binary = name.starts_with(TAKEN) && !name.contains(PART);
            let unwanted = binary && !wanted.contains(&entry.path());
            if unwanted {
                std::fs::remove_file(entry.path()).ok();
            }
        }
    }

    async fn take(&self, blob: &BlobId, binary: &Binary) -> Result<(), Refusal> {
        let _one_at_a_time = self.taking.lock().await;
        let file = self.taken(blob);
        if file.exists() {
            return Ok(());
        }
        let said = |error: &dyn std::fmt::Display| refused(format!("{}: {error}", binary.url));
        let mut sha256 = [0; 32];
        hex::decode_to_slice(&binary.sha256, &mut sha256).map_err(|error| said(&error))?;
        let bytes =
            crate::archive::fetched(&self.channel, CORE_KIND, &binary.url, &sha256, |_, _| ())
                .await
                .map_err(|error| said(&error))?;
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        let part = self.dir.join(format!("{CORE_KIND}{PART}{attempt}"));
        let dir = self.dir.clone();
        let placed = disk::cpus::spawn_computing(move || {
            std::fs::create_dir_all(dir)?;
            std::fs::write(&part, &bytes)?;
            std::fs::rename(&part, file)
        });
        placed
            .await
            .map_err(|error| said(&error))?
            .map_err(|error| said(&error))
    }
}
