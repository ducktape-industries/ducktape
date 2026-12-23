// A joiner's side of a snapshot: it downloads its source's newest one beside the runtime, moves
// the commitments the snapshot's head names into the runtime's storage in place of what was there,
// and removes them, with the download, when the join refuses them.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use abi::reason;
use statesync::{Head, Place};

use crate::{Client, Error, Result};

const JOINING: &str = "joining";

pub(crate) struct Placing {
    source: Client,
    staging: PathBuf,
    runtime: PathBuf,
    placed: Option<String>,
}

impl Placing {
    pub(crate) fn new(source: Client, workspace: &Path, runtime: PathBuf) -> Placing {
        Placing {
            source,
            staging: workspace.join(JOINING),
            runtime,
            placed: None,
        }
    }
}

impl Place for Placing {
    type Error = Error;

    async fn place(&mut self, name: &str) -> Result<Option<Head>> {
        let head = match crate::snapshot::fetch(&self.source, &self.staging).await {
            Ok(head) => head,
            Err(error) => return unserved(error),
        };
        self.placed = Some(name.to_owned());
        let staging = self.staging.clone();
        let runtime = self.runtime.clone();
        let store = name.to_owned();
        crate::offload(move || moved(&staging, &runtime, &store)).await??;
        Ok(Some(head))
    }

    async fn discard(&mut self) -> Result<()> {
        let staging = self.staging.clone();
        let runtime = self.runtime.clone();
        let placed = self.placed.take();
        crate::offload(move || discarded(&staging, &runtime, placed.as_deref())).await??;
        Ok(())
    }
}

fn unserved(error: Error) -> Result<Option<Head>> {
    let keeps_none = matches!(&error, Error::Client(node_client::Error::Refused(refusal)) if refusal.reason == reason::NOT_FOUND);
    match keeps_none {
        true => Ok(None),
        false => Err(error),
    }
}

pub(super) fn moved(staging: &Path, runtime: &Path, store: &str) -> io::Result<()> {
    let downloaded = staging.join(super::RUNTIME);
    synced(&downloaded)?;
    removed(runtime, store)?;
    std::fs::create_dir_all(runtime)?;
    for partition in state::commitments(&downloaded, store)? {
        std::fs::rename(downloaded.join(&partition), runtime.join(&partition))?;
    }
    File::open(runtime)?.sync_all()?;
    std::fs::remove_dir_all(staging)
}

pub(super) fn discarded(staging: &Path, runtime: &Path, placed: Option<&str>) -> io::Result<()> {
    if let Some(store) = placed {
        removed(runtime, store)?;
    }
    match std::fs::remove_dir_all(staging) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn removed(runtime: &Path, store: &str) -> io::Result<()> {
    for partition in state::commitments(runtime, store)? {
        std::fs::remove_dir_all(runtime.join(partition))?;
    }
    Ok(())
}

fn synced(path: &Path) -> io::Result<()> {
    let directory = std::fs::symlink_metadata(path)?.is_dir();
    if directory {
        for entry in std::fs::read_dir(path)? {
            synced(&entry?.path())?;
        }
    }
    File::open(path)?.sync_all()
}
