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
use commonware_storage::journal::contiguous::{Contiguous as _, Many, variable};
use commonware_storage::merkle::{self, Family as _, batch::MerkleizedBatch, full};
use futures::StreamExt as _;
use state_proof::tree::Tree;

use super::active::Active;
use super::joined::Joined;
use super::rows::{Header, Rows, Taken};
use super::{Tuning, runtime};
use crate::{Cut, Error, Family, Location, Op, Result, SyncTarget};

pub type Log<E> = variable::Journal<Joined<E>, Op>;
pub type Nodes<E> = full::Merkle<Family, Joined<E>, Digest, Sequential>;

pub struct Config {
    pub log: variable::Config<()>,
    pub nodes: full::Config<Sequential>,
}

pub struct Engine<E: Context> {
    log: Log<E>,
    nodes: Nodes<E>,
    active: Active,
    commit: Commit,
    root: Digest,
}

pub struct Files<E: Context> {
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
    pub async fn open(context: E, config: Config, rows: Option<(Rows, Header)>) -> Result<Self> {
        let log = committed_log(&context, config.log).await?;
        let leaves = Location::new(log.size());
        let files = Joined(context.child("merkle"));
        let nodes = Nodes::init_at_most(files, &Tree::new(), config.nodes, leaves).await?;
        let nodes = grown(nodes, &log).await?;
        let commit = last_commit(&log).await?;
        Self::over(log, nodes, commit, rows).await
    }

    pub async fn received(
        context: E,
        config: full::Config<Sequential>,
        files: Files<E>,
        target: &SyncTarget,
        pinned: Vec<Digest>,
        refused: &mut Option<Files<E>>,
    ) -> Result<Self> {
        let Files { log, nodes } = files;
        let nodes = match nodes {
            Some(nodes) => nodes,
            None => {
                let sync = full::SyncConfig {
                    config,
                    range: target.range.clone(),
                    pinned_nodes: Some(pinned),
                };
                Nodes::init_sync(Joined(context.child("merkle")), sync).await?
            }
        };
        let nodes = grown(nodes, &log).await?;
        let commit = match reached(&log, &nodes, target).await {
            Ok(commit) => commit,
            Err(error) => {
                *refused = Some(Files {
                    log,
                    nodes: Some(nodes),
                });
                return Err(error);
            }
        };
        let nodes = nodes.prune(Location::new(log.bounds().start)).await?;
        Self::over(log, nodes, commit, None).await
    }

    pub async fn kept(
        context: E,
        config: full::Config<Sequential>,
        log: &Log<E>,
        target: &SyncTarget,
    ) -> Result<Option<Vec<Digest>>> {
        let nodes = match Nodes::init(Joined(context), &Tree::new(), config).await {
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

    async fn over(
        log: Log<E>,
        nodes: Nodes<E>,
        commit: Commit,
        rows: Option<(Rows, Header)>,
    ) -> Result<Self> {
        let bounds = log.bounds();
        let reached = rows.filter(|(_, header)| (bounds.start..=bounds.end).contains(&header.size));
        let (mut active, from) = match reached {
            Some((rows, header)) => (Active::restored(rows, header)?, header.size),
            None => (Active::from(bounds.start, *commit.floor)?, *commit.floor),
        };
        replay(&log, from, &mut active).await?;
        let root = root(&nodes, commit.floor)?;
        Ok(Engine {
            log,
            nodes,
            active,
            commit,
            root,
        })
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

    pub fn header(&self) -> Header {
        self.active.header()
    }

    pub fn indexed(&self) -> bool {
        self.active.kept()
    }

    pub fn keep(&mut self, rows: &Rows) -> Result<Header> {
        self.active.keep(rows)
    }

    pub fn take(&mut self, since: u64) -> Taken {
        self.active.take(since)
    }

    pub async fn plan(
        &self,
        mut writes: BTreeMap<Digest, Option<Vec<u8>>>,
        metadata: Vec<u8>,
    ) -> Result<Planned> {
        let base = self.log.size();
        let keys: BTreeSet<Digest> = writes.keys().copied().collect();
        let located = self.active.locate(&self.log, &keys).await?;
        let steps = located.len() + 1;
        let mut ops = Vec::new();
        let mut moves = BTreeMap::new();
        let mut active = self.active.keys();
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
            _ => self.raised(steps, &mut ops, &mut moves).await?,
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
        steps: usize,
        ops: &mut Vec<Op>,
        moves: &mut BTreeMap<Digest, Moved>,
    ) -> Result<u64> {
        let base = self.log.size();
        let written = ops.len();
        let mut floor = *self.commit.floor;
        let mut left = steps;
        while left > 0 {
            let hinted: Vec<u64> = self.active.hinted(floor).take(left).collect();
            let Some(last) = hinted.last() else {
                break;
            };
            floor = last + 1;
            let read = self.log.read_many(&hinted).await?;
            for (at, op) in hinted.into_iter().zip(read) {
                let Op::Update(key, value) = op else {
                    continue;
                };
                let still = !moves.contains_key(&key) && self.active.holds(&key, at)?;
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
        (self.log, _) = self.log.append_many(Many::Flat(&planned.ops)).await?;
        self.nodes = self.nodes.apply_batch(&planned.nodes)?;
        let size = self.log.size();
        self.active.extend_to(size);
        for (key, moved) in &planned.moves {
            self.active.moved(key, moved.from, moved.to)?;
        }
        self.active.committed(size - 1);
        self.root = root(&self.nodes, planned.commit.floor)?;
        self.commit = planned.commit;
        Ok(self)
    }

    pub async fn settled(mut self) -> Result<Self> {
        let (log, ops) = self.log.start_sync().await?;
        let (nodes, tree) = self.nodes.start_sync().await?;
        futures::try_join!(ops, tree).map_err(runtime)?;
        self.log = log;
        self.nodes = nodes;
        Ok(self)
    }

    pub async fn sync(mut self) -> Result<Self> {
        self.log = self.log.sync().await?;
        self.nodes = self.nodes.sync().await?;
        Ok(self)
    }

    pub async fn prune(mut self, to: u64) -> Result<Self> {
        self = self.sync().await?;
        (self.log, _) = self.log.prune(to).await?;
        let start = Location::new(self.log.bounds().start);
        self.nodes = self.nodes.prune(start).await?;
        self.active.prune(*start);
        Ok(self)
    }

    pub async fn reader(mut self) -> Result<(Self, Reader<E>)> {
        let (log, ops) = self.log.snapshot().await?;
        let (nodes, tree) = self.nodes.reader().await?;
        self.log = log;
        self.nodes = nodes;
        Ok((self, Reader { ops, tree }))
    }

    pub fn into_files(self) -> Files<E> {
        Files {
            log: self.log,
            nodes: Some(self.nodes),
        }
    }
}

pub struct Reader<E: Context> {
    pub ops: variable::Reader<'static, Joined<E>, Op>,
    pub tree: full::Reader<Family, Joined<E>, Digest>,
}

async fn committed_log<E: Context>(context: &E, config: variable::Config<()>) -> Result<Log<E>> {
    let log = Log::init(Joined(context.child("log")), config.clone()).await?;
    let bounds = log.bounds();
    if bounds.end == 0 {
        let (log, _) = log.append(&Op::Commit(None, Location::new(0))).await?;
        return Ok(log.sync().await?);
    }
    let mut end = bounds.end;
    while end > bounds.start && !matches!(log.read(end - 1).await?, Op::Commit(..)) {
        end -= 1;
    }
    if end == bounds.start {
        return Err(Cut("an op log holds no commit".into()).into());
    }
    if end == bounds.end {
        return Ok(log);
    }
    drop(log);
    Ok(Log::init_at_most(Joined(context.child("cut")), config, end).await?)
}

pub async fn cut_back<E: Context>(
    context: &E,
    config: variable::Config<()>,
    at: u64,
) -> Result<()> {
    let log = Log::init(Joined(context.child("log")), config.clone()).await?;
    let bounds = log.bounds();
    let mut end = bounds.end;
    let floor = loop {
        if end == bounds.start {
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
    if floor < bounds.start {
        return Err(Cut(format!(
            "an op log starts at {}, past the {floor} its commit of block {at} reads from",
            bounds.start
        ))
        .into());
    }
    drop(log);
    let cut = Log::init_at_most(Joined(context.child("cut")), config, end).await?;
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
    let buffer = Tuning::default().replay_buffer;
    let read = log
        .replay(from..bounds.end, buffer, ReadOptions::default())
        .await?;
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

async fn replay<E: Context>(log: &Log<E>, from: u64, active: &mut Active) -> Result<()> {
    let end = log.size();
    active.extend_to(end);
    if from == end {
        return Ok(());
    }
    let buffer = Tuning::default().replay_buffer;
    let read = log
        .replay(from..end, buffer, ReadOptions::default())
        .await?;
    let mut read = pin!(read);
    while let Some(batch) = read.next().await {
        for (at, op) in batch? {
            let (key, to) = match op {
                Op::Update(key, _) => (key, Some(at)),
                Op::Delete(key) => (key, None),
                Op::Commit(..) => {
                    active.committed(at);
                    continue;
                }
            };
            let located = active.locate(log, &BTreeSet::from([key])).await?;
            let from = located.into_keys().next();
            active.moved(&key, from, to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
