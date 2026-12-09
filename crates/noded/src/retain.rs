// A follower holds at its source the blobs released past the tip it held from, so a block it has
// yet to apply can still read them when it falls behind. The hold is signed by the follower's node
// key, admitted only for a member, and lapses once its anchor leaves the window; the follower renews it.

use std::sync::Arc;

use abi::{Refusal, reason};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::PublicKey;
use host::ANCHOR_WINDOW;

use crate::{Client, Context, Daemon};
use node_client::{Holder, Holding};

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
        let signer = PublicKey::decode(submission.signer.as_slice())
            .map_err(|_| Refusal::new(reason::INVALID_INPUT, "a hold is signed with a node key"))?;
        let member = self.halo.members().seated(&signer);
        if !member {
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "only a member of the network holds released blobs at its source",
            ));
        }
        let from: u64 = abi::decode(&submission.payload)?;
        Ok(Admitted {
            from,
            lapses_past: submission.anchor.height + ANCHOR_WINDOW,
        })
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
        Holding::Held { from, .. } => {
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
    holder
        .hold(daemon.tips.subscribe(), |tip| Some(*tip), told)
        .await;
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
