// The frames a node holds for a block, preconfirmed over a snapshot of the applied state rather
// than over the store a block applies to. The node's pool task drives it; consensus builds from it.

use std::collections::HashMap;

use abi::{Outcome, Receipt, Refusal};
use commonware_cryptography::Digestible as _;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use host::{ANCHOR_WINDOW, Flushed, Snapshot, Submission, SubmissionId, Tip};

use crate::block::{Block, Digest, Filling};
use crate::flushes::Flushes;
use crate::frame::{Checked, Frame};
use crate::pool::{Before, Held, Order, Pool, Weights};
use crate::verified::Verified;
use crate::{Dates, Error, Preconfirm, Result, Source, Taken, admissible};

/// What a held frame would do in the next block, or why one from outside is held no more.
pub type Predicted = std::result::Result<Receipt, Refusal>;

/// `P` is a party whose frames share its part of the room, whatever the node tells parties by.
pub struct Mempool<E, P>
where
    E: Context + Spawner + Dates,
    P: Clone + Ord,
{
    context: E,
    network: Vec<u8>,
    pool: Pool<P>,
    weights: Weights,
    applied: Tip,
    speculative: Snapshot<E>,
    carrying: Carrying,
    flushes: Flushes,
    flushed: Flushed,
}

impl<E, P> Mempool<E, P>
where
    E: Context + Spawner + Dates,
    P: Clone + Ord,
{
    pub fn new(
        context: E,
        verified: Verified,
        weights: Weights,
        applied: Snapshot<E>,
    ) -> Result<Mempool<E, P>> {
        let tip = applied.source().tip()?;
        Ok(Mempool {
            context,
            network: verified.network().to_vec(),
            pool: Pool::new(verified, weights),
            weights,
            applied: tip,
            speculative: applied,
            carrying: Carrying::default(),
            flushes: Flushes::default(),
            flushed: Flushed::new(),
        })
    }

    pub fn applied(&self) -> Tip {
        self.applied
    }

    pub fn len(&self) -> usize {
        self.pool.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pool.is_empty()
    }

    pub fn pool(&self) -> &Pool<P> {
        &self.pool
    }

    pub fn speculative(&self) -> &Snapshot<E> {
        &self.speculative
    }

    /// What the frames predicted since it was last asked flushed.
    pub fn take_flushed(&mut self) -> Flushed {
        std::mem::take(&mut self.flushed)
    }

    pub fn predicting(&self) -> bool {
        self.pool.predicting()
    }

    /// Whether a frame it holds has whoever gave it wait for its prediction.
    pub fn unpredicted(&self, id: &SubmissionId) -> bool {
        self.pool.get(id).is_some_and(|held| held.unpredicted())
    }

    /// Takes a frame as [`Mempool::take`] does and predicts as far as that one, if it is to be.
    pub async fn submit(
        &mut self,
        frame: Vec<u8>,
        from: P,
        source: Source,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        let checked = match admissible(frame, &self.network) {
            Ok(checked) => checked,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let id = checked.id();
        let taken = match self.take(checked, from, source, preconfirm)? {
            Ok(taken) => taken,
            Err(refusal) => return Ok(Err(refusal)),
        };
        while self.unpredicted(&id) {
            match self.predict_next().await {
                Some((predicted, Err(error))) if predicted == id => return Err(error),
                Some((predicted, Ok(Err(refusal)))) if predicted == id => return Ok(Err(refusal)),
                _ => {}
            }
        }
        let prediction = (self.pool.get(&id)).and_then(|held| held.prediction.clone());
        Ok(Ok(match prediction {
            Some(prediction) => taken.predicted(prediction),
            None => taken,
        }))
    }

    /// Holds a frame of `from`, unless the pool has no room for it. One to be preconfirmed waits for
    /// [`Mempool::predict_next`] to reach it. An operation is held once, so a member that hands over
    /// the bytes of another proof of it hears that they are not here.
    pub fn take(
        &mut self,
        checked: Checked,
        from: P,
        source: Source,
        preconfirm: Preconfirm,
    ) -> Result<std::result::Result<Taken, Refusal>> {
        if let Some(held) = self.pool.get(&checked.id()) {
            let is_from_a_member = matches!(source, Source::Peer(_));
            if is_from_a_member && held.frame() != checked.frame() {
                return Err(Error::Full);
            }
            return Ok(Ok(Taken::Held(held.prediction.clone())));
        }
        let unanchored = self.awaits_its_anchor(&checked, &source);
        if !unanchored && let Err(refusal) = may_land(&self.speculative, &checked)? {
            return Ok(Err(refusal));
        }
        if !self.pool.has_place(&from, &source, &checked) {
            return Err(Error::Full);
        }
        if unanchored {
            self.pool.admit_unanchored(checked, from, source);
            return Ok(Ok(Taken::Unanchored));
        }
        self.pool.admit(checked, from, source, preconfirm);
        Ok(Ok(Taken::New(None)))
    }

    fn awaits_its_anchor(&self, checked: &Checked, source: &Source) -> bool {
        let anchored = checked.submission().anchor.height;
        let applied = self.applied.height;
        let unapplied = anchored > applied;
        let within_the_window = anchored <= applied.saturating_add(ANCHOR_WINDOW);
        matches!(source, Source::Peer(_)) && unapplied && within_the_window
    }

    /// Goes on over the block just applied, and answers the frames it let go of, each with why.
    pub fn rebase(&mut self, applied: Snapshot<E>) -> Result<Vec<(SubmissionId, Refusal)>> {
        let tip = applied.source().tip()?;
        let mut gone = Vec::new();
        for held in self.pool.line() {
            if let Err(refusal) = applied.source().fresh(held.submission().anchor, &held.id)? {
                gone.push((held.id, refusal));
            }
        }
        let mut anchored = Vec::new();
        for held in self.pool.anchored_by(tip.height) {
            match may_land(&applied, held.checked())? {
                Ok(()) => anchored.push(held.id),
                Err(refusal) => gone.push((held.id, refusal)),
            }
        }
        let ids: Vec<SubmissionId> = gone.iter().map(|(id, _)| *id).collect();
        self.pool.remove(&ids);
        for id in &anchored {
            self.pool.line_up(id);
        }
        self.pool.predict_again();
        self.applied = tip;
        self.speculative = applied;
        self.flushed = Flushed::new();
        Ok(gone)
    }

    /// Whether the layer shows again what it did over the block before, of everybody but a party whose
    /// crowd waits for its turns.
    pub fn caught_up(&self) -> bool {
        self.pool.caught_up(self.order())
    }

    /// While one block's worth is all that waits and the last block began all it carried, nobody waits
    /// for anybody. Past that the parties take turns.
    pub fn order(&self) -> Order {
        let nobody_waits = self.pool.is_a_blocks_worth() && !self.speculative.left_unbegun();
        match nobody_waits {
            true => Order::Arrival,
            false => Order::Turns,
        }
    }

    /// Predicts the next frame that waits for it and says which that was. One that cannot be
    /// predicted leaves, unless whoever gave it heard a prediction before. One from outside whose first
    /// prediction refuses it leaves too, with why, and the layer is as if it had never come.
    pub async fn predict_next(&mut self) -> Option<(SubmissionId, Result<Predicted>)> {
        let held = self.pool.next_to_predict(self.order())?;
        let (id, submission) = (held.id, held.submission().clone());
        let (unpredicted, is_on_trial) = (held.unpredicted(), held.is_on_trial());
        let before = self.speculative.clone();
        let predicted = self.preconfirm(submission).await;
        let predicted = predicted.map(|receipt| match receipt.outcome {
            Outcome::Rejected(refusal) if is_on_trial => Err(refusal),
            _ => Ok(receipt),
        });
        match &predicted {
            Ok(Ok(receipt)) => self.pool.predict(&id, receipt.clone()),
            Ok(Err(_)) => {
                self.pool.remove(&[id]);
                self.speculative = before;
            }
            Err(_) if unpredicted => self.pool.remove(&[id]),
            Err(_) => self.pool.pass(&id),
        }
        Some((id, predicted))
    }

    /// The next block after `parent`. `others_hold` says which frames a quorum holds, as far as this
    /// node was told.
    pub fn build<'a>(
        &mut self,
        parent: Tip,
        unapplied: impl IntoIterator<Item = &'a Block>,
        time: u64,
        others_hold: impl Fn(&Held<P>) -> bool,
    ) -> Block {
        let weights = self.weights;
        let carried = |block: &Block| carried_by(block, weights);
        let applied = self.applied.height;
        let above = self.carrying.above(applied, parent, unapplied, carried);
        let before = Before {
            blocks: self.carrying.of(&above),
            running: applied + 1,
        };
        let filling = Filling::of(&Block::next(parent, time, Vec::new()));
        let height = parent.height + 1;
        let order = self.order();
        let frames = (self.pool).next_block(height, filling, &before, order, others_hold);
        Block::packed(parent, time, frames.into_iter().map(|held| held.shared()))
    }

    async fn preconfirm(&mut self, submission: Submission) -> Result<Receipt> {
        let flush = self.flushes.of(&self.speculative.source(), &submission);
        let time = self.now();
        let mut predicted = self
            .speculative
            .preconfirm(time, vec![(submission, flush)])
            .await?;
        let predicted = predicted.pop().ok_or(Error::Unpredicted)?;
        for (program, slots) in predicted.flushed {
            self.flushed.entry(program).or_default().extend(slots);
        }
        Ok(predicted.receipt)
    }

    fn now(&self) -> u64 {
        self.context.date_ms()
    }
}

/// Whether the block after the applied one may carry it.
fn may_land<E>(applied: &Snapshot<E>, checked: &Checked) -> Result<std::result::Result<(), Refusal>>
where
    E: Context + Spawner,
{
    let applied = applied.source();
    if let Err(refusal) = checked.begun(applied.next_version()?) {
        return Ok(Err(refusal));
    }
    Ok(applied.fresh(checked.submission().anchor, &checked.id())?)
}

#[derive(Default)]
struct Carrying {
    by: HashMap<Digest, HashMap<SubmissionId, usize>>,
}

impl Carrying {
    fn above<'a>(
        &mut self,
        applied: u64,
        parent: Tip,
        unapplied: impl IntoIterator<Item = &'a Block>,
        carried: impl Fn(&Block) -> HashMap<SubmissionId, usize>,
    ) -> Vec<(u64, Digest)> {
        let unapplied: Vec<&Block> = unapplied
            .into_iter()
            .filter(|block| block.height > applied)
            .collect();
        let mut named: HashMap<u64, Digest> = unapplied
            .iter()
            .map(|block| (block.height - 1, block.parent))
            .collect();
        named.insert(parent.height, Digest::from(parent.id));
        let above: Vec<(u64, Digest)> = unapplied
            .into_iter()
            .map(|block| {
                let digest = match named.get(&block.height) {
                    Some(digest) => *digest,
                    None => block.digest(),
                };
                self.by.entry(digest).or_insert_with(|| carried(block));
                (block.height, digest)
            })
            .collect();
        self.by
            .retain(|digest, _| above.iter().any(|(_, kept)| kept == digest));
        above
    }

    fn of(&self, above: &[(u64, Digest)]) -> Vec<(u64, &HashMap<SubmissionId, usize>)> {
        above
            .iter()
            .filter_map(|(height, digest)| Some((*height, self.by.get(digest)?)))
            .collect()
    }
}

/// What each frame of a block weighs.
fn carried_by(block: &Block, weights: Weights) -> HashMap<SubmissionId, usize> {
    block
        .frames
        .iter()
        .filter_map(|frame| {
            let id = Frame::decode(frame).ok()?.body.into_submission().id();
            Some((id, weights.of(frame.len())))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::collections::HashMap;

    use commonware_cryptography::Digestible as _;
    use host::Tip;

    use super::Carrying;
    use crate::block::Block;

    fn child(parent: Tip, salt: u8) -> Block {
        Block::next(parent, parent.height + 1, vec![vec![salt; 8]])
    }

    #[test]
    fn a_build_reads_each_unapplied_block_once_and_names_it_by_the_chain_it_builds_on() {
        let decoded = Cell::new(0);
        let frame = |salt: u8| HashMap::from([([salt; 32], 8)]);
        let carried = |block: &Block| {
            decoded.set(decoded.get() + 1);
            frame(block.frames[0][0])
        };
        let mut carrying = Carrying::default();
        let lower = child(
            Tip {
                height: 4,
                id: [9; 32],
            },
            1,
        );
        let upper = child(lower.tip(), 2);
        let above = carrying.above(4, lower.tip(), [&lower], carried);
        assert_eq!(above, [(5, lower.digest())]);
        assert_eq!(carrying.of(&above), [(5, &frame(1))]);
        let above = carrying.above(4, upper.tip(), [&upper, &lower], carried);
        assert_eq!(above, [(6, upper.digest()), (5, lower.digest())]);
        assert_eq!(decoded.get(), 2, "a block read before is not read again");
        assert_eq!(carrying.of(&above), [(6, &frame(2)), (5, &frame(1))]);
        let above = carrying.above(5, upper.tip(), [&upper, &lower], carried);
        assert_eq!(
            carrying.of(&above),
            [(6, &frame(2))],
            "an applied block no longer counts"
        );
        assert_eq!(carrying.by.len(), 1);
        carrying.above(5, upper.tip(), [&upper], carried);
        assert_eq!(decoded.get(), 2);
    }
}
