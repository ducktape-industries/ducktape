//! A join has its source keep every blob it releases, from before the join reads a head until the
//! node holds from its own tip: the blocks after the state it takes read some of them.
#[cfg(test)]
mod tests;

use std::sync::Arc;

use abi::BlobId;
use commonware_cryptography::ed25519::PrivateKey;
use futures::Stream;
use futures::future::{Either, select};
use light::Followed;
use node_client::{HoldSource, Holder, Holding, Wanted};
use statesync::{Exchange, Held, Request, Response};
use tokio::sync::{oneshot, watch};

const EVERYTHING: u64 = 0;

/// Runs a join once its source has answered whether it holds, and asks again for a hold it lost with
/// each head the source gives the join.
pub(crate) async fn joining<X, F>(
    exchange: X,
    key: &PrivateKey,
    network: &[u8],
    join: impl FnOnce(Heard<X>) -> F,
) -> F::Output
where
    X: Exchange + HoldSource,
    F: Future,
{
    let (heads, read) = watch::channel(0);
    let (answered, answer) = oneshot::channel();
    let mut answered = Some(answered);
    let mut holds = None;
    let told = |holding: Holding<'_>| {
        let held = matches!(holding, Holding::Held { .. });
        let said_already = holds.replace(held) == Some(held);
        if !said_already {
            say(holding);
        }
        if let Some(answered) = answered.take() {
            let _ = answered.send(());
        }
    };
    let holder = Holder {
        source: &exchange,
        key,
        network,
    };
    let wanted = |head: &u64| {
        Some(Wanted {
            at: *head,
            from: EVERYTHING,
        })
    };
    let holding = holder.hold(read, wanted, told);
    let heard = Heard {
        exchange: exchange.clone(),
        heads: Arc::new(heads),
    };
    let joined = async {
        let _ = answer.await;
        join(heard).await
    };
    futures::pin_mut!(joined, holding);
    match select(joined, holding).await {
        Either::Left((joined, _)) => joined,
        Either::Right(((), joined)) => joined.await,
    }
}

fn say(holding: Holding<'_>) {
    match holding {
        Holding::Held { from, later } => tracing::info!(
            target: "ducktape::sync",
            event = "join_blobs_retained",
            from = later.unwrap_or(from),
            "the source keeps every blob it releases past this height until the joining node holds from its own tip"
        ),
        Holding::Unheld { error, refused, .. } => tracing::warn!(
            target: "ducktape::sync",
            event = "join_blobs_unretained",
            refused,
            %error,
            "the source does not keep the blobs it releases while the node joins; it is asked again with the next head the join reads, and a block that reads one it let go re-adopts the state"
        ),
    }
}

/// An exchange that tells the height of each head its source gives.
#[derive(Clone)]
pub(crate) struct Heard<X> {
    exchange: X,
    heads: Arc<watch::Sender<u64>>,
}

impl<X: Exchange> Exchange for Heard<X> {
    type Error = X::Error;

    async fn exchange(&self, request: Request) -> Result<Response, X::Error> {
        self.exchange.exchange(request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<Held, X::Error> {
        let held = self.exchange.hold(past).await?;
        if let Response::Head(head) = &held.head {
            self.heads.send_replace(head.tip.height);
        }
        Ok(held)
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, X::Error>> + Send {
        self.exchange.stream_blobs(ids)
    }

    async fn trusted(&self) -> Result<Followed, X::Error> {
        self.exchange.trusted().await
    }

    fn founded(&self) -> Option<u64> {
        self.exchange.founded()
    }

    async fn turn(&self) {
        self.exchange.turn().await;
    }
}
