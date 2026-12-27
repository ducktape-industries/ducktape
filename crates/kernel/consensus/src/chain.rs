use std::convert::Infallible;
use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{self, Poll};

use chain_frame::block::{Block, Digest, Load, Settled};
use clock::Dates;
use commonware_actor::Feedback;
use commonware_codec::EncodeSize as _;
use commonware_consensus::marshal::Update;
use commonware_consensus::marshal::ancestry::Ancestry;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::Context;
use commonware_consensus::{Application, Reporter};
use commonware_cryptography::Digested;
use commonware_cryptography::ed25519::PublicKey;
use commonware_parallel::Sequential;
use commonware_runtime::{Clock, Metrics, Spawner};
use commonware_utils::acknowledgement::{Acknowledgement, Exact, ExactWaiter};
use futures::StreamExt as _;
use rand_core::Rng;

use crate::line::Line;
use crate::pace::{Dated, Pace};
use crate::votes::Votes;

pub trait Chain: Clone + Send + Sync + 'static {
    fn supports(&self, height: u64) -> impl Future<Output = bool> + Send;
    /// A block after `parent` that holds no more than `load` lets it.
    fn propose(
        &mut self,
        parent: Arc<Block>,
        ancestors: impl Ancestry<Block>,
        time: u64,
        load: Load,
    ) -> impl Future<Output = Option<Block>> + Send;
    fn deliver(&mut self, block: Arc<Block>, ack: Exact);
    fn finalized(&mut self, _height: u64) {}
    fn applied_id(&self, _height: u64) -> Option<[u8; 32]> {
        None
    }
    fn settled_tip(&self) -> Option<Settled> {
        None
    }
    fn settled_at(&self, _height: u64) -> impl Future<Output = Option<[u8; 32]>> + Send {
        std::future::ready(None)
    }
}

pub async fn unapplied(
    parent: Arc<Block>,
    mut ancestors: impl Ancestry<Block>,
    applied: u64,
) -> Vec<Arc<Block>> {
    let mut unapplied = Vec::new();
    let mut block = parent;
    while block.height > applied {
        unapplied.push(block);
        let Some(older) = ancestors.next().await else {
            break;
        };
        block = older.inner_shared();
    }
    unapplied
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opening {
    pub first: u64,
    pub settled: Option<Settled>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unopened {
    Stray,
    Doubled,
    Misplaced,
    Missing,
    Unsettled,
    Wrong,
}

impl Unopened {
    pub fn reason(self) -> &'static str {
        match self {
            Unopened::Stray => "stray",
            Unopened::Doubled => "doubled",
            Unopened::Misplaced => "misplaced",
            Unopened::Missing => "missing",
            Unopened::Unsettled => "unsettled",
            Unopened::Wrong => "wrong_root",
        }
    }
}

impl Opening {
    pub fn sealing(&self, height: u64) -> Option<Settled> {
        let opens = height == self.first;
        opens.then_some(self.settled).flatten()
    }

    pub fn stamps(&self, height: u64, applied: Settled) -> Option<Settled> {
        let held = self.settled.is_some();
        let past_the_opening = height > self.first;
        let within = applied.height >= self.floor() && applied.height < height;
        (held && past_the_opening && within).then_some(applied)
    }

    pub fn admits(&self, block: &Block) -> Result<Option<Settled>, Unopened> {
        let records: Vec<(usize, Settled)> = block.records().collect();
        let opens = block.height == self.first;
        if !opens {
            return self.stamped(block, &records);
        }
        match records.as_slice() {
            [] => Err(Unopened::Missing),
            [(index, carried)] => self.carries(block, *index, carried).map(|()| None),
            _ => Err(Unopened::Doubled),
        }
    }

    fn floor(&self) -> u64 {
        self.first.saturating_sub(1)
    }

    fn stamped(
        &self,
        block: &Block,
        records: &[(usize, Settled)],
    ) -> Result<Option<Settled>, Unopened> {
        let (index, carried) = match records {
            [] => return Ok(None),
            [(index, carried)] => (*index, *carried),
            _ => return Err(Unopened::Doubled),
        };
        let last = index + 1 == block.frames.len();
        if !last {
            return Err(Unopened::Misplaced);
        }
        let within = carried.height >= self.floor() && carried.height < block.height;
        match within {
            true => Ok(Some(carried)),
            false => Err(Unopened::Stray),
        }
    }

    fn carries(&self, block: &Block, index: usize, carried: &Settled) -> Result<(), Unopened> {
        let last = index + 1 == block.frames.len();
        if !last {
            return Err(Unopened::Misplaced);
        }
        let Some(settled) = self.settled else {
            return Err(Unopened::Unsettled);
        };
        let agrees = settled == *carried;
        match agrees {
            true => Ok(()),
            false => Err(Unopened::Wrong),
        }
    }
}

#[derive(Clone)]
pub struct Delivery<C>(pub C);

/// What the marshal waits for before it hands on the next block. A chain that drops a block's
/// acknowledgement lets go of that block and no more: the marshal ends only once it is stopped, after
/// the engine, so it still stores each block the engine votes for.
#[derive(Clone, Debug)]
pub struct Taken(Exact);

pub struct Taking(ExactWaiter);

impl Acknowledgement for Taken {
    type Waiter = Taking;
    type Error = Infallible;

    fn handle() -> (Taken, Taking) {
        let (taken, taking) = Exact::handle();
        (Taken(taken), Taking(taking))
    }

    fn acknowledge(self) {
        self.0.acknowledge();
    }
}

impl Future for Taking {
    type Output = Result<(), Infallible>;

    fn poll(mut self: Pin<&mut Self>, context: &mut task::Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.0).poll(context) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(_)) | Poll::Pending => Poll::Pending,
        }
    }
}

pub struct App<E, C> {
    chain: C,
    pace: Pace,
    line: Line,
    opening: Opening,
    votes: Votes,
    _runtime: PhantomData<fn() -> E>,
}

impl<E, C: Clone> Clone for App<E, C> {
    fn clone(&self) -> Self {
        App {
            chain: self.chain.clone(),
            pace: self.pace.clone(),
            line: self.line.clone(),
            opening: self.opening,
            votes: self.votes.clone(),
            _runtime: PhantomData,
        }
    }
}

impl<E, C: Chain> App<E, C> {
    pub fn new(chain: C, pace: Pace, line: Line, opening: Opening, votes: Votes) -> App<E, C> {
        App {
            chain,
            pace,
            line,
            opening,
            votes,
            _runtime: PhantomData,
        }
    }

    async fn opened(&self, block: &Block) -> bool {
        let (unopened, held) = match self.opening.admits(block) {
            Ok(None) => return true,
            Ok(Some(stamped)) => {
                let applied = self.chain.settled_at(stamped.height).await;
                if applied == Some(stamped.root) {
                    return true;
                }
                (Unopened::Wrong, applied)
            }
            Err(unopened) => (unopened, self.opening.settled.map(|settled| settled.root)),
        };
        let held = held.map(|root| abi::hex(&root));
        let carried = block
            .records()
            .last()
            .map(|(_, settled)| abi::hex(&settled.root));
        tracing::warn!(
            target: "ducktape::consensus",
            event = "epoch_root_refused",
            height = block.height,
            reason = unopened.reason(),
            held = ?held,
            carried = ?carried,
            "the node refused a proposal whose epoch root it does not hold"
        );
        false
    }

    async fn takes(&self, clock: &impl Clock, block: &Block, parent: &Block, arrived: u64) -> bool {
        match self.pace.takes(block, parent, arrived) {
            Dated::Taken { after } => {
                if !after.is_zero() {
                    clock.sleep(after).await;
                }
                true
            }
            Dated::Ahead(ahead) => {
                tracing::warn!(
                    target: "ducktape::consensus",
                    event = "block_time_refused",
                    height = block.height,
                    reason = "ahead_of_the_clock",
                    ahead_ms = ahead.as_millis() as u64,
                    "the node refused a proposal dated past what its own clock reaches in a view"
                );
                false
            }
        }
    }
}

impl<E, C> Application<E> for App<E, C>
where
    E: Rng + Spawner + Metrics + Clock + Dates,
    C: Chain,
{
    type SigningScheme = Scheme;
    type Context = Context<Digest, PublicKey>;
    type Block = Block;
    type Input = ();

    async fn propose(
        &mut self,
        (context, proposing): (E, Self::Context),
        mut ancestry: impl Ancestry<Block>,
        _: (),
    ) -> Option<Digested<Block>> {
        let parent = ancestry.next().await?.inner_shared();
        let supported = self.chain.supports(parent.height.checked_add(1)?).await;
        if !supported {
            return None;
        }
        let rest = self.pace.rest(&parent, context.date_ms());
        if !rest.is_zero() {
            context.sleep(rest).await;
        }
        let time = self.pace.writes(&parent, context.date_ms());
        let load = self.line.load();
        let mut block = self.chain.propose(parent, ancestry, time, load).await?;
        let opens = self.opening.sealing(block.height);
        let stamps = || self.opening.stamps(block.height, self.chain.settled_tip()?);
        let sealing = opens.or_else(stamps);
        if let Some(settled) = sealing {
            block.settle(settled);
        }
        self.votes.judged(block.height);
        let bytes = block.encode_size();
        let block = Digested::compute(block, &Sequential).await;
        self.line.made(proposing.round, bytes, context.current());
        Some(block)
    }

    async fn verify(
        &mut self,
        (context, _): (E, Self::Context),
        mut ancestry: impl Ancestry<Block>,
    ) -> bool {
        let Some(block) = ancestry.next().await else {
            return false;
        };
        let Some(parent) = ancestry.next().await else {
            return false;
        };
        let arrived = context.date_ms();
        let (block, parent) = (block.inner(), parent.inner());
        if !self.chain.supports(block.height).await {
            return false;
        }
        let follows = block.follows(parent);
        let opened = self.opened(block).await;
        let taken = follows && opened && self.takes(&context, block, parent, arrived).await;
        if taken {
            self.votes.judged(block.height);
        }
        taken
    }
}

impl<C: Chain> Reporter for Delivery<C> {
    type Activity = Update<Block, Taken>;

    fn report(&mut self, update: Update<Block, Taken>) -> Feedback {
        let Delivery(chain) = self;
        match update {
            Update::Block(block, Taken(ack)) => chain.deliver(block.inner_shared(), ack),
            Update::Tip(_, height, _) => chain.finalized(height.get()),
        }
        Feedback::Ok
    }
}

#[cfg(test)]
mod tests;
