//! The halo's hold of released blobs at its node, through node_client's hold client from its
//! newest head: each placed run and each query it answers keeps the hold it began under until it
//! ends, since it asks the node for rows and then, in other asks, for the blobs they name.
use std::sync::{Mutex, MutexGuard, PoisonError};

use node_client::wire::Head;
use node_client::{Holder, Holding, Kept};

use super::TARGET;
use super::run::Served;

#[derive(Default)]
pub(crate) struct Retained {
    current: Mutex<Option<Kept>>,
}

impl Retained {
    pub(crate) fn held(&self) -> Option<Kept> {
        self.current().clone()
    }

    fn replace(&self, kept: Kept) {
        *self.current() = Some(kept);
    }

    fn current(&self) -> MutexGuard<'_, Option<Kept>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) async fn retained(served: &Served) {
    let holder = Holder {
        source: &served.client,
        key: &served.key,
        network: served.network.as_bytes(),
    };
    let mut failing = false;
    let told = |holding: Holding<'_>| match holding {
        Holding::Held { kept, .. } => {
            served.retained.replace(kept);
            failing = false;
        }
        Holding::Unheld {
            from,
            error,
            refused,
        } => {
            if !failing {
                tracing::warn!(
                    target: TARGET,
                    event = "blobs_unheld",
                    from,
                    refused,
                    %error,
                    "the node took no hold of the blobs it releases for this halo; a read across a release may miss one, and the halo asks again on its next head, or next epoch once refused"
                );
            }
            failing = true;
        }
    };
    let height = |head: &Option<Head>| head.map(|head| head.height);
    holder.hold(served.newest.subscribe(), height, told).await;
}
