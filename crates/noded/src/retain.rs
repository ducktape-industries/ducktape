// A follower holds at its source the blobs released past the tip it held from, so a block it has
// yet to apply can still read them when it falls behind; it moves the hold to its tip each epoch,
// and the source lets go of what the old hold kept once no hold is below it.

use std::sync::Arc;

use futures::StreamExt as _;

use crate::client::Heights;
use crate::{Client, Context, Daemon};

pub(crate) async fn hold<E: Context>(daemon: Arc<Daemon<E>>, source: Client) {
    let epoch = daemon.network.epoch_length.max(1);
    let mut tips = daemon.tips.subscribe();
    let mut held: Option<(u64, Heights)> = None;
    let mut refused_in: Option<u64> = None;
    loop {
        let tip = *tips.borrow_and_update();
        let moved_epoch = held
            .as_ref()
            .is_none_or(|(from, _)| tip / epoch > from / epoch);
        let refused_this_epoch = refused_in == Some(tip / epoch);
        let holds_anew = moved_epoch && !refused_this_epoch;
        if holds_anew {
            match source.hold_blobs(tip).await {
                Ok(heights) => {
                    if held.is_none() {
                        retained(tip);
                    }
                    held = Some((tip, heights));
                    refused_in = None;
                }
                Err(error) => {
                    unheld(tip, &error);
                    refused_in = Some(tip / epoch);
                }
            }
        }
        let next = async {
            match held.as_mut() {
                Some((_, heights)) => heights.next().await,
                None => std::future::pending().await,
            }
        };
        let ended = tokio::select! {
            changed = tips.changed() => {
                if changed.is_err() {
                    return;
                }
                false
            }
            height = next => !matches!(height, Some(Ok(_))),
        };
        if ended {
            held = None;
        }
    }
}

fn retained(from: u64) {
    tracing::info!(
        target: "ducktape::sync",
        event = "blobs_retained",
        from,
        "the source holds the blobs released past this node's tip, and this node moves the hold to its tip each epoch"
    );
}

fn unheld(from: u64, error: &crate::Error) {
    tracing::warn!(
        target: "ducktape::sync",
        event = "blobs_unretained",
        from,
        %error,
        "the source did not hold the blobs released past this node's tip; it asks again next epoch, and a block that reads a blob the source let go re-adopts the state"
    );
}
