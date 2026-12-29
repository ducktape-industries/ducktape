//! Block summaries this node records as it applies blocks, served by the
//! block read routes from the recent window and, past it, from the node's
//! history store; no route reads the marshal archive.
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use abi::kernel::awaits::FrameId;
use abi::{Outcome, Receipt};
use arc_swap::ArcSwap;
use chain_frame::finalized::{Certificate, validators_of};
use commonware_cryptography::sha256;
use host::{ANCHOR_WINDOW, Submission, SubmissionId};
use node::{BLOCK_BYTES, Block, Carried, Frame, Node};

use crate::history::{Outlasting, Row, Summary};
use crate::wire::{
    BlockAsk, BlockRef, Blocks, Facts, FactsAsk, FactsPage, Finalized, Located, MOST_LISTED, Page,
    Tx, TxAsk, TxEnd, TxEndAsk, TxFind, TxFound, TxPage, TxPlace, TxRange, TxRef, TxSummary,
};
use crate::{Context, Daemon, Error, Result};

struct Kept {
    block: Finalized,
    frames: Vec<u32>,
}

impl From<Summary> for Kept {
    fn from(summary: Summary) -> Kept {
        let (block, frames) = summary.into_block();
        Kept { block, frames }
    }
}

type Ran = Vec<(u32, SubmissionId, Submission)>;

/// What a block's submissions did as this node ran them, `waits` by their positions.
pub(crate) struct Did {
    pub(crate) receipts: Vec<Receipt>,
    pub(crate) waits: Vec<(usize, FrameId)>,
    pub(crate) ended: BTreeMap<FrameId, Outcome>,
}

pub(crate) struct Recorded {
    pub(crate) proposing: Duration,
    pub(crate) keeping: Duration,
    pub(crate) in_history: InHistory,
}

pub(crate) struct InHistory(crate::wire::Head);

impl InHistory {
    pub(crate) fn head(&self) -> crate::wire::Head {
        self.0
    }
}

pub(crate) struct Recent {
    window: ArcSwap<VecDeque<Arc<Kept>>>,
}

impl Recent {
    pub(crate) fn new() -> Recent {
        Recent {
            window: ArcSwap::from_pointee(VecDeque::new()),
        }
    }

    fn keep(&self, kept: Arc<Kept>) {
        let mut window = VecDeque::clone(&self.window.load());
        let follows = window
            .back()
            .is_some_and(|last| last.block.height + 1 == kept.block.height);
        if !follows {
            window.clear();
        }
        window.push_back(kept);
        let spilled = window.len().saturating_sub(ANCHOR_WINDOW as usize);
        window.drain(..spilled);
        self.window.store(Arc::new(window));
    }

    fn at(&self, height: u64) -> Option<Arc<Kept>> {
        let window = self.window.load();
        let oldest = window.front()?.block.height;
        let offset = usize::try_from(height.checked_sub(oldest)?).ok()?;
        window.get(offset).cloned()
    }

    fn by_id(&self, id: [u8; 32]) -> Option<Arc<Kept>> {
        let window = self.window.load();
        window.iter().find(|kept| kept.block.id == id).cloned()
    }

    fn place(&self, hash: [u8; 32]) -> Option<(u64, u32)> {
        let window = self.window.load();
        let oldest = window.front()?.block.height;
        let (height, position, anchor) = window.iter().find_map(|kept| {
            let (position, tx) = kept
                .block
                .txs
                .iter()
                .enumerate()
                .find(|(_, tx)| tx.hash == hash)?;
            Some((kept.block.height, position as u32, tx.anchor.height))
        })?;
        let no_landing_precedes_the_window = anchor >= oldest;
        no_landing_precedes_the_window.then_some((height, position))
    }
}

#[derive(Default)]
struct Listing {
    blocks: Vec<Finalized>,
    bytes: usize,
}

impl Listing {
    fn takes(&mut self, block: Finalized) -> Result<bool> {
        self.bytes += borsh::object_length(&block)?;
        let full = !self.blocks.is_empty() && self.bytes > BLOCK_BYTES;
        if full {
            return Ok(false);
        }
        self.blocks.push(block);
        Ok(true)
    }
}

impl<E: Context> Daemon<E> {
    pub async fn blocks(&self, page: Blocks) -> Result<Page> {
        let Some((lowest, newest)) = self.history.span() else {
            return Ok(Page {
                blocks: Vec::new(),
                listed_from: None,
            });
        };
        let listed_from = Some(lowest);
        let Some(top) = listed_top(lowest, newest, page.before) else {
            return Ok(Page {
                blocks: Vec::new(),
                listed_from,
            });
        };
        let mut listing = Listing::default();
        for height in (lowest..=top).rev().take(listed_limit(page.limit)) {
            let Some(kept) = self.summary(height).await? else {
                break;
            };
            let block = self.listed(&kept, page.most).await?;
            if !listing.takes(block)? {
                break;
            }
        }
        Ok(Page {
            blocks: listing.blocks,
            listed_from,
        })
    }

    pub async fn block_facts(&self, ask: FactsAsk) -> Result<FactsPage> {
        let Some((lowest, newest)) = self.history.span() else {
            return Ok(FactsPage {
                blocks: Vec::new(),
                listed_from: None,
            });
        };
        let listed_from = Some(lowest);
        let Some(top) = listed_top(lowest, newest, ask.before) else {
            return Ok(FactsPage {
                blocks: Vec::new(),
                listed_from,
            });
        };
        let mut blocks = Vec::new();
        for height in (lowest..=top).rev().take(listed_limit(ask.limit)) {
            let Some(kept) = self.summary(height).await? else {
                break;
            };
            blocks.push(facts_of(&kept.block));
        }
        Ok(FactsPage {
            blocks,
            listed_from,
        })
    }

    pub async fn txs(&self, range: TxRange) -> Result<TxPage> {
        let Some((lowest, newest)) = self.history.span() else {
            return Ok(TxPage {
                txs: Vec::new(),
                next: None,
            });
        };
        let mut ranged = Ranged::new(&range, lowest, newest);
        while let Some(height) = ranged.wants() {
            let Some(kept) = self.summary(height).await? else {
                ranged.gone();
                break;
            };
            ranged.take(&kept.block);
        }
        Ok(ranged.page())
    }

    pub async fn block(&self, ask: BlockAsk) -> Result<Option<Finalized>> {
        let kept = match ask.by {
            BlockRef::Height(height) => self.summary(height).await?,
            BlockRef::Id(id) => self.summary_by_id(id).await?,
        };
        let Some(kept) = kept else {
            return Ok(None);
        };
        Ok(Some(self.listed(&kept, ask.most).await?))
    }

    async fn listed(&self, kept: &Kept, most: u32) -> Result<Finalized> {
        let mut block = kept.block.clone();
        let within: Vec<u32> = block
            .txs
            .iter()
            .enumerate()
            .filter(|(_, tx)| tx.size <= most)
            .map(|(position, _)| position as u32)
            .collect();
        if within.is_empty() {
            return Ok(block);
        }
        let payloads = self.payloads(block.height, within.clone()).await?;
        for (position, payload) in within.into_iter().zip(payloads) {
            block.txs[position as usize].payload = Some(payload);
        }
        Ok(block)
    }

    pub async fn tx(&self, ask: TxAsk) -> Result<Option<Located>> {
        let place = match ask.tx {
            TxRef::At { height, position } => Some((height, position)),
            TxRef::Hash(hash) => self.placed(hash).await?,
        };
        let Some((height, position)) = place else {
            return Ok(None);
        };
        let Some(kept) = self.summary(height).await? else {
            return Ok(None);
        };
        self.recorded(&kept, position, ask.most).await
    }

    pub async fn tx_find(&self, ask: TxFind) -> Result<TxFound> {
        let history = self.history.clone();
        let found = crate::offload(move || history.find(ask.hash)).await??;
        let Some((height, position)) = found.place else {
            return Ok(TxFound {
                located: None,
                covers: found.covers,
            });
        };
        let located = match self.summary(height).await? {
            Some(kept) => self.recorded(&kept, position, ask.most).await?,
            None => None,
        };
        let covers = found.covers.filter(|_| located.is_some());
        Ok(TxFound { located, covers })
    }

    pub async fn tx_end(&self, ask: TxEndAsk) -> Result<Option<TxEnd>> {
        let history = self.history.clone();
        crate::offload(move || history.end(ask.hash)).await?
    }

    async fn placed(&self, hash: [u8; 32]) -> Result<Option<(u64, u32)>> {
        if let Some(place) = self.recent.place(hash) {
            return Ok(Some(place));
        }
        let history = self.history.clone();
        crate::offload(move || history.place(hash)).await?
    }

    async fn summary(&self, height: u64) -> Result<Option<Arc<Kept>>> {
        if let Some(kept) = self.recent.at(height) {
            return Ok(Some(kept));
        }
        let history = self.history.clone();
        let read = crate::offload(move || history.summary(height)).await??;
        Ok(read.map(|summary| Arc::new(Kept::from(summary))))
    }

    pub(crate) async fn head(&self, height: u64) -> Result<Option<crate::wire::Head>> {
        let kept = self.summary(height).await?;
        Ok(kept.map(|kept| crate::wire::Head {
            height: kept.block.height,
            id: kept.block.id,
            time: kept.block.time,
        }))
    }

    async fn summary_by_id(&self, id: [u8; 32]) -> Result<Option<Arc<Kept>>> {
        if let Some(kept) = self.recent.by_id(id) {
            return Ok(Some(kept));
        }
        let history = self.history.clone();
        let read = crate::offload(move || history.summary_by_id(id)).await??;
        Ok(read.map(|summary| Arc::new(Kept::from(summary))))
    }

    async fn payloads(&self, height: u64, positions: Vec<u32>) -> Result<Vec<Vec<u8>>> {
        let history = self.history.clone();
        crate::offload(move || {
            positions
                .into_iter()
                .map(|position| {
                    history.payload(height, position)?.ok_or_else(|| {
                        Error::Corrupt(format!(
                            "block {height} is summarized and keeps no payload for tx {position}"
                        ))
                    })
                })
                .collect()
        })
        .await?
    }

    async fn recorded(&self, kept: &Kept, position: u32, most: u32) -> Result<Option<Located>> {
        let Some(summary) = kept.block.txs.get(position as usize) else {
            return Ok(None);
        };
        let mut tx = summary.clone();
        let within = tx.size <= most;
        if within {
            let payload = self.payloads(kept.block.height, vec![position]).await?;
            tx.payload = payload.into_iter().next();
        }
        Ok(Some(Located {
            height: kept.block.height,
            position,
            time: kept.block.time,
            tx,
        }))
    }

    pub(crate) async fn record(
        &self,
        node: &Node<E>,
        block: &Block,
        id: sha256::Digest,
        ran: Ran,
        did: Option<Did>,
        finalization: Option<Certificate>,
    ) -> Result<Recorded> {
        let asked = self.context.current();
        let proposer = match &finalization {
            Some(certificate) => proposer_of(node, certificate)?,
            None => None,
        };
        let proposed = self.context.current();
        let (receipts, outlasting) = match did {
            Some(Did {
                receipts,
                waits,
                ended,
            }) => {
                let hash = |position: usize| ran.get(position).map(|(_, hash, _)| *hash);
                let waits = waits
                    .into_iter()
                    .filter_map(|(position, frame)| Some((frame, hash(position)?)))
                    .collect();
                (Some(receipts), Some(Outlasting { waits, ended }))
            }
            None => (None, None),
        };
        let (kept, payloads) = summarize(
            block,
            id,
            self.network.epoch_length,
            proposer,
            ran,
            receipts,
        )?;
        self.history.keep(row_of(&kept, payloads, outlasting))?;
        let stored = self.context.current();
        self.recent.keep(Arc::new(kept));
        Ok(Recorded {
            proposing: since(asked, proposed),
            keeping: since(proposed, stored),
            in_history: InHistory(head_of(block, id)),
        })
    }

    pub(crate) async fn record_unrecorded(
        &self,
        node: &Node<E>,
        block: &Block,
        id: sha256::Digest,
        finalization: Option<Certificate>,
    ) -> Result<InHistory> {
        if self.history.has(block.height)? {
            return Ok(InHistory(head_of(block, id)));
        }
        let ran = node
            .carried(block)
            .into_iter()
            .map(|(frame, submission)| (frame, submission.id(), submission))
            .collect();
        let recording = self.record(node, block, id, ran, None, finalization);
        Ok(recording.await?.in_history)
    }
}

fn head_of(block: &Block, id: sha256::Digest) -> crate::wire::Head {
    crate::wire::Head {
        height: block.height,
        id: id.0,
        time: block.time,
    }
}

fn listed_top(lowest: u64, newest: u64, before: Option<u64>) -> Option<u64> {
    let top = match before {
        None => Some(newest),
        Some(before) => before.checked_sub(1).map(|top| top.min(newest)),
    };
    top.filter(|top| *top >= lowest)
}

fn facts_of(block: &Finalized) -> Facts {
    Facts {
        height: block.height,
        id: block.id,
        parent: block.parent,
        time: block.time,
        epoch: block.epoch,
        proposer: block.proposer.clone(),
        txs: block.txs.len() as u32,
    }
}

fn summary_of(block: &Finalized, position: u32, tx: &Tx) -> TxSummary {
    let applied = tx
        .receipt
        .as_ref()
        .map(|receipt| matches!(receipt.outcome, abi::Outcome::Applied { .. }));
    TxSummary {
        height: block.height,
        position,
        time: block.time,
        hash: tx.hash,
        signer: tx.signer.clone(),
        anchor: tx.anchor,
        target: tx.target.clone(),
        size: tx.size,
        applied,
    }
}

pub(crate) fn listed_limit(limit: u32) -> usize {
    limit.min(MOST_LISTED) as usize
}

fn below(place: TxPlace, newest: u64) -> Option<(u64, Option<u32>)> {
    let past_the_tip = place.height > newest;
    if past_the_tip {
        return Some((newest, None));
    }
    let before_the_block = place.position == 0;
    if before_the_block {
        return place.height.checked_sub(1).map(|height| (height, None));
    }
    Some((place.height, Some(place.position)))
}

struct Ranged<'a> {
    target: Option<&'a str>,
    oldest: u64,
    newest: u64,
    limit: usize,
    read: usize,
    txs: Vec<TxSummary>,
    next: Option<TxPlace>,
}

impl<'a> Ranged<'a> {
    fn new(range: &'a TxRange, lowest: u64, newest: u64) -> Ranged<'a> {
        let past_the_tip = TxPlace {
            height: newest.saturating_add(1),
            position: 0,
        };
        Ranged {
            target: range.target.as_deref(),
            oldest: range.oldest.max(lowest),
            newest,
            limit: listed_limit(range.limit),
            read: 0,
            txs: Vec::new(),
            next: Some(range.before.unwrap_or(past_the_tip)),
        }
    }

    fn at(&self) -> Option<(u64, Option<u32>)> {
        let next = self.next?;
        below(next, self.newest).filter(|(height, _)| *height >= self.oldest)
    }

    fn wants(&self) -> Option<u64> {
        let rows_taken = self.txs.len() >= self.limit;
        let blocks_read = self.read >= self.limit;
        let page_spent = rows_taken || blocks_read;
        if page_spent {
            return None;
        }
        self.at().map(|(height, _)| height)
    }

    fn take(&mut self, block: &Finalized) {
        self.read += 1;
        let Some((_, end)) = self.at() else {
            return;
        };
        let end = end.map_or(block.txs.len(), |end| block.txs.len().min(end as usize));
        let target = self.target;
        for position in (0..end).rev() {
            let rows_taken = self.txs.len() >= self.limit;
            if rows_taken {
                self.next = Some(TxPlace {
                    height: block.height,
                    position: position as u32 + 1,
                });
                return;
            }
            let tx = &block.txs[position];
            let sent_to_target = target.is_none_or(|target| tx.target == target);
            if sent_to_target {
                self.txs.push(summary_of(block, position as u32, tx));
            }
        }
        self.next = Some(TxPlace {
            height: block.height,
            position: 0,
        });
    }

    fn gone(&mut self) {
        self.next = None;
    }

    fn page(self) -> TxPage {
        let next = self.at().and(self.next);
        TxPage {
            txs: self.txs,
            next,
        }
    }
}

fn proposer_of<E: Context>(node: &Node<E>, certificate: &Certificate) -> Result<Option<Vec<u8>>> {
    let epoch = certificate.proposal.round.epoch().get();
    let validators = node.epoch_validators(epoch)?;
    let Some(validators) = validators.as_deref().and_then(validators_of) else {
        return Ok(None);
    };
    let previous = match epoch.checked_sub(1) {
        Some(before) => {
            let previous = node.epoch_validators(before)?;
            let Some(previous) = previous.as_deref().and_then(validators_of) else {
                return Ok(None);
            };
            Some(previous)
        }
        None => None,
    };
    let proposer = consensus::proposer(certificate, &validators, previous.as_ref());
    Ok(proposer.map(|key| key.as_ref().to_vec()))
}

fn since(from: SystemTime, to: SystemTime) -> Duration {
    to.duration_since(from).unwrap_or_default()
}

pub(crate) fn ran(block: &Block, carried: &[Carried]) -> Result<Ran> {
    carried
        .iter()
        .map(|carried| {
            let bytes = block.frames.get(carried.frame as usize).ok_or_else(|| {
                Error::Corrupt(format!(
                    "block {} ran a frame {} it does not carry",
                    block.height, carried.frame
                ))
            })?;
            let submission = Frame::decode(bytes)
                .map_err(|refusal| {
                    Error::Corrupt(format!("block {}: {}", block.height, refusal.sentence))
                })?
                .body
                .submission();
            Ok((carried.frame, carried.id, submission))
        })
        .collect()
}

fn row_of(kept: &Kept, payloads: Vec<Vec<u8>>, outlasting: Option<Outlasting>) -> Row {
    Row {
        summary: Summary::of(&kept.block, &kept.frames),
        payloads,
        outlasting,
    }
}

fn summarize(
    block: &Block,
    id: sha256::Digest,
    epoch_length: u64,
    proposer: Option<Vec<u8>>,
    ran: Ran,
    receipts: Option<Vec<Receipt>>,
) -> Result<(Kept, Vec<Vec<u8>>)> {
    let receipts: Vec<Option<Receipt>> = match receipts {
        None => vec![None; ran.len()],
        Some(receipts) if receipts.len() == ran.len() => receipts.into_iter().map(Some).collect(),
        Some(receipts) => {
            return Err(Error::Corrupt(format!(
                "block {} ran {} frames and made {} receipts",
                block.height,
                ran.len(),
                receipts.len()
            )));
        }
    };
    let mut frames = Vec::with_capacity(ran.len());
    let mut txs = Vec::with_capacity(ran.len());
    let mut payloads = Vec::with_capacity(ran.len());
    for ((frame, id, submission), receipt) in ran.into_iter().zip(receipts) {
        let (tx, payload) = tx_of(id, submission, receipt);
        frames.push(frame);
        txs.push(tx);
        payloads.push(payload);
    }
    let kept = Kept {
        block: Finalized {
            height: block.height,
            id: id.0,
            parent: block.parent.0,
            time: block.time,
            epoch: block.height / epoch_length,
            proposer,
            txs,
        },
        frames,
    };
    Ok((kept, payloads))
}

fn tx_of(id: SubmissionId, submission: Submission, receipt: Option<Receipt>) -> (Tx, Vec<u8>) {
    let tx = Tx {
        hash: id,
        signer: submission.signer,
        anchor: submission.anchor,
        target: submission.target,
        size: submission.payload.len() as u32,
        payload: None,
        receipt,
    };
    (tx, submission.payload)
}

#[cfg(test)]
mod tests;
