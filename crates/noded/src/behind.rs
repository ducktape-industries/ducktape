//! What a node hears that its network has gone on without: whether any member still holds the block
//! after its tip. While one does, the node replays its way back. Once none does, no block will ever
//! come, and it takes the state of the network's newest one instead. Members' links open one by one,
//! so it says so only after every member it knows was asked or cannot be reached.

use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use futures::stream::{FuturesUnordered, StreamExt as _};
use halo::Halo;
use statesync::Exchange as _;
use tokio::sync::watch;

use crate::source::Source;
use crate::{Client, Context, Daemon};

/// What a member says of one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Says {
    Holds,
    LetGo,
    /// It is not past the block, does not tell what it holds, or could not be asked.
    Nothing,
}

/// Asks once more with each newer epoch the network is heard in, so a member that links later, or
/// lets go of the block meanwhile, is counted then.
pub(crate) async fn watching<E: Context>(
    daemon: Arc<Daemon<E>>,
    source: Source,
    mut ahead: watch::Receiver<Option<u64>>,
    stranded: watch::Sender<Option<u64>>,
) {
    while ahead.changed().await.is_ok() {
        let past = *daemon.tips.borrow();
        let next = past + 1;
        let own = daemon.held.as_ref();
        let holds_it = own.is_some_and(|held| held.whole_from(next) <= next);
        if holds_it {
            continue;
        }
        let halo = &daemon.halo;
        let members = halo.members().others(halo.me());
        let members = members.into_iter().map(|member| member.key).collect();
        let is_gone = gone(&source, members, |member| out_of_reach(halo, member), next).await;
        if !is_gone {
            continue;
        }
        match source.trusted().await {
            Ok(_) => {
                stranded.send_replace(Some(past));
            }
            Err(error) => tracing::error!(
                target: "ducktape::node",
                event = "state_untrusted",
                height = past,
                %error,
                "no member holds the next block any more, and this node cannot check the network's newest state from what it trusts, so it keeps its own and waits"
            ),
        }
    }
}

/// Returns once nothing is left that could still lead to `member`.
async fn out_of_reach(halo: &Halo, member: PublicKey) {
    while halo.sought(&member).await.is_ok() {
        halo.unlinked(&member).await;
    }
}

/// Whether the block at `height` is held by none of `members` any more, and one that is past it says so.
async fn gone<F: Future<Output = ()>>(
    source: &Source,
    members: Vec<PublicKey>,
    out_of_reach: impl Fn(PublicKey) -> F,
    height: u64,
) -> bool {
    let mut asks: FuturesUnordered<_> = members
        .into_iter()
        .map(|member| {
            let out_of_reach = out_of_reach(member.clone());
            async move {
                tokio::select! {
                    says = asked(source, &member, height) => says,
                    () = out_of_reach => Says::Nothing,
                }
            }
        })
        .collect();
    let mut let_go = false;
    while let Some(says) = asks.next().await {
        match says {
            Says::Holds => return false,
            Says::LetGo => let_go = true,
            Says::Nothing => {}
        }
    }
    let unlinked = source.joined_at_alone().filter(|_| !let_go);
    match unlinked {
        Some(client) => said(&client, height).await == Says::LetGo,
        None => let_go,
    }
}

async fn asked(source: &Source, member: &PublicKey, height: u64) -> Says {
    let Ok((_ask, client)) = source.once_linked(member).await else {
        return Says::Nothing;
    };
    said(&client, height).await
}

async fn said(client: &Client, height: u64) -> Says {
    match client.blocks_held().await {
        Ok((tip, Some(from))) if tip >= height => match from <= height {
            true => Says::Holds,
            false => Says::LetGo,
        },
        Ok(_) | Err(_) => Says::Nothing,
    }
}

#[cfg(test)]
mod tests;
