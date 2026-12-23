//! Keeps the blobs a placed program's reads name readable at the halo's node: one hold there,
//! through node_client's hold client, on the blobs released past the lowest height a read in
//! flight reads at, else past the newest head.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use node_client::wire::Head;
use node_client::{Client, Holder, Holding, Wanted};

use super::TARGET;
use super::run::Served;

#[derive(Default)]
pub(crate) struct Reads {
    begun: Mutex<BTreeMap<u64, usize>>,
}

pub(crate) struct Reading {
    reads: Arc<Reads>,
    height: u64,
}

impl Reads {
    pub(super) fn begin(self: &Arc<Self>, height: u64) -> Reading {
        *self.begun().entry(height).or_default() += 1;
        Reading {
            reads: self.clone(),
            height,
        }
    }

    pub(super) fn resumed(
        self: &Arc<Self>,
        carried_by_the_answered_call: Option<Arc<Reading>>,
        carried_by_calls_in_flight: &Weak<Reading>,
        newest: u64,
    ) -> Arc<Reading> {
        carried_by_the_answered_call
            .or_else(|| carried_by_calls_in_flight.upgrade())
            .unwrap_or_else(|| Arc::new(self.begin(newest)))
    }

    pub(super) fn lowest(&self) -> Option<u64> {
        self.begun().keys().next().copied()
    }

    fn begun(&self) -> MutexGuard<'_, BTreeMap<u64, usize>> {
        self.begun.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Reading {
    pub(crate) fn again(&self) -> Reading {
        self.reads.begin(self.height)
    }

    pub(super) fn height(&self) -> u64 {
        self.height
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut begun = self.reads.begun();
        let Some(count) = begun.get_mut(&self.height) else {
            return;
        };
        *count -= 1;
        let none_left = *count == 0;
        if none_left {
            begun.remove(&self.height);
        }
    }
}

impl Served {
    pub(super) fn holder<'a>(&'a self, node: &'a Client) -> Holder<'a, Client> {
        Holder {
            source: node,
            key: &self.key,
            network: self.network.as_bytes(),
        }
    }

    pub(crate) fn began_reading(&self, head: u64) -> Reading {
        self.reads.begin(head)
    }

    pub(crate) async fn reading<T>(&self, head: u64, read: impl Future<Output = T>) -> T {
        let _reading = self.began_reading(head);
        read.await
    }
}

/// How much the node keeps of what the reads in flight may need.
#[derive(PartialEq, Eq)]
enum Kept {
    All,
    Part,
    Nothing,
}

fn wanted(head: Option<Head>, lowest: Option<u64>) -> Option<Wanted> {
    let at = head?.height;
    let from = lowest.map_or(at, |lowest| lowest.min(at));
    Some(Wanted { at, from })
}

pub(crate) async fn held(served: &Served) {
    let holder = served.holder(&served.client);
    let mut said = None;
    let told = |holding: Holding<'_>| {
        let kept = Some(match holding {
            Holding::Held { later: None, .. } => Kept::All,
            Holding::Held { .. } => Kept::Part,
            Holding::Unheld { .. } => Kept::Nothing,
        });
        if said == kept {
            return;
        }
        said = kept;
        match holding {
            Holding::Held { from, later: None } => retained(from),
            Holding::Held {
                from,
                later: Some(later),
            } => retained_from_later(from, later),
            Holding::Unheld {
                from,
                error,
                refused,
            } => unretained(from, refused, error),
        }
    };
    let reads = &served.reads;
    let wanted_now = |head: &Option<Head>| wanted(*head, reads.lowest());
    holder
        .hold(served.newest.subscribe(), wanted_now, told)
        .await;
}

fn retained(from: u64) {
    tracing::info!(
        target: TARGET,
        event = "placed_reads_retained",
        from,
        "the halo's node holds the blobs released past this height, so a blob a placed read names stays readable until that read ends"
    );
}

fn retained_from_later(from: u64, later: u64) {
    tracing::info!(
        target: TARGET,
        event = "placed_reads_retained_from_later",
        from,
        later,
        "the halo's node has every blob it released past a later height, and not surely those past this one; a run that reads below that at a blob the node does not have ends and runs again"
    );
}

fn unretained(from: u64, refused: bool, why: &node_client::Error) {
    tracing::warn!(
        target: TARGET,
        event = "placed_reads_unretained",
        from,
        refused,
        %why,
        "the halo's node did not hold the blobs released past this height; a read across a release may miss one, and the halo asks again on its next head, or in the next epoch once refused"
    );
}
