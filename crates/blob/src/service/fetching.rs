// One blob a caller waits for. Each round asks the members, then the source the caller names, and a
// round that missed rests until an event changes why: a member's link or lane, this node's store, an
// upload, the source, or, past one that did not answer, the network going on. A landing ends it.

use std::sync::Arc;

use abi::BlobId;
use halo::{Class, Links, Medium};
use tokio::sync::watch;

use super::{Fetched, Inner, Missed, Source, Sourced};
use crate::Blobs;
use crate::contract::Entry;

pub struct Fetching<'a, S, M: Medium = Arc<Links>> {
    inner: &'a Arc<Inner<M>>,
    id: BlobId,
    class: Class,
    declared: Option<Entry>,
    source: Option<&'a S>,
    source_failed: bool,
    source_moves: Option<watch::Receiver<u64>>,
    stored: watch::Receiver<()>,
    number: u64,
    rounds: u64,
}

impl<S, M: Medium> Drop for Fetching<'_, S, M> {
    fn drop(&mut self) {
        self.inner.state().wanted.fetched(self.number);
    }
}

impl<'a, S: Source, M: Medium> Fetching<'a, S, M> {
    pub(super) fn begun(
        inner: &'a Arc<Inner<M>>,
        id: BlobId,
        class: Class,
        source: Option<&'a S>,
    ) -> Fetching<'a, S, M> {
        Fetching {
            inner,
            id,
            class,
            declared: inner.declared(&id),
            source,
            source_failed: false,
            source_moves: source.map(S::moves),
            stored: inner.store.stored(),
            number: inner.state().wanted.fetching(id),
            rounds: 0,
        }
    }

    pub async fn landed(mut self) {
        while self.next().await == Fetched::Unheld {}
    }

    pub async fn again(&mut self) -> Fetched {
        self.inner.state().wanted.wake_fetch(self.number);
        self.next().await
    }

    pub async fn next(&mut self) -> Fetched {
        loop {
            if self.rested().await == Rested::Landed {
                return Fetched::Landed;
            }
            if let Some(fetched) = self.asked().await {
                return fetched;
            }
        }
    }

    async fn rested(&mut self) -> Rested {
        let inner = self.inner;
        loop {
            let work = inner.work.notified();
            tokio::pin!(work);
            work.as_mut().enable();
            self.stored.borrow_and_update();
            let landed = matches!(inner.store.has(&self.id), Ok(true));
            if landed {
                return Rested::Landed;
            }
            let rests = inner.state().wanted.fetch_rests(self.number);
            if !rests {
                return Rested::Due;
            }
            let source_moves = match self.source_failed {
                true => self.source_moves.as_mut(),
                false => None,
            };
            tokio::select! {
                () = work => {}
                () = changed(Some(&mut self.stored)) => {}
                () = changed(source_moves) => return Rested::Due,
            }
        }
    }

    async fn asked(&mut self) -> Option<Fetched> {
        let id = self.id;
        self.inner.state().wanted.fetch_pulled(self.number);
        self.source_failed = false;
        if let Some(moves) = &mut self.source_moves {
            moves.borrow_and_update();
        }
        let adopter = self.inner.clone();
        let adopted = tokio::task::spawn_blocking(move || adopter.adopt_staged(&id)).await;
        let staged = adopted.unwrap_or(false);
        let landed = staged && matches!(self.inner.store.has(&id), Ok(true));
        if landed {
            return Some(Fetched::Landed);
        }
        let round = self.inner.round(&id, self.declared.as_ref(), self.class);
        let Err(missed) = round.await else {
            return Some(Fetched::Landed);
        };
        self.rounds += 1;
        let answered = self.sourced(&missed).await;
        self.inner
            .state()
            .wanted
            .fetch_missed(self.number, missed.clone(), self.source_failed);
        match (answered, missed) {
            (Answered::Landed, _) => Some(Fetched::Landed),
            (Answered::Failed, _) => None,
            (Answered::Lacks, Missed::Unheld | Missed::Unreached(_) | Missed::Unanswered(_)) => {
                Some(Fetched::Unheld)
            }
            (Answered::Lacks, Missed::Unlaned | Missed::Unstored) => None,
        }
    }

    async fn sourced(&mut self, missed: &Missed) -> Answered {
        let (id, rounds, reason) = (self.id, self.rounds, missed.reason());
        let worth_a_line = rounds.is_power_of_two();
        if worth_a_line {
            tracing::warn!(target: "ducktape::blob", event = "blob_unfetched", ?id, attempts = rounds, reason, "no member gave a blob this node needs; it asks again once a member, its own store or the source changes, or the network goes on");
        }
        let Some(source) = self.source else {
            return Answered::Lacks;
        };
        let unsourced = match self.inner.sourced(id, self.class, source).await {
            Ok(Sourced::Given) => {
                tracing::error!(target: "ducktape::blob", event = "blob_from_source", ?id, attempts = rounds, reason, "no member gave a blob this node needs over halo, so it took the blob from its source: halo does not reach the members");
                return Answered::Landed;
            }
            Ok(Sourced::Elsewhere) => return Answered::Landed,
            Ok(Sourced::Lacks) => return Answered::Lacks,
            Err(unsourced) => unsourced,
        };
        self.source_failed = true;
        if worth_a_line {
            tracing::warn!(target: "ducktape::blob", event = "blob_unsourced", ?id, attempts = rounds, reason = unsourced, "the source did not give a blob this node needs either");
        }
        Answered::Failed
    }
}

#[derive(PartialEq, Eq)]
enum Rested {
    Landed,
    Due,
}

/// What the source answered after a round no member gave the blob in.
enum Answered {
    Landed,
    Lacks,
    Failed,
}

pub(super) async fn held(store: &Blobs, id: &BlobId) {
    let mut stored = store.stored();
    loop {
        stored.borrow_and_update();
        let landed = matches!(store.has(id), Ok(true));
        if landed {
            return;
        }
        changed(Some(&mut stored)).await;
    }
}

async fn changed<T>(watched: Option<&mut watch::Receiver<T>>) {
    let Some(watched) = watched else {
        return std::future::pending().await;
    };
    let closed = watched.changed().await.is_err();
    if closed {
        std::future::pending::<()>().await;
    }
}
