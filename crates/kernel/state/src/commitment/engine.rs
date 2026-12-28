//! A commitment's log of operations, the Merkle tree over them, and the rules by which every node
//! turns one block's writes into operations: their order, how far the floor rises and the root.
//! A node that did any of it otherwise would leave the chain; `tests/golden` records what it reaches.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::pin::pin;
use std::sync::Arc;

use commonware_codec::Encode as _;
use commonware_cryptography::sha256::Digest;
use commonware_parallel::Sequential;
use commonware_runtime::ReadOptions;
use commonware_storage::Context;
use commonware_storage::merkle::{self, Family as _, batch::MerkleizedBatch, full};
use commonware_utils::range::NonEmptyRange;
use futures::StreamExt as _;
use state_proof::tree::Tree;

use super::active::Active;
use super::joined::{NewFiles, Partitions};
use super::log;
pub use super::log::Log;
use super::packs::Stretch;
use super::reader::Reader;
use super::rows::{Header, Index, Rows};
use super::touched::Touches;
use super::{Reopened, Tuning};
use crate::keys::Keys;
use crate::storage::Change;
use crate::{Cut, Error, Family, Location, Op, Result, SyncTarget};

pub type Nodes<E> = full::Merkle<Family, Partitions<E>, Digest, Sequential>;

pub struct Config {
    pub log: log::Config,
    pub nodes: full::Config<Sequential>,
}

pub struct Engine<E: Context> {
    touches: Touches,
    log: Log<E>,
    nodes: Nodes<E>,
    active: Option<Active>,
    commit: Commit,
    root: Digest,
    synced: u64,
}

pub struct Files<E: Context> {
    pub(crate) touches: Touches,
    pub(crate) new_files: NewFiles,
    pub(crate) log: Log<E>,
    pub(crate) nodes: Option<Nodes<E>>,
}

impl<E: Context> Files<E> {
    pub(crate) async fn destroy(self) -> Result<()> {
        self.log.destroy().await?;
        if let Some(nodes) = self.nodes {
            nodes.destroy().await?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Commit {
    metadata: Option<Vec<u8>>,
    floor: Location,
}

#[derive(Clone, Copy)]
struct Moved {
    from: Option<u64>,
    to: Option<u64>,
}

pub struct Planned {
    ops: Vec<Op>,
    moves: BTreeMap<Digest, Moved>,
    commit: Commit,
    nodes: Arc<MerkleizedBatch<Family, Digest, Sequential>>,
}

impl<E: Context> Engine<E> {
    /// Opens the log and its tree as they were left, with no index: they serve, and take no block
    /// before [Self::index].
    pub async fn open(context: E, config: Config) -> Result<Self> {
        let touches = Touches::default();
        let log = committed_log(&context, &touches, config.log).await?;
        let leaves = Location::new(log.size());
        let files = Partitions::new(context.child("merkle"), &touches);
        let nodes = Nodes::init_at_most(files, &Tree::new(), config.nodes, leaves).await?;
        let nodes = grown(nodes, &log).await?;
        let nodes = nodes.prune(Location::new(log.newest_start())).await?;
        let commit = last_commit(&log).await?;
        Self::over(touches, log, nodes, commit)
    }

    pub async fn received(
        context: &E,
        config: full::Config<Sequential>,
        files: Files<E>,
        target: &SyncTarget,
        pinned: Vec<Digest>,
        refused: &mut Option<Files<E>>,
    ) -> Result<Self> {
        let Files {
            touches,
            new_files,
            log,
            nodes,
        } = files;
        let nodes = match nodes {
            Some(nodes) => nodes,
            None => {
                let (range, pinned) = match log.packs().end() {
                    None => (target.range.clone(), pinned),
                    Some(end) => {
                        let range = Location::new(end)..target.range.end();
                        let range = NonEmptyRange::new(range)
                            .map_err(|_| Error::Sync("the packs reach the target's end".into()))?;
                        (range, log.packs().peaks(end).await?)
                    }
                };
                let sync = full::SyncConfig {
                    config,
                    range,
                    pinned_nodes: Some(pinned),
                };
                let files = Partitions::new(context.child("merkle"), &touches);
                Nodes::init_sync(files.making(new_files.clone()), sync).await?
            }
        };
        let nodes = grown(nodes, &log).await?;
        let commit = match reached(&log, &nodes, target).await {
            Ok(commit) => commit,
            Err(error) => {
                *refused = Some(Files {
                    touches,
                    new_files,
                    log,
                    nodes: Some(nodes),
                });
                return Err(error);
            }
        };
        let nodes = nodes.prune(Location::new(log.newest_start())).await?;
        Self::over(touches, log, nodes, commit)
    }

    pub async fn kept(
        context: E,
        config: full::Config<Sequential>,
        files: &Files<E>,
        target: &SyncTarget,
    ) -> Result<Option<Vec<Digest>>> {
        let Files {
            touches,
            new_files,
            log,
            ..
        } = files;
        let the_packs_have_them = log.packs().end().is_some();
        if the_packs_have_them {
            return Ok(Some(Vec::new()));
        }
        let partitions = Partitions::new(context, touches).making(new_files.clone());
        let nodes = match Nodes::init(partitions, &Tree::new(), config).await {
            Ok(nodes) => nodes,
            Err(merkle::Error::MissingNode(_)) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let (start, end) = (target.range.start(), target.range.end());
        let bounds = nodes.bounds();
        let covers = bounds.start <= start && bounds.end == end;
        if !covers || root(&nodes, last_commit(log).await?.floor)? != target.root {
            return Ok(None);
        }
        Ok(Some(nodes.pinned_nodes_at(start).await?))
    }

    fn over(touches: Touches, log: Log<E>, nodes: Nodes<E>, commit: Commit) -> Result<Self> {
        let root = root(&nodes, commit.floor)?;
        Ok(Engine {
            touches,
            synced: log.size(),
            log,
            nodes,
            active: None,
            commit,
            root,
        })
    }

    /// Brings the index in `rows` to the log's end a step at a time, and `keys` with it: on from
    /// the size `header` names, or from nothing where the log does not go on from there.
    pub async fn index(
        &mut self,
        rows: Rows,
        header: Option<Header>,
        mut keys: Option<Keys>,
    ) -> Result<Reopened> {
        let Range { start, end } = self.bounds();
        let goes_on = header.filter(|header| start < header.size && header.size <= end);
        if let Some(header) = goes_on {
            let followed = match Active::restored(rows.clone(), header, start) {
                Ok(active) => follow(&self.log, active, keys.as_mut()).await,
                Err(error) => Err(error),
            };
            match followed {
                Err(Error::Index(_)) => {}
                followed => {
                    self.active = Some(followed?);
                    return Ok(Reopened::Persisted);
                }
            }
        }
        if let Some(keys) = &mut keys {
            keys.clear()?;
        }
        let past = header.map(|header| header.size).filter(|size| *size > end);
        let empty = Active::empty(rows, start, *self.commit.floor, past)?;
        self.active = Some(follow(&self.log, empty, keys.as_mut()).await?);
        Ok(match past {
            Some(_) => Reopened::Short,
            None => Reopened::Built,
        })
    }

    fn active(&self) -> Result<&Active> {
        self.active.as_ref().ok_or(Error::Unindexed)
    }

    pub fn root(&self) -> Digest {
        self.root
    }

    pub fn bounds(&self) -> Range<u64> {
        self.log.bounds()
    }

    pub fn floor(&self) -> Location {
        self.commit.floor
    }

    pub fn metadata(&self) -> Option<&[u8]> {
        self.commit.metadata.as_deref()
    }

    pub fn rows(&self) -> Option<&Index> {
        self.active.as_ref().map(Active::index)
    }

    /// The size the index had reached where the log no longer reaches it.
    pub fn past(&self) -> Option<u64> {
        self.active.as_ref().and_then(Active::past)
    }

    pub fn persist(&mut self) -> Result<()> {
        let active = self.active.as_mut().ok_or(Error::Unindexed)?;
        active.write(Change::default(), true)
    }

    pub async fn plan(
        &self,
        mut writes: BTreeMap<Digest, Option<Vec<u8>>>,
        stood: Option<&BTreeSet<Digest>>,
        metadata: Vec<u8>,
    ) -> Result<Planned> {
        let base = self.log.size();
        let index = self.active()?;
        let keys: BTreeSet<Digest> = writes.keys().copied().collect();
        let located = index.locate(&self.log, &keys, stood).await?;
        let steps = located.len() + 1;
        let mut ops = Vec::new();
        let mut moves = BTreeMap::new();
        let mut active = index.keys();
        for (from, key) in located {
            let written = writes.remove(&key).flatten();
            let to = written.is_some().then_some(base + ops.len() as u64);
            active -= u64::from(to.is_none());
            moves.insert(
                key,
                Moved {
                    from: Some(from),
                    to,
                },
            );
            ops.push(match written {
                Some(value) => Op::Update(key, value),
                None => Op::Delete(key),
            });
        }
        for (key, written) in writes {
            let Some(value) = written else {
                continue;
            };
            let to = Some(base + ops.len() as u64);
            active += 1;
            moves.insert(key, Moved { from: None, to });
            ops.push(Op::Update(key, value));
        }
        let floor = match active {
            0 => base + ops.len() as u64,
            _ => self.raised(index, steps, &mut ops, &mut moves).await?,
        };
        let commit = Commit {
            metadata: Some(metadata),
            floor: Location::new(floor),
        };
        ops.push(Op::Commit(commit.metadata.clone(), commit.floor));
        let nodes = leaves(&self.nodes, &ops);
        Ok(Planned {
            ops,
            moves,
            commit,
            nodes,
        })
    }

    async fn raised(
        &self,
        active: &Active,
        steps: usize,
        ops: &mut Vec<Op>,
        moves: &mut BTreeMap<Digest, Moved>,
    ) -> Result<u64> {
        let base = self.log.size();
        let written = ops.len();
        let mut floor = *self.commit.floor;
        let mut left = steps;
        while left > 0 {
            let hinted = active.hinted(floor..base, left)?;
            let Some(last) = hinted.last() else {
                break;
            };
            floor = last + 1;
            let read = self.log.read_many(&hinted).await?;
            let held = active.held(&hinted, &read)?;
            for (at, op) in hinted.into_iter().zip(read) {
                let Op::Update(key, value) = op else {
                    continue;
                };
                let still = !moves.contains_key(&key) && held.contains(&at);
                if !still {
                    continue;
                }
                let to = Some(base + ops.len() as u64);
                moves.insert(key, Moved { from: Some(at), to });
                ops.push(Op::Update(key, value));
                left -= 1;
            }
        }
        for own in 0..written {
            if left == 0 {
                break;
            }
            floor = base + own as u64 + 1;
            let Op::Update(key, value) = ops[own].clone() else {
                continue;
            };
            if let Some(moved) = moves.get_mut(&key) {
                moved.to = Some(base + ops.len() as u64);
            }
            ops.push(Op::Update(key, value));
            left -= 1;
        }
        Ok(floor)
    }

    pub async fn land(mut self, planned: Planned) -> Result<Self> {
        self.log = self.log.append(&planned.ops).await?;
        self.nodes = self.nodes.apply_batch(&planned.nodes)?;
        let size = self.log.size();
        let active = self.active.as_mut().ok_or(Error::Unindexed)?;
        active.extend_to(size);
        active.touch(planned.moves.keys())?;
        for (key, moved) in &planned.moves {
            active.moved(key, moved.from, moved.to)?;
        }
        active.committed(size - 1)?;
        self.root = root(&self.nodes, planned.commit.floor)?;
        self.commit = planned.commit;
        Ok(self)
    }

    pub async fn settled(mut self) -> Result<Self> {
        let section = Tuning::default().items_per_section.get();
        let enters_a_section = self.log.size() / section > self.synced / section;
        if enters_a_section {
            return self.sync().await;
        }
        self.log = self.log.commit().await?;
        Ok(self)
    }

    pub async fn sync(mut self) -> Result<Self> {
        self.log = self.log.sync().await?;
        self.nodes = self.nodes.sync().await?;
        self.synced = self.log.size();
        Ok(self)
    }

    pub async fn prune(mut self, to: u64) -> Result<Self> {
        self = self.sync().await?;
        if let Some(active) = &self.active {
            active.settle()?;
        }
        self.log = self.log.prune(to).await?;
        self.nodes = self
            .nodes
            .prune(Location::new(self.log.newest_start()))
            .await?;
        let start = self.log.bounds().start;
        if let Some(active) = &mut self.active {
            active.prune(start);
        }
        Ok(self)
    }

    pub fn start_after(&self, to: u64) -> u64 {
        self.log.start_after(to)
    }

    pub async fn adopt(mut self, packed: Vec<Stretch>) -> Result<Self> {
        self = self.sync().await?;
        self.log = self.log.adopt(packed).await?;
        self.nodes = self
            .nodes
            .prune(Location::new(self.log.newest_start()))
            .await?;
        Ok(self)
    }

    pub async fn without_strays(self) -> Result<Self> {
        self.log.packs().remove_strays().await?;
        Ok(self)
    }

    pub async fn reader(mut self) -> Result<(Self, Reader<E>)> {
        let (log, ops) = self.log.shown().await?;
        let (nodes, tree) = self.nodes.reader().await?;
        let from = nodes.bounds().start;
        self.log = log;
        self.nodes = nodes;
        Ok((self, Reader::new(ops, tree, from)))
    }

    pub(crate) fn touches(&self) -> &Touches {
        &self.touches
    }

    pub fn into_files(self) -> Files<E> {
        Files {
            touches: self.touches,
            new_files: NewFiles::SureAtOnce,
            log: self.log,
            nodes: Some(self.nodes),
        }
    }
}

async fn committed_log<E: Context>(
    context: &E,
    touches: &Touches,
    config: log::Config,
) -> Result<Log<E>> {
    let log = Log::init(context, touches, config.clone()).await?;
    let (start, size) = (log.newest_start(), log.size());
    if size == 0 {
        let log = log.append(&[Op::Commit(None, Location::new(0))]).await?;
        return log.sync().await;
    }
    let mut end = size;
    while end > start && !matches!(log.read(end - 1).await?, Op::Commit(..)) {
        end -= 1;
    }
    if end == start {
        return Err(Cut("an op log holds no commit".into()).into());
    }
    if end == size {
        return Ok(log);
    }
    drop(log);
    Log::init_at_most(context, touches, config, end).await
}

pub async fn cut_back<E: Context>(context: &E, config: log::Config, at: u64) -> Result<()> {
    let touches = Touches::default();
    let log = Log::init(context, &touches, config.clone()).await?;
    let mut end = log.size();
    let floor = loop {
        if end == log.newest_start() {
            return Err(Cut(format!("an op log holds no commit from block {at} back")).into());
        }
        if let Op::Commit(metadata, floor) = log.read(end - 1).await? {
            let height = metadata.map(|metadata| height_of(&metadata)).transpose()?;
            if height.is_none_or(|height| height <= at) {
                break *floor;
            }
        }
        end -= 1;
    };
    let start = log.bounds().start;
    if floor < start {
        return Err(Cut(format!(
            "an op log starts at {start}, past the {floor} its commit of block {at} reads from"
        ))
        .into());
    }
    drop(log);
    let cut = Log::init_at_most(context, &touches, config, end).await?;
    cut.sync().await?;
    Ok(())
}

pub fn height_of(metadata: &[u8]) -> Result<u64> {
    abi::decode(metadata).map_err(|refusal| Error::Corrupt(refusal.sentence))
}

async fn last_commit<E: Context>(log: &Log<E>) -> Result<Commit> {
    let last = log.size() - 1;
    match log.read(last).await? {
        Op::Commit(metadata, floor) if *floor <= last => Ok(Commit { metadata, floor }),
        _ => Err(Cut("an op log does not end in a commit".into()).into()),
    }
}

async fn reached<E: Context>(
    log: &Log<E>,
    nodes: &Nodes<E>,
    target: &SyncTarget,
) -> Result<Commit> {
    let commit = last_commit(log).await?;
    let actual = root(nodes, commit.floor)?;
    if actual != target.root {
        return Err(Error::RootMismatch {
            expected: abi::Root(target.root.0),
            actual: abi::Root(actual.0),
        });
    }
    Ok(commit)
}

async fn grown<E: Context>(mut nodes: Nodes<E>, log: &Log<E>) -> Result<Nodes<E>> {
    let bounds = log.bounds();
    let from = *nodes.leaves();
    tracing::debug!(
        target: "ducktape::state",
        event = "commitment_tree_opened",
        records_replayed = bounds.end.saturating_sub(from),
    );
    if from == bounds.end {
        return Ok(nodes);
    }
    if from < bounds.start {
        return Err(Error::Cut(Cut(format!(
            "a commitment's tree ends at {from}, before its op log starts at {}",
            bounds.start
        ))));
    }
    let read = log.replay(from..bounds.end, ReadOptions::default()).await?;
    let mut read = pin!(read);
    while let Some(batch) = read.next().await {
        let batch = leaves(&nodes, &batch?.items);
        nodes = nodes.apply_batch(&batch)?.flush().await?;
    }
    Ok(nodes.sync().await?)
}

fn leaves<E: Context>(
    nodes: &Nodes<E>,
    ops: &[Op],
) -> Arc<MerkleizedBatch<Family, Digest, Sequential>> {
    let hasher = Tree::new();
    ops.iter()
        .fold(nodes.new_batch(), |batch, op| {
            batch.add(&hasher, &op.encode())
        })
        .merkleize(nodes.mem(), &hasher)
}

fn root<E: Context>(nodes: &Nodes<E>, floor: Location) -> Result<Digest> {
    let inactive = Family::inactive_peaks(nodes.leaves(), floor);
    Ok(nodes.root(&Tree::new(), inactive)?)
}

async fn follow<E: Context>(
    log: &Log<E>,
    mut active: Active,
    mut keys: Option<&mut Keys>,
) -> Result<Active> {
    let (from, end) = (active.size(), log.size());
    let page = Tuning::default().sync_apply_batch.get() as usize;
    let read = log.replay(from..end, ReadOptions::default()).await?;
    let mut read = pin!(read);
    while let Some(batch) = read.next().await {
        let batch = batch?;
        for (start, ops) in (batch.start..).step_by(page).zip(batch.items.chunks(page)) {
            let keys = keys.as_deref_mut();
            active.follow(log, start, ops, keys).await?;
        }
        if active.size() < end {
            active.write(staged(&mut keys, false), false)?;
        }
    }
    let rests_until_the_next_block = keys.is_none() && active.named();
    if !rests_until_the_next_block {
        active.write(staged(&mut keys, true), true)?;
    }
    Ok(active)
}

fn staged(keys: &mut Option<&mut Keys>, at_the_end: bool) -> Change {
    keys.as_mut()
        .map(|keys| keys.staged(at_the_end))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
