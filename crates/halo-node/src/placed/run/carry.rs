//! The frames placed programs submitted that their node took, each looked up by its own hash at a
//! new head and carried until a block holds it: posted again when the head stream comes back, signed
//! again once no block that could hold it does, and let go, each run that submitted it told its fate.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::Refusal;
use abi::chain::{Preconfirm, SubmissionId};
use chain_frame::frame::Frame;
use node_client::wire::Head;
use tokio::sync::{oneshot, watch};

use super::{Placing, Sent, Served, TARGET, sent};
use crate::placed::counting::Asking;

/// What became of an op a run submitted: a block holds it, or why none is known to.
pub(super) type Fate = Result<(), String>;

/// A frame its node took that no block is known to hold yet, with the op it was signed from.
#[derive(Clone)]
pub(super) struct Carried {
    pub(super) frame: Frame,
    pub(super) program: String,
    pub(super) op: Vec<u8>,
}

/// A run that submitted a frame, still to be told its fate, and its op's wait for a block, which goes on
/// without the run.
pub(super) struct Submitter {
    pub(super) run: oneshot::Sender<Fate>,
    pub(super) landing: Asking,
}

impl Submitter {
    fn told(self, fate: &Fate) {
        self.landing.answered(fate.is_err());
        let _run_already_open_again = self.run.send(fate.clone());
    }
}

/// A carried frame and every run that submitted it.
struct Awaited {
    carried: Carried,
    runs: Vec<Submitter>,
}

impl Carried {
    fn id(&self) -> SubmissionId {
        self.frame.body.submission().id()
    }

    fn anchored(&self) -> u64 {
        self.frame.body.submission().anchor.height
    }
}

/// The frames a halo carries, by submission id.
#[derive(Default)]
pub(crate) struct Carrying {
    frames: Mutex<BTreeMap<SubmissionId, Awaited>>,
}

impl Carrying {
    pub(super) fn take(&self, carried: Carried, run: Submitter) {
        joined(&mut self.held(), carried, vec![run]);
    }

    fn let_go(&self, id: &SubmissionId, fate: &Fate) {
        let awaited = self.held().remove(id);
        for run in awaited.into_iter().flat_map(|awaited| awaited.runs) {
            run.told(fate);
        }
    }

    fn signed_again(&self, was: &SubmissionId, again: Carried) {
        let mut held = self.held();
        let awaited = held.remove(was);
        let runs = awaited.map(|awaited| awaited.runs).unwrap_or_default();
        joined(&mut held, again, runs);
    }

    fn every(&self) -> Vec<Carried> {
        let held = self.held();
        held.values().map(|held| held.carried.clone()).collect()
    }

    fn held(&self) -> MutexGuard<'_, BTreeMap<SubmissionId, Awaited>> {
        self.frames.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn joined(held: &mut BTreeMap<SubmissionId, Awaited>, carried: Carried, runs: Vec<Submitter>) {
    let awaited = held.entry(carried.id()).or_insert_with(|| Awaited {
        carried,
        runs: Vec::new(),
    });
    awaited.runs.extend(runs);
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

async fn resend(served: &Served) {
    for held in served.carrying.every() {
        let send = || served.client.submit(held.frame.encode(), Preconfirm::Off);
        match kept(sent(served.posted(send).await)) {
            Kept::Carrying => resent(&held),
            Kept::Dropped(refusal) => dropped(&served.carrying, &held, &refusal),
        }
    }
}

async fn settle(served: &Served, head: Head) {
    let placed = |held: &Carried| {
        let frame = held.frame.clone();
        async move { served.placed(&served.client, &frame, head.height).await }
    };
    let mut unjudged = Vec::new();
    for (held, placing) in placed_each(served.carrying.every(), placed).await {
        match placing {
            Ok(Placing::InBlock(located)) => in_block(&served.carrying, &held, located.height),
            Ok(Placing::Landable) => {}
            Ok(Placing::InNoBlock) => resign(served, held, head).await,
            Ok(Placing::Unknown(_)) => unjudged.push(held),
            Err(refusal) => unplaced(&held, &refusal),
        }
    }
    unknown(&served.carrying, &unjudged);
}

async fn placed_each<P>(
    carried: Vec<Carried>,
    placed: impl Fn(&Carried) -> P,
) -> Vec<(Carried, Result<Placing, Refusal>)>
where
    P: Future<Output = Result<Placing, Refusal>>,
{
    let mut placings = Vec::with_capacity(carried.len());
    for held in carried {
        let placing = placed(&held).await;
        placings.push((held, placing));
    }
    placings
}

async fn resign(served: &Served, held: Carried, head: Head) {
    let frame = served.signed(head, &held.program, held.op.clone());
    let send = || served.client.submit(frame.encode(), Preconfirm::Off);
    match kept(sent(served.posted(send).await)) {
        Kept::Carrying => signed_again(&served.carrying, held, frame),
        Kept::Dropped(refusal) => dropped(&served.carrying, &held, &refusal),
    }
}

fn unplaced(held: &Carried, refusal: &Refusal) {
    tracing::debug!(
        target: TARGET,
        event = "placed_submit_unplaced",
        to = %held.program,
        frame = %hex::encode(held.id()),
        reason = %refusal.reason,
        why = %refusal.sentence,
        "the halo's node did not say whether a block holds a frame the halo carries; the next head asks again"
    );
}

fn in_block(carrying: &Carrying, held: &Carried, height: u64) {
    carrying.let_go(&held.id(), &Ok(()));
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

fn signed_again(carrying: &Carrying, held: Carried, frame: Frame) {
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
    carrying.signed_again(&held.frame.body.submission().id(), again);
}

fn unknown(carrying: &Carrying, unjudged: &[Carried]) {
    for held in unjudged {
        let lost = format!(
            "the node cannot say whether a block holds an op for {}, so whether it applied is unknown",
            held.program
        );
        carrying.let_go(&held.id(), &Err(lost));
        tracing::debug!(
            target: TARGET,
            event = "placed_submit_unknown",
            to = %held.program,
            frame = %hex::encode(held.id()),
            anchor = held.anchored(),
            "the halo let go of a frame unsigned: its node cannot say whether a block holds it"
        );
    }
    let none_let_go = unjudged.is_empty();
    if none_let_go {
        return;
    }
    tracing::warn!(
        target: TARGET,
        event = "placed_submits_unknown",
        frames = unjudged.len(),
        "the halo let go of frames without signing them again: its node cannot say whether a block holds them, so whether they applied is unknown"
    );
}

fn dropped(carrying: &Carrying, held: &Carried, refusal: &Refusal) {
    let lost = format!(
        "the node refused an op for {}: {}",
        held.program, refusal.sentence
    );
    carrying.let_go(&held.id(), &Err(lost));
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
