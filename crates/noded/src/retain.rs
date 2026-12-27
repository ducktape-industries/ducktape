// A follower holds at its source the blobs released past the tip it held from, and a halo node those
// its placed reads name. A hold is signed by the node's key, admitted for a member or a node the halo
// role places a slot on, and lapses once its anchor leaves the window; its node renews it, and takes
// one it lost again as its network goes on or a member's link moves, whether or not it goes on itself.
// Any account can have such a node, so `blob::Retention` bounds what all holds keep, not who may take one.

mod joining;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use abi::carrier;
use abi::{Origin, Refusal, reason};
use blob::service::Source as _;
use bytes::Bytes;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use host::{ANCHOR_WINDOW, Layer, Snapshot, Submission};

use crate::source::Source;
use crate::turns::Asker;
use crate::{Context, Daemon};
use node_client::{HoldSource, Holder, Holding, Wanted};
use tokio::sync::watch;

pub(crate) use joining::joining;

pub(crate) struct Admitted {
    pub(crate) from: u64,
    pub(crate) lapses_past: u64,
}

impl<E: Context> Daemon<E> {
    pub(crate) async fn admit_hold(
        &self,
        asker: &Asker,
        frame: Bytes,
    ) -> crate::Result<Result<Admitted, Refusal>> {
        let check = |frame: Bytes, network: &[u8]| node::verify_hold(&frame, network);
        let (submission, asker) = match self.proven(asker, frame, check).await? {
            Ok(proven) => proven,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let state = match self.held_from(&submission).await {
            Ok(state) => state,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let holder = match self.member(&submission.signer) {
            Ok(true) => Ok(true),
            Ok(false) => placed_on(&asker, state, self.now(), submission.signer.clone()).await?,
            Err(refusal) => Err(refusal),
        };
        Ok(holder.and_then(|holder| admitted(holder, &submission)))
    }

    /// The state a hold is judged at, once the block it is anchored at is applied here.
    async fn held_from(&self, submission: &Submission) -> Result<Snapshot<E>, Refusal> {
        let tips = self.tips.subscribe();
        let view = self
            .current
            .for_anchor(tips, &self.finalized, submission.anchor.height)
            .await
            .map_err(unchecked)?;
        view.source()
            .fresh(submission.anchor, &submission.id())
            .map_err(unchecked)??;
        Ok(view.snapshot())
    }

    fn member(&self, signer: &[u8]) -> Result<bool, Refusal> {
        let signer = PublicKey::decode(Copying(signer))
            .map_err(|_| Refusal::new(reason::INVALID_INPUT, "a hold is signed with a node key"))?;
        Ok(self.halo.members().seated(&signer))
    }
}

fn admitted(holder: bool, submission: &Submission) -> Result<Admitted, Refusal> {
    if !holder {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            "only a member of the network or a node the halo role places a slot on holds released blobs at its source",
        ));
    }
    let from: u64 = abi::decode(&submission.payload)?;
    Ok(Admitted {
        from,
        lapses_past: submission.anchor.height + ANCHOR_WINDOW,
    })
}

async fn placed_on<E: Context>(
    asker: &Asker,
    state: Snapshot<E>,
    time: u64,
    node: Vec<u8>,
) -> crate::Result<Result<bool, Refusal>> {
    let (after, limit) = (None, Some(1));
    let held = carrier::halo::Read::Held {
        node: node.clone(),
        after,
        limit,
    };
    let slots = carrier::halo::Read::Slots { node, after, limit };
    let reading = asker.offload(move || {
        let source = state.source();
        let ask = |read: carrier::halo::Read| {
            let asked = abi::encode(&carrier::Read::Halo(read));
            let (layer, asker) = (Layer::Confirmed, Origin::System);
            let answering = source.query(layer, time, asker, carrier::PROGRAM, asked);
            tokio::runtime::Handle::current().block_on(answering)
        };
        let answer = match ask(held).map_err(unchecked)? {
            Err(refusal) if earlier(&refusal) => ask(slots).map_err(unchecked)??,
            answer => answer?,
        };
        placed(&answer)
    });
    reading.await
}

fn earlier(refusal: &Refusal) -> bool {
    [reason::PROTOCOL, reason::UNSUPPORTED].contains(&&*refusal.reason)
}

fn placed(answer: &[u8]) -> Result<bool, Refusal> {
    match abi::decode::<carrier::Answer>(answer).map_err(unchecked)? {
        carrier::Answer::Halo(carrier::halo::Answer::Held { slots, .. }) => Ok(!slots.is_empty()),
        carrier::Answer::Halo(carrier::halo::Answer::Slots { slots, .. }) => Ok(!slots.is_empty()),
        _ => Err(unchecked(
            "the halo role answered Slots with another answer",
        )),
    }
}

fn unchecked(error: impl std::fmt::Display) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("this node could not check the call against its tip: {error}"),
    )
}

pub(crate) async fn hold<E: Context>(daemon: Arc<Daemon<E>>, source: Source) {
    let network = daemon.descriptor.id();
    let holder = Holder {
        source: &source,
        key: &daemon.key,
        network: &network,
    };
    let mut unanswered: u64 = 0;
    let mut said_later = None;
    let told = |holding: Holding<'_>| match holding {
        Holding::Held { from, later } => {
            if said_later != Some(later.is_some()) {
                match later {
                    None => retained(from),
                    Some(later) => retained_from_later(from, later),
                }
                said_later = Some(later.is_some());
            }
            unanswered = 0;
        }
        Holding::Unheld {
            from,
            error,
            refused,
        } => {
            said_later = None;
            unanswered += 1;
            let worth_a_line = refused
                || unanswered == 1
                || unanswered.is_multiple_of(statesync::ATTEMPTS_PER_LINE);
            if worth_a_line {
                unheld(from, error);
            }
        }
    };
    let finalized = daemon.finalized.clone();
    held_from(
        holder,
        daemon.tips.subscribe(),
        finalized,
        source.moves(),
        told,
    )
    .await;
}

/// Holds from this node's own tip, and asks for a hold it lost as the network finalizes a block or a
/// member's link moves: the tip stands still while the node waits for a blob or takes a state over, a
/// node epochs behind hears of no block finalized, and it needs its hold then.
async fn held_from<S: HoldSource>(
    holder: Holder<'_, S>,
    tips: watch::Receiver<u64>,
    finalized: watch::Receiver<u64>,
    mut moves: watch::Receiver<u64>,
    told: impl FnMut(Holding<'_>),
) {
    let (woken, wakes) = watch::channel(());
    let mut goes_on = finalized.clone();
    let waking = async move {
        loop {
            let changed = tokio::select! {
                changed = goes_on.changed() => changed,
                changed = moves.changed() => changed,
            };
            if changed.is_err() {
                return;
            }
            woken.send_replace(());
        }
    };
    let wanted = |(): &()| {
        Some(Wanted {
            at: *finalized.borrow(),
            from: *tips.borrow(),
        })
    };
    tokio::join!(holder.hold(wakes, wanted, told), waking);
}

fn retained(from: u64) {
    tracing::info!(
        target: "ducktape::sync",
        event = "blobs_retained",
        from,
        "the source holds the blobs released past this node's tip, and this node renews the hold at its tip before its anchor leaves the window"
    );
}

fn retained_from_later(from: u64, later: u64) {
    tracing::info!(
        target: "ducktape::sync",
        event = "blobs_retained_from_later",
        from,
        later,
        "the source has every blob it released past a later height, and not surely those past this node's tip; a block that reads one it let go of re-adopts the state"
    );
}

fn unheld(from: u64, error: &node_client::Error) {
    tracing::warn!(
        target: "ducktape::sync",
        event = "blobs_unretained",
        from,
        %error,
        "the source did not hold the blobs released past this node's tip; it asks again as the network finalizes its next block or a member's link moves while the source does not answer, next epoch when it refuses, and a block that reads a blob the source let go re-adopts the state"
    );
}
