//! The node's reads worker: it keeps the open `$reads` rows from what each applied block wrote and
//! answers the ones that are this node's turn on the rpc runtime, each reply put as a blob, with
//! `Answer`, then `Ready` once the blobs role holds that blob. A read's turn passes to the next
//! validator when a block shows the one before it no longer signs. Spawned by `run.rs`.
mod preparation;

use std::collections::BTreeMap;
use std::sync::Arc;

use abi::role::reads::{self, Entry, Op, PreparationRow, PreparationState, Row, State};
use abi::{BlobId, Origin, Refusal, reason};
use host::{ANCHOR_WINDOW, Layer, ReadsMoved, Responders};
use node::{Frame, Preconfirm, Signing as _, Source, Taken};
use state::Writes;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{Context, Daemon, Error, Result, offload};

const TARGET: &str = "ducktape::reads";

type Answered = (u64, Option<(Op, Option<Framed>)>);

pub(crate) enum Heard {
    /// A block the writer applied, with everything it wrote.
    Applied { height: u64, writes: Arc<Writes> },
    /// One of this node's asks ended, with the op that answers it.
    Answered(Answered),
}

pub(crate) struct Framed {
    entries: Vec<blob::contract::Entry>,
    framed: Vec<u8>,
}

#[derive(Default)]
struct Slot {
    asking: Option<JoinHandle<()>>,
    op: Option<Op>,
    reply: Option<Framed>,
    frame: Option<Vec<u8>>,
    refused: bool,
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
            Heard::Answered(answered) => took(&daemon, &mut reading.slots, answered).await,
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

async fn took<E: Context>(daemon: &Daemon<E>, slots: &mut BTreeMap<u64, Slot>, heard: Answered) {
    let (id, answer) = heard;
    let Some(slot) = slots.get_mut(&id) else {
        return;
    };
    slot.asking = None;
    let (op, reply) = answer.unzip();
    slot.op = op;
    slot.reply = reply.flatten();
    slot.frame = None;
    send(daemon, id, slot).await;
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
        let Some(put) = open.put() else {
            asked(daemon, *id, open, slot);
            send(daemon, *id, slot).await;
            continue;
        };
        let readied = matches!(slot.op, Some(Op::Ready { .. }));
        if !readied {
            let held = match put {
                Put::Blob(blob) => source.holds(blob, now).await?,
                Put::Bundle(bundle) => source.preparation_held(bundle, now).await?,
            };
            if !held {
                continue;
            }
            slot.ready(*id);
        }
        send(daemon, *id, slot).await;
    }
    Ok(())
}

fn asked<E: Context>(daemon: &Arc<Daemon<E>>, id: u64, open: &Open, slot: &mut Slot) {
    let idle = slot.asking.is_none() && slot.op.is_none();
    if !idle {
        return;
    }
    slot.asking = Some(match open {
        Open::Read(row) => ask(daemon, id, row.clone()),
        Open::Preparation(row) => preparation::ask(daemon, id, row.clone()),
    });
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
}

impl Slot {
    fn ready(&mut self, id: u64) {
        self.op = Some(Op::Ready { id });
        self.reply = None;
        self.frame = None;
        self.refused = false;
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
        let Some(slot) = self.slots.remove(&id) else {
            return;
        };
        if let Some(asking) = slot.asking {
            asking.abort();
        }
    }
}

fn fell_silent(signed: Option<&u64>, at: u64) -> bool {
    signed.is_none_or(|signed| signed.saturating_add(1) < at)
}

fn ask<E: Context>(daemon: &Arc<Daemon<E>>, id: u64, row: Row) -> JoinHandle<()> {
    tracing::debug!(target: TARGET, event = "read_asked", id, program = %row.target);
    let reader = daemon.clone();
    tokio::spawn(async move {
        let answered = match answer(&reader, row).await {
            Ok((at, outcome, reply)) => Some((Op::Answer { id, at, outcome }, reply)),
            Err(error) => {
                tracing::warn!(
                    target: TARGET,
                    event = "read_unrun",
                    id,
                    reason = "node_failed",
                    %error,
                    "the node could not run a read; it asks again next block"
                );
                None
            }
        };
        let _ = reader.reads.send(Heard::Answered((id, answered)));
    })
}

async fn answer<E: Context>(
    daemon: &Daemon<E>,
    row: Row,
) -> Result<(u64, std::result::Result<Entry, Refusal>, Option<Framed>)> {
    let view = daemon.view()?;
    let at = view.tip().height;
    let time = daemon.now();
    let Row {
        requester,
        target,
        query,
        ..
    } = row;
    let program = target.clone();
    let queried = offload(move || {
        let source = view.source();
        let origin = Origin::Program(requester);
        tokio::runtime::Handle::current().block_on(source.queried(
            Layer::Confirmed,
            time,
            origin,
            &program,
            query,
        ))
    })
    .await??;
    let _ = daemon.queried.send(crate::census::Queried {
        program: target,
        fuel: queried.fuel,
        ran_out: queried.ran_out,
    });
    let reply = match queried.answer {
        Ok(reply) => reply,
        Err(refusal) => return Ok((at, Err(refusal), None)),
    };
    let framed = match blob::frame(reads::KIND, &reply) {
        Ok(framed) => framed,
        Err(refusal) => return Ok((at, Err(refusal), None)),
    };
    let entry = blob::contract::Entry::of(&framed)
        .ok_or_else(|| Error::Corrupt("a framed reply names no blob".into()))?;
    let read = Entry {
        id: entry.id,
        len: entry.len,
        kind: entry.kind.clone(),
    };
    Ok((
        at,
        Ok(read),
        Some(Framed {
            entries: vec![entry],
            framed,
        }),
    ))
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
    let Some(op) = &slot.op else {
        return;
    };
    if slot.refused {
        return;
    }
    let (frame, staged) = match slot.frame.take() {
        Some(frame) => (frame, None),
        None => {
            let (frame, last_landing) = match sign(daemon, op) {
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
            match staged(daemon, slot.reply.as_ref(), last_landing).await {
                Ok(staged) => (frame, staged),
                Err(refusal) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "read_unstaged",
                        id,
                        reason = %refusal.reason,
                        sentence = %refusal.sentence,
                        "the node could not stage a read's reply; it asks again next block"
                    );
                    slot.op = None;
                    slot.reply = None;
                    return;
                }
            }
        }
    };
    let taken = daemon
        .submit(frame.clone(), Source::Client, Preconfirm::Off)
        .await;
    slot.frame = match taken {
        Ok(Ok(Taken::New(_))) => {
            daemon.relay.send([bytes::Bytes::from(frame.clone())]);
            Some(frame)
        }
        Ok(Ok(Taken::Held(_))) => Some(frame),
        Ok(Err(refusal)) => match refusal.reason.as_str() {
            reason::ANCHOR => {
                unstage(staged);
                None
            }
            reason::DUPLICATE => Some(frame),
            _ => {
                tracing::warn!(
                    target: TARGET,
                    event = "read_refused",
                    id,
                    reason = %refusal.reason,
                    sentence = %refusal.sentence,
                    "the node refused a reads frame of its own"
                );
                unstage(staged);
                slot.refused = true;
                None
            }
        },
        Err(error) => {
            tracing::warn!(
                target: TARGET,
                event = "read_untaken",
                id,
                reason = "node_failed",
                %error,
                "the node failed to take a reads frame; it is sent again next block"
            );
            None
        }
    };
}

#[cfg(test)]
mod tests;
