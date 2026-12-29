mod stores;
mod stretches;

use std::io;
use std::num::{NonZeroU64, NonZeroUsize};
use std::time::Duration;

use abi::chain::Tip;
use chain_frame::block::{Block, Digest};
use chain_frame::finalized::{Anchor, Certificate};
use clock::Context;
use commonware_consensus::marshal::core::{Actor, Mailbox};
use commonware_consensus::marshal::resolver::p2p as backfill;
use commonware_consensus::marshal::standard::Standard;
use commonware_consensus::marshal::{Config, Start};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::types::{FixedEpocher, Height, ViewDelta};
use commonware_cryptography::ed25519::PublicKey;
use commonware_cryptography::{Digested, Digestible as _};
use commonware_p2p::{Blocker, Provider, Receiver, Sender};
use commonware_parallel::Sequential;
use commonware_runtime::Handle;
use commonware_storage::archive;
use commonware_utils::NonZeroDuration;
use commonware_utils::vec::NonEmptyVec;

use crate::Network;
use crate::arrived::Arrived;
use crate::chain::{Chain, Delivery};
use crate::lanes::MarshalLanes;
use crate::lent::{Loan, lend};
use crate::proposals;
use crate::roster::Roster;
pub(crate) use stores::Mark;
use stores::{BUFFER, ITEMS_PER_SECTION, Opened, page_cache};
pub use stores::{Finalized, Stores, holds_finalized};
use stretches::Begun;
pub use stretches::Held;

const MAILBOX: NonZeroUsize = NonZeroUsize::new(1024).expect("nonzero");
const VIEW_RETENTION: u64 = 10;
const REPAIR_BATCH: NonZeroUsize = NonZeroUsize::new(64).expect("nonzero");
const PENDING_ACKS: NonZeroUsize = NonZeroUsize::new(1).expect("nonzero");
const FETCH_PACING: Duration = Duration::from_secs(1);

pub(crate) type MarshalMailbox = Mailbox<Scheme, Standard<Block>>;

#[derive(Clone)]
pub struct MarshalReader {
    mailbox: MarshalMailbox,
    begun: Begun,
}

pub struct Marshal {
    mailbox: MarshalMailbox,
    anchor: Anchor,
    actor: Handle<()>,
    broadcast: Handle<()>,
    backfill: Handle<()>,
    fed: Option<Fed>,
    closing: Option<[Loan; 2]>,
    mark: Option<Mark>,
    held: Held,
    begun: Begun,
    held_at_start: u64,
}

type Fed = (proposals::Mailbox, backfill::Mailbox<Digest, PublicKey>);

impl Drop for Marshal {
    fn drop(&mut self) {
        self.backfill.abort();
        self.actor.abort();
        self.broadcast.abort();
    }
}

pub struct Transport<S, R, P, B> {
    pub me: PublicKey,
    pub provider: P,
    pub blocker: B,
    pub lanes: MarshalLanes<S, R>,
    pub arrived: Arrived,
}

impl Marshal {
    pub async fn start<E, C, S, R, P, B>(
        context: E,
        stores: Stores,
        network: &Network,
        roster: Roster,
        anchor: Anchor,
        transport: Transport<S, R, P, B>,
        chain: C,
    ) -> Result<Marshal, MarshalError>
    where
        E: Context,
        C: Chain,
        S: Sender<PublicKey = PublicKey>,
        R: Receiver<PublicKey = PublicKey>,
        P: Provider<PublicKey = PublicKey> + Clone,
        B: Blocker<PublicKey = PublicKey>,
    {
        let page_cache = page_cache();
        let Opened {
            certificates,
            blocks,
            mark,
        } = stores
            .opened(&context, network, &anchor, &page_cache)
            .await?;
        let held = blocks.held().clone();
        let held_at_start = held.last().unwrap_or(0);
        let (certificates, certificates_closing) =
            lend(certificates, mark.clone(), |archive| async move {
                closed("certificates", archive.close().await)
            });
        let (blocks, blocks_closing) = lend(blocks, mark.clone(), |archive| async move {
            closed("blocks", archive.close().await)
        });

        let (broadcast, buffer) = proposals::start(
            context.child("broadcast"),
            proposals::Config {
                me: transport.me.clone(),
                provider: transport.provider.clone(),
                blocker: transport.blocker.clone(),
                roster: roster.clone(),
                arrived: transport.arrived,
            },
            proposals::Lanes {
                whole: transport.lanes.broadcast,
                lists: transport.lanes.lists,
            },
        );

        let config = backfill::Config {
            public_key: transport.me,
            peer_provider: transport.provider,
            blocker: transport.blocker,
            mailbox_size: MAILBOX,
            fetch_timeout: NonZeroDuration::new(FETCH_PACING).expect("nonzero"),
            fetch_retry_delay: FETCH_PACING,
            priority_requests: false,
            priority_responses: false,
        };
        let lanes = transport.lanes.backfill;
        let (resolved, resolving) = futures::channel::oneshot::channel();
        let backfill = context.child("backfill").spawn(move |context| async move {
            let resolver = backfill::init(context, config, lanes);
            if resolved.send(resolver).is_err() {
                return;
            }
            futures::future::pending::<()>().await
        });
        let resolver = resolving.await.map_err(|_| MarshalError::Backfill)?;

        let (actor, mailbox, _) = Actor::init(
            context.child("marshal"),
            certificates,
            blocks,
            Config {
                provider: roster,
                epocher: FixedEpocher::new(
                    NonZeroU64::new(network.epoch_length).expect("an epoch spans blocks"),
                ),
                start: start(&anchor),
                partition_prefix: stores.prefix(),
                mailbox_size: MAILBOX,
                view_retention: ViewDelta::new(VIEW_RETENTION),
                prunable_items_per_section: ITEMS_PER_SECTION,
                page_cache,
                replay_buffer: BUFFER,
                key_write_buffer: BUFFER,
                value_write_buffer: BUFFER,
                block_codec_config: (),
                max_repair: REPAIR_BATCH,
                max_pending_acks: PENDING_ACKS,
                strategy: Sequential,
            },
        )
        .await;
        let fed = Some((buffer.clone(), resolver.1.clone()));
        let actor = actor.start(Delivery(chain), buffer, resolver);
        Ok(Marshal {
            mailbox,
            anchor,
            actor,
            broadcast,
            backfill,
            fed,
            closing: Some([certificates_closing, blocks_closing]),
            mark,
            held,
            begun: stores.begun().clone(),
            held_at_start,
        })
    }

    pub fn reader(&self) -> MarshalReader {
        MarshalReader {
            mailbox: self.mailbox.clone(),
            begun: self.begun.clone(),
        }
    }

    /// Which blocks this node holds, for whoever tells of them and may not reach the marshal.
    pub fn held(&self) -> Held {
        self.held.clone()
    }

    pub(crate) fn mailbox(&self) -> &MarshalMailbox {
        &self.mailbox
    }

    pub(crate) fn proposals(&self) -> proposals::Mailbox {
        let (proposals, _) = self.fed.as_ref().expect("a running marshal is fed");
        proposals.clone()
    }

    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    pub(crate) fn held_at_start(&self) -> u64 {
        self.held_at_start
    }

    pub async fn stop(mut self) {
        let closing = self
            .closing
            .take()
            .expect("a running marshal holds its archives' loans");
        let shut = futures::future::join_all(closing.iter().map(Loan::shut)).await;
        self.broadcast.abort();
        let _ = (&mut self.broadcast).await;
        self.backfill.abort();
        let _ = (&mut self.backfill).await;
        self.actor.abort();
        let _ = (&mut self.actor).await;
        drop(self.fed.take());
        futures::future::join_all(closing.into_iter().map(Loan::end)).await;
        drop(shut);
        if let Some(mark) = &self.mark {
            mark.ended();
        }
    }

    pub async fn processed(&self) -> Option<u64> {
        let processed = self.mailbox.get_processed().await?;
        Some(processed.height().get())
    }

    pub fn hint(&self, height: u64, peers: NonEmptyVec<PublicKey>) {
        self.mailbox.hint_finalized(Height::new(height), peers);
    }
}

impl MarshalReader {
    pub async fn block(&self, height: u64) -> Option<Block> {
        let block = self.mailbox.get_block(Height::new(height)).await?;
        Some(block.inner().clone())
    }

    pub async fn certificate(&self, height: u64) -> Option<Certificate> {
        self.mailbox.get_finalization(Height::new(height)).await
    }

    /// Whether the blocks to come go into stretches, which can be let go of.
    pub fn in_stretches(&self) -> bool {
        self.begun.has()
    }

    /// Has the blocks to come go into stretches, where a core from before them finds none.
    pub fn begin_stretches(&self) {
        self.begun.begin();
    }

    /// Lets go of the blocks below `height` and their certificates a whole stretch at a time, the
    /// oldest first and one a call. The marshal goes no further than what it handed on.
    pub fn let_go_below(&self, height: u64) {
        self.mailbox.prune(Height::new(height));
    }

    pub async fn anchor(&self, tip: Tip) -> Option<Anchor> {
        match tip.height {
            0 => self.block(0).await.map(Anchor::Genesis),
            height => self.certificate(height).await.map(Anchor::Finalized),
        }
    }
}

fn start(anchor: &Anchor) -> Start<Scheme, Digest, Digested<Block>> {
    match anchor {
        Anchor::Genesis(block) => {
            Start::Genesis(Digested::precomputed(block.clone(), block.digest()))
        }
        Anchor::Finalized(certificate) => Start::Floor(certificate.clone()),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MarshalError {
    #[error("the backfill task ended before it handed back its resolver")]
    Backfill,
    #[error("a store of finalized blocks does not open: {0}")]
    Store(#[from] archive::Error),
    #[error("the stores of finalized blocks could not be read or thrown away: {0}")]
    Unread(#[from] io::Error),
}

fn closed(archive: &str, result: Result<(), archive::Error>) {
    if let Err(error) = result {
        tracing::warn!(
            target: "ducktape::consensus",
            event = "marshal_archive_unclosed",
            archive,
            %error,
            "the marshal could not close an archive, so its next open recovers the archive's table"
        );
    }
}

#[cfg(test)]
mod tests;
