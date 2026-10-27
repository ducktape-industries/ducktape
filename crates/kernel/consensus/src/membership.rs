use abi::Root;
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::types::Height;
use commonware_cryptography::certificate::Scheme as _;
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::{Blocker, Receiver, Sender};
use commonware_runtime::Handle;
use commonware_utils::ordered::Set;
use futures::StreamExt as _;
use futures::channel::mpsc;
use host::Tip;
use node::Settled;

use crate::anchor::Anchor;
use crate::catchup::{self, Signal};
use crate::chain::{Chain, Opening, required_after};
use crate::engine::{Engine, Epoch, floor, sweep};
use crate::lanes::{EngineMux, Lanes};
use crate::marshal::{Marshal, MarshalMailbox, Reports};
use crate::roster::{Roster, validators_of};
use crate::votes::Votes;
use crate::{Context, Network};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("epoch {epoch} names a validator key no validator scheme decodes")]
    Validators { epoch: u64 },
    #[error(
        "epoch {epoch} has no floor: marshal holds no finalization at the tip, and neither marshal nor the node's applied history holds the block the epoch opens on"
    )]
    Floor { epoch: u64 },
    #[error("epoch {epoch} follows an epoch the roster never seated")]
    Previous { epoch: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Validator,
    Follower,
}

pub struct Membership<E, S: Sender, R: Receiver, B, C> {
    context: E,
    partition: String,
    network: Network,
    roster: Roster,
    lanes: Lanes<S, R, B>,
    marshal: MarshalMailbox,
    reports: Reports,
    anchor: Anchor,
    chain: C,
    votes: Votes,
    engine: Option<Engine>,
    swept: u64,
    seats: mpsc::UnboundedSender<Signal>,
    catch_up: Handle<()>,
}

impl<E, S: Sender, R: Receiver, B, C> Drop for Membership<E, S, R, B, C> {
    fn drop(&mut self) {
        self.catch_up.abort();
    }
}

impl<E, S, R, B, C> Membership<E, S, R, B, C>
where
    E: Context,
    S: Sender<PublicKey = PublicKey>,
    R: Receiver<PublicKey = PublicKey>,
    B: Blocker<PublicKey = PublicKey>,
    C: Chain,
{
    pub fn new(
        context: E,
        partition: String,
        network: Network,
        roster: Roster,
        mux: EngineMux<S, R, B>,
        marshal: &Marshal,
        chain: C,
    ) -> Membership<E, S, R, B, C> {
        let EngineMux { lanes, heard } = mux;
        let (seats, seated) = mpsc::unbounded();
        let heard = heard
            .into_stream()
            .map(|(epoch, peer)| Signal::Heard { epoch, peer });
        let signals = futures::stream::select(seated, heard);
        let catch_up = context.child("catch_up").spawn({
            let network = network.clone();
            let marshal = marshal.mailbox().clone();
            move |_| catchup::run(network, marshal, signals)
        });
        Membership {
            context,
            partition,
            network,
            roster,
            lanes,
            marshal: marshal.mailbox().clone(),
            reports: marshal.reports(),
            anchor: marshal.anchor().clone(),
            chain,
            votes: Votes::default(),
            engine: None,
            swept: 0,
            seats,
            catch_up,
        }
    }

    pub fn roster(&self) -> &Roster {
        &self.roster
    }

    pub fn anchored(&mut self, anchor: Anchor) {
        self.anchor = anchor;
    }

    /// The finalize votes the engines this membership seats hear.
    pub fn votes(&self) -> &Votes {
        &self.votes
    }

    pub async fn stop(mut self) {
        self.catch_up.abort();
        let Some(engine) = self.engine.take() else {
            return;
        };
        engine.stop().await;
    }

    /// Seats the epoch after `tip` with its `validators`' keys; a node whose
    /// key is not among them follows.
    pub async fn seat(
        &mut self,
        tip: Tip,
        root: Root,
        validators: &[Vec<u8>],
    ) -> Result<Standing, Error> {
        let epoch = self.network.epoch_after(tip.height);
        let validators = validators_of(validators).ok_or(Error::Validators { epoch })?;
        self.roster.seat(epoch, validators);
        let opening = opening(&self.marshal, &self.network, epoch, tip, root).await;
        let standing = self.engine(epoch, tip, opening).await?;
        let _ = self.seats.unbounded_send(Signal::Seated(epoch));
        Ok(standing)
    }

    async fn engine(&mut self, epoch: u64, tip: Tip, opening: Opening) -> Result<Standing, Error> {
        let Some((scheme, standing)) = self.seat_in(epoch) else {
            self.engine = None;
            self.votes.clear();
            return Ok(Standing::Follower);
        };
        let previous = self.previous(epoch)?;
        let floor = floor(&self.marshal, &self.anchor, &self.network, tip, &self.chain)
            .await
            .ok_or(Error::Floor { epoch })?;
        let lanes = self.lanes.register(epoch).await;
        self.engine = None;
        self.swept = sweep(&self.context, &self.partition, self.swept, epoch).await;
        self.votes.seat(scheme.participants());
        self.engine = Some(Engine::start(
            self.context.child("engine").with_attribute("epoch", epoch),
            &self.partition,
            &self.network,
            Epoch {
                number: epoch,
                scheme,
                previous,
                floor,
                votes: self.votes.clone(),
                opening,
                reports: self.reports.clone(),
            },
            lanes,
            &self.marshal,
            self.chain.clone(),
        ));
        Ok(standing)
    }

    fn previous(&self, epoch: u64) -> Result<Option<Set<PublicKey>>, Error> {
        let Some(before) = epoch.checked_sub(1) else {
            return Ok(None);
        };
        let previous = self
            .roster
            .seated(before)
            .ok_or(Error::Previous { epoch })?;
        Ok(Some(previous))
    }

    fn seat_in(&self, epoch: u64) -> Option<(Scheme, Standing)> {
        if let Some(signer) = self.roster.scheme(epoch) {
            return Some((signer, Standing::Validator));
        }
        let verifier = self.roster.verifier(epoch)?;
        let seats_someone = !verifier.participants().is_empty();
        seats_someone.then_some((verifier, Standing::Follower))
    }
}

async fn opening(
    marshal: &MarshalMailbox,
    network: &Network,
    epoch: u64,
    tip: Tip,
    root: Root,
) -> Opening {
    let first = network.first(epoch);
    let floored_on_the_close = tip.height + 1 == first;
    let settled = floored_on_the_close.then_some(Settled {
        height: tip.height,
        root: root.0,
    });
    let required = opened(marshal, network, epoch.checked_sub(1)).await;
    Opening {
        first,
        settled,
        required,
    }
}

async fn opened(marshal: &MarshalMailbox, network: &Network, epoch: Option<u64>) -> bool {
    let Some(epoch) = epoch else {
        return false;
    };
    let first = Height::new(network.first(epoch));
    let previous = marshal.get_block(first).await;
    required_after(previous.as_ref())
}
