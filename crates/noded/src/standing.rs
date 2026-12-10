// The `/v1/watch` socket: one program's changes and the client's standing queries. It pulls what
// moved since its last message, merged, only once it can send, and runs again at that view each
// standing query whose read set those writes touched, sending what moved with the block or frame.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use abi::{Entry, Origin, ProgramId, Refusal, Scan, reason};
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use commonware_cryptography::{Hasher as _, Sha256, sha256};
use futures::stream::{SplitSink, SplitStream};
use futures::{SinkExt as _, StreamExt as _, pin_mut};
use host::{Layer, ReadSet, Submission, Written};

use crate::changes::{Merged, Pull, Told, Watched};
use crate::readers::Read;
use crate::view::{Reading, View};
use crate::wire::{MOST_LISTED, Outcome, Pushed, Watch};
use crate::{Context, Daemon, offload};

pub(crate) struct Watching<E: Context> {
    pub(crate) pull: Pull<E>,
    pub(crate) daemon: Arc<Daemon<E>>,
    pub(crate) follow: Follow,
}

#[derive(Clone)]
pub(crate) struct Follow {
    pub(crate) program: ProgramId,
    pub(crate) prefixes: Vec<Vec<u8>>,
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
    fn owed(&self) -> Seed {
        match self.seeds {
            true => Seed::Owed,
            false => Seed::Given,
        }
    }

    fn narrows(&self) -> bool {
        !self.prefixes.is_empty()
    }

    fn covers(&self, key: &[u8]) -> bool {
        let under = |prefix: &Vec<u8>| key.starts_with(prefix);
        !self.narrows() || self.prefixes.iter().any(under)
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
    signer: Vec<u8>,
    target: ProgramId,
    payload: Vec<u8>,
}

impl From<Submission> for Asked {
    fn from(submission: Submission) -> Asked {
        Asked {
            signer: submission.signer,
            target: submission.target,
            payload: submission.payload,
        }
    }
}

struct Standing {
    asked: Asked,
    reads: ReadSet,
    at: u64,
    sent: Option<sha256::Digest>,
}

enum Ran {
    Answered(Vec<u8>, ReadSet),
    Refused(Refusal, ReadSet),
    Moved(Option<ReadSet>),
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
    Stopped,
    Ended,
    Refused,
}

struct Socket<E: Context> {
    client: SplitSink<WebSocket, Message>,
    pull: Pull<E>,
    daemon: Arc<Daemon<E>>,
    standing: BTreeMap<u32, Standing>,
    stopping: bool,
    seed: Seed,
    follow: Follow,
}

pub(crate) async fn serve<E: Context>(socket: WebSocket, watching: Watching<E>) {
    let Watching {
        pull,
        daemon,
        follow,
    } = watching;
    let (client, mut frames) = socket.split();
    let mut pulling = pull.next();
    let mut socket = Socket {
        client,
        pull,
        daemon,
        standing: BTreeMap::new(),
        stopping: false,
        seed: follow.owed(),
        follow,
    };
    loop {
        let next = tokio::select! {
            dropped = &mut socket.pull.cut, if !socket.stopping => match dropped {
                Ok(()) => Next::Stopping,
                Err(_) => Next::Ended,
            },
            merged = &mut pulling => merged.map_or(Next::Stopped, Next::Pulled),
            frame = frames.next() => heard(frame),
        };
        let flow = match next {
            Next::Pulled(merged) => socket.pulled(merged).await,
            Next::Ask { id, frame } => socket.ask(id, frame).await,
            Next::Drop(id) => socket.dropped(id),
            Next::Pinged => Flow::Watching,
            Next::Malformed => socket.malformed().await,
            Next::Stopping => socket.stop(),
            Next::Stopped => Flow::Stopped,
            Next::Ended => Flow::Ended,
        };
        match flow {
            Flow::Watching => {}
            Flow::Pulled => pulling = socket.pull.next(),
            Flow::Stopped => return crate::server::goodbye(socket.client).await,
            Flow::Ended => return,
            Flow::Refused => return socket.hear_close(frames).await,
        }
    }
}

impl<E: Context> Socket<E> {
    async fn pulled(&mut self, merged: Merged<E>) -> Flow {
        let Merged {
            height,
            told,
            step,
            reading,
            writes,
            written,
            closes,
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
            .standing
            .iter()
            .filter(|(_, standing)| standing.moved_by(step, &written))
            .map(|(id, standing)| (*id, standing.asked.clone()))
            .collect();
        let time = self.daemon.now();
        let Ok(newest) = self.daemon.view() else {
            return Flow::Stopped;
        };
        let ran = rerun(step, newest, reading, self.layer(), due, time).await;
        let answers: Vec<(u32, Outcome)> = ran
            .into_iter()
            .filter_map(|(id, ran)| self.land(id, step, ran))
            .collect();
        let quiet = writes.is_empty() && answers.is_empty();
        if quiet {
            return pulled_on(self.send(height, ping(height)).await);
        }
        let block = match told {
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
        };
        let sent = self.send(height, binary(&block)).await;
        let pings_too = closes && matches!(sent, Flow::Watching);
        if !pings_too {
            return pulled_on(sent);
        }
        pulled_on(self.send(height, ping(height)).await)
    }

    async fn still_reads(&mut self) -> Result<(), Flow> {
        if !self.follow.narrows() {
            return Ok(());
        }
        let Ok(newest) = self.daemon.view() else {
            return Err(Flow::Stopped);
        };
        let height = newest.tip().height;
        let time = self.daemon.now();
        let reader = self.follow.reader.clone();
        let program = self.follow.program.clone();
        let judged = offload(move || {
            let judging = crate::readers::judged(&newest, &reader, time);
            match tokio::runtime::Handle::current().block_on(judging) {
                Ok(Ok(judged)) => Ok(judged.admitted(&Read::Program(&program))),
                Ok(Err(refusal)) => Ok(Err(refusal)),
                Err(error) => Err(error),
            }
        })
        .await;
        let refusal = match judged {
            Ok(Ok(Ok(()))) => return Ok(()),
            Ok(Ok(Err(refusal))) => refusal,
            Ok(Err(_)) | Err(_) => return Err(Flow::Stopped),
        };
        let closing = CloseFrame {
            code: close_code::POLICY,
            reason: refusal.sentence.into(),
        };
        match self.send(height, Message::Close(Some(closing))).await {
            Flow::Watching => Err(Flow::Refused),
            other => Err(other),
        }
    }

    async fn seeded(&mut self, height: u64, reading: Option<Reading<E>>) -> Seeded {
        let reading = match owes(self.seed, reading) {
            Owes::Writes => return Seeded::Before,
            Owes::Nothing => return Seeded::Unread,
            Owes::Seed(reading) => reading,
        };
        for prefix in self.follow.prefixes.clone() {
            let mut from = Some(prefix.clone());
            while let Some(lo) = from {
                let layer = self.layer();
                let program = self.follow.program.clone();
                let at = reading.clone();
                let hi = past(&prefix);
                let read = offload(move || seed_page(&at, layer, &program, lo, hi)).await;
                let Ok(Ok(entries)) = read else {
                    return Seeded::Cut(Flow::Stopped);
                };
                from = after_page(&entries);
                let entries = entries
                    .into_iter()
                    .map(|Entry { key, value }| (key, value))
                    .collect();
                let sent = self
                    .send(height, binary(&Pushed::Seed { height, entries }))
                    .await;
                if !matches!(sent, Flow::Watching) {
                    return Seeded::Cut(sent);
                }
            }
        }
        let sent = self.send(height, binary(&Pushed::Seeded { height })).await;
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
        let standing = self.standing.get_mut(&id)?;
        let outcome = standing.landed(step, ran)?;
        Some((id, outcome))
    }

    async fn ask(&mut self, id: u32, frame: Vec<u8>) -> Flow {
        self.standing.remove(&id);
        let layer = self.layer();
        let Ok(reading) = self.daemon.current.reading(layer) else {
            return Flow::Stopped;
        };
        let Ok(newest) = self.daemon.view() else {
            return Flow::Stopped;
        };
        let height = reading.height();
        let step = reading.step();
        let network = self.daemon.descriptor.id();
        let time = self.daemon.now();
        let answered =
            offload(move || asked_first(&newest, &reading, layer, &network, time, &frame)).await;
        let outcome = match answered {
            Ok(Ok((asked, ran))) => self.stand(id, step, asked, ran),
            Ok(Err(refusal)) => Outcome::Refused(refusal),
            Err(_) => Outcome::Refused(unserved()),
        };
        let answer = Pushed::Answer {
            id,
            height,
            outcome,
        };
        self.send(height, binary(&answer)).await
    }

    fn stand(&mut self, id: u32, step: u64, asked: Asked, ran: Ran) -> Outcome {
        if let Ran::Refused(refusal, _) = ran {
            return Outcome::Refused(refusal);
        }
        let mut standing = Standing {
            asked,
            reads: ReadSet::default(),
            at: step,
            sent: None,
        };
        let outcome = standing.landed(step, ran).unwrap_or(Outcome::Moved);
        self.standing.insert(id, standing);
        outcome
    }

    fn dropped(&mut self, id: u32) -> Flow {
        self.standing.remove(&id);
        Flow::Watching
    }

    fn stop(&mut self) -> Flow {
        self.stopping = true;
        Flow::Watching
    }

    async fn malformed(&mut self) -> Flow {
        let refused = CloseFrame {
            code: close_code::PROTOCOL,
            reason: "a frame that is not a Watch".into(),
        };
        let height = self.daemon.view().map_or(0, |view| view.tip().height);
        match self.send(height, Message::Close(Some(refused))).await {
            Flow::Watching => Flow::Refused,
            other => other,
        }
    }

    async fn hear_close(self, frames: SplitStream<WebSocket>) {
        let Socket {
            client: _client,
            pull,
            stopping,
            ..
        } = self;
        if stopping {
            return;
        }
        let until_close = frames
            .take_while(|frame| {
                let open = matches!(frame, Ok(message) if !matches!(message, Message::Close(_)));
                std::future::ready(open)
            })
            .for_each(|_| std::future::ready(()));
        tokio::select! {
            () = until_close => {}
            _ = pull.cut => {}
        }
    }

    async fn send(&mut self, height: u64, message: Message) -> Flow {
        self.pull.writing.begin(height);
        let send = self.client.send(message);
        pin_mut!(send);
        loop {
            tokio::select! {
                sent = &mut send => {
                    self.pull.writing.end();
                    return sent.map_or(Flow::Ended, |()| Flow::Watching);
                }
                dropped = &mut self.pull.cut, if !self.stopping => match dropped {
                    Ok(()) => self.stopping = true,
                    Err(_) => return Flow::Ended,
                },
            }
        }
    }
}

async fn rerun<E: Context>(
    step: u64,
    newest: Arc<View<E>>,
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
    let reran = offload(move || {
        let started = Instant::now();
        let ran: Vec<(u32, Ran)> = due
            .into_iter()
            .map(|(id, asked)| (id, run(&newest, &reading, layer, time, &asked)))
            .collect();
        (ran, started.elapsed())
    })
    .await;
    let Ok((ran, held)) = reran else {
        return moved(&ids);
    };
    tracing::debug!(
        target: "ducktape::http",
        event = "watch_reran",
        step,
        ?layer,
        count = ids.len() as u64,
        held_ms = held.as_millis() as u64,
        "standing queries ran again at a block's view"
    );
    ran
}

impl Standing {
    fn moved_by(&self, height: u64, written: &Written) -> bool {
        let older = self.at < height;
        older && self.reads.touched(written)
    }

    fn landed(&mut self, height: u64, ran: Ran) -> Option<Outcome> {
        self.at = height;
        match ran {
            Ran::Answered(bytes, reads) => self.answered(bytes, reads),
            Ran::Refused(refusal, reads) => self.refused(refusal, reads),
            Ran::Moved(reads) => self.moved(reads),
        }
    }

    fn answered(&mut self, bytes: Vec<u8>, reads: ReadSet) -> Option<Outcome> {
        self.reads = reads;
        let digest = Sha256::hash(&[bytes.as_slice()]);
        let unchanged = self.sent.as_ref() == Some(&digest);
        self.sent = Some(digest);
        (!unchanged).then_some(Outcome::Answered(bytes))
    }

    fn refused(&mut self, refusal: Refusal, reads: ReadSet) -> Option<Outcome> {
        self.reads = reads;
        self.sent = None;
        Some(Outcome::Refused(refusal))
    }

    fn moved(&mut self, reads: Option<ReadSet>) -> Option<Outcome> {
        self.reads.union(widened(reads, &self.asked.target));
        self.sent = None;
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
        Ok(Watch::Ask { id, frame }) => Next::Ask { id, frame },
        Ok(Watch::Drop { id }) => Next::Drop(id),
        Err(_) => Next::Malformed,
    }
}

fn asked_first<E: Context>(
    newest: &View<E>,
    reading: &Reading<E>,
    layer: Layer,
    network: &[u8],
    time: u64,
    frame: &[u8],
) -> Result<(Asked, Ran), Refusal> {
    let submission = node::verify_query(frame, network)?;
    let fresh = reading.source().fresh(&submission);
    let asked = Asked::from(submission);
    let ran = match fresh {
        Ok(Ok(())) => run(newest, reading, layer, time, &asked),
        Ok(Err(refusal)) => return Err(refusal),
        Err(_) => Ran::Moved(None),
    };
    Ok((asked, ran))
}

fn run<E: Context>(
    newest: &View<E>,
    reading: &Reading<E>,
    layer: Layer,
    time: u64,
    asked: &Asked,
) -> Ran {
    let judging = crate::readers::judged(newest, &asked.signer, time);
    let admitted = match tokio::runtime::Handle::current().block_on(judging) {
        Ok(Ok(judged)) => judged.admitted(&Read::Program(&asked.target)),
        Ok(Err(refusal)) => Err(refusal),
        Err(error) => return unrun(&error),
    };
    if let Err(refusal) = admitted {
        return Ran::Refused(refusal, ReadSet::default());
    }
    let source = reading.source();
    let origin = Origin::External(asked.signer.clone());
    let answer = source.watch(layer, time, origin, &asked.target, asked.payload.clone());
    match tokio::runtime::Handle::current().block_on(answer) {
        Ok((Ok(bytes), reads)) => Ran::Answered(bytes, reads),
        Ok((Err(refusal), reads)) => ran_refused(refusal, reads),
        Err(error) => unrun(&error),
    }
}

fn ran_refused(refusal: Refusal, reads: ReadSet) -> Ran {
    let out_of_fuel = refusal.reason == reason::TRAP && refusal.sentence == host::OUT_OF_FUEL;
    match out_of_fuel {
        true => Ran::Moved(Some(reads)),
        false => Ran::Refused(refusal, reads),
    }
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

fn widened(reads: Option<ReadSet>, target: &str) -> ReadSet {
    let mut reads = reads.unwrap_or_default();
    reads.whole(target);
    reads.point(host::PROGRAMS, target.as_bytes());
    reads
}

fn moved(ids: &[u32]) -> Vec<(u32, Ran)> {
    ids.iter().map(|id| (*id, Ran::Moved(None))).collect()
}

fn unserved() -> Refusal {
    Refusal::new(reason::UNSUPPORTED, "this node cannot serve the request")
}

fn pulled_on(flow: Flow) -> Flow {
    match flow {
        Flow::Watching | Flow::Pulled => Flow::Pulled,
        Flow::Stopped => Flow::Stopped,
        Flow::Ended => Flow::Ended,
        Flow::Refused => Flow::Refused,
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

fn binary(pushed: &Pushed) -> Message {
    Message::Binary(abi::encode(pushed).into())
}

fn ping(height: u64) -> Message {
    Message::Ping(Bytes::copy_from_slice(&height.to_le_bytes()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use abi::{Refusal, reason};
    use host::{ReadSet, Written};

    use abi::Entry;
    use axum::extract::ws::Message;

    use super::{
        Asked, MOST_LISTED, Next, Owes, Ran, Seed, Standing, after_page, heard, owes, past,
        ran_refused,
    };
    use crate::wire::{Outcome, Watch};

    type E = commonware_runtime::tokio::Context;

    #[test]
    fn a_follow_owes_nothing_before_its_first_reading_its_seed_at_it_and_each_write_after() {
        assert!(matches!(owes::<u64>(Seed::Owed, None), Owes::Nothing));
        assert!(matches!(owes(Seed::Owed, Some(7)), Owes::Seed(7)));
        assert!(matches!(owes(Seed::Given, Some(8)), Owes::Writes));
        assert!(matches!(owes::<u64>(Seed::Given, None), Owes::Writes));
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

    fn standing() -> Standing {
        Standing {
            asked: Asked {
                signer: Vec::new(),
                target: "probe".into(),
                payload: Vec::new(),
            },
            reads: ReadSet::default(),
            at: 1,
            sent: None,
        }
    }

    fn wrote(program: &str, key: &[u8]) -> Written {
        Written::from([(program.to_owned(), BTreeSet::from([key.to_vec()]))])
    }

    fn answered(bytes: &[u8]) -> Ran {
        Ran::Answered(bytes.to_vec(), ReadSet::default())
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
    fn a_rerun_out_of_fuel_is_moved_and_runs_again_on_any_later_write_to_its_program_or_code() {
        let mut standing = standing();
        let spent = Refusal::new(reason::TRAP, host::OUT_OF_FUEL);
        let ran = ran_refused(spent, ReadSet::default());
        assert_eq!(standing.landed(2, ran), Some(Outcome::Moved));
        assert!(!standing.moved_by(2, &wrote("probe", b"any")));
        assert!(standing.moved_by(3, &wrote("probe", b"any")));
        assert!(standing.moved_by(3, &wrote(host::PROGRAMS, b"probe")));
        assert!(!standing.moved_by(3, &wrote("other", b"any")));
        let refused = ran_refused(Refusal::new("probe", "no"), ReadSet::default());
        let landed = standing.landed(3, refused);
        assert!(matches!(landed, Some(Outcome::Refused(_))));
    }
}
