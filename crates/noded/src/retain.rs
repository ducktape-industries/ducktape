// A follower holds at its source the blobs released past the tip it held from, and a halo node those
// its placed reads name. A hold is signed by the node's key, admitted for a member or a node the halo
// role places a slot on, and lapses once its anchor leaves the window; its node renews it.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use abi::carrier;
use abi::{Origin, Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use host::{ANCHOR_WINDOW, Layer};

use crate::view::View;
use crate::{Client, Context, Daemon};
use node_client::{Holder, Holding, Wanted};

pub(crate) struct Admitted {
    pub(crate) from: u64,
    pub(crate) lapses_past: u64,
}

impl<E: Context> Daemon<E> {
    pub(crate) async fn admit_hold(&self, frame: &[u8]) -> Result<Admitted, Refusal> {
        let submission = node::verify_hold(frame, &self.descriptor.id())?;
        let tips = self.tips.subscribe();
        let view = self
            .current
            .for_anchor(tips, &self.finalized, submission.anchor.height)
            .await
            .map_err(unchecked)?;
        view.source().fresh(&submission).map_err(unchecked)??;
        let signer = PublicKey::decode(Copying(submission.signer.as_slice()))
            .map_err(|_| Refusal::new(reason::INVALID_INPUT, "a hold is signed with a node key"))?;
        let member = self.halo.members().seated(&signer);
        let holder = member || self.placed_on(view, submission.signer.clone()).await?;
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

    async fn placed_on(&self, view: Arc<View<E>>, node: Vec<u8>) -> Result<bool, Refusal> {
        let time = self.now();
        let (after, limit) = (None, Some(1));
        let held = carrier::halo::Read::Held {
            node: node.clone(),
            after,
            limit,
        };
        let slots = carrier::halo::Read::Slots { node, after, limit };
        crate::offload(move || {
            let source = view.source();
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
        })
        .await
        .map_err(unchecked)?
    }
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

pub(crate) async fn hold<E: Context>(daemon: Arc<Daemon<E>>, source: Client) {
    let network = daemon.descriptor.id();
    let holder = Holder {
        source: &source,
        key: &daemon.key,
        network: &network,
    };
    let mut unanswered: u64 = 0;
    let mut retained_once = false;
    let told = |holding: Holding<'_>| match holding {
        Holding::Held { from } => {
            if !retained_once {
                retained(from);
                retained_once = true;
            }
            unanswered = 0;
        }
        Holding::Unheld {
            from,
            error,
            refused,
        } => {
            retained_once = false;
            unanswered += 1;
            let worth_a_line = refused
                || unanswered == 1
                || unanswered.is_multiple_of(statesync::ATTEMPTS_PER_LINE);
            if worth_a_line {
                unheld(from, error);
            }
        }
    };
    let wanted = |tip: &u64| {
        Some(Wanted {
            at: *tip,
            from: *tip,
        })
    };
    holder.hold(daemon.tips.subscribe(), wanted, told).await;
}

fn retained(from: u64) {
    tracing::info!(
        target: "ducktape::sync",
        event = "blobs_retained",
        from,
        "the source holds the blobs released past this node's tip, and this node renews the hold at its tip before its anchor leaves the window"
    );
}

fn unheld(from: u64, error: &node_client::Error) {
    tracing::warn!(
        target: "ducktape::sync",
        event = "blobs_unretained",
        from,
        %error,
        "the source did not hold the blobs released past this node's tip; it asks again on its next block while the source does not answer, next epoch when it refuses, and a block that reads a blob the source let go re-adopts the state"
    );
}
