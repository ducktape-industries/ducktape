//! A commitment as whoever serves it reads it: its operations and its tree as they stood after one
//! block, however far the log goes on, and the writing of their closed stretches into packs.
use std::ops::Range;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use commonware_codec::Encode as _;
use commonware_cryptography::sha256::Digest;
use commonware_runtime::ReadOptions;
use commonware_storage::Context;
use commonware_storage::merkle::mem::{self, Mem};
use commonware_storage::merkle::storage::Storage;
use commonware_storage::merkle::{self, Family as _, Position, full};
use futures::StreamExt as _;
use state_proof::tree::Tree;

use super::joined::Partitions;
use super::log::{Log, Shown};
use super::pack::{Node, Result};
use super::packs::Stretch;
use super::{Family, Location};

pub struct Reader<E: Context> {
    pub ops: Log<E, Shown<E>>,
    tree: full::Reader<Family, Partitions<E>, Digest>,
    from: u64,
}

impl<E: Context> Reader<E> {
    pub fn new(
        ops: Log<E, Shown<E>>,
        tree: full::Reader<Family, Partitions<E>, Digest>,
        from: Location,
    ) -> Reader<E> {
        Reader {
            ops,
            tree,
            from: *from,
        }
    }

    fn in_packs(&self, position: Position<Family>) -> bool {
        let last = Node::at(position).last;
        self.ops.packs().end().is_some_and(|end| last < end)
    }

    async fn peaks(&self, before: u64) -> Result<Vec<Digest>> {
        let positions = Family::nodes_to_pin(Location::new(before));
        let peaks = positions.map(async |position| {
            let peak = self.get_node(position).await?;
            peak.ok_or(merkle::Error::MissingNode(position))
        });
        futures::future::try_join_all(peaks).await
    }

    fn closed(&self) -> impl Iterator<Item = Range<u64>> + use<E> {
        self.ops
            .closed_stretches(self.ops.newest_start().max(self.from))
    }

    pub fn has_closed(&self) -> bool {
        self.closed().next().is_some()
    }

    pub async fn pack(&self, most: usize, enough: &AtomicBool) -> Result<Vec<Stretch>> {
        let mut packed = Vec::new();
        let goes_on = |_: &Range<u64>| !enough.load(Ordering::Acquire);
        for stretch in self.closed().take(most).take_while(goes_on) {
            self.packed(stretch.clone()).await?;
            packed.push(Arc::new(stretch));
        }
        Ok(packed)
    }

    async fn packed(&self, stretch: Range<u64>) -> Result<()> {
        let hasher = Tree::new();
        let peaks = self.peaks(stretch.start).await?;
        let mut tree = Mem::init(mem::Config {
            nodes: Vec::new(),
            pruning_boundary: Location::new(stretch.start),
            pinned_nodes: peaks.clone(),
        })?;
        let mut packing = self.ops.packs().create(&stretch).await?;
        let end = stretch.end;
        let read = self.ops.replay(stretch, ReadOptions::DONT_CACHE).await?;
        let mut read = pin!(read);
        while let Some(batch) = read.next().await {
            let ops = batch?.items;
            packing.append(&ops).await?;
            let leaves = ops.iter().fold(tree.new_batch(), |batch, op| {
                batch.add(&hasher, &op.encode())
            });
            let leaves = leaves.merkleize(&tree, &hasher);
            tree.apply_batch(&leaves)?;
        }
        for (position, peak) in Family::nodes_to_pin(Location::new(end)).zip(self.peaks(end).await?)
        {
            let agrees = tree.get_node(position) == Some(peak);
            if !agrees {
                return Err(merkle::Error::DataCorrupted(
                    "an op log's operations are not the ones its tree was grown from",
                ));
            }
        }
        packing
            .finish(&peaks, |position| tree.get_node(position))
            .await
    }
}

impl<E: Context> Storage<Family> for Reader<E> {
    type Digest = Digest;

    fn size(&self) -> Position<Family> {
        self.tree.size()
    }

    async fn get_node(&self, position: Position<Family>) -> Result<Option<Digest>> {
        match self.in_packs(position) {
            true => self.ops.packs().node(Node::at(position)).await,
            false => self.tree.get_node(position).await,
        }
    }

    async fn get_nodes(&self, positions: &[Position<Family>]) -> Result<Vec<Digest>> {
        let packed = positions.partition_point(|position| self.in_packs(*position));
        let (packed, newest) = positions.split_at(packed);
        let mut nodes = Vec::with_capacity(positions.len());
        for position in packed.iter().copied() {
            let node = self.ops.packs().node(Node::at(position)).await?;
            nodes.push(node.ok_or(merkle::Error::ElementPruned(position))?);
        }
        nodes.extend(self.tree.get_nodes(newest).await?);
        Ok(nodes)
    }
}
