//! The packs a commitment holds, oldest first and end to end: the first starts where its log does,
//! and its journal goes on from the last. The journal is pruned to a pack's end once the disk keeps
//! the pack whole, so its start tells the packs that count from what a crash cut short.
use std::collections::{BTreeSet, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use commonware_cryptography::sha256::Digest;
use commonware_runtime::{Blob as _, Storage as _};
use commonware_storage::Context;
use commonware_storage::journal::contiguous::Batch;
use commonware_storage::merkle::{self, Family as _, Position};
use futures::{Stream, stream};
use tokio::sync::OnceCell;

use super::joined::{Joined, Partitions};
use super::pack::{self, Chunk, Node, Pack, Packing, Result, runtime};
use super::{Family, Location};
use crate::Op;

pub const OPS_IN_A_PACK: u64 = 16_384;

const OPEN_PACKS: usize = 64;
const UNPACKED_CHUNKS: usize = 32;
const MOST_BYTES: usize = 2 << 20;

/// The operations one pack holds, by where they lie in the log. Whoever may still read the pack
/// holds this, and its file stays until nobody does.
pub type Stretch = Arc<Range<u64>>;

type Held<E> = Pack<Joined<<E as commonware_runtime::Storage>::Blob>>;

/// What was read last: so many at most, of so many bytes, and never less than the newest. The
/// runtime opens no file that is open, so who asks for what another is reading waits for that one
/// read, and what somebody still has is not let go.
struct Recent<K, V> {
    most: usize,
    most_bytes: usize,
    bytes: fn(&V) -> usize,
    read: Mutex<VecDeque<(K, Arc<Reading<V>>)>>,
}

type Reading<V> = OnceCell<Arc<V>>;

fn somebody_has<V>(reading: &mut Arc<Reading<V>>) -> bool {
    let Some(reading) = Arc::get_mut(reading) else {
        return true;
    };
    let value = reading.get_mut();
    value.is_some_and(|value| Arc::get_mut(value).is_none())
}

impl<K: Copy + PartialEq, V> Recent<K, V> {
    fn new(most: usize, most_bytes: usize, bytes: fn(&V) -> usize) -> Recent<K, V> {
        Recent {
            most,
            most_bytes,
            bytes,
            read: Mutex::new(VecDeque::new()),
        }
    }

    async fn get(&self, key: K, read: impl Future<Output = Result<V>>) -> Result<Arc<V>> {
        let reading = self.newest(key);
        let read = || async { read.await.map(Arc::new) };
        let value = reading.get_or_try_init(read).await.cloned();
        drop(reading);
        self.let_go();
        value
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<(K, Arc<Reading<V>>)>> {
        self.read.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn newest(&self, key: K) -> Arc<Reading<V>> {
        let mut read = self.lock();
        let at = read.iter().position(|(held, _)| *held == key);
        let held = at.and_then(|at| read.remove(at));
        let (_, reading) = held.unwrap_or_else(|| (key, Arc::default()));
        read.push_front((key, reading.clone()));
        reading
    }

    fn let_go(&self) {
        let mut newer = 0;
        let mut bytes = 0;
        self.lock().retain_mut(|(_, reading)| {
            bytes += reading.get().map_or(0, |value| (self.bytes)(value));
            let fits = newer < self.most && bytes <= self.most_bytes;
            let newest = newer == 0;
            newer += 1;
            newest || fits || somebody_has(reading)
        });
    }
}

pub struct Packs<E: Context> {
    files: Arc<Partitions<E>>,
    partition: Arc<str>,
    held: Arc<Vec<Stretch>>,
    dropped: Vec<Stretch>,
    open: Arc<Recent<u64, Held<E>>>,
    chunks: Arc<Recent<(u64, usize), Chunk>>,
}

fn name_of(stretch: &Range<u64>) -> Vec<u8> {
    [stretch.start, stretch.end].map(u64::to_be_bytes).concat()
}

fn stretch_of(name: &[u8]) -> Option<Range<u64>> {
    let (bounds, rest) = name.as_chunks::<8>();
    let [start, end] = *bounds.as_array::<2>()?;
    let [start, end] = [start, end].map(u64::from_be_bytes);
    let shaped = rest.is_empty() && start < end;
    shaped.then_some(start..end)
}

fn joined_to(journal: u64, mut found: Vec<Range<u64>>) -> Vec<Range<u64>> {
    found.sort_by_key(|stretch| (stretch.end, stretch.start));
    let mut start = journal;
    let mut held = Vec::new();
    for stretch in found.into_iter().rev() {
        if stretch.end == start {
            start = stretch.start;
            held.push(stretch);
        }
    }
    held.reverse();
    held
}

async fn names_in<E: Context>(files: &Partitions<E>, partition: &str) -> Result<Vec<Vec<u8>>> {
    match files.scan(partition).await {
        Ok(names) => Ok(names),
        Err(commonware_runtime::Error::PartitionMissing(_)) => Ok(Vec::new()),
        Err(error) => Err(runtime(error)),
    }
}

impl<E: Context> Packs<E> {
    pub async fn open(files: Partitions<E>, partition: String, journal: u64) -> Result<Packs<E>> {
        let names = names_in(&files, &partition).await?;
        let found = names.iter().filter_map(|name| stretch_of(name)).collect();
        let held: Vec<Stretch> = joined_to(journal, found)
            .into_iter()
            .map(Arc::new)
            .collect();
        let packs = Packs {
            files: Arc::new(files),
            partition: partition.into(),
            held: Arc::new(held),
            dropped: Vec::new(),
            open: Arc::new(Recent::new(OPEN_PACKS, MOST_BYTES, Pack::bytes)),
            chunks: Arc::new(Recent::new(UNPACKED_CHUNKS, MOST_BYTES, Chunk::bytes)),
        };
        packs.remove_all_but_known(names).await?;
        Ok(packs)
    }

    pub async fn remove_strays(&self) -> Result<()> {
        let names = names_in(&self.files, &self.partition).await?;
        self.remove_all_but_known(names).await
    }

    async fn remove_all_but_known(&self, mut names: Vec<Vec<u8>>) -> Result<()> {
        let known = self.held.iter().chain(&self.dropped);
        let known: BTreeSet<Vec<u8>> = known.map(|stretch| name_of(stretch)).collect();
        names.retain(|name| !known.contains(name));
        self.remove(names).await
    }

    async fn remove(&self, names: Vec<Vec<u8>>) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let removed = self.files.remove_many(&self.partition, &names);
        removed.await.map_err(runtime)
    }

    pub fn shown(&self) -> Packs<E> {
        Packs {
            files: self.files.clone(),
            partition: self.partition.clone(),
            held: self.held.clone(),
            dropped: Vec::new(),
            open: self.open.clone(),
            chunks: self.chunks.clone(),
        }
    }

    pub fn start(&self) -> Option<u64> {
        self.held.first().map(|stretch| stretch.start)
    }

    pub fn end(&self) -> Option<u64> {
        self.held.last().map(|stretch| stretch.end)
    }

    pub fn start_after(&self, to: u64) -> Option<u64> {
        let left = self.held.iter().find(|stretch| stretch.end > to);
        left.map(|stretch| stretch.start)
    }

    pub async fn prune(&mut self, to: u64) -> Result<()> {
        let gone = self.held.partition_point(|stretch| stretch.end <= to);
        if gone > 0 {
            let gone = Arc::make_mut(&mut self.held).drain(..gone);
            self.dropped.extend(gone);
        }
        let unread = |stretch: &mut Stretch| Arc::strong_count(stretch) == 1;
        let unread = self.dropped.extract_if(.., unread);
        let names = unread.map(|stretch| name_of(&stretch)).collect();
        self.remove(names).await
    }

    pub async fn destroy(self) -> Result<()> {
        match self.files.remove(&self.partition, None).await {
            Ok(()) | Err(commonware_runtime::Error::PartitionMissing(_)) => Ok(()),
            Err(error) => Err(runtime(error)),
        }
    }

    pub fn adopt(&mut self, packed: Vec<Stretch>) {
        for whole in &packed {
            self.files.touch(&self.partition, &name_of(whole));
        }
        Arc::make_mut(&mut self.held).extend(packed);
    }

    pub async fn create(&self, stretch: &Range<u64>) -> Result<Packing<Joined<E::Blob>>> {
        let opened = self.files.open(&self.partition, &name_of(stretch)).await;
        let (blob, size) = opened.map_err(runtime)?;
        if size > 0 {
            blob.resize(0).await.map_err(runtime)?;
        }
        Packing::new(blob, stretch.start)
    }

    fn holding(&self, at: u64) -> Result<&Stretch> {
        let n = self.held.partition_point(|stretch| stretch.end <= at);
        let holds = self.held.get(n).filter(|stretch| stretch.start <= at);
        holds.ok_or(merkle::Error::DataCorrupted("no pack holds an operation"))
    }

    async fn pack(&self, stretch: &Stretch) -> Result<Arc<Held<E>>> {
        let read = async {
            let opened = self.files.open(&self.partition, &name_of(stretch)).await;
            let (blob, size) = opened.map_err(runtime)?;
            Box::pin(Pack::open(blob, size, stretch)).await
        };
        self.open.get(stretch.start, read).await
    }

    async fn chunk(&self, at: u64) -> Result<Arc<Chunk>> {
        let stretch = self.holding(at)?;
        let pack = self.pack(stretch).await?;
        let n = pack.chunk_of(at);
        let read = async { Box::pin(pack.chunk(n)).await };
        self.chunks.get((stretch.start, n), read).await
    }

    pub async fn read_many(&self, positions: &[u64]) -> Result<Vec<Op>> {
        let mut ops = Vec::with_capacity(positions.len());
        let mut chunk: Option<Arc<Chunk>> = None;
        for at in positions.iter().copied() {
            let held = match chunk.take().filter(|chunk| at < chunk.end()) {
                Some(chunk) => chunk,
                None => self.chunk(at).await?,
            };
            ops.push(held.op(at)?);
            chunk = Some(held);
        }
        Ok(ops)
    }

    pub fn replay(
        &self,
        range: Range<u64>,
        most: usize,
    ) -> impl Stream<Item = Result<Batch<Op>>> + Send + '_ {
        stream::try_unfold(range, move |Range { start, end }| async move {
            let mut items = Vec::new();
            let mut at = start;
            let mut bytes = 0;
            while at < end && bytes < most {
                let chunk = self.chunk(at).await?;
                let until = chunk.end().min(end);
                items.extend(
                    (at..until)
                        .map(|at| chunk.op(at))
                        .collect::<Result<Vec<_>>>()?,
                );
                bytes += chunk.bytes();
                at = until;
            }
            let batch = (!items.is_empty()).then_some(Batch { start, items });
            Ok(batch.map(|batch| (batch, at..end)))
        })
    }

    pub async fn peaks(&self, end: u64) -> Result<Vec<Digest>> {
        let mut peaks = Vec::new();
        for position in Family::nodes_to_pin(Location::new(end)) {
            let peak = self.node(Node::at(position)).await?;
            peaks.push(peak.ok_or(merkle::Error::MissingNode(position))?);
        }
        Ok(peaks)
    }

    pub async fn node(&self, node: Node) -> Result<Option<Digest>> {
        let Some(first) = self.held.first() else {
            return Ok(None);
        };
        if node.last < first.start {
            return Ok(self.pack(first).await?.peak(node.position));
        }
        let stretch = self.holding(node.last)?;
        let pack = self.pack(stretch).await?;
        if let Some(kept) = pack.kept(node) {
            return kept.map(Some);
        }
        let from = node.first.max(stretch.start);
        let under: Vec<u64> = (from..=node.last).collect();
        let ops = self.read_many(&under).await?;
        let peak = |position: Position<Family>| pack.peak(position);
        pack::hashed_from_ops(node, &ops, from, &peak).map(Some)
    }
}

#[cfg(test)]
mod tests;
