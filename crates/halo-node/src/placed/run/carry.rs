//! The frames placed programs submitted that their node took, each carried until a block the halo
//! reads holds it: posted again when the head stream comes back, signed again once every block that
//! could hold it was read without it, and let go, each run that submitted it told its fate.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::Refusal;
use abi::chain::{ANCHOR_WINDOW, Preconfirm, SubmissionId};
use chain_frame::frame::Frame;
use node_client::wire::{FactsAsk, Head, MOST_LISTED, TxPlace, TxRange, TxSummary};
use tokio::sync::{oneshot, watch};

use super::{Sent, Served, TARGET, sent, unanswered};

/// What became of an op a run submitted: a block holds it, or why none is known to.
pub(super) type Fate = Result<(), String>;

/// A frame its node took that no block is known to hold yet, with the op it was signed from.
#[derive(Clone)]
pub(super) struct Carried {
    pub(super) frame: Frame,
    pub(super) program: String,
    pub(super) op: Vec<u8>,
}

/// A carried frame and every run that submitted it, each still to be told its fate.
struct Awaited {
    carried: Carried,
    runs: Vec<oneshot::Sender<Fate>>,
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
    pub(super) fn take(&self, carried: Carried, run: oneshot::Sender<Fate>) {
        joined(&mut self.held(), carried, vec![run]);
    }

    fn let_go(&self, id: &SubmissionId, fate: &Fate) {
        let awaited = self.held().remove(id);
        for run in awaited.into_iter().flat_map(|awaited| awaited.runs) {
            let _run_already_open_again = run.send(fate.clone());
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

fn joined(
    held: &mut BTreeMap<SubmissionId, Awaited>,
    carried: Carried,
    runs: Vec<oneshot::Sender<Fate>>,
) {
    let awaited = held.entry(carried.id()).or_insert_with(|| Awaited {
        carried,
        runs: Vec::new(),
    });
    awaited.runs.extend(runs);
}

/// The blocks the carrier has read: the heights read without a gap, and where each frame they held
/// landed, kept one anchor window back from the newest height read.
#[derive(Default)]
struct Read {
    span: Option<Span>,
    landed: HashMap<SubmissionId, u64>,
}

/// Heights read without a gap, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Span {
    from: u64,
    through: u64,
}

/// The heights a head lets the carrier read that it has not read yet, both included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Unread {
    first: u64,
    last: u64,
}

/// What the node answered for a run of heights: the frames they hold, and the lowest height it lists
/// once they were read.
struct Listed {
    txs: Vec<TxSummary>,
    lowest: Option<u64>,
}

impl Read {
    fn unread(&self, head: &Head) -> Option<Unread> {
        let last = head.height.checked_sub(1)?;
        let first = match self.span {
            Some(span) => span.through + 1,
            None => head.height.saturating_sub(ANCHOR_WINDOW),
        };
        let read_already = first > last;
        if read_already {
            return None;
        }
        Some(Unread { first, last })
    }

    fn took(&mut self, unread: Unread, listed: Listed) {
        for tx in &listed.txs {
            self.landed.insert(tx.hash, tx.height);
        }
        let Some(lowest) = listed.lowest else {
            return;
        };
        let read_on_without_a_gap = self.span.filter(|_| lowest <= unread.first);
        let from = match read_on_without_a_gap {
            Some(span) => span.from,
            None => lowest.max(unread.first),
        };
        self.span = Some(Span {
            from,
            through: unread.last,
        });
    }

    fn forget_older_than_a_window(&mut self) {
        let Some(span) = self.span else {
            return;
        };
        let kept_from = span.through.saturating_sub(ANCHOR_WINDOW);
        self.landed.retain(|_, height| *height >= kept_from);
        self.span = Some(Span {
            from: span.from.max(kept_from),
            through: span.through,
        });
    }
}

/// What the blocks read say of a carried frame.
#[derive(Debug, PartialEq, Eq)]
enum Judged {
    /// The block at this height holds it.
    InBlock(u64),
    /// A block that could still hold it is not read yet.
    Landable,
    /// Every block that could hold it was read, and none does.
    InNoBlock,
    /// A block that could have held it is one its node no longer lists.
    Unknown,
}

fn judged(read: &Read, carried: &Carried) -> Judged {
    if let Some(height) = read.landed.get(&carried.id()) {
        return Judged::InBlock(*height);
    }
    let Some(span) = read.span else {
        return Judged::Landable;
    };
    let first_that_could_hold_it = carried.anchored() + 1;
    let last_that_could_hold_it = carried.anchored() + ANCHOR_WINDOW;
    let unread_yet = span.through < last_that_could_hold_it;
    if unread_yet {
        return Judged::Landable;
    }
    let read_whole = span.from <= first_that_could_hold_it;
    match read_whole {
        true => Judged::InNoBlock,
        false => Judged::Unknown,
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

pub(crate) async fn carry_taken(served: &Served) {
    let mut heads = served.newest.subscribe();
    let mut rejoins = served.rejoined.subscribe();
    let mut read = Read::default();
    loop {
        match woke(&mut heads, &mut rejoins).await {
            Woke::Rejoined => resend(served).await,
            Woke::Head(head) => settle(served, &mut read, head).await,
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
        match kept(sent(served.asked("submit", send).await)) {
            Kept::Carrying => resent(&held),
            Kept::Dropped(refusal) => dropped(&served.carrying, &held, &refusal),
        }
    }
}

async fn settle(served: &Served, read: &mut Read, head: Head) {
    if let Some(unread) = read.unread(&head) {
        match listed(served, unread).await {
            Ok(listed) => read.took(unread, listed),
            Err(refusal) => unlisted(unread, &refusal),
        }
    }
    let mut unjudged = Vec::new();
    for held in served.carrying.every() {
        match judged(read, &held) {
            Judged::InBlock(height) => in_block(&served.carrying, &held, height),
            Judged::Landable => {}
            Judged::InNoBlock => resign(served, held, head).await,
            Judged::Unknown => unjudged.push(held),
        }
    }
    unknown(&served.carrying, &unjudged);
    read.forget_older_than_a_window();
}

async fn listed(served: &Served, unread: Unread) -> Result<Listed, Refusal> {
    let mut range = TxRange {
        before: Some(TxPlace {
            height: unread.last + 1,
            position: 0,
        }),
        oldest: unread.first,
        target: None,
        limit: MOST_LISTED,
    };
    let mut txs = Vec::new();
    loop {
        let page = served
            .asked("txs", || served.client.txs(range.clone()))
            .await;
        let page = page.map_err(unanswered)?;
        txs.extend(page.txs);
        let Some(next) = page.next else {
            break;
        };
        range.before = Some(next);
    }
    let lowest_listed = FactsAsk {
        before: None,
        limit: 0,
    };
    let facts = served
        .asked("block_facts", || {
            served.client.block_facts(lowest_listed.clone())
        })
        .await;
    let lowest = facts.map_err(unanswered)?.listed_from;
    Ok(Listed { txs, lowest })
}

async fn resign(served: &Served, held: Carried, head: Head) {
    let frame = served.signed(head, &held.program, held.op.clone());
    let send = || served.client.submit(frame.encode(), Preconfirm::Off);
    match kept(sent(served.asked("submit", send).await)) {
        Kept::Carrying => signed_again(&served.carrying, held, frame),
        Kept::Dropped(refusal) => dropped(&served.carrying, &held, &refusal),
    }
}

fn unlisted(unread: Unread, refusal: &Refusal) {
    tracing::debug!(
        target: TARGET,
        event = "placed_blocks_unread",
        first = unread.first,
        last = unread.last,
        reason = %refusal.reason,
        why = %refusal.sentence,
        "the halo's node did not list the blocks its carrier reads; the next head reads them"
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
            "the node no longer lists a block that could hold an op for {}, so whether it applied is unknown",
            held.program
        );
        carrying.let_go(&held.id(), &Err(lost));
        tracing::debug!(
            target: TARGET,
            event = "placed_submit_unknown",
            to = %held.program,
            frame = %hex::encode(held.id()),
            anchor = held.anchored(),
            "the halo let go of a frame unsigned: its node no longer lists a block that could hold it"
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
        "the halo let go of frames without signing them again: its node no longer lists a block that could hold them, so whether they applied is unknown"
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
