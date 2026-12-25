//! What a halo's runs share to read their network: the heads their node pinned since the halo heard its
//! newest one, until it hears another, and one session with the node for as long as the halo's heads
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
    /// Since the halo heard its newest head, at or past this block: what resumes the step is of it.
    Block(u64),
    /// Since the step asks: what resumes it may be of a head the halo has not heard yet.
    Now,
}

impl Since {
    pub(super) fn floor(self) -> u64 {
        match self {
            Since::Block(block) => block,
            Since::Heard | Since::Now => 0,
        }
    }
}

struct Asked<P> {
    pinned: Pinned<P>,
    sent: Arc<AtomicBool>,
}

/// The pins asked since the halo heard this head, oldest first: the newest answered one and any still
/// on their way.
struct AtHead<P> {
    heard: Option<u64>,
    asked: Vec<Asked<P>>,
}

/// The pins every step shares until the halo hears another head. A step that needs none newer than
/// that head reads at the one answered, whatever another run has asked for since.
pub(crate) struct Pins<P>(Mutex<AtHead<P>>);

impl<P> Default for Pins<P> {
    fn default() -> Pins<P> {
        Pins(Mutex::new(AtHead {
            heard: None,
            asked: Vec::new(),
        }))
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
        let mut at_head = self.at_head();
        at_head.hears(heard);
        at_head.keeps_the_newest_answered();
        let asked = &mut at_head.asked;
        let shared = match since {
            Since::Heard | Since::Block(_) => asked.iter().find(|asked| asked.serves(&serves)),
            Since::Now => {
                let last = asked.last();
                last.filter(|asked| !asked.sent.load(Ordering::Acquire))
            }
        };
        if let Some(shared) = shared {
            return shared.pinned.clone();
        }
        let on_its_way = asked.last().map(|asked| asked.pinned.clone());
        let sent = Arc::new(AtomicBool::new(false));
        let (sending, pin) = (sent.clone(), pin());
        let pinned = apart_from_any_run(async move {
            if let Some(on_its_way) = on_its_way {
                let _ = on_its_way.await;
            }
            sending.store(true, Ordering::Release);
            pin.await
        });
        asked.push(Asked {
            pinned: pinned.clone(),
            sent,
        });
        pinned
    }

    pub(super) fn heard(&self, heard: Option<u64>) {
        self.at_head().hears(heard);
    }

    pub(super) fn let_go(&self, gone: impl Fn(&P) -> bool) {
        let let_go = |asked: &Asked<P>| matches!(asked.answer(), Some(Ok(pinned)) if gone(pinned));
        self.at_head().asked.retain(|asked| !let_go(asked));
    }

    fn at_head(&self) -> MutexGuard<'_, AtHead<P>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<P: Send + Sync + 'static> AtHead<P> {
    fn hears(&mut self, heard: Option<u64>) {
        if self.heard != heard {
            self.heard = heard;
            self.asked.clear();
        }
    }

    fn keeps_the_newest_answered(&mut self) {
        self.asked
            .retain(|asked| !matches!(asked.answer(), Some(Err(_))));
        let answered = |asked: &Asked<P>| asked.answer().is_some();
        let newest = self.asked.iter().rposition(answered);
        self.asked.drain(..newest.unwrap_or(0));
    }
}

impl<P: Send + Sync + 'static> Asked<P> {
    fn answer(&self) -> Option<&Result<Arc<P>, Refusal>> {
        self.pinned.peek()
    }

    fn serves(&self, serves: impl Fn(&P) -> bool) -> bool {
        match self.answer() {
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
