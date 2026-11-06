//! Node storage reads: physical bytes from the filesystem, the blob log's own accounting and
//! logical state counted from the confirmed view, all off the executor.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use abi::{ProgramId, Refusal, Scan, reason};
use host::Layer;

use crate::view::View;
use crate::wire::MOST_LISTED;
use crate::wire::storage::{
    Ask, BlobLog, Disk, Holding, HoldingKey, HoldingsAsk, HoldingsPage, Namespace, NamespacePage,
    Page, WorkspaceEntry,
};
use crate::workspace::STORE_DIRS;
use crate::{Context, Daemon, Result};

const STATE_ROWS_PER_READ: u64 = 4096;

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
        let counts_rows = ask.namespace_limit > 0;
        let counting = match counts_rows {
            true => self.counting.clone().acquire_owned().await.ok(),
            false => None,
        };
        let measured = crate::offload(move || {
            let _counting = counting;
            measured(&dir, &blobs, &view, &ask)
        })
        .await??;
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

impl<E: Context> Daemon<E> {
    pub async fn blob_holdings(
        &self,
        ask: HoldingsAsk,
    ) -> Result<std::result::Result<HoldingsPage, Refusal>> {
        if ask.limit == 0 {
            return Ok(Err(Refusal::new(
                reason::INVALID_INPUT,
                "a holdings page lists at least one group: limit is 1 or more",
            )));
        }
        let view = self.view()?;
        let blobs = self.blobs.store().clone();
        let node_key = self.halo.me().as_ref().to_vec();
        let observed_at_ms = self.now();
        let tip_height = view.tip().height;
        let counting = self.counting.clone().acquire_owned().await.ok();
        let holdings = crate::offload(move || {
            let _counting = counting;
            let source = view.source();
            Ok::<_, crate::Error>(host::holdings(&source.view(Layer::Confirmed), &blobs)?)
        })
        .await??;
        let mut page = HoldingsPage {
            node_key,
            observed_at_ms,
            tip_height,
            named_blobs: holdings.named_blobs,
            named_bytes: holdings.named_bytes,
            absent_blobs: holdings.absent_blobs,
            groups: holdings.groups.len() as u64,
            rows: Vec::new(),
            next: None,
        };
        let mut rows = holdings
            .groups
            .into_iter()
            .map(|(key, counted)| Holding {
                key: HoldingKey {
                    holder: key.holder,
                    kind: key.kind,
                    alone: key.alone,
                    on_lines: key.on_lines,
                },
                blobs: counted.blobs,
                bytes: counted.bytes,
                sole_blobs: counted.sole_blobs,
                sole_bytes: counted.sole_bytes,
            })
            .filter(|row| ask.after.as_ref().is_none_or(|after| row.key > *after));
        let limit = ask.limit.min(MOST_LISTED) as usize;
        page.rows.extend(rows.by_ref().take(limit));
        if rows.next().is_some() {
            page.next = page.rows.last().map(|row| row.key.clone());
        }
        Ok(Ok(page))
    }
}

fn measured<E: Context>(
    dir: &Path,
    blobs: &blob::Blobs,
    view: &Arc<View<E>>,
    ask: &Ask,
) -> Result<Measured> {
    Ok(Measured {
        disk: disk(dir)?,
        workspace: workspace(dir)?,
        blobs: blob_log(blobs.usage()?),
        namespaces: namespaces(view, ask)?,
    })
}

#[cfg(unix)]
fn disk(dir: &Path) -> Result<Option<Disk>> {
    let stats = rustix::fs::statvfs(dir).map_err(std::io::Error::from)?;
    let unit = stats.f_frsize;
    Ok(Some(Disk {
        total_bytes: stats.f_blocks.saturating_mul(unit),
        free_bytes: stats.f_bfree.saturating_mul(unit),
        available_bytes: stats.f_bavail.saturating_mul(unit),
    }))
}

#[cfg(not(unix))]
fn disk(_: &Path) -> Result<Option<Disk>> {
    Ok(None)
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

fn allocated(path: &Path) -> std::io::Result<Option<u64>> {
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
    let state = source.view(Layer::Confirmed);
    let mut rows = held
        .into_iter()
        .filter(|(namespace, _)| after.is_none_or(|after| namespace.as_str() > after));
    let limit = ask.namespace_limit.min(MOST_LISTED) as usize;
    for (namespace, programs) in rows.by_ref().take(limit) {
        page.rows.push(counted(&state, namespace, programs)?);
    }
    if rows.next().is_some() {
        page.next = page.rows.last().map(|row| row.namespace.clone());
    }
    Ok(page)
}

fn counted(
    state: &state::View<'_>,
    namespace: String,
    programs: Vec<ProgramId>,
) -> Result<Namespace> {
    let mut row = Namespace {
        namespace,
        programs,
        keys: 0,
        key_bytes: 0,
        value_bytes: 0,
    };
    let mut lo = Vec::new();
    loop {
        let scan = Scan {
            lo,
            hi: None,
            reverse: false,
            limit: Some(STATE_ROWS_PER_READ),
        };
        let entries = state
            .scan(&row.namespace, &scan)
            .map_err(host::Error::from)?;
        for entry in &entries {
            row.keys += 1;
            row.key_bytes += entry.key.len() as u64;
            row.value_bytes += entry.value.len() as u64;
        }
        let read_the_rest = (entries.len() as u64) < STATE_ROWS_PER_READ;
        let Some(last) = entries.into_iter().next_back() else {
            return Ok(row);
        };
        if read_the_rest {
            return Ok(row);
        }
        lo = last.key;
        lo.push(0);
    }
}

#[cfg(test)]
mod tests;
