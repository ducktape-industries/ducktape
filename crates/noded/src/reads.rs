//! The node's reads worker, spawned by `run.rs`: it keeps the open `$reads` rows from what each
//! applied block wrote and answers the ones that are this node's turn on the rpc runtime. A reply
//! goes in the frame that answers (`Reply`), or, longer than one piece of the blob store, as a blob
//! beside `Answer`, then `Ready` once the blobs role holds it; an answer whose bytes no member holds
//! is answered again. A read's turn passes to the next validator when a block shows the one before it
//! no longer signs.
mod preparation;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use abi::role::reads::{self, Entry, Op, PreparationRow, PreparationState, Row, State};
use abi::version::Version;
use abi::{BlobId, Origin, Refusal, reason};
use blob::service::Fetched;
use host::{ANCHOR_WINDOW, Layer, ReadsMoved, Responders};
use node::{Frame, Preconfirm, Signing as _};
use state::Writes;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::wire::health::{By, Way};
use crate::{Context, Daemon, Error, Result, offload_waiting};

const TARGET: &str = "ducktape::reads";

type Said = (Op, Option<Framed>);

pub(crate) enum Heard {
    /// A block the writer applied, with everything it wrote.
    Applied { height: u64, writes: Arc<Writes> },
    /// One of this node's asks ended, with the op that answers it, or none as the node stops.
    Answered {
        id: u64,
        bundle: Option<u64>,
        said: Option<Said>,
    },
    /// A look for the bytes of an answer ended: whether a member gave them.
    Sought { id: u64, bundle: u64, held: bool },
}

pub(crate) struct Framed {
    entries: Vec<blob::contract::Entry>,
    framed: Vec<u8>,
}

struct Saying {
    op: Op,
    reply: Option<Framed>,
    frame: Option<Vec<u8>>,
}

#[derive(Default)]
enum Work {
    #[default]
    Unbegun,
    /// A task runs the read, or looks for the bytes of its answer.
    Running(JoinHandle<()>),
    /// The answer's bytes are here, and the blobs role does not hold them yet.
    Held,
    /// No member holds the answer's bytes, so the read is run again.
    Lost,
    /// An op is on its way into a block.
    Saying(Saying),
}

/// This node's work on one open row, for as long as the row waits on the same bundle, or on none.
#[derive(Default)]
struct Slot {
    bundle: Option<u64>,
    work: Work,
}

enum Open {
    /// A read a program asked.
    Read(Row),
    /// A preparation a program asked.
    Preparation(PreparationRow),
}

/// What the blobs role must hold before an answered row is ready.
enum Put<'r> {
    /// The blob of a read's reply.
    Blob(&'r BlobId),
    /// The bundle of a preparation's product.
    Bundle(u64),
}

/// The open rows as of the block `at`, who answers them, and this node's work on its own.
#[derive(Default)]
struct Reading {
    at: Option<u64>,
    open: BTreeMap<u64, Open>,
    responders: Option<Responders>,
    slots: BTreeMap<u64, Slot>,
    unread: u64,
}

pub(crate) fn spawn<E: Context>(
    daemon: Arc<Daemon<E>>,
    rpc: &tokio::runtime::Handle,
    heard: mpsc::UnboundedReceiver<Heard>,
) {
    rpc.spawn(work(daemon, heard));
}

async fn work<E: Context>(daemon: Arc<Daemon<E>>, mut heard: mpsc::UnboundedReceiver<Heard>) {
    let mut reading = Reading::default();
    while let Some(heard) = heard.recv().await {
        match heard {
            Heard::Applied { height, writes } => {
                applied(&daemon, &mut reading, height, &writes).await
            }
            Heard::Answered { id, bundle, said } => {
                if let Some(slot) = reading.slots.get_mut(&id) {
                    slot.answered(bundle, said);
                    send(&daemon, id, slot).await;
                }
            }
            Heard::Sought { id, bundle, held } => {
                let open = reading.open.get(&id);
                if let Some((open, slot)) = open.zip(reading.slots.get_mut(&id)) {
                    slot.sought(bundle, held);
                    begin(&daemon, id, open, slot);
                }
            }
        }
    }
}

async fn applied<E: Context>(
    daemon: &Arc<Daemon<E>>,
    reading: &mut Reading,
    height: u64,
    writes: &Writes,
) {
    let Err(error) = pass(daemon, reading, height, writes).await else {
        reading.unread = 0;
        return;
    };
    reading.unread += 1;
    if reading.unread.is_power_of_two() {
        tracing::warn!(
            target: TARGET,
            event = "reads_unread",
            attempts = reading.unread,
            reason = "reads_query_failed",
            %error,
            "the reads worker could not read the open reads"
        );
    }
}

async fn pass<E: Context>(
    daemon: &Arc<Daemon<E>>,
    reading: &mut Reading,
    height: u64,
    writes: &Writes,
) -> Result<()> {
    let view = daemon.view()?;
    let source = view.source();
    let signed = daemon.votes.heights();
    let viewed = view.tip().height;
    reading.follow(&source, &daemon.identity, &signed, viewed, height, writes)?;
    let now = daemon.now();
    for (id, slot) in &mut reading.slots {
        let Some(open) = reading.open.get(id) else {
            continue;
        };
        slot.waits_on(open.bundle());
        if let Some(put) = open.put()
            && !slot.readying()
        {
            let held = match put {
                Put::Blob(blob) => source.holds(blob, now).await?,
                Put::Bundle(bundle) => source.preparation_held(bundle, now).await?,
            };
            if held {
                slot.say(Op::Ready { id: *id }, None);
            }
        }
        begin(daemon, *id, open, slot);
        send(daemon, *id, slot).await;
    }
    Ok(())
}

fn begin<E: Context>(daemon: &Arc<Daemon<E>>, id: u64, open: &Open, slot: &mut Slot) {
    let task = match (&slot.work, slot.bundle) {
        (Work::Unbegun, Some(bundle)) => seek(daemon, id, bundle, open.blobs()),
        (Work::Unbegun, None) | (Work::Lost, _) => match open {
            Open::Read(row) => ask(daemon, id, slot.bundle, row.clone()),
            Open::Preparation(row) => preparation::ask(daemon, id, slot.bundle, row.clone()),
        },
        (Work::Running(_) | Work::Held | Work::Saying(_), _) => return,
    };
    slot.work = Work::Running(task);
}

impl Open {
    fn made(&self) -> u64 {
        match self {
            Open::Read(row) => row.made,
            Open::Preparation(row) => row.made,
        }
    }

    fn put(&self) -> Option<Put<'_>> {
        match self {
            Open::Read(row) => match &row.state {
                State::Asked => None,
                State::Putting { read, .. } => Some(Put::Blob(&read.entry.id)),
            },
            Open::Preparation(row) => match &row.state {
                PreparationState::Asked => None,
                PreparationState::Putting { bundle, .. } => Some(Put::Bundle(*bundle)),
            },
        }
    }

    fn bundle(&self) -> Option<u64> {
        match self {
            Open::Read(Row {
                state: State::Putting { bundle, .. },
                ..
            })
            | Open::Preparation(PreparationRow {
                state: PreparationState::Putting { bundle, .. },
                ..
            }) => Some(*bundle),
            Open::Read(_) | Open::Preparation(_) => None,
        }
    }

    fn blobs(&self) -> Vec<BlobId> {
        match self {
            Open::Read(Row {
                state: State::Putting { read, .. },
                ..
            }) => vec![read.entry.id],
            Open::Preparation(PreparationRow {
                state: PreparationState::Putting { read, produced, .. },
                ..
            }) => {
                let reply = std::iter::once(&read.entry);
                produced.iter().chain(reply).map(|entry| entry.id).collect()
            }
            Open::Read(_) | Open::Preparation(_) => Vec::new(),
        }
    }
}

impl Slot {
    fn waits_on(&mut self, bundle: Option<u64>) {
        if self.bundle != bundle {
            self.leave();
            self.bundle = bundle;
        }
    }

    fn say(&mut self, op: Op, reply: Option<Framed>) {
        self.leave();
        self.work = Work::Saying(Saying {
            op,
            reply,
            frame: None,
        });
    }

    fn readying(&self) -> bool {
        matches!(&self.work, Work::Saying(saying) if matches!(saying.op, Op::Ready { .. }))
    }

    fn answered(&mut self, bundle: Option<u64>, said: Option<Said>) {
        let asked = matches!(self.work, Work::Running(_)) && self.bundle == bundle;
        if !asked {
            return;
        }
        match said {
            Some((op, reply)) => self.say(op, reply),
            None => self.work = Work::Unbegun,
        }
    }

    fn sought(&mut self, bundle: u64, held: bool) {
        let asked = matches!(self.work, Work::Running(_)) && self.bundle == Some(bundle);
        if asked {
            self.work = match held {
                true => Work::Held,
                false => Work::Lost,
            };
        }
    }

    fn leave(&mut self) {
        if let Work::Running(task) = std::mem::take(&mut self.work) {
            task.abort();
        }
    }
}

impl Saying {
    fn refused(&mut self, refusal: Refusal) {
        self.reply = None;
        match &mut self.op {
            Op::Answer { outcome, .. } => *outcome = Err(refusal),
            Op::PreparedAnswer { outcome, .. } => *outcome = Err(refusal),
            Op::Reply { id, at, .. } => {
                self.op = Op::Answer {
                    id: *id,
                    at: *at,
                    outcome: Err(refusal),
                }
            }
            Op::Read { .. } | Op::Ready { .. } | Op::Prepare { .. } => {}
        }
    }
}

impl Reading {
    fn follow<E: Context>(
        &mut self,
        source: &host::Source<'_, E>,
        identity: &[u8],
        signed: &BTreeMap<Vec<u8>, u64>,
        viewed: u64,
        height: u64,
        writes: &Writes,
    ) -> Result<()> {
        let behind = self.at.is_none_or(|at| at.saturating_add(1) < height);
        if behind {
            self.seed(source, viewed)?;
        }
        let next = self.at.and_then(|at| at.checked_add(1)) == Some(height);
        let moved = match next {
            true => Some(ReadsMoved::of(writes)?),
            false => None,
        };
        let reseated = moved.as_ref().is_some_and(|moved| moved.reseated);
        let at = match next {
            true => height,
            false => self.at.unwrap_or(height),
        };
        let answering = at.saturating_add(1);
        let seated = self
            .responders
            .as_ref()
            .is_some_and(|responders| responders.answer_at(answering));
        let reassigned = reseated || !seated;
        let responders = match reassigned {
            true => Some(source.responders(answering)?),
            false => None,
        };
        if let Some(moved) = moved {
            self.note(moved, height);
        }
        if let Some(responders) = responders {
            self.responders = responders;
        }
        self.assign(identity, signed, at);
        Ok(())
    }

    fn seed<E: Context>(&mut self, source: &host::Source<'_, E>, viewed: u64) -> Result<()> {
        let reads = source.reads()?;
        let preparations = source.preparations()?;
        let reads = reads.into_iter().map(|(id, row)| (id, Open::Read(row)));
        let preparations = preparations
            .into_iter()
            .map(|(id, row)| (id, Open::Preparation(row)));
        self.open = reads.chain(preparations).collect();
        self.at = Some(viewed);
        self.responders = None;
        Ok(())
    }

    fn note(&mut self, moved: ReadsMoved, height: u64) {
        let reads = moved
            .reads
            .into_iter()
            .map(|(id, row)| (id, row.map(Open::Read)));
        let preparations = moved
            .preparations
            .into_iter()
            .map(|(id, row)| (id, row.map(Open::Preparation)));
        let rows: Vec<(u64, Option<Open>)> = reads.chain(preparations).collect();
        for (id, _) in &rows {
            self.open.remove(id);
        }
        for (id, row) in rows {
            if let Some(open) = row {
                self.open.insert(id, open);
            }
        }
        self.at = Some(height);
    }

    fn assign(&mut self, identity: &[u8], signed: &BTreeMap<Vec<u8>, u64>, at: u64) {
        let mut let_go: Vec<u64> = self.slots.keys().copied().collect();
        let_go.retain(|id| !self.open.contains_key(id));
        let mut taken = Vec::new();
        for (id, open) in &self.open {
            let answerers = self.answerers(*id, open);
            let Some(turn) = answerers.iter().position(|key| *key == identity) else {
                let_go.push(*id);
                continue;
            };
            let mut before = answerers.iter().take(turn);
            if before.all(|key| fell_silent(signed.get(*key), at)) {
                taken.push(*id);
            }
        }
        for id in let_go {
            self.release(id);
        }
        for id in taken {
            self.slots.entry(id).or_default();
        }
    }

    fn answerers(&self, id: u64, open: &Open) -> Vec<&[u8]> {
        let Some(responders) = &self.responders else {
            return Vec::new();
        };
        match open {
            Open::Read(_) => responders.readers(id, open.made()),
            Open::Preparation(_) => responders.preparers(id, open.made()),
        }
    }

    fn release(&mut self, id: u64) {
        if let Some(mut slot) = self.slots.remove(&id) {
            slot.leave();
        }
    }
}

fn fell_silent(signed: Option<&u64>, at: u64) -> bool {
    signed.is_none_or(|signed| signed.saturating_add(1) < at)
}

fn seek<E: Context>(
    daemon: &Arc<Daemon<E>>,
    id: u64,
    bundle: u64,
    blobs: Vec<BlobId>,
) -> JoinHandle<()> {
    let seeker = daemon.clone();
    tokio::spawn(async move {
        let mut held = true;
        for blob in blobs {
            held = held && here(&seeker, blob).await;
        }
        let _ = seeker.reads.send(Heard::Sought { id, bundle, held });
    })
}

async fn here<E: Context>(daemon: &Daemon<E>, blob: BlobId) -> bool {
    let fetched = daemon.blobs.fetch_held(blob, halo::Class::Client).await;
    fetched == Fetched::Landed
}

/// What fetches the blobs a read waits at.
struct Here<E: Context>(Arc<Daemon<E>>);

impl<E: Context> host::Brings for Here<E> {
    fn brings(&self, id: BlobId) -> host::Bringing<'_> {
        Box::pin(here(&self.0, id))
    }
}

fn ask<E: Context>(
    daemon: &Arc<Daemon<E>>,
    id: u64,
    bundle: Option<u64>,
    row: Row,
) -> JoinHandle<()> {
    tracing::debug!(target: TARGET, event = "read_asked", id, program = %row.target);
    let reader = daemon.clone();
    tokio::spawn(async move {
        let said = said(&reader, id, row).await;
        let _ = reader.reads.send(Heard::Answered { id, bundle, said });
    })
}

async fn said<E: Context>(daemon: &Arc<Daemon<E>>, id: u64, row: Row) -> Option<Said> {
    let at = daemon.view().ok()?.tip().height;
    let mut brought = BTreeSet::new();
    loop {
        let error = match answer(daemon, id, row.clone()).await {
            Ok(said) => return Some(said),
            Err(Error::Stopped) => return None,
            Err(error) => error,
        };
        if let Error::Host(host::Error::BlobUnavailable(blob)) = &error
            && brought.insert(*blob)
            && here(daemon, *blob).await
        {
            continue;
        }
        let outcome = Err(unrun(id, &error));
        return Some((Op::Answer { id, at, outcome }, None));
    }
}

fn unrun(id: u64, error: &Error) -> Refusal {
    tracing::warn!(
        target: TARGET,
        event = "read_unrun",
        id,
        reason = "node_failed",
        %error,
        "the node could not run a read, and answers with why"
    );
    let failed = format!("the validator that ran the read failed: {error}");
    Refusal::new(reason::CORRUPT, failed)
}

async fn answer<E: Context>(daemon: &Arc<Daemon<E>>, id: u64, row: Row) -> Result<Said> {
    let view = daemon.view()?;
    let at = view.tip().height;
    let next_block = at.saturating_add(1);
    let replies = view.source().runs(next_block, Version::Replied);
    let time = daemon.now();
    let Row {
        requester,
        target,
        query,
        ..
    } = row;
    let queried = crate::placing::with_bodies(&daemon.blobs, offload_waiting, |lent| {
        let (view, target, query) = (view.clone(), target.clone(), query.clone());
        let (here, requester) = (Here(daemon.clone()), requester.clone());
        let hears = view.asking.of(By::Program, Way::Once);
        async move {
            let source = view.source().bringing(&here).heard_by(&hears);
            let origin = Origin::Program(source.runs_as(&requester, at).to_owned());
            source
                .read_for_program(&lent, Layer::Confirmed, time, origin, &target, query)
                .await
        }
    });
    let queried = match queried.await? {
        Ok(queried) => queried,
        Err(refusal) => return Ok(refused(id, at, refusal)),
    };
    match queried.answer {
        Ok(reply) => given(id, at, reply, replies),
        Err(refusal) => Ok(refused(id, at, refusal)),
    }
}

fn refused(id: u64, at: u64, refusal: Refusal) -> Said {
    let outcome = Err(refusal);
    (Op::Answer { id, at, outcome }, None)
}

fn given(id: u64, at: u64, body: Vec<u8>, replies: bool) -> Result<Said> {
    let one_piece = body.len() as u64 <= blob::FRAME_BYTES;
    let in_the_frame = replies && one_piece;
    if in_the_frame {
        return Ok((Op::Reply { id, at, body }, None));
    }
    let framed = match blob::frame(reads::KIND, &body) {
        Ok(framed) => framed,
        Err(refusal) => return Ok(refused(id, at, refusal)),
    };
    let entry = blob::contract::Entry::of(&framed)
        .ok_or_else(|| Error::Corrupt("a framed reply names no blob".into()))?;
    let outcome = Ok(Entry {
        id: entry.id,
        len: entry.len,
        kind: entry.kind.clone(),
    });
    let reply = Framed {
        entries: vec![entry],
        framed,
    };
    Ok((Op::Answer { id, at, outcome }, Some(reply)))
}

fn sign<E: Context>(daemon: &Daemon<E>, op: &Op) -> Result<(Vec<u8>, u64)> {
    let view = daemon.view()?;
    let anchor = view.tip();
    let frame = Frame::sign(
        &daemon.key,
        &daemon.descriptor.id(),
        anchor,
        None,
        reads::PROGRAM,
        abi::encode(op),
    );
    let last_landing = anchor.height.saturating_add(ANCHOR_WINDOW);
    Ok((frame.encode(), last_landing))
}

async fn staged<E: Context>(
    daemon: &Daemon<E>,
    reply: Option<&Framed>,
    last_landing: u64,
) -> std::result::Result<Option<blob::service::Staged>, Refusal> {
    let Some(Framed { entries, framed }) = reply else {
        return Ok(None);
    };
    let staged = daemon
        .blobs
        .stage(entries, &mut framed.as_slice(), last_landing)
        .await?;
    Ok(Some(staged))
}

fn unstage(staged: Option<blob::service::Staged>) {
    if let Some(staged) = staged {
        staged.refused();
    }
}

async fn send<E: Context>(daemon: &Daemon<E>, id: u64, slot: &mut Slot) {
    let Work::Saying(saying) = &mut slot.work else {
        return;
    };
    let (frame, staged) = match saying.frame.take() {
        Some(frame) => (frame, None),
        None => {
            let (frame, last_landing) = match sign(daemon, &saying.op) {
                Ok(signed) => signed,
                Err(error) => {
                    tracing::debug!(
                        target: TARGET,
                        event = "read_unsigned",
                        id,
                        reason = "node_stopped",
                        %error,
                        "the reads worker could not anchor a frame"
                    );
                    return;
                }
            };
            match staged(daemon, saying.reply.as_ref(), last_landing).await {
                Ok(staged) => (frame, staged),
                Err(refusal) => {
                    untaken(id, saying, refusal);
                    return;
                }
            }
        }
    };
    let taken = daemon.submit(frame.clone(), Preconfirm::Off).await;
    match taken {
        Ok(Ok(_)) => saying.frame = Some(frame),
        Ok(Err(refusal)) if refusal.reason == reason::DUPLICATE => saying.frame = Some(frame),
        Ok(Err(refusal)) => {
            unstage(staged);
            untaken(id, saying, refusal);
        }
        Err(error) => tracing::warn!(
            target: TARGET,
            event = "read_untaken",
            id,
            reason = "node_failed",
            %error,
            "the node failed to take a reads frame; it is sent again next block"
        ),
    }
}

fn untaken(id: u64, saying: &mut Saying, refusal: Refusal) {
    if refusal.reason == reason::ANCHOR {
        return;
    }
    tracing::warn!(
        target: TARGET,
        event = "read_refused",
        id,
        reason = %refusal.reason,
        sentence = %refusal.sentence,
        "the node refused a reads frame of its own, and says so in the next one"
    );
    saying.refused(refusal);
}

#[cfg(test)]
mod tests;
