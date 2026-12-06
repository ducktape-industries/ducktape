//! The frames placed programs submitted that their node took, each carried until a block holds
//! it: posted again when the head stream comes back, signed again once no block can carry it.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::Refusal;
use abi::chain::{ANCHOR_WINDOW, Preconfirm, SubmissionId};
use chain_frame::frame::Frame;
use node_client::wire::{Head, Located};
use tokio::sync::watch;

use super::{Sent, Served, TARGET, carried, sent};

/// A frame its node took that no block is known to hold yet, with the op it was signed from.
#[derive(Clone)]
pub(super) struct Carried {
    pub(super) frame: Frame,
    pub(super) program: String,
    pub(super) op: Vec<u8>,
}

impl Carried {
    fn id(&self) -> SubmissionId {
        self.frame.body.submission().id()
    }

    fn landable_through(&self) -> u64 {
        self.frame.body.submission().anchor.height + ANCHOR_WINDOW
    }
}

/// The frames a halo carries, by submission id.
#[derive(Default)]
pub(crate) struct Carrying {
    frames: Mutex<BTreeMap<SubmissionId, Carried>>,
}

impl Carrying {
    pub(super) fn take(&self, carried: Carried) {
        self.held().insert(carried.id(), carried);
    }

    fn let_go(&self, id: &SubmissionId) {
        self.held().remove(id);
    }

    fn every(&self) -> Vec<Carried> {
        self.held().values().cloned().collect()
    }

    fn unlandable_at(&self, head: &Head) -> Vec<Carried> {
        let no_block_can_carry = |carried: &&Carried| head.height > carried.landable_through();
        self.held().values().filter(no_block_can_carry).cloned().collect()
    }

    fn held(&self) -> MutexGuard<'_, BTreeMap<SubmissionId, Carried>> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What wakes the carrier.
enum Woke {
    /// The head stream heard its first head since it was subscribed.
    Rejoined,
    /// A newer head.
    Head(Head),
    /// A change that told no head.
    Unheaded,
    /// The halo's head senders are gone.
    Closed,
}

/// What became of a carried frame posted or signed again.
enum Kept {
    /// Its node took it, holds it already, or found its anchor aged: it stays carried.
    Carrying,
    /// Its node refused it for another reason.
    Dropped(Refusal),
}

/// What the lookup of a carried frame says once no block can carry it any more.
enum Settled {
    /// The block at this height carries it.
    InBlock(u64),
    /// No block carries it.
    InNoBlock,
    /// The node refused the lookup.
    Unread(Refusal),
}

pub(crate) async fn carry_taken(served: &Served) {
    let mut heads = served.newest.subscribe();
    let mut rejoins = served.rejoined.subscribe();
    loop {
        match woke(&mut heads, &mut rejoins).await {
            Woke::Rejoined => resend(served).await,
            Woke::Head(head) => settle(served, head).await,
            Woke::Unheaded => continue,
            Woke::Closed => return,
        }
    }
}

async fn woke(
    heads: &mut watch::Receiver<Option<Head>>,
    rejoins: &mut watch::Receiver<u64>,
) -> Woke {
    tokio::select! {
        rejoined = rejoins.changed() => match rejoined {
            Ok(()) => Woke::Rejoined,
            Err(_) => Woke::Closed,
        },
        changed = heads.changed() => match changed {
            Ok(()) => told(*heads.borrow_and_update()),
            Err(_) => Woke::Closed,
        },
    }
}

fn told(head: Option<Head>) -> Woke {
    match head {
        Some(head) => Woke::Head(head),
        None => Woke::Unheaded,
    }
}

fn kept(sent: Sent) -> Kept {
    match sent {
        Sent::Landed => Kept::Carrying,
        Sent::AgedOut => Kept::Carrying,
        Sent::Refused(refusal) => Kept::Dropped(refusal),
    }
}

fn settled(located: Result<Option<Located>, Refusal>) -> Settled {
    match located {
        Ok(Some(located)) => Settled::InBlock(located.height),
        Ok(None) => Settled::InNoBlock,
        Err(refusal) => Settled::Unread(refusal),
    }
}

async fn resend(served: &Served) {
    for held in served.carrying.every() {
        let send = || served.client.submit(held.frame.encode(), Preconfirm::Off);
        match kept(sent(served.asked("submit", send).await)) {
            Kept::Carrying => resent(&held),
            Kept::Dropped(refusal) => dropped(served, &held, &refusal),
        }
    }
}

async fn settle(served: &Served, head: Head) {
    for held in served.carrying.unlandable_at(&head) {
        match settled(carried(served, &held.frame).await) {
            Settled::InBlock(height) => in_block(served, &held, height),
            Settled::InNoBlock => resign(served, held, head).await,
            Settled::Unread(refusal) => dropped(served, &held, &refusal),
        }
    }
}

async fn resign(served: &Served, held: Carried, head: Head) {
    let frame = served.signed(head, &held.program, held.op.clone());
    let send = || served.client.submit(frame.encode(), Preconfirm::Off);
    match kept(sent(served.asked("submit", send).await)) {
        Kept::Carrying => signed_again(served, held, frame),
        Kept::Dropped(refusal) => dropped(served, &held, &refusal),
    }
}

fn in_block(served: &Served, held: &Carried, height: u64) {
    served.carrying.let_go(&held.id());
    tracing::debug!(
        target: TARGET,
        event = "placed_submit_carried",
        to = %held.program,
        frame = %hex::encode(held.id()),
        height,
        "a block carries a frame the halo submitted"
    );
}

fn resent(held: &Carried) {
    tracing::debug!(
        target: TARGET,
        event = "placed_submit_resent",
        to = %held.program,
        frame = %hex::encode(held.id()),
        "the halo posted a frame it carries to its node again"
    );
}

fn signed_again(served: &Served, held: Carried, frame: Frame) {
    served.carrying.let_go(&held.id());
    let again = Carried {
        frame,
        program: held.program,
        op: held.op,
    };
    tracing::debug!(
        target: TARGET,
        event = "placed_submit_resigned",
        to = %again.program,
        was = %hex::encode(held.frame.body.submission().id()),
        frame = %hex::encode(again.id()),
        "no block carried a frame the halo submitted, so it signed its op again"
    );
    served.carrying.take(again);
}

fn dropped(served: &Served, held: &Carried, refusal: &Refusal) {
    served.carrying.let_go(&held.id());
    tracing::warn!(
        target: TARGET,
        event = "placed_submit_dropped",
        to = %held.program,
        frame = %hex::encode(held.id()),
        reason = %refusal.reason,
        why = %refusal.sentence,
        "the halo let go of a frame it carried, refused"
    );
}
