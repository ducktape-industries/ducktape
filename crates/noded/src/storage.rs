//! Node storage reads: physical bytes from the filesystem, the blob log's own accounting and what
//! each namespace of the confirmed state holds, as the state store keeps it, off the executor.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use abi::ProgramId;

use crate::home::STORE_DIRS;
use crate::view::View;
use crate::wire::MOST_LISTED;
use crate::wire::health::Stored;
use crate::wire::storage::{Ask, BlobLog, Disk, Namespace, NamespacePage, Page, WorkspaceEntry};
use crate::work::Wanted;
use crate::{Context, Daemon, Result};

struct Measured {
    disk: Option<Disk>,
    workspace: Vec<WorkspaceEntry>,
    blobs: BlobLog,
    namespaces: NamespacePage,
}

fn blob_log(usage: blob::Usage) -> BlobLog {
    BlobLog {
        segments: usage.segments,
        segment_bytes: usage.segment_bytes,
        live_bytes: usage.live_bytes,
        dead_bytes: usage.dead_bytes,
        records: usage.records,
        framed_files: usage.framed_files,
        framed_bytes: usage.framed_bytes,
    }
}

impl<E: Context> Daemon<E> {
    pub async fn storage(&self, ask: Ask) -> Result<Page> {
        let view = self.view()?;
        let dir = self.dir.clone();
        let blobs = self.blobs.store().clone();
        let node_key = self.halo.me().as_ref().to_vec();
        let observed_at_ms = self.now();
        let tip_height = view.tip().height;
        let measured = crate::offload(move || measured(&dir, &blobs, &view, &ask)).await??;
        Ok(Page {
            node_key,
            observed_at_ms,
            tip_height,
            disk: measured.disk,
            workspace: measured.workspace,
            blobs: measured.blobs,
            namespaces: measured.namespaces,
        })
    }
}

fn measured<E: Context>(
    dir: &Path,
    blobs: &blob::Blobs,
    view: &Arc<View<E>>,
    ask: &Ask,
) -> Result<Measured> {
    Ok(Measured {
        disk: disk::space(dir)?.map(|space| Disk {
            total_bytes: space.total,
            free_bytes: space.free,
            available_bytes: space.available,
        }),
        workspace: counted(dir, ask)?,
        blobs: blob_log(blobs.usage()?),
        namespaces: namespaces(view, ask)?,
    })
}

fn counted(dir: &Path, ask: &Ask) -> Result<Vec<WorkspaceEntry>> {
    match ask.without_workspace.0 {
        true => Ok(Vec::new()),
        false => workspace(dir),
    }
}

fn workspace(dir: &Path) -> Result<Vec<WorkspaceEntry>> {
    let mut entries = Vec::new();
    for name in STORE_DIRS {
        let Some(allocated_bytes) = allocated(&dir.join(name))? else {
            continue;
        };
        entries.push(WorkspaceEntry {
            name: name.to_owned(),
            allocated_bytes: Some(allocated_bytes),
        });
    }
    Ok(entries)
}

pub(crate) fn allocated(path: &Path) -> std::io::Result<Option<u64>> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let own = allocated_by(&metadata);
    if !metadata.is_dir() {
        return Ok(Some(own));
    }
    let children = match std::fs::read_dir(path) {
        Ok(children) => children,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut total = own;
    for child in children {
        total += allocated(&child?.path())?.unwrap_or(0);
    }
    Ok(Some(total))
}

#[cfg(unix)]
fn allocated_by(metadata: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt as _;
    metadata.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn allocated_by(metadata: &std::fs::Metadata) -> u64 {
    metadata.len()
}

pub(crate) fn by_program<E: Context>(view: &View<E>, wanted: &Wanted) -> Result<Vec<Stored>> {
    let source = view.source();
    let mut stored = Vec::new();
    for program in source.programs()?.into_keys() {
        if !wanted.names(Some(&program)) {
            continue;
        }
        let place = source.place_of(&program);
        let held = source.totals(place.as_deref().unwrap_or(&program))?;
        stored.push(Stored {
            program,
            rows: held.keys,
            bytes: held.key_bytes + held.value_bytes,
        });
    }
    stored.sort_by_key(|row| std::cmp::Reverse(row.bytes));
    Ok(stored)
}

fn namespaces<E: Context>(view: &Arc<View<E>>, ask: &Ask) -> Result<NamespacePage> {
    let source = view.source();
    let mut held: BTreeMap<String, Vec<ProgramId>> = host::RESERVED
        .iter()
        .map(|reserved| (reserved.to_string(), Vec::new()))
        .collect();
    for program in source.programs()?.into_keys() {
        let place = source.place_of(&program).unwrap_or_else(|| program.clone());
        held.entry(place).or_default().push(program);
    }
    let mut page = NamespacePage {
        total: held.len() as u64,
        rows: Vec::new(),
        next: None,
    };
    if ask.namespace_limit == 0 {
        return Ok(page);
    }
    let after = ask.namespace_after.as_deref();
    let mut rows = held
        .into_iter()
        .filter(|(namespace, _)| after.is_none_or(|after| namespace.as_str() > after));
    let limit = ask.namespace_limit.min(MOST_LISTED) as usize;
    for (namespace, programs) in rows.by_ref().take(limit) {
        let held = source.totals(&namespace)?;
        page.rows.push(Namespace {
            namespace,
            programs,
            keys: held.keys,
            key_bytes: held.key_bytes,
            value_bytes: held.value_bytes,
        });
    }
    if rows.next().is_some() {
        page.next = page.rows.last().map(|row| row.namespace.clone());
    }
    Ok(page)
}

#[cfg(test)]
mod tests;
