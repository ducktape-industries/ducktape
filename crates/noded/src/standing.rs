// A follow: one program's changes and its client's standing queries, on a `/v1/watch` socket or one of
// many on a session. It pulls what moved since its last message, merged, only once its line takes more,
// and runs again at that view, in its signer's turn, each standing query whose read set they touched.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use abi::{Entry, Origin, ProgramId, Refusal, Scan, reason};
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, close_code};
use commonware_cryptography::{Hasher as _, Sha256, sha256};
use connections::http::Socket;
use connections::{Held, Kept};
use futures::channel::mpsc;
use futures::stream::{BoxStream, SplitSink, SplitStream};
use futures::{SinkExt as _, Stream, StreamExt as _, pin_mut};
use host::{Hears as _, Layer, ReadSet, Submission, Written};

use crate::changes::{Merged, Pull, Told, Watched, Writing};
use crate::query::{Chain, judged_at};
use crate::readers::{self, Admitted, Read, Whom};
use crate::turns::Asker;
use crate::view::{Newest, Reading};
use crate::wire::health::Way;
use crate::wire::{self, MOST_LISTED, Outcome, Pushed, SUBMIT_BODY_BYTES, Watch, Writes};
use crate::{Context, Daemon};

pub(crate) struct Watching<E: Context> {
    pub(crate) pull: Pull<E>,
    pub(crate) daemon: Arc<Daemon<E>>,
    pub(crate) follow: Follow,
    pub(crate) asker: Asker,
}

#[derive(Clone)]
pub(crate) struct Follow {
    pub(crate) program: ProgramId,
    pub(crate) writes: Writes,
    pub(crate) seeds: bool,
    pub(crate) reader: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seed {
    Owed,
    Given,
}

enum Seeded {
    Before,
    Now,
    Unread,
    Cut(Flow),
}

enum Owes<R> {
    Writes,
    Nothing,
    Seed(R),
}

fn owes<R>(seed: Seed, reading: Option<R>) -> Owes<R> {
    match (seed, reading) {
        (Seed::Given, _) => Owes::Writes,
        (Seed::Owed, None) => Owes::Nothing,
        (Seed::Owed, Some(reading)) => Owes::Seed(reading),
    }
}

impl Follow {
    pub(crate) fn of(asked: wire::Follow, reader: Vec<u8>) -> Result<Follow, Refusal> {
        let wire::Follow {
            program,
            writes,
            seed,
            ..
        } = asked;
        let most = abi::role::halo::MAX_PAGE;
        let prefixes = match &writes {
            Writes::Every => 0,
            Writes::Under(prefixes) => prefixes.len(),
        };
        if prefixes > usize::try_from(most).unwrap_or(usize::MAX) {
            let why = format!("a follow names at most {most} prefixes");
            return Err(Refusal::new(reason::WRONG_STATE, why));
        }
        let unbounded_seed = seed && prefixes == 0;
        if unbounded_seed {
            let why = "a seed is read under prefixes only";
            return Err(Refusal::new(reason::WRONG_STATE, why));
        }
        Ok(Follow {
            program,
            writes,
            seeds: seed,
            reader,
        })
    }

    fn owed(&self) -> Seed {
        match self.seeds {
            true => Seed::Owed,
            false => Seed::Given,
        }
    }

    /// What it takes to keep it.
    fn bytes(&self) -> usize {
        let prefixes = match &self.writes {
            Writes::Every => 0,
            Writes::Under(prefixes) => prefixes.iter().map(Vec::len).sum(),
        };
        self.program.len() + self.reader.len() + prefixes
    }

    fn covers(&self, key: &[u8]) -> bool {
        match &self.writes {
            Writes::Every => true,
            Writes::Under(prefixes) => prefixes.iter().any(|prefix| key.starts_with(prefix)),
        }
    }

    fn narrowed(
        &self,
        writes: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    ) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        writes
            .into_iter()
            .filter(|(key, _)| self.covers(key))
            .collect()
    }
}

#[derive(Clone)]
struct Asked {
    asker: Asker,
    signer: Vec<u8>,
    target: ProgramId,
    payload: Vec<u8>,
    said: Option<Sent>,
}

impl Asked {
    fn of(submission: Submission, asker: Asker) -> Asked {
        Asked {
            asker,
            signer: submission.signer,
            target: submission.target,
            payload: submission.payload,
            said: None,
        }
    }
}

struct Standing {
    asked: Asked,
    reads: ReadSet,
    at: u64,
}

/// What a client was told of a query last: nothing of one it was left to ask itself.
#[derive(Clone, PartialEq, Eq)]
enum Sent {
    Answered(sha256::Digest),
    Refused(Refusal),
}

/// The queries that stand, and what its connection keeps here for them and for the follow itself.
#[derive(Default)]
struct Queries {
    standing: BTreeMap<u32, Standing>,
    bytes: usize,
    follow: usize,
    kept: Option<Kept>,
}

enum Ran {
    Said(Sent, Outcome, ReadSet),
    Moved(Option<ReadSet>),
}

impl Ran {
    fn of(answer: Result<Vec<u8>, Refusal>, reads: ReadSet) -> Ran {
        match answer {
            Ok(bytes) => {
                let sent = Sent::Answered(Sha256::hash(&[bytes.as_slice()]));
                Ran::Said(sent, Outcome::Answered(bytes), reads)
            }
            Err(refusal) if host::out_of_fuel(&refusal) => Ran::Moved(Some(reads)),
            Err(refusal) => Ran::refused(refusal, reads),
        }
    }

    fn refused(refusal: Refusal, reads: ReadSet) -> Ran {
        Ran::Said(
            Sent::Refused(refusal.clone()),
            Outcome::Refused(refusal),
            reads,
        )
    }

    fn says_again(&self, asked: &Asked) -> bool {
        match self {
            Ran::Said(sent, ..) => asked.said.as_ref() == Some(sent),
            Ran::Moved(_) => false,
        }
    }
}

enum Next<E: Context> {
    Pulled(Merged<E>),
    Ask { id: u32, frame: Vec<u8> },
    Drop(u32),
    Pinged,
    Malformed,
    Stopping,
    Stopped,
    Ended,
}

enum Flow {
    Watching,
    Pulled,
    Over(Over),
}

pub(crate) enum Over {
    Stopped,
    Ended,
    Refused(Refusal),
    Malformed,
}

pub(crate) enum Said {
    Pushed(Pushed),
    /// A block that moved nothing of the follow, by its height.
    Quiet(u64),
}

pub(crate) struct Gone;

/// Where a follow says what it has: a socket of its own, or its place on a session.
pub(crate) trait Line: Send {
    fn say(&mut self, said: Said) -> impl Future<Output = Result<(), Gone>> + Send;
}

struct Alone {
    client: SplitSink<Socket, Message>,
    writing: Arc<Writing>,
}

impl Alone {
    async fn send(&mut self, message: Message) -> Result<(), Gone> {
        self.writing.begin();
        let sent = self.client.send(message).await;
        self.writing.end();
        sent.map_err(|_| Gone)
    }
}

impl Line for Alone {
    async fn say(&mut self, said: Said) -> Result<(), Gone> {
        let message = match said {
            Said::Pushed(pushed) => Message::Binary(abi::encode(&pushed).into()),
            Said::Quiet(height) => ping(height),
        };
        self.send(message).await
    }
}

/// A follow's place on a session, whose heads say the node is alive while the follow has nothing to say.
pub(crate) struct Shared {
    pub(crate) line: mpsc::Sender<Vec<u8>>,
    pub(crate) held: Held,
}

impl Line for Shared {
    async fn say(&mut self, said: Said) -> Result<(), Gone> {
        let Said::Pushed(pushed) = said else {
            return Ok(());
        };
        let pushed = abi::encode(&pushed);
        let _untaken = self.held.keeps(pushed.len() as u64);
        self.line.send(pushed).await.map_err(|_| Gone)
    }
}

struct Following<E: Context, L: Line> {
    line: L,
    pull: Pull<E>,
    daemon: Arc<Daemon<E>>,
    queries: Queries,
    stopping: bool,
    seed: Seed,
    follow: Follow,
    asker: Asker,
}

pub(crate) async fn serve<E: Context>(socket: Socket, watching: Watching<E>) {
    let (client, mut frames) = socket.split();
    let writing = watching.pull.writing.clone();
    let mut following = Following::of(Alone { client, writing }, watching);
    let asks = frames.by_ref().map(|frame| heard(Some(frame)));
    let closing = match following.run(asks).await {
        Over::Ended => return,
        Over::Stopped => return crate::server::goodbye(following.line.client).await,
        Over::Refused(refusal) => CloseFrame {
            code: close_code::POLICY,
            reason: refusal.sentence.into(),
        },
        Over::Malformed => CloseFrame {
            code: close_code::PROTOCOL,
            reason: "a frame that is not a Watch".into(),
        },
    };
    following.close(closing, frames).await
}

/// Serves a follow on a session until it is over, and answers why.
pub(crate) async fn shared<E: Context>(
    line: Shared,
    asks: BoxStream<'static, Watch>,
    watching: Watching<E>,
) -> Over {
    Following::of(line, watching)
        .run(asks.map(Next::from))
        .await
}

impl<E: Context> From<Watch> for Next<E> {
    fn from(watch: Watch) -> Next<E> {
        match watch {
            Watch::Ask { id, frame } => Next::Ask { id, frame },
            Watch::Drop { id } => Next::Drop(id),
        }
    }
}

/// Judges anew, by the newest state, whoever was let read what goes on after its answer.
pub(crate) async fn reads_still<E: Context, T: Send + 'static>(
    daemon: &Daemon<E>,
    asker: &Asker,
    reader: Vec<u8>,
    asked: T,
    read: impl for<'a> FnOnce(&'a T) -> Read<'a> + Send + 'static,
) -> Result<(), Over> {
    let Ok(newest) = daemon.newest() else {
        return Err(Over::Stopped);
    };
    let judging = readers::admit(asker, newest, reader, daemon.now(), asked, read);
    match judging.await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(refusal)) => Err(Over::Refused(refusal)),
        Err(crate::Error::Host(_)) => Err(Over::Stopped),
        Err(_) => Err(Over::Ended),
    }
}

impl<E: Context> Following<E, Alone> {
    async fn close(mut self, closing: CloseFrame, frames: SplitStream<Socket>) {
        let stopping = self.stopping;
        let close = self.line.send(Message::Close(Some(closing)));
        let closed = async {
            if close.await.is_err() || stopping {
                return;
            }
            let open = |frame: &Result<Message, _>| matches!(frame, Ok(message) if !matches!(message, Message::Close(_)));
            frames
                .take_while(|frame| std::future::ready(open(frame)))
                .for_each(|_| std::future::ready(()))
                .await;
        };
        tokio::select! {
            () = closed => {}
            _ = &mut self.pull.cut, if !stopping => {}
        }
    }
}

impl<E: Context, L: Line> Following<E, L> {
    fn of(line: L, watching: Watching<E>) -> Following<E, L> {
        let Watching {
            pull,
            daemon,
            follow,
            asker,
        } = watching;
        let queries = Queries::of(follow.bytes(), asker.connection());
        Following {
            line,
            pull,
            daemon,
            queries,
            stopping: false,
            seed: follow.owed(),
            follow,
            asker,
        }
    }

    async fn run(&mut self, asks: impl Stream<Item = Next<E>>) -> Over {
        pin_mut!(asks);
        let mut pulling = self.pull.next();
        loop {
            let next = tokio::select! {
                dropped = &mut self.pull.cut, if !self.stopping => match dropped {
                    Ok(()) => Next::Stopping,
                    Err(_) => Next::Ended,
                },
                merged = &mut pulling => merged.map_or(Next::Stopped, Next::Pulled),
                ask = asks.next() => ask.unwrap_or(Next::Ended),
            };
            let flow = match next {
                Next::Pulled(merged) => self.pulled(merged).await,
                Next::Ask { id, frame } => self.ask(id, frame).await,
                Next::Drop(id) => self.dropped(id),
                Next::Pinged => Flow::Watching,
                Next::Malformed => Flow::Over(Over::Malformed),
                Next::Stopping => self.stop(),
                Next::Stopped => Flow::Over(Over::Stopped),
                Next::Ended => Flow::Over(Over::Ended),
            };
            match flow {
                Flow::Watching => {}
                Flow::Pulled => pulling = self.pull.next(),
                Flow::Over(over) => return over,
            }
        }
    }

    async fn pulled(&mut self, merged: Merged<E>) -> Flow {
        let Merged {
            height,
            told,
            step,
            reading,
            writes,
            written,
            landed_as_told,
            closes,
            bytes: _,
            kept: _until_said,
        } = merged;
        if let Err(flow) = self.still_reads().await {
            return pulled_on(flow);
        }
        let writes = match self.seeded(height, reading.clone()).await {
            Seeded::Before => self.follow.narrowed(writes),
            Seeded::Now | Seeded::Unread => Vec::new(),
            Seeded::Cut(flow) => return pulled_on(flow),
        };
        let due: Vec<(u32, Asked)> = self
            .queries
            .standing
            .iter()
            .filter(|(_, standing)| standing.moved_by(step, &written, &landed_as_told))
            .map(|(id, standing)| (*id, standing.asked.clone()))
            .collect();
        let time = self.daemon.now();
        let Ok(newest) = self.daemon.newest() else {
            return Flow::Over(Over::Stopped);
        };
        let ran = rerun(step, newest, reading, self.layer(), due, time).await;
        let answers: Vec<(u32, Outcome)> = ran
            .into_iter()
            .filter_map(|(id, ran)| self.land(id, step, ran))
            .collect();
        let quiet = writes.is_empty() && answers.is_empty();
        if quiet {
            return pulled_on(self.send(Said::Quiet(height)).await);
        }
        let block = said_at(told, height, writes, answers);
        let sent = self.send(Said::Pushed(block)).await;
        let pings_too = closes && matches!(sent, Flow::Watching);
        if !pings_too {
            return pulled_on(sent);
        }
        pulled_on(self.send(Said::Quiet(height)).await)
    }

    async fn still_reads(&mut self) -> Result<(), Flow> {
        let reader = self.follow.reader.clone();
        let program = self.follow.program.clone();
        let judging = reads_still(&self.daemon, &self.asker, reader, program, |program| {
            Read::Program(program)
        });
        judging.await.map_err(Flow::Over)
    }

    /// The reader takes the seed as slowly as it likes, and all of it reads the state of one block.
    async fn seeded(&mut self, height: u64, reading: Option<Reading<E>>) -> Seeded {
        let loans = self.daemon.loans.clone();
        let over = self.asker.connection().cloned();
        let seeding = self.seeding(height, reading);
        let seeded = loans.lending(wire::route::WATCH, over, seeding).await;
        seeded.unwrap_or(Seeded::Cut(Flow::Over(Over::Ended)))
    }

    async fn seeding(&mut self, height: u64, reading: Option<Reading<E>>) -> Seeded {
        let reading = match owes(self.seed, reading) {
            Owes::Writes => return Seeded::Before,
            Owes::Nothing => return Seeded::Unread,
            Owes::Seed(reading) => reading,
        };
        let prefixes = match &self.follow.writes {
            Writes::Every => Vec::new(),
            Writes::Under(prefixes) => prefixes.clone(),
        };
        for prefix in prefixes {
            let mut from = Some(prefix.clone());
            while let Some(lo) = from {
                let layer = self.layer();
                let program = self.follow.program.clone();
                let at = reading.clone();
                let hi = past(&prefix);
                let page = move || seed_page(&at, layer, &program, lo, hi);
                let Ok(read) = self.asker.offload(page).await else {
                    return Seeded::Cut(Flow::Over(Over::Ended));
                };
                let Ok(entries) = read else {
                    return Seeded::Cut(Flow::Over(Over::Stopped));
                };
                from = after_page(&entries);
                let entries = entries
                    .into_iter()
                    .map(|Entry { key, value }| (key, value))
                    .collect();
                let page = Said::Pushed(Pushed::Seed { height, entries });
                let sent = self.send(page).await;
                if !matches!(sent, Flow::Watching) {
                    return Seeded::Cut(sent);
                }
            }
        }
        let seeded = Said::Pushed(Pushed::Seeded { height });
        let sent = self.send(seeded).await;
        if !matches!(sent, Flow::Watching) {
            return Seeded::Cut(sent);
        }
        self.seed = Seed::Given;
        Seeded::Now
    }

    fn layer(&self) -> Layer {
        match self.pull.watched {
            Watched::Confirmed => Layer::Confirmed,
            Watched::Flushed => Layer::Flushed,
        }
    }

    fn land(&mut self, id: u32, step: u64, ran: Ran) -> Option<(u32, Outcome)> {
        let standing = self.queries.standing.get_mut(&id)?;
        let outcome = standing.landed(step, ran)?;
        Some((id, outcome))
    }

    async fn ask(&mut self, id: u32, frame: Vec<u8>) -> Flow {
        self.queries.let_go(id);
        let layer = self.layer();
        let Ok(reading) = self.daemon.current.reading(layer) else {
            return Flow::Over(Over::Stopped);
        };
        let height = reading.height();
        let step = reading.step();
        let told = reading.told();
        let first = match self.queries.room(frame.len()) {
            Ok(()) => {
                let asker = self.asker.asks(frame.len());
                asked_first(&self.daemon, asker, reading, layer, frame).await
            }
            Err(refusal) => Ok(Err(refusal)),
        };
        let Ok(first) = first else {
            return Flow::Over(Over::Ended);
        };
        let first = first.map(|(asked, ran)| self.queries.begin(id, step, asked, ran));
        let answer = first_said(told, height, id, first);
        self.send(Said::Pushed(answer)).await
    }

    fn dropped(&mut self, id: u32) -> Flow {
        self.queries.let_go(id);
        Flow::Watching
    }

    fn stop(&mut self) -> Flow {
        self.stopping = true;
        Flow::Watching
    }

    async fn send(&mut self, said: Said) -> Flow {
        let saying = self.line.say(said);
        pin_mut!(saying);
        loop {
            tokio::select! {
                said = &mut saying => {
                    return said.map_or(Flow::Over(Over::Ended), |()| Flow::Watching);
                }
                dropped = &mut self.pull.cut, if !self.stopping => match dropped {
                    Ok(()) => self.stopping = true,
                    Err(_) => return Flow::Over(Over::Ended),
                },
            }
        }
    }
}

async fn rerun<E: Context>(
    step: u64,
    newest: Newest<E>,
    reading: Option<Reading<E>>,
    layer: Layer,
    due: Vec<(u32, Asked)>,
    time: u64,
) -> Vec<(u32, Ran)> {
    let ids: Vec<u32> = due.iter().map(|(id, _)| *id).collect();
    let runnable = reading.filter(|_| !due.is_empty());
    let Some(reading) = runnable else {
        return moved(&ids);
    };
    let started = Instant::now();
    let mut ran = Vec::with_capacity(due.len());
    for (id, asked) in due {
        let run = run_in_turn(
            newest.clone(),
            reading.clone(),
            layer,
            time,
            asked,
            Way::Rerun,
        );
        ran.push((id, run.await));
    }
    tracing::debug!(
        target: "ducktape::http",
        event = "watch_reran",
        step,
        ?layer,
        count = ids.len() as u64,
        took_ms = started.elapsed().as_millis() as u64,
        "standing queries ran again at a block's view"
    );
    ran
}

fn said_at(
    told: Told,
    height: u64,
    writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    answers: Vec<(u32, Outcome)>,
) -> Pushed {
    match told {
        Told::Block { root } => Pushed::Block {
            height,
            root,
            writes,
            answers,
        },
        Told::Flushed => Pushed::Flushed {
            height,
            writes,
            answers,
        },
    }
}

/// An `Answer` that is refused tells its client that nothing stands, so what the program refused of a
/// query that stands is said as a block says it.
fn first_said(told: Told, height: u64, id: u32, first: Result<Outcome, Refusal>) -> Pushed {
    let outcome = match first {
        Ok(refused @ Outcome::Refused(_)) => {
            return said_at(told, height, Vec::new(), vec![(id, refused)]);
        }
        Ok(outcome) => outcome,
        Err(refusal) => Outcome::Refused(refusal),
    };
    Pushed::Answer {
        id,
        height,
        outcome,
    }
}

impl Standing {
    fn moved_by(&self, height: u64, written: &Written, landed_as_told: &Written) -> bool {
        let older = self.at < height;
        older && (self.reads.touched(written) || self.reads.moved_by_landing(landed_as_told))
    }

    fn landed(&mut self, height: u64, ran: Ran) -> Option<Outcome> {
        self.at = height;
        match ran {
            Ran::Said(sent, outcome, reads) => self.said(sent, outcome, reads),
            Ran::Moved(reads) => self.moved(reads),
        }
    }

    fn said(&mut self, sent: Sent, outcome: Outcome, reads: ReadSet) -> Option<Outcome> {
        self.reads = reads;
        let moved = self.asked.said.as_ref() != Some(&sent);
        self.asked.said = Some(sent);
        moved.then_some(outcome)
    }

    fn moved(&mut self, reads: Option<ReadSet>) -> Option<Outcome> {
        self.reads.union(widened(reads, &self.asked.target));
        self.asked.said = None;
        Some(Outcome::Moved)
    }
}

fn heard<E: Context>(frame: Option<Result<Message, axum::Error>>) -> Next<E> {
    match frame {
        Some(Ok(Message::Binary(bytes))) => decoded(&bytes),
        Some(Ok(Message::Ping(_) | Message::Pong(_))) => Next::Pinged,
        Some(Ok(Message::Text(_))) => Next::Malformed,
        Some(Ok(Message::Close(_)) | Err(_)) | None => Next::Ended,
    }
}

fn decoded<E: Context>(bytes: &[u8]) -> Next<E> {
    match abi::decode::<Watch>(bytes) {
        Ok(watch) => Next::from(watch),
        Err(_) => Next::Malformed,
    }
}

impl Queries {
    fn of(follow: usize, connection: Option<&Held>) -> Queries {
        Queries {
            follow,
            kept: connection.map(|held| held.keeps(follow as u64)),
            ..Queries::default()
        }
    }

    fn count(&mut self) {
        let bytes = self.follow + self.bytes;
        if let Some(kept) = &mut self.kept {
            kept.set(bytes as u64);
        }
    }

    fn room(&self, frame: usize) -> Result<(), Refusal> {
        let too_many = self.standing.len() >= MOST_LISTED as usize;
        let too_large = self.bytes + frame > SUBMIT_BODY_BYTES;
        let full = too_many || too_large;
        if full {
            let why = format!(
                "a follow stands at most {MOST_LISTED} queries, {SUBMIT_BODY_BYTES} bytes together"
            );
            return Err(Refusal::new(reason::CAPACITY, why));
        }
        Ok(())
    }

    fn begin(&mut self, id: u32, step: u64, asked: Asked, ran: Ran) -> Outcome {
        let mut standing = Standing {
            asked,
            reads: ReadSet::default(),
            at: step,
        };
        let outcome = standing.landed(step, ran).unwrap_or(Outcome::Moved);
        self.stand(id, standing);
        outcome
    }

    fn stand(&mut self, id: u32, standing: Standing) {
        self.let_go(id);
        self.bytes += standing.asked.payload.len();
        self.standing.insert(id, standing);
        self.count();
    }

    fn let_go(&mut self, id: u32) {
        if let Some(gone) = self.standing.remove(&id) {
            self.bytes -= gone.asked.payload.len();
            self.count();
        }
    }
}

/// The query a client leaves here and its first answer, once its signature is checked; an error where
/// that finds no room, since what is not proven cannot stand.
async fn asked_first<E: Context>(
    daemon: &Daemon<E>,
    asker: Asker,
    reading: Reading<E>,
    layer: Layer,
    frame: Vec<u8>,
) -> crate::Result<Result<(Asked, Ran), Refusal>> {
    let check = |frame: Bytes, network: &[u8]| node::verify_query(&frame, network);
    match daemon.proven(&asker, frame.into(), check).await? {
        Ok((submission, asker)) => {
            let (chain, now) = (daemon.chain(), || daemon.now());
            ran_first(chain, submission, asker, reading, layer, now).await
        }
        Err(refusal) => Ok(Err(refusal)),
    }
}

async fn ran_first<E: Context>(
    chain: Chain<'_, E>,
    submission: Submission,
    asker: Asker,
    reading: Reading<E>,
    layer: Layer,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<(Asked, Ran), Refusal>> {
    let newest = judged_at(chain, submission.anchor).await?;
    let fresh = newest.source().fresh(submission.anchor, &submission.id());
    let asked = Asked::of(submission, asker);
    let ran = match fresh {
        Ok(Ok(())) => {
            asked.asker.recognised();
            run_in_turn(newest, reading, layer, now(), asked.clone(), Way::Standing).await
        }
        Ok(Err(refusal)) => return Ok(Err(refusal)),
        Err(_) => Ran::Moved(None),
    };
    Ok(Ok((asked, ran)))
}

/// One that finds no room is left to its client to ask, and still stands: the next write it reads runs
/// it here again.
async fn run_in_turn<E: Context>(
    newest: Newest<E>,
    reading: Reading<E>,
    layer: Layer,
    time: u64,
    asked: Asked,
    way: Way,
) -> Ran {
    let asker = asked.asker.clone();
    let running = asker.offload(move || run(&newest, &reading, layer, time, &asked, way));
    running.await.unwrap_or(Ran::Moved(None))
}

fn run<E: Context>(
    newest: &Newest<E>,
    reading: &Reading<E>,
    layer: Layer,
    time: u64,
    asked: &Asked,
    way: Way,
) -> Ran {
    let source = reading.source();
    let reached = match source.reached(&asked.target, &asked.payload) {
        Ok(reached) => reached,
        Err(refusal) => return Ran::refused(refusal, of_the_roles()),
    };
    let read = Read::asked(&reached, &asked.payload);
    let whom = Whom {
        key: &asked.signer,
        introduced: asked.asker.introduced(),
    };
    let judging = readers::admitted(newest, whom, time, &read);
    let by_the_judge = match tokio::runtime::Handle::current().block_on(judging) {
        Ok(Ok(Admitted::Whole)) => None,
        Ok(Ok(Admitted::KeysAlone(answer))) => Some(Ok(answer)),
        Ok(Err(refusal)) => Some(Err(refusal)),
        Err(error) => return unrun(&error),
    };
    if let Some(answer) = by_the_judge {
        let judging = newest.source();
        let judged = readers::judged_on(&judging, &asked.signer, time);
        return match tokio::runtime::Handle::current().block_on(judged) {
            Ok(reads) => Ran::of(answer, reads),
            Err(error) => unrun(&error),
        };
    }
    let origin = Origin::External(asked.signer.clone());
    let answer = source.watch(layer, time, origin, &asked.target, asked.payload.clone());
    let (answer, cost, reads) = match tokio::runtime::Handle::current().block_on(answer) {
        Ok(answered) => answered,
        Err(error) => return unrun(&error),
    };
    let ran = Ran::of(answer, reads);
    let way = match ran.says_again(asked) {
        true => Way::Same,
        false => way,
    };
    newest.asking.of(asked.asker.by(), way).cost(cost);
    ran
}

fn unrun(error: &host::Error) -> Ran {
    tracing::debug!(
        target: "ducktape::http",
        event = "watch_moved",
        %error,
        reason = "host_error",
        "a standing query could not run, so its client asks it itself"
    );
    Ran::Moved(None)
}

/// What says that a query reaches no program: only a role is ever filled by none.
fn of_the_roles() -> ReadSet {
    let mut reads = ReadSet::default();
    reads.point(host::NETWORK, host::ROLES);
    reads
}

fn widened(reads: Option<ReadSet>, target: &str) -> ReadSet {
    let mut reads = reads.unwrap_or_default();
    reads.whole(target);
    reads.point(host::PROGRAMS, target.as_bytes());
    reads
}

fn moved(ids: &[u32]) -> Vec<(u32, Ran)> {
    ids.iter().map(|id| (*id, Ran::Moved(None))).collect()
}

fn pulled_on(flow: Flow) -> Flow {
    match flow {
        Flow::Watching | Flow::Pulled => Flow::Pulled,
        over => over,
    }
}

fn seed_page<E: Context>(
    reading: &Reading<E>,
    layer: Layer,
    program: &ProgramId,
    lo: Vec<u8>,
    hi: Option<Vec<u8>>,
) -> host::Result<Vec<Entry>> {
    let scan = Scan {
        lo,
        hi,
        reverse: false,
        limit: Some(u64::from(MOST_LISTED)),
    };
    reading.source().scan(layer, program, &scan)
}

fn after_page(entries: &[Entry]) -> Option<Vec<u8>> {
    let full = entries.len() >= MOST_LISTED as usize;
    let last = entries.last().filter(|_| full)?;
    Some([last.key.as_slice(), &[0]].concat())
}

fn past(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < u8::MAX {
            end.push(last + 1);
            return Some(end);
        }
    }
    None
}

fn ping(height: u64) -> Message {
    Message::Ping(Bytes::copy_from_slice(&height.to_le_bytes()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use abi::carrier::{self, valset};
    use abi::kernel::validators::QueryPolicy;
    use abi::{Refusal, reason};
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use fixture_probe::Step;
    use host::query::Rows;
    use host::{Layer, ReadSet, Written};
    use node::{Frame, Signing as _};
    use tokio::sync::watch;

    use abi::Entry;
    use axum::extract::ws::Message;
    use connections::http::Caller;
    use futures::StreamExt as _;

    use super::{
        Asked, Follow, Line as _, MOST_LISTED, Next, Owes, Queries, Ran, SUBMIT_BODY_BYTES, Said,
        Seed, Sent, Shared, Standing, after_page, first_said, heard, owes, past, ran_first,
    };
    use crate::changes::Told;
    use crate::query::Chain;
    use crate::turns::tests::stranger;
    use crate::view::tests::{NETWORK, TIME, founded, founded_on, genesis};
    use crate::view::{Current, Reading, Speculative};
    use crate::wire::{self, Outcome, Pushed, Watch, Writes};

    type E = node::Steady<commonware_runtime::tokio::Context>;

    #[test]
    fn a_follow_owes_nothing_before_its_first_reading_its_seed_at_it_and_each_write_after() {
        assert!(matches!(owes::<u64>(Seed::Owed, None), Owes::Nothing));
        assert!(matches!(owes(Seed::Owed, Some(7)), Owes::Seed(7)));
        assert!(matches!(owes(Seed::Given, Some(8)), Owes::Writes));
        assert!(matches!(owes::<u64>(Seed::Given, None), Owes::Writes));
    }

    #[test]
    fn a_follow_is_told_the_writes_it_names_and_none_where_it_names_no_prefix() {
        let written = |writes: Writes| {
            let asked = wire::Follow {
                writes,
                ..wire::Follow::keys("chat")
            };
            let follow = Follow::of(asked, Vec::new()).unwrap();
            let keys = [b"room/1".to_vec(), b"seat/1".to_vec()];
            let block = keys.into_iter().map(|key| (key, None)).collect();
            let told = follow.narrowed(block).into_iter();
            told.map(|(key, _)| key).collect::<Vec<_>>()
        };
        assert_eq!(written(Writes::Every).len(), 2);
        assert_eq!(written(Writes::Under(vec![b"seat/".to_vec()])), [b"seat/1"]);
        assert!(written(Writes::Under(Vec::new())).is_empty());
    }

    #[tokio::test]
    async fn a_follow_on_a_session_says_what_moved_and_nothing_at_a_quiet_block() {
        let (line, mut told) = futures::channel::mpsc::channel(1);
        let held = Caller::default().held().clone();
        let mut line = Shared { line, held };
        assert!(line.say(Said::Quiet(1)).await.is_ok());
        let seeded = Pushed::Seeded { height: 2 };
        assert!(line.say(Said::Pushed(seeded.clone())).await.is_ok());
        assert_eq!(told.next().await, Some(abi::encode(&seeded)));
        drop(line);
        assert_eq!(told.next().await, None);
    }

    #[test]
    fn a_seed_walks_a_prefix_page_by_page_up_to_the_first_key_past_it() {
        assert_eq!(past(b"ab"), Some(b"ac".to_vec()));
        assert_eq!(past(&[1, 0xff]), Some(vec![2]));
        assert_eq!(past(&[0xff, 0xff]), None, "no key is past it");
        let entry = |key: u8| Entry {
            key: vec![key],
            value: Vec::new(),
        };
        let short: Vec<Entry> = (0..3).map(entry).collect();
        assert_eq!(after_page(&short), None, "a short page is the last");
        let full: Vec<Entry> = (0..MOST_LISTED).map(|key| entry(key as u8)).collect();
        let last = full.last().unwrap().key.clone();
        assert_eq!(after_page(&full), Some([last.as_slice(), &[0]].concat()));
    }

    #[test]
    fn a_frame_that_is_no_watch_is_malformed_and_a_close_ends_the_socket() {
        let binary = |bytes: Vec<u8>| Some(Ok(Message::Binary(bytes.into())));
        assert!(matches!(heard::<E>(binary(vec![0xff])), Next::Malformed));
        let text = Some(Ok(Message::Text("watch".into())));
        assert!(matches!(heard::<E>(text), Next::Malformed));
        let dropped = abi::encode(&Watch::Drop { id: 3 });
        assert!(matches!(heard::<E>(binary(dropped)), Next::Drop(3)));
        assert!(matches!(
            heard::<E>(Some(Ok(Message::Close(None)))),
            Next::Ended
        ));
        assert!(matches!(heard::<E>(None), Next::Ended));
    }

    #[test]
    fn a_query_anchored_at_the_newest_tip_stands_over_a_layer_a_block_behind() {
        founded(|founded| async move {
            let anchor = founded.next.tip();
            let asked = abi::encode(&vec![Step::Env]);
            let frame = Frame::sign_query(&founded.key, NETWORK, anchor, "probe", asked);
            let submission = node::verify_query(&frame.encode(), NETWORK).unwrap();
            let current = Current::new();
            current.views.store(Some(founded.next.clone()));
            let (_tips, tips) = watch::channel(anchor.height);
            let (_finalized, finalized) = watch::channel(anchor.height);
            let chain = Chain {
                current: &current,
                tips,
                finalized: &finalized,
            };
            let behind = Speculative::over(founded.first.clone(), founded.first.snapshot(), 1);
            let reading = Reading::Preconfirmed(Arc::new(behind));
            let (layer, now) = (Layer::Flushed, || TIME);
            let first = ran_first(chain, submission, stranger(), reading, layer, now).await;
            let Ok(Ok((_, Ran::Said(Sent::Answered(_), ..)))) = first else {
                panic!("the node refused a query anchored at its own head");
            };
        });
    }

    #[test]
    fn members_told_without_addresses_are_told_again_once_an_account_holds_the_key() {
        let closed = |key: &PrivateKey| host::Genesis {
            queries: QueryPolicy::Closed,
            ..genesis(key)
        };
        founded_on(closed, |founded| async move {
            let anchor = founded.next.tip();
            let stranger_key = PrivateKey::from_seed(9);
            let asked = abi::encode(&carrier::Read::Valset(valset::Read::Members));
            let program = carrier::PROGRAM;
            let frame = Frame::sign_query(&stranger_key, NETWORK, anchor, program, asked);
            let submission = node::verify_query(&frame.encode(), NETWORK).unwrap();
            let current = Current::new();
            current.views.store(Some(founded.next.clone()));
            let (_tips, tips) = watch::channel(anchor.height);
            let (_finalized, finalized) = watch::channel(anchor.height);
            let chain = Chain {
                current: &current,
                tips,
                finalized: &finalized,
            };
            let reading = Reading::Confirmed(founded.next.clone());
            let (layer, now) = (Layer::Confirmed, || TIME);
            let first = ran_first(chain, submission, stranger(), reading, layer, now).await;
            let Ok(Ok((_, Ran::Said(_, Outcome::Answered(told), reads)))) = first else {
                panic!("the node did not say who its network's computers are");
            };
            let told: carrier::Answer = abi::decode(&told).unwrap();
            let carrier::Answer::Valset(valset::Answer::Members(members)) = told else {
                panic!("the members are answered with {told:?}");
            };
            assert_eq!(members.len(), 1);
            assert!(members[0].halo.is_empty());
            let held = wrote("identity", stranger_key.public_key().as_ref());
            assert!(reads.touched(&held));
        });
    }

    fn standing() -> Standing {
        Standing {
            asked: Asked {
                asker: stranger(),
                signer: Vec::new(),
                target: "probe".into(),
                payload: Vec::new(),
                said: None,
            },
            reads: ReadSet::default(),
            at: 1,
        }
    }

    fn wrote(program: &str, key: &[u8]) -> Written {
        Written::from([(program.to_owned(), BTreeSet::from([key.to_vec()]))])
    }

    fn answered(bytes: &[u8]) -> Ran {
        Ran::of(Ok(bytes.to_vec()), ReadSet::default())
    }

    #[test]
    fn a_follow_stands_so_many_queries_and_so_many_bytes_of_them_and_refuses_the_next() {
        let full = |queries: &Queries, frame| {
            let refused = queries.room(frame).err();
            refused.is_some_and(|refusal| refusal.reason == reason::CAPACITY)
        };
        let mut many = Queries::default();
        for id in 0..MOST_LISTED {
            assert!(!full(&many, 1));
            many.stand(id, standing());
        }
        assert!(full(&many, 1));
        many.let_go(0);
        assert!(!full(&many, 1));
    }

    #[test]
    fn a_query_replaced_or_let_go_gives_its_bytes_back_once() {
        let of = |bytes: usize| {
            let mut query = standing();
            query.asked.payload = vec![0; bytes];
            query
        };
        let mut queries = Queries::default();
        queries.stand(1, of(SUBMIT_BODY_BYTES));
        assert!(queries.room(1).is_err());
        queries.stand(1, of(SUBMIT_BODY_BYTES - 1));
        assert!(queries.room(1).is_ok());
        assert!(queries.room(2).is_err());
        queries.let_go(1);
        queries.let_go(1);
        assert!(queries.room(SUBMIT_BODY_BYTES).is_ok());
        assert!(queries.room(SUBMIT_BODY_BYTES + 1).is_err());
    }

    #[test]
    fn a_rerun_sends_its_answer_only_when_the_bytes_change() {
        let mut standing = standing();
        let first = standing.landed(2, answered(b"x"));
        assert_eq!(first, Some(Outcome::Answered(b"x".to_vec())));
        assert_eq!(standing.landed(3, answered(b"x")), None);
        let other = standing.landed(4, answered(b"y"));
        assert_eq!(other, Some(Outcome::Answered(b"y".to_vec())));
    }

    #[test]
    fn a_rerun_nobody_needed_is_one_that_says_what_its_query_last_said() {
        let mut standing = standing();
        assert!(
            !answered(b"x").says_again(&standing.asked),
            "a first answer"
        );
        standing.landed(2, answered(b"x"));
        assert!(answered(b"x").says_again(&standing.asked));
        assert!(!answered(b"y").says_again(&standing.asked));
        let spent = Refusal::new(reason::TRAP, host::OUT_OF_FUEL);
        let moved = Ran::of(Err(spent), ReadSet::default());
        assert!(!moved.says_again(&standing.asked));
        standing.landed(3, moved);
        assert!(
            !answered(b"x").says_again(&standing.asked),
            "its client was left to ask"
        );
    }

    #[test]
    fn a_query_refused_as_it_is_asked_stands_on_what_the_refusal_read() {
        let refused = |sentence: &str| {
            let mut reads = ReadSet::default();
            reads.point("probe", b"key");
            Ran::of(Err(Refusal::new("not_found", sentence)), reads)
        };
        let mut queries = Queries::default();
        let first = queries.begin(7, 2, standing().asked, refused("no such key"));
        assert!(matches!(first, Outcome::Refused(_)));
        let standing = queries.standing.get_mut(&7).expect("it stands");
        let none = Written::new();
        assert!(!standing.moved_by(3, &wrote("probe", b"other"), &none));
        assert!(standing.moved_by(3, &wrote("probe", b"key"), &none));
        assert_eq!(standing.landed(3, refused("no such key")), None);
        let other = standing.landed(4, refused("gone"));
        assert!(matches!(other, Some(Outcome::Refused(_))));
        let found = standing.landed(5, answered(b"x"));
        assert_eq!(found, Some(Outcome::Answered(b"x".to_vec())));
        let lost = standing.landed(6, refused("gone"));
        assert!(matches!(lost, Some(Outcome::Refused(_))));
    }

    #[test]
    fn a_refusal_that_stands_is_said_as_a_block_says_it_and_one_that_does_not_as_an_answer() {
        let refusal = Refusal::new("not_found", "no such key");
        let refused = Outcome::Refused(refusal.clone());
        let root = abi::Root([1; 32]);
        let writes = Vec::new();
        let answers = vec![(7, refused.clone())];
        assert_eq!(
            first_said(Told::Block { root }, 3, 7, Ok(refused.clone())),
            Pushed::Block {
                height: 3,
                root,
                writes: writes.clone(),
                answers: answers.clone(),
            }
        );
        assert_eq!(
            first_said(Told::Flushed, 3, 7, Ok(refused.clone())),
            Pushed::Flushed {
                height: 3,
                writes,
                answers,
            }
        );
        let answer = |outcome| Pushed::Answer {
            id: 7,
            height: 3,
            outcome,
        };
        let said = Outcome::Answered(b"x".to_vec());
        for told in [Told::Block { root }, Told::Flushed] {
            let unproven = first_said(told, 3, 7, Err(refusal.clone()));
            assert_eq!(unproven, answer(refused.clone()));
            let answered = first_said(told, 3, 7, Ok(said.clone()));
            assert_eq!(answered, answer(said.clone()));
        }
    }

    #[test]
    fn a_rerun_out_of_fuel_is_moved_and_runs_again_on_any_later_write_to_its_program_or_code() {
        let mut standing = standing();
        let spent = Refusal::new(reason::TRAP, host::OUT_OF_FUEL);
        let ran = Ran::of(Err(spent), ReadSet::default());
        assert_eq!(standing.landed(2, ran), Some(Outcome::Moved));
        let none = Written::new();
        assert!(!standing.moved_by(2, &wrote("probe", b"any"), &none));
        assert!(standing.moved_by(3, &wrote("probe", b"any"), &none));
        assert!(standing.moved_by(3, &wrote(host::PROGRAMS, b"probe"), &none));
        assert!(!standing.moved_by(3, &wrote("other", b"any"), &none));
        let refused = Ran::of(Err(Refusal::new("probe", "no")), ReadSet::default());
        let landed = standing.landed(3, refused);
        assert!(matches!(landed, Some(Outcome::Refused(_))));
    }

    #[test]
    fn a_row_landed_as_it_was_predicted_runs_again_a_query_that_read_its_program_whole() {
        let mut standing = standing();
        standing.reads = ReadSet::default();
        standing.reads.whole("probe");
        let none = Written::new();
        assert!(standing.moved_by(2, &none, &wrote("probe", b"said")));
        assert!(!standing.moved_by(2, &none, &wrote("other", b"said")));
    }

    #[test]
    fn a_row_landed_as_it_was_predicted_runs_again_only_a_query_that_read_it_as_of_the_last_block()
    {
        let none = Written::new();
        let reads = |rows| {
            let mut reads = ReadSet::default();
            reads.of(rows).point("probe", b"said");
            let mut standing = standing();
            standing.reads = reads;
            standing
        };
        let landed = wrote("probe", b"said");
        assert!(reads(Rows::Committed).moved_by(2, &none, &landed));
        assert!(!reads(Rows::Newest).moved_by(2, &none, &landed));
        assert!(!reads(Rows::Committed).moved_by(2, &none, &wrote("probe", b"other")));
        for rows in [Rows::Committed, Rows::Newest] {
            assert!(reads(rows).moved_by(2, &landed, &none));
        }
    }
}
