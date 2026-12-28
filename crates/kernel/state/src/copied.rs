//! A commitment taken in from a copy of the files another node keeps of its own. The copy gives the
//! operations; the log they are written to, where each lies in it, the tree over them and its root
//! are this node's own, and no root but the target's is taken.
use std::collections::BTreeMap;
use std::pin::pin;
use std::time::Instant;

use abi::ProgramId;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::sha256::Digest;
use commonware_runtime::{ReadOptions, Spawner};
use commonware_storage::Context;
use commonware_storage::merkle::{self, Family as _};
use commonware_storage::metadata::{self, Metadata};
use commonware_utils::range::NonEmptyRange;
use commonware_utils::sequence::prefixed_u64::U64;
use futures::StreamExt as _;

use crate::commitment::{OpLog, Partitions, Touches, config_under, copy_prefix, remove_copy};
use crate::{
    Commitment, Error, Family, Location, Receiving, Result, SyncTarget, commitment_name, each,
};

const NODE: u8 = 0;
const PRUNED_TO: u8 = 1;

type TreeMetadata<E> = Metadata<Partitions<E>, U64, Vec<u8>>;

pub async fn taken_in<E: Context + Spawner>(
    context: &E,
    name: &str,
    targets: &BTreeMap<ProgramId, SyncTarget>,
) -> Result<BTreeMap<ProgramId, Commitment<E>>> {
    let taking = targets.iter().map(|(program, target)| {
        let context = context
            .child("copy")
            .with_attribute("program", program.as_str());
        let taken = program_taken_in(context, name.to_owned(), program.clone(), target.clone());
        (program.clone(), taken)
    });
    each(context, taking).await
}

async fn program_taken_in<E: Context + Spawner>(
    context: E,
    store: String,
    program: ProgramId,
    target: SyncTarget,
) -> Result<Commitment<E>> {
    let started = Instant::now();
    let operations = *target.range.end();
    let name = commitment_name(&store, &program);
    match Commitment::take_in(context, &name, target).await {
        Ok(commitment) => {
            tracing::info!(
                target: "ducktape::state",
                event = "copy_taken_in",
                program = program.as_str(),
                operations,
                elapsed_ms = started.elapsed().as_millis(),
                "the node wrote a copied program's operations into a log of its own, and they give the root its target names"
            );
            Ok(commitment)
        }
        Err(source) => Err(Error::Copied {
            program,
            source: Box::new(source),
        }),
    }
}

impl<E: Context + Spawner> Commitment<E> {
    pub async fn take_in(context: E, name: &str, target: SyncTarget) -> Result<Commitment<E>> {
        let Copied { log, range, pinned } = Copied::open(&context, name, &target).await?;
        let whole = SyncTarget {
            root: target.root,
            range,
        };
        let receiving = Self::receive(context.child("taking"), name, None, whole).await?;
        let receiving = read_into(receiving, &log, *target.range.end()).await?;
        drop(log);
        remove_copy(&context, name).await?;
        let commitment = receiving.finish(pinned).await?;
        let taken = commitment.target()?;
        if taken != target {
            return Err(Error::Sync(format!(
                "the copy ends at {taken:?}, and its source names {target:?}"
            )));
        }
        Ok(commitment)
    }
}

async fn read_into<E: Context + Spawner>(
    mut receiving: Receiving<E>,
    log: &OpLog<E>,
    end: u64,
) -> Result<Receiving<E>> {
    let left = receiving.size()..end;
    let read = log.replay(left, ReadOptions::default()).await?;
    let mut read = pin!(read);
    while let Some(batch) = read.next().await {
        receiving = receiving.append(&batch?.items).await?;
    }
    Ok(receiving)
}

struct Copied<E: Context> {
    log: OpLog<E>,
    range: NonEmptyRange<Location>,
    pinned: Vec<Digest>,
}

impl<E: Context> Copied<E> {
    async fn open(context: &E, name: &str, target: &SyncTarget) -> Result<Copied<E>> {
        let config = config_under(&copy_prefix(name));
        let touches = Touches::default();
        let log = OpLog::init(context, &touches, config.log).await?;
        let (start, tree) = match log.packs().start() {
            Some(start) => (Location::new(start), None),
            None => {
                let tree = tree(context, &touches, config.nodes.metadata_partition).await?;
                (beginning(&tree)?, Some(tree))
            }
        };
        let named = target.range.start();
        if start > named {
            return Err(Error::Sync(format!(
                "the copy begins at {start}, past the {named} its source names"
            )));
        }
        let pinned = match tree {
            Some(tree) => pinned(&tree, start)?,
            None => log.packs().peaks(*start).await?,
        };
        let range = NonEmptyRange::new(start..target.range.end());
        Ok(Copied {
            log,
            range: range.map_err(|error| Error::Sync(error.to_string()))?,
            pinned,
        })
    }
}

async fn tree<E: Context>(
    context: &E,
    touches: &Touches,
    partition: String,
) -> Result<TreeMetadata<E>> {
    let config = metadata::Config {
        partition,
        codec_config: ((0..).into(), ()),
    };
    let files = Partitions::new(context.child("tree"), touches);
    let tree = Metadata::init(files, config).await;
    Ok(tree.map_err(merkle::Error::Metadata)?)
}

fn beginning<E: Context>(tree: &TreeMetadata<E>) -> Result<Location> {
    let Some(pruned_to) = tree.get(&U64::new(PRUNED_TO, 0)) else {
        return Ok(Location::new(0));
    };
    let pruned_to = pruned_to.as_slice().try_into();
    let pruned_to = pruned_to.map_err(|_| merkle::Error::DataCorrupted("where a tree begins"))?;
    Ok(Location::new(u64::from_be_bytes(pruned_to)))
}

fn pinned<E: Context>(tree: &TreeMetadata<E>, start: Location) -> Result<Vec<Digest>> {
    merkle::Position::<Family>::try_from(start)?;
    let nodes = Family::nodes_to_pin(start).map(|position| -> Result<Digest> {
        let node = tree.get(&U64::new(NODE, *position));
        let node = node.ok_or(merkle::Error::MissingNode(position))?;
        let node = Digest::decode(Copying(node.as_slice()));
        Ok(node.map_err(|_| merkle::Error::DataCorrupted("a node before a tree's beginning"))?)
    });
    nodes.collect()
}
