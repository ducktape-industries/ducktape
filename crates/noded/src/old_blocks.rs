//! How far back this node keeps blocks, and the task that lets go of older ones, whole stretches at a
//! time. The blocks of the first month go into no stretch, so a node can go back to a core from before
//! them meanwhile, and a neighbour that was away finds every block while its own core learns to come
//! back by the state.
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use consensus::{MarshalReader, holds_finalized};
use disk::Space;
use node::Node;
use node_home::KeepBlocks;

use crate::storage::allocated;
use crate::{Context, Daemon, Result};

const DAYS_KEPT: NonZeroU32 = NonZeroU32::new(7).unwrap();

const DAYS_BEFORE_STRETCHES: u32 = 30;

/// How many blocks pass from one look at what may go to the next. A look lets one stretch go at most,
/// so many of them fit in the time a stretch fills.
const LOOKS_EVERY: u64 = 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Keeping {
    pub(crate) set: Option<KeepBlocks>,
    pub(crate) proven_closes: NonZeroUsize,
    pub(crate) epoch_length: u64,
}

impl Keeping {
    /// The height from which on blocks go into stretches, where only cores that read them worked here
    /// beside the network since the block at `since`. A node that keeps every block has no use for them.
    fn in_stretches_from(&self, since: u64, block_time: Duration) -> Option<u64> {
        let keeps_all = self.set == Some(KeepBlocks::All);
        let month = blocks_in(DAYS_BEFORE_STRETCHES, block_time);
        (!keeps_all).then(|| since.saturating_add(month))
    }

    /// The height below which every block may go once the one at `tip` is applied.
    fn below(&self, tip: u64, block_time: Duration) -> Option<u64> {
        let days = match self.set {
            Some(KeepBlocks::All) => return None,
            Some(KeepBlocks::Days(days)) => days,
            None => DAYS_KEPT,
        };
        let kept = blocks_in(days.get(), block_time);
        (tip + 1).checked_sub(kept.max(self.own_need()))
    }

    /// The same for a node whose disk is short of room: it keeps nothing for others.
    fn below_own_need(&self, tip: u64) -> Option<u64> {
        (tip + 1).checked_sub(self.own_need())
    }

    /// The blocks this node starts again from and proves its closes with.
    fn own_need(&self) -> u64 {
        let closes = self.proven_closes.get() as u64 + 2;
        self.epoch_length.saturating_mul(closes)
    }

    /// Only a node whose owner said nothing gives way: one told to keep blocks must not lose them unseen.
    fn gives_way(&self) -> bool {
        self.set.is_none()
    }
}

fn blocks_in(days: u32, block_time: Duration) -> u64 {
    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    let a_block = u64::try_from(block_time.as_millis()).unwrap_or(u64::MAX);
    u64::from(days) * DAY_MS / a_block.max(1)
}

/// Has the blocks to come go into stretches once the month is over, and closes the state to a core
/// from before them first, which would find no block to go on from. A state taken anew is open to every
/// core again, so each block closes it. The month begins where this computer has caught up with its
/// network: one that was off for longer than a month has all of it before it.
pub(crate) fn begin_stretches<E: Context>(
    blocks: &MarshalReader,
    daemon: &Daemon<E>,
    node: &Node<E>,
    keeping: &Keeping,
) -> Result<()> {
    let (host, tip) = (node.host(), node.tip()?.height);
    let mut since = host.stretches_read_since()?;
    let has_caught_up = since.is_none() && daemon.votes.a_quorum_signed(tip);
    if let Some(core) = node_home::build_commit().filter(|_| has_caught_up) {
        host.reads_stretches(core)?;
        since = host.stretches_read_since()?;
    }
    let from = since.and_then(|since| keeping.in_stretches_from(since, daemon.block_time()));
    let is_over = from.is_some_and(|from| tip >= from);
    if is_over || blocks.in_stretches() {
        host.closes_to_cores_before_stretches()?;
        blocks.begin_stretches();
    }
    Ok(())
}

pub(crate) async fn letting_go<E: Context>(
    blocks: MarshalReader,
    daemon: Arc<Daemon<E>>,
    keeping: Keeping,
    runtime: PathBuf,
) {
    let mut tips = daemon.tips.subscribe();
    let mut looked = *tips.borrow_and_update() / LOOKS_EVERY;
    while tips.changed().await.is_ok() {
        let tip = *tips.borrow_and_update();
        let look = tip / LOOKS_EVERY;
        if look == looked {
            continue;
        }
        looked = look;
        let network = &daemon.descriptor.network;
        let below = match keeping.gives_way() && is_short_of_room(&runtime, network).await {
            true => keeping.below_own_need(tip),
            false => keeping.below(tip, daemon.block_time()),
        };
        if let Some(below) = below {
            blocks.let_go_below(below);
        }
    }
}

/// Whether the blocks this node keeps outweigh the room its disk has left.
async fn is_short_of_room(runtime: &Path, network: &str) -> bool {
    let (dir, network) = (runtime.to_path_buf(), network.to_owned());
    let weighed = crate::offload(move || -> Result<bool> {
        let Some(room) = disk::space(&dir)? else {
            return Ok(false);
        };
        outweigh(room, || held(&dir, &network))
    });
    weighed.await.flatten().unwrap_or_else(|error| {
        tracing::warn!(
            target: "ducktape::node",
            event = "blocks_unweighed",
            %error,
            "the node could not weigh the blocks it keeps against the room its disk has left, so it keeps as many days of them as it would with room enough"
        );
        false
    })
}

/// Blocks are part of what is used, so they are weighed only where all that is used outweighs the room.
fn outweigh(room: Space, blocks: impl FnOnce() -> Result<u64>) -> Result<bool> {
    let used = room.total.saturating_sub(room.free);
    Ok(used > room.available && blocks()? > room.available)
}

fn held(runtime: &Path, network: &str) -> Result<u64> {
    let mut held = 0;
    for partition in std::fs::read_dir(runtime)? {
        let partition = partition?;
        let name = partition.file_name();
        let is_ours = name
            .to_str()
            .is_some_and(|name| holds_finalized(network, name));
        if is_ours {
            held += allocated(&partition.path())?.unwrap_or(0);
        }
    }
    Ok(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);
    const DAY: u64 = 86_400;

    fn keeping(set: Option<KeepBlocks>, epoch_length: u64) -> Keeping {
        Keeping {
            set,
            proven_closes: 4.try_into().unwrap(),
            epoch_length,
        }
    }

    fn days(days: u32) -> Option<KeepBlocks> {
        Some(KeepBlocks::Days(days.try_into().unwrap()))
    }

    #[test]
    fn blocks_go_once_older_than_the_days_set_or_a_week_and_never_below_what_the_node_needs() {
        for week in [days(7), None] {
            let below = |tip| keeping(week, 64).below(tip, SECOND);
            assert_eq!(below(7 * DAY - 2), None);
            assert_eq!(below(7 * DAY - 1), Some(0));
            assert_eq!(below(9 * DAY), Some(2 * DAY + 1));
        }
        let twice_as_slow = keeping(None, 64).below(9 * DAY, 2 * SECOND);
        assert_eq!(twice_as_slow, Some(9 * DAY + 1 - 7 * DAY / 2));
        let long_epochs = keeping(days(1), DAY).below(10 * DAY, SECOND);
        assert_eq!(long_epochs, Some(4 * DAY + 1), "six epochs outlast the day");
        let all = keeping(Some(KeepBlocks::All), 64).below(u64::MAX - 1, SECOND);
        assert_eq!(all, None);
    }

    #[test]
    fn stretches_begin_a_month_after_the_first_core_that_reads_them_and_never_where_all_is_kept() {
        let from = |set| keeping(set, 64).in_stretches_from(100, SECOND);
        assert_eq!(from(None), Some(30 * DAY + 100));
        assert_eq!(from(days(90)), Some(30 * DAY + 100));
        assert_eq!(from(Some(KeepBlocks::All)), None);
    }

    #[test]
    fn a_disk_short_of_room_leaves_the_blocks_the_node_needs_unless_its_owner_said_how_many() {
        let unsaid = keeping(None, 64);
        assert!(unsaid.gives_way());
        assert_eq!(unsaid.below_own_need(1000), Some(1001 - 6 * 64));
        assert_eq!(unsaid.below_own_need(100), None);
        for said in [days(7), Some(KeepBlocks::All)] {
            assert!(!keeping(said, 64).gives_way());
        }
    }

    #[test]
    fn blocks_are_weighed_against_the_room_left_only_where_all_that_is_used_outweighs_it() {
        let room = |free, available| Space {
            total: 100,
            free,
            available,
        };
        let short = |room, blocks| outweigh(room, || Ok(blocks)).unwrap();
        assert!(short(room(30, 25), 26));
        assert!(!short(room(30, 25), 25));
        let roomy = outweigh(room(60, 55), || panic!("nothing used outweighs the room"));
        assert!(!roomy.unwrap());
    }

    #[test]
    fn only_the_blocks_and_certificates_of_the_network_weigh() {
        let dir = tempfile::tempdir().unwrap();
        let kept = |partition: &str| {
            let partition = dir.path().join(partition);
            std::fs::create_dir(&partition).unwrap();
            std::fs::write(partition.join("00"), [1; 9000]).unwrap();
            allocated(&partition).unwrap().unwrap()
        };
        let ours = [
            "pond-certificates-values",
            "pond-blocks-z-keys",
            "pond-blocks-z-3-values",
        ];
        let ours: u64 = ours.map(kept).iter().sum();
        for other in ["pond-state-values", "pond-two-blocks-z-values"] {
            kept(other);
        }
        assert_eq!(held(dir.path(), "pond").unwrap(), ours);
    }
}
