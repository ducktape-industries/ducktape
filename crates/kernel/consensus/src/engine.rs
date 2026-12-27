use std::num::{NonZeroU16, NonZeroU64, NonZeroUsize};

use abi::chain::Tip;
use chain_frame::block::Digest;
use chain_frame::finalized::{Anchor, Certificate};
use clock::Context;
use commonware_consensus::marshal::standard::Inline;
use commonware_consensus::simplex::Listening;
use commonware_consensus::simplex::config::{Config, Floor, ForwardPolicy, SkipBudget, SkipPolicy};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::types::{Epoch as EpochNumber, FixedEpocher, Height, ViewDelta};
use commonware_cryptography::certificate::Scheme as _;
use commonware_cryptography::ed25519::PublicKey;
use commonware_cryptography::sha256;
use commonware_p2p::{Blocker, Receiver, Sender};
use commonware_parallel::Sequential;
use commonware_runtime::Handle;
use commonware_runtime::buffer::paged::CacheRef;
use commonware_storage::metadata::{self, Metadata};
use commonware_utils::ordered::Set;
use disk::{Damage, log_damage};

use crate::Network;
use crate::chain::{App, Chain, Opening};
use crate::elector::{Continuing, Makers};
use crate::lanes::EngineLanes;
use crate::line::Line;
use crate::marshal::MarshalMailbox;
use crate::naming::Naming;
use crate::pace::Pace;
use crate::proposals;
use crate::votes::Votes;

const MAILBOX: NonZeroUsize = NonZeroUsize::new(1024).expect("nonzero");
const BUFFER: NonZeroUsize = NonZeroUsize::new(1 << 20).expect("nonzero");
pub(crate) const VIEW_RETENTION: u64 = 10;
const PAGE_SIZE: u16 = 1024;
const PAGE_CACHE_PAGES: usize = 64;

pub(crate) type EngineFloor = Floor<Scheme, Digest>;

pub(crate) struct Epoch {
    pub number: u64,
    pub scheme: Scheme,
    pub previous: Option<Set<PublicKey>>,
    pub floor: EngineFloor,
    /// The book the engine counts each finalize vote it hears into.
    pub votes: Votes,
    /// Told what each round of the epoch proposes.
    pub proposals: proposals::Mailbox,
    pub opening: Opening,
    pub pace: Pace,
    pub line: Line,
    pub listening: Listening<PublicKey>,
}

pub(crate) struct Engine {
    handle: Handle<()>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl Engine {
    pub(crate) async fn stop(mut self) {
        self.handle.abort();
        let _ = (&mut self.handle).await;
    }

    pub(crate) fn start<E, C, S, R, B>(
        context: E,
        partition: &str,
        network: &Network,
        epoch: Epoch,
        lanes: EngineLanes<S, R, B>,
        marshal: &MarshalMailbox,
        chain: C,
    ) -> Engine
    where
        E: Context,
        C: Chain,
        S: Sender<PublicKey = PublicKey>,
        R: Receiver<PublicKey = PublicKey>,
        B: Blocker<PublicKey = PublicKey>,
    {
        let network = network.clone();
        let partition = partition.to_owned();
        let marshal = marshal.clone();
        let handle = context.spawn(move |context| async move {
            let pace = epoch.pace.among(epoch.scheme.participants().len());
            let line = epoch.line.among(epoch.scheme.participants().len());
            let cadence = pace.cadence();
            let inline = Inline::new(
                context.child("inline"),
                App::<E, C>::new(
                    chain,
                    pace,
                    line.clone(),
                    epoch.opening,
                    epoch.votes.clone(),
                ),
                marshal.clone(),
                FixedEpocher::new(
                    NonZeroU64::new(network.epoch_length).expect("an epoch spans blocks"),
                ),
            )
            .alone(alone(&epoch.scheme));
            let page_cache = CacheRef::new(
                NonZeroU16::new(PAGE_SIZE).expect("nonzero"),
                NonZeroUsize::new(PAGE_CACHE_PAGES).expect("nonzero"),
            );
            let elector = Continuing::new(epoch.number, epoch.previous);
            let makers = Makers::among(epoch.scheme.participants().clone(), elector.clone());
            let hearing = line.hearing(context.child("line"), makers.clone(), inline.clone());
            let reporter = epoch
                .votes
                .recorder(hearing, epoch.scheme.participants().clone());
            let engine = commonware_consensus::simplex::Engine::new(
                context.child("simplex"),
                Config {
                    scheme: epoch.scheme,
                    elector,
                    blocker: lanes.blocker,
                    automaton: Naming::new(inline.clone(), makers, epoch.proposals),
                    relay: inline,
                    reporter,
                    strategy: Sequential,
                    partition: journal(&partition, epoch.number),
                    mailbox_size: MAILBOX,
                    epoch: EpochNumber::new(epoch.number),
                    floor: epoch.floor,
                    leader_timeout: cadence.leader_timeout(),
                    certification_timeout: cadence.certification_timeout(),
                    timeout_retry: cadence.timeout_retry(),
                    fetch_timeout: cadence.fetch_timeout(),
                    fetch_retry_delay: cadence.fetch_timeout().get(),
                    view_retention: ViewDelta::new(VIEW_RETENTION),
                    skip: SkipPolicy::Enabled {
                        timeout: cadence.skip_timeout(),
                        budget: SkipBudget::default(),
                    },
                    track_historical_votes: false,
                    replay_buffer: BUFFER,
                    write_buffer: BUFFER,
                    page_cache,
                    forward: ForwardPolicy::Disabled,
                },
            );
            let _ = engine
                .listening(epoch.listening)
                .start(lanes.vote, lanes.certificate, lanes.resolver)
                .await;
        });
        Engine { handle }
    }
}

/// Whether this node is the only validator of the epoch `scheme` signs in. A node that follows one
/// validator is not: that validator may serve it any block it voted for.
fn alone(scheme: &Scheme) -> bool {
    scheme.me().is_some() && scheme.participants().len() == 1
}

/// Who proposed the block a finalization certifies: the leader of the
/// certified round among `validators`, the set the engine of that epoch
/// was seated with.
pub fn proposer(
    certificate: &Certificate,
    validators: &Set<PublicKey>,
    previous: Option<&Set<PublicKey>>,
) -> Option<PublicKey> {
    if validators.is_empty() {
        return None;
    }
    let round = certificate.proposal.round;
    let elector = Continuing::new(round.epoch().get(), previous.cloned());
    Makers::among(validators.clone(), elector)
        .of(round)
        .cloned()
}

pub(crate) async fn floor<C: Chain>(
    marshal: &MarshalMailbox,
    anchor: &Anchor,
    network: &Network,
    tip: Tip,
    chain: &C,
) -> Option<EngineFloor> {
    let epoch = network.epoch_after(tip.height);
    let tip_anchors_the_epoch = tip.height == network.anchor(epoch);
    if tip_anchors_the_epoch {
        return Some(Floor::Genesis(sha256::Digest(tip.id)));
    }
    if let Some(certificate) = marshal.get_finalization(Height::new(tip.height)).await {
        return Some(Floor::Finalized(certificate));
    }
    if let Some(floor) = anchored_in(anchor, epoch) {
        return Some(floor);
    }
    let opening = network.anchor(epoch);
    if let Some(opened_on) = marshal.get_block(Height::new(opening)).await {
        return Some(Floor::Genesis(sha256::Digest(opened_on.inner().tip().id)));
    }
    let applied = chain.applied_id(opening)?;
    Some(Floor::Genesis(sha256::Digest(applied)))
}

fn anchored_in(anchor: &Anchor, epoch: u64) -> Option<EngineFloor> {
    let Anchor::Finalized(certificate) = anchor else {
        return None;
    };
    let in_the_epoch = certificate.proposal.round.epoch().get() == epoch;
    in_the_epoch.then(|| Floor::Finalized(certificate.clone()))
}

pub(crate) fn journal(partition: &str, epoch: u64) -> String {
    format!("{partition}-simplex-{epoch}")
}

const SWEPT: u8 = 0;

pub(crate) type Swept<E> = Metadata<E, u8, u64>;

pub(crate) async fn swept<E: Context>(context: E, partition: &str) -> Swept<E> {
    let partition = format!("{partition}-votes-swept");
    let config = || metadata::Config {
        partition: partition.clone(),
        codec_config: (),
    };
    let opened = Swept::init(context.child("kept"), config()).await;
    let damaged = matches!(&opened, Err(error) if log_damage(error) != Damage::None);
    if !damaged {
        return opened.expect("the vote journal sweep record opens");
    }
    let removed = context.remove(&partition, None).await;
    removed.expect("a damaged vote journal sweep record is removed");
    Swept::init(context.child("again"), config())
        .await
        .expect("a new vote journal sweep record opens")
}

pub(crate) fn kept_from<E: Context>(swept: &Swept<E>) -> u64 {
    swept.get(&SWEPT).copied().unwrap_or(0)
}

pub(crate) async fn sweep<E: Context>(
    context: &E,
    partition: &str,
    swept: Swept<E>,
    epoch: u64,
) -> Swept<E> {
    let from = kept_from(&swept);
    let kept = epoch.saturating_sub(1);
    let mut reached = from;
    while reached < kept {
        match context.remove(&journal(partition, reached), None).await {
            Ok(()) | Err(commonware_runtime::Error::PartitionMissing(_)) => reached += 1,
            Err(error) => {
                tracing::warn!(
                    target: "ducktape::consensus",
                    event = "journal_unremoved",
                    epoch = reached,
                    %error,
                    reason = "store_failed",
                    "a finished epoch's vote journal was not removed"
                );
                break;
            }
        }
    }
    if reached == from {
        return swept;
    }
    swept
        .put_sync(SWEPT, reached)
        .await
        .expect("the vote journal sweep record writes")
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
    use commonware_runtime::{
        Blob as _, Runner as _, Storage as _, Supervisor as _, WriteOptions, deterministic,
    };
    use commonware_utils::ordered::Set;

    use super::{SWEPT, alone, journal, sweep, swept};
    use crate::roster::Roster;

    #[test]
    fn a_node_is_alone_where_it_holds_the_epochs_one_seat() {
        let roster = Roster::new(b"ns".to_vec(), Some(PrivateKey::from_seed(1)), |_| None);
        for (seeds, is_alone) in [(vec![1], true), (vec![2], false), (vec![1, 2], false)] {
            let seat = |seed: &u64| PrivateKey::from_seed(*seed).public_key();
            let seats: Vec<PublicKey> = seeds.iter().map(seat).collect();
            roster.seat(0, Set::try_from(seats).unwrap());
            let (scheme, _) = roster.standing(0).unwrap();
            assert_eq!(alone(&scheme), is_alone, "seated: {seeds:?}");
        }
    }

    async fn held(context: &deterministic::Context, epoch: u64) -> bool {
        context.scan(&journal("p", epoch)).await.is_ok()
    }

    #[test]
    fn a_damaged_record_of_the_sweep_begins_again() {
        deterministic::Runner::default().start(|context| async move {
            let _ = context.open(&journal("p", 0), b"j").await.unwrap();
            let record = swept(context.child("first"), "p").await;
            let record = sweep(&context, "p", record, 6).await;
            drop(sweep(&context, "p", record, 7).await);
            for copy in [b"left".as_slice(), b"right"] {
                let (copy, _) = context.open("p-votes-swept", copy).await.unwrap();
                let lost = copy.write_at(0, vec![7; 64], WriteOptions::SYNC);
                lost.await.unwrap();
            }
            let record = swept(context.child("second"), "p").await;
            assert_eq!(record.get(&SWEPT), None);
        });
    }

    #[test]
    fn starting_an_epoch_removes_the_vote_journals_below_the_one_before_it_once() {
        deterministic::Runner::default().start(|context| async move {
            for epoch in [0, 1, 2, 4, 5, 6] {
                let _ = context.open(&journal("p", epoch), b"j").await.unwrap();
            }
            let record = swept(context.child("first"), "p").await;
            let record = sweep(&context, "p", record, 6).await;
            for epoch in [0, 1, 2, 4] {
                assert!(!held(&context, epoch).await, "{epoch}");
            }
            for epoch in [5, 6] {
                assert!(held(&context, epoch).await, "{epoch}");
            }
            drop(record);

            let _ = context.open(&journal("p", 3), b"j").await.unwrap();
            let record = swept(context.child("again"), "p").await;
            assert_eq!(record.get(&SWEPT).copied(), Some(5));
            let _record = sweep(&context, "p", record, 7).await;
            assert!(
                held(&context, 3).await,
                "a reopened sweep starts where the last one got"
            );
            assert!(!held(&context, 5).await);
            assert!(held(&context, 6).await);
        });
    }
}
