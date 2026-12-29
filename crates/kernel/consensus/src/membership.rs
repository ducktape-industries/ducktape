use abi::Root;
use abi::chain::Tip;
use chain_frame::block::Settled;
use chain_frame::finalized::{Anchor, Certificate, validators_of};
use clock::Context;
use commonware_cryptography::certificate::Scheme as _;
use commonware_cryptography::ed25519::PublicKey;
use commonware_p2p::{Blocker, Receiver, Sender};
use commonware_runtime::Handle;
use commonware_utils::ordered::Set;
use futures::StreamExt as _;
use futures::channel::mpsc;
use tokio::sync::watch;

use crate::catchup::{self, Signal};
use crate::chain::{Chain, Opening};
use crate::engine::{Engine, Epoch, Swept, floor, kept_from, sweep, swept};
use crate::lanes::{EngineMux, Lanes};
use crate::marshal::{Marshal, MarshalMailbox};
use crate::pace::{Kept, Pace};
use crate::roster::Roster;
use crate::votes::Votes;
use crate::{Cadence, Network, proposals};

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
    /// The node's state is behind what the node had finalized or voted on, and it votes in no epoch
    /// until it is past both, since it could give a second vote where it gave one before.
    CatchingUp,
}

pub struct Membership<E: Context, S: Sender, R: Receiver, B, C> {
    context: E,
    partition: String,
    network: Network,
    roster: Roster,
    lanes: Lanes<S, R, B>,
    marshal: MarshalMailbox,
    proposals: proposals::Mailbox,
    anchor: Anchor,
    chain: C,
    votes: Votes,
    seen: Kept,
    engine: Option<Engine>,
    held: Option<u64>,
    swept: Option<Swept<E>>,
    seats: mpsc::UnboundedSender<Signal>,
    catch_up: Handle<()>,
    ahead: watch::Receiver<Option<u64>>,
}

impl<E: Context, S: Sender, R: Receiver, B, C> Drop for Membership<E, S, R, B, C> {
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
        let (told, ahead) = watch::channel(None);
        let catch_up = context.child("catch_up").spawn({
            let network = network.clone();
            let marshal = marshal.mailbox().clone();
            move |_| catchup::run(network, marshal, signals, told)
        });
        Membership {
            context,
            partition,
            network,
            roster,
            lanes,
            marshal: marshal.mailbox().clone(),
            proposals: marshal.proposals(),
            anchor: marshal.anchor().clone(),
            chain,
            votes: Votes::default(),
            seen: Kept::default(),
            engine: None,
            held: Some(marshal.held_at_start()),
            swept: None,
            seats,
            catch_up,
            ahead,
        }
    }

    pub fn roster(&self) -> &Roster {
        &self.roster
    }

    /// Moves with each epoch a member is newly heard in while this node is a whole epoch or more short of it.
    pub fn ahead(&self) -> watch::Receiver<Option<u64>> {
        self.ahead.clone()
    }

    pub fn anchored(&mut self, anchor: Anchor) {
        self.anchor = anchor;
    }

    pub fn goes_on_from(&self, certificate: Certificate) {
        self.marshal.set_floor(certificate);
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
        cadence: Cadence,
    ) -> Result<Standing, Error> {
        let Seat {
            epoch,
            first,
            settled,
        } = seat_after(&self.network, tip, root);
        let validators = validators_of(validators).ok_or(Error::Validators { epoch })?;
        self.roster.seat(epoch, validators);
        let opening = Opening { first, settled };
        let catching_up = self.held.is_some_and(|held| tip.height < held);
        let standing = match catching_up {
            true => Standing::CatchingUp,
            false => self.engine(epoch, tip, opening, cadence).await?,
        };
        self.held = self.held.filter(|_| catching_up);
        let _ = self.seats.unbounded_send(Signal::Seated(epoch));
        Ok(standing)
    }

    pub fn caught_up(&self, height: u64) -> bool {
        self.held.is_some_and(|held| height >= held)
    }

    async fn engine(
        &mut self,
        epoch: u64,
        tip: Tip,
        opening: Opening,
        cadence: Cadence,
    ) -> Result<Standing, Error> {
        let Some((scheme, standing)) = self.roster.standing(epoch) else {
            self.engine = None;
            self.lanes.leave();
            self.votes.clear();
            return Ok(Standing::Follower);
        };
        let record = match self.swept.take() {
            Some(record) => record,
            None => swept(self.context.child("swept"), &self.partition).await,
        };
        let votes_are_gone = epoch < kept_from(&record);
        if votes_are_gone {
            self.swept = Some(record);
            return Ok(Standing::CatchingUp);
        }
        let previous = self.previous(epoch)?;
        let floor = floor(&self.marshal, &self.anchor, &self.network, tip, &self.chain)
            .await
            .ok_or(Error::Floor { epoch })?;
        let lanes = self.lanes.register(epoch).await;
        self.engine = None;
        self.swept = Some(sweep(&self.context, &self.partition, record, epoch).await);
        self.votes.seat(scheme.participants(), cadence);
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
                proposals: self.proposals.clone(),
                opening,
                pace: Pace::keeping(cadence, self.seen.clone()),
                listening: self.votes.listening(),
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
}

struct Seat {
    epoch: u64,
    first: u64,
    settled: Option<Settled>,
}

fn seat_after(network: &Network, tip: Tip, root: Root) -> Seat {
    let epoch = network.epoch_after(tip.height);
    let first = network.first(epoch);
    let floored_on_the_close = tip.height + 1 == first;
    let settled = floored_on_the_close.then_some(Settled {
        height: tip.height,
        root: root.0,
    });
    Seat {
        epoch,
        first,
        settled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network() -> Network {
        Network { epoch_length: 10 }
    }

    fn tip(height: u64) -> Tip {
        Tip {
            height,
            id: [height as u8; 32],
        }
    }

    fn seated(height: u64) -> (u64, u64, Option<Settled>) {
        let seat = seat_after(&network(), tip(height), Root([4; 32]));
        (seat.epoch, seat.first, seat.settled)
    }

    #[test]
    fn a_node_restarted_mid_epoch_seats_the_epoch_its_tip_is_in_with_no_record_to_open_on() {
        assert_eq!(seated(14), (1, 10, None));
        assert_eq!(seated(10), (1, 10, None), "the epoch's first block");
    }

    #[test]
    fn a_node_on_an_epochs_last_block_seats_the_next_epoch_opening_on_that_blocks_root() {
        let settled = Settled {
            height: 19,
            root: [4; 32],
        };
        assert_eq!(seated(19), (2, 20, Some(settled)));
    }
}
