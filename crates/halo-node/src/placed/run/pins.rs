//! What a halo's runs share to read their network: the head their node pinned for the newest head the
//! halo heard, until it hears another, and one session with the node for as long as the halo's heads
//! come on the same stream.
#[cfg(test)]
mod tests;

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::{Refusal, reason};
use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};
use node_client::Client;
use tokio::task::JoinSet;

pub(super) type Pinned<P> = Shared<BoxFuture<'static, Result<Arc<P>, Refusal>>>;

/// From when on the pin a step reads at was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Since {
    /// Since the halo heard its newest head.
    Heard,
    /// Since the step asks: what resumes it may be of a head the halo has not heard yet.
    Now,
}

struct Newest<P> {
    heard: Option<u64>,
    pinned: Pinned<P>,
    sent: Arc<AtomicBool>,
}

/// The pin asked last, which every step shares until the halo hears another head.
pub(crate) struct Pins<P>(Mutex<Option<Newest<P>>>);

impl<P> Default for Pins<P> {
    fn default() -> Pins<P> {
        Pins(Mutex::new(None))
    }
}

impl<P: Send + Sync + 'static> Pins<P> {
    pub(super) fn pinned<F>(
        &self,
        since: Since,
        heard: Option<u64>,
        serves: impl Fn(&P) -> bool,
        pin: impl FnOnce() -> F,
    ) -> Pinned<P>
    where
        F: Future<Output = Result<P, Refusal>> + Send + 'static,
    {
        let mut newest = self.newest();
        let at_this_head = newest.as_ref().filter(|newest| newest.heard == heard);
        let shared = at_this_head.filter(|newest| match since {
            Since::Heard => newest.serves(serves),
            Since::Now => !newest.sent.load(Ordering::Acquire),
        });
        if let Some(shared) = shared {
            return shared.pinned.clone();
        }
        let on_its_way = at_this_head.map(|newest| newest.pinned.clone());
        let sent = Arc::new(AtomicBool::new(false));
        let (sending, pin) = (sent.clone(), pin());
        let pinned = apart_from_any_run(async move {
            if let Some(on_its_way) = on_its_way {
                let _ = on_its_way.await;
            }
            sending.store(true, Ordering::Release);
            pin.await
        });
        *newest = Some(Newest {
            heard,
            pinned: pinned.clone(),
            sent,
        });
        pinned
    }

    pub(super) fn heard(&self, heard: Option<u64>) {
        self.newest().take_if(|newest| newest.heard != heard);
    }

    pub(super) fn let_go(&self, gone: impl Fn(&P) -> bool) {
        self.newest()
            .take_if(|newest| matches!(newest.pinned.peek(), Some(Ok(pinned)) if gone(pinned)));
    }

    fn newest(&self) -> MutexGuard<'_, Option<Newest<P>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<P: Send + Sync + 'static> Newest<P> {
    fn serves(&self, serves: impl Fn(&P) -> bool) -> bool {
        match self.pinned.peek() {
            None => true,
            Some(Ok(pinned)) => serves(pinned),
            Some(Err(_)) => false,
        }
    }
}

fn apart_from_any_run<P: Send + Sync + 'static>(
    pin: impl Future<Output = Result<P, Refusal>> + Send + 'static,
) -> Pinned<P> {
    let mut pinning = JoinSet::new();
    pinning.spawn(pin);
    let pinned = async move {
        match pinning.join_next().await {
            Some(Ok(pinned)) => pinned.map(Arc::new),
            Some(Err(_)) | None => Err(Refusal::new(
                reason::WRONG_STATE,
                "the halo stopped before its node pinned a head",
            )),
        }
    };
    pinned.boxed().shared()
}

/// The session the runs ask their node on, and the stream of heads it was opened under.
#[derive(Default)]
pub(crate) struct Standing(Mutex<Option<(u64, Client)>>);

impl Standing {
    pub(super) fn under(&self, stream: u64, open: impl FnOnce() -> Client) -> Client {
        let mut standing = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let held = standing.as_ref().filter(|(under, _)| *under == stream);
        if let Some((_, node)) = held {
            return node.clone();
        }
        let node = open();
        *standing = Some((stream, node.clone()));
        node
    }
}
