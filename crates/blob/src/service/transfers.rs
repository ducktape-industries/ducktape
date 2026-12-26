//! Owned blob transfer attempts and their terminal outcomes; bytes belong to the Halo lane.
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::Miss;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferCounts {
    pub started: u64,
    pub in_flight: u64,
    pub completed: u64,
    pub unserved: u64,
    pub failed: u64,
    pub superseded: u64,
    pub cancelled: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Transfers {
    pub fetching: TransferCounts,
    pub serving: TransferCounts,
}

#[derive(Default)]
struct Counts {
    started: AtomicU64,
    in_flight: AtomicU64,
    completed: AtomicU64,
    unserved: AtomicU64,
    failed: AtomicU64,
    superseded: AtomicU64,
    cancelled: AtomicU64,
    #[cfg(test)]
    changed: tokio::sync::Notify,
}

#[derive(Default)]
pub(super) struct TransferLog {
    fetching: Arc<Counts>,
    serving: Arc<Counts>,
}

pub(super) enum Outcome {
    Completed,
    Unserved,
    Failed,
    Superseded,
    Cancelled,
}

pub(super) struct Attempt {
    counts: Arc<Counts>,
    outcome: Outcome,
}

impl Counts {
    #[cfg(test)]
    async fn idle(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let idle = self.in_flight.load(Ordering::Acquire) == 0;
            if idle {
                return;
            }
            changed.await;
        }
    }

    fn read(&self) -> TransferCounts {
        TransferCounts {
            started: self.started.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            completed: self.completed.load(Ordering::Relaxed),
            unserved: self.unserved.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            superseded: self.superseded.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
        }
    }

    fn start(self: &Arc<Self>) -> Attempt {
        self.started.fetch_add(1, Ordering::Relaxed);
        self.in_flight.fetch_add(1, Ordering::Relaxed);
        Attempt {
            counts: self.clone(),
            outcome: Outcome::Cancelled,
        }
    }
}

impl TransferLog {
    #[cfg(test)]
    pub(super) async fn fetching_idle(&self) {
        self.fetching.idle().await;
    }

    #[cfg(test)]
    pub(super) async fn serving_idle(&self) {
        self.serving.idle().await;
    }

    pub(super) fn read(&self) -> Transfers {
        Transfers {
            fetching: self.fetching.read(),
            serving: self.serving.read(),
        }
    }

    pub(super) fn fetching(&self) -> Attempt {
        self.fetching.start()
    }

    pub(super) fn serving(&self) -> Attempt {
        self.serving.start()
    }
}

impl Attempt {
    pub(super) fn finish(mut self, outcome: Outcome) {
        self.outcome = outcome;
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        let counter = match self.outcome {
            Outcome::Completed => &self.counts.completed,
            Outcome::Unserved => &self.counts.unserved,
            Outcome::Failed => &self.counts.failed,
            Outcome::Superseded => &self.counts.superseded,
            Outcome::Cancelled => &self.counts.cancelled,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        self.counts.in_flight.fetch_sub(1, Ordering::Release);
        #[cfg(test)]
        self.counts.changed.notify_waiters();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(super) enum TransferFailure {
    #[error("lacks")]
    Unserved,
    #[error("offset_past_end")]
    OffsetPastEnd,
    #[error("{0}")]
    Failed(&'static str),
    #[error("{0}")]
    Unanswered(&'static str),
    #[error("unbound")]
    Unbound,
    #[error("{0}")]
    Unstored(&'static str),
}

impl From<&'static str> for TransferFailure {
    fn from(reason: &'static str) -> Self {
        Self::Failed(reason)
    }
}

impl TransferFailure {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Unserved => "lacks",
            Self::OffsetPastEnd => "offset_past_end",
            Self::Failed(reason) => reason,
            Self::Unanswered(reason) => reason,
            Self::Unbound => "unbound",
            Self::Unstored(reason) => reason,
        }
    }

    pub(super) fn outcome(self) -> Outcome {
        match self {
            Self::Unserved | Self::OffsetPastEnd | Self::Unbound => Outcome::Unserved,
            Self::Failed(_) | Self::Unanswered(_) | Self::Unstored(_) => Outcome::Failed,
        }
    }

    pub(super) fn miss(self) -> Miss {
        match self {
            Self::Unserved | Self::OffsetPastEnd | Self::Failed(_) => Miss::Refused(self.reason()),
            Self::Unanswered(reason) => Miss::Unasked(reason),
            Self::Unbound => Miss::Unbound,
            Self::Unstored(reason) => Miss::Unstored(reason),
        }
    }
}

#[cfg(test)]
mod tests;
