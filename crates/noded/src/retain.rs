// A follower holds at its source the blobs released past the tip it held from, so a block it has
// yet to apply can still read them when it falls behind. The hold is signed by the follower's node
// key, admitted only for a member, and lapses once its anchor leaves the window; the follower renews it.

use std::sync::Arc;
use std::time::Duration;

use abi::{Refusal, reason};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::ed25519::PublicKey;
use futures::StreamExt as _;
use host::ANCHOR_WINDOW;
use statesync::{Failure, Fault as _};

use crate::{Client, Context, Daemon};
use node_client::Heights;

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

struct Holding {
    renews_at: u64,
    due: bool,
    heights: Heights,
}

async fn opened<E: Context>(
    daemon: &Daemon<E>,
    source: &Client,
    from: u64,
) -> crate::Result<Holding> {
    let anchor = source.status().await?.anchor();
    let hold = node::Frame::sign_hold(
        &daemon.key,
        &daemon.descriptor.id(),
        anchor,
        abi::encode(&from),
    );
    let heights = source.hold_blobs(&hold).await?;
    Ok(Holding {
        renews_at: anchor.height + ANCHOR_WINDOW / 2,
        due: false,
        heights,
    })
}

pub(crate) async fn hold<E: Context>(daemon: Arc<Daemon<E>>, source: Client) {
    let epoch = daemon.network.epoch_length.max(1);
    let pause = Duration::from_millis(daemon.descriptor.block_time_ms);
    let mut unanswered: u64 = 0;
    let mut tips = daemon.tips.subscribe();
    let mut held: Option<Holding> = None;
    let mut refused_in: Option<u64> = None;
    let mut retained_once = false;
    loop {
        let tip = *tips.borrow_and_update();
        let due = held.as_ref().is_none_or(|held| held.due);
        let refused_this_epoch = refused_in == Some(tip / epoch);
        let holds_anew = due && !refused_this_epoch;
        if holds_anew {
            match opened(&daemon, &source, tip).await {
                Ok(holding) => {
                    if !retained_once {
                        retained(tip);
                        retained_once = true;
                    }
                    held = Some(holding);
                    refused_in = None;
                    unanswered = 0;
                }
                Err(error) => match error.failure() {
                    Failure::Transient(_) => {
                        unanswered += 1;
                        let worth_a_line = unanswered == 1
                            || unanswered.is_multiple_of(statesync::ATTEMPTS_PER_LINE);
                        if worth_a_line {
                            unheld(tip, &error);
                        }
                        retained_once = false;
                        daemon.context.sleep(pause).await;
                        continue;
                    }
                    Failure::Definite => {
                        unheld(tip, &error);
                        retained_once = false;
                        refused_in = Some(tip / epoch);
                    }
                },
            }
        }
        let next = async {
            match held.as_mut() {
                Some(holding) => holding.heights.next().await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            changed = tips.changed() => {
                if changed.is_err() {
                    return;
                }
            }
            height = next => match (height, held.as_mut()) {
                (Some(Ok(height)), Some(holding)) => holding.due = height >= holding.renews_at,
                _ => held = None,
            },
        }
    }
}

fn retained(from: u64) {
    tracing::info!(
        target: "ducktape::sync",
        event = "blobs_retained",
        from,
        "the source holds the blobs released past this node's tip, and this node renews the hold at its tip before its anchor leaves the window"
    );
}

fn unheld(from: u64, error: &crate::Error) {
    tracing::warn!(
        target: "ducktape::sync",
        event = "blobs_unretained",
        from,
        %error,
        "the source did not hold the blobs released past this node's tip; it asks again every block time while the source does not answer, next epoch when it refuses, and a block that reads a blob the source let go re-adopts the state"
    );
}
