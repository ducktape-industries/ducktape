// A joiner's side of a snapshot: it downloads its source's newest one beside the runtime, lays the
// logs of the programs the snapshot's head names into the runtime's storage as copies to take in, with
// nothing left of what the store held there, and removes both when the join refuses them.

use std::io;
use std::path::{Path, PathBuf};

use abi::{ProgramId, reason};
use statesync::{Head, Place};

use crate::{Client, Error, Result};

const JOINING: &str = node_home::names::JOINING;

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
        let runtime = self.runtime.clone();
        let store = name.to_owned();
        crate::offload(move || uncopied(&runtime, &store)).await??;
        let head = match crate::snapshot::fetch(&self.source, &self.staging).await {
            Ok(head) => head,
            Err(error) => return unserved(error),
        };
        self.placed = Some(name.to_owned());
        let staging = self.staging.clone();
        let runtime = self.runtime.clone();
        let store = name.to_owned();
        let programs = head.targets.keys().cloned().collect();
        crate::offload(move || moved(&staging, &runtime, &store, programs)).await??;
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

pub(super) fn moved(
    staging: &Path,
    runtime: &Path,
    store: &str,
    programs: Vec<ProgramId>,
) -> io::Result<()> {
    let downloaded = staging.join(super::RUNTIME);
    removed(runtime, state::commitments(runtime, store)?)?;
    std::fs::create_dir_all(runtime)?;
    let named: Vec<String> = programs
        .iter()
        .map(|program| state::partition_prefix(&state::commitment_name(store, program)))
        .collect();
    for partition in state::commitments(&downloaded, store)? {
        let is_named = named.iter().any(|prefix| partition.starts_with(prefix));
        let copy = is_named.then(|| state::copy_of(&partition)).flatten();
        if let Some(copy) = copy {
            std::fs::rename(downloaded.join(&partition), runtime.join(copy))?;
        }
    }
    std::fs::remove_dir_all(staging)
}

pub(super) fn discarded(staging: &Path, runtime: &Path, placed: Option<&str>) -> io::Result<()> {
    if let Some(store) = placed {
        removed(runtime, state::commitments(runtime, store)?)?;
        uncopied(runtime, store)?;
    }
    match std::fs::remove_dir_all(staging) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn uncopied(runtime: &Path, store: &str) -> io::Result<()> {
    removed(runtime, state::copies(runtime, store)?)
}

fn removed(runtime: &Path, partitions: Vec<String>) -> io::Result<()> {
    for partition in partitions {
        std::fs::remove_dir_all(runtime.join(partition))?;
    }
    Ok(())
}
