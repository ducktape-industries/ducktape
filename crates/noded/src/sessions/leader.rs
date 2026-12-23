//! One session this node leads: it rebuilds the state its commits end at, commits any voided range
//! again, then serves the room on the relay, running each input as the next tick and committing each
//! period. It ends interrupted (anyone may lead at once) or failed (with why this code cannot be led).
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use abi::carrier::sessions;
use abi::session::{
    Event, INPUT_TRACKS, Input, Log, Row, STATE_TRACK, Sent, Session, Standing, Tick, Write, again,
    unled,
};
use abi::version::Version;
use abi::{BlobId, Root};
use live_wire::{Alias, Code, Control, Mode, RequestId, Start, Track};
use tokio::sync::{oneshot, watch};

use super::TARGET;
use super::chain::{
    Handed, Telling, a_block_carries, blob_body, commit_at, commit_overhead, key_account, log_of,
    room_relay, setting, submit,
};
use super::checker::{proven, unsigned_in};
use super::process::Process;
use super::room::{Room, State, TooLarge};
use crate::live::{Inbound, Local, Out};
use crate::{Context, Daemon, Error, Result};

const STATE: RequestId = 1;
const WATCH: RequestId = 2;
const FIRST_SUBSCRIBE: RequestId = 3;

#[derive(Clone, Debug)]
pub(super) struct Turn {
    pub height: u64,
    pub code: BlobId,
    pub row: Row,
}

pub(super) type Turns = watch::Receiver<Turn>;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Ended {
    Interrupted(String),
    Failed {
        reason: &'static str,
        detail: String,
    },
}

type Led<T> = std::result::Result<T, Ended>;

impl From<Error> for Ended {
    fn from(error: Error) -> Ended {
        Ended::Interrupted(error.to_string())
    }
}

impl From<TooLarge> for Ended {
    fn from(TooLarge(why): TooLarge) -> Ended {
        failed(unled::TOO_LARGE)(why)
    }
}

fn failed<T: ToString>(reason: &'static str) -> impl Fn(T) -> Ended {
    move |why| Ended::Failed {
        reason,
        detail: why.to_string(),
    }
}

pub(super) fn unloaded(error: Error) -> Ended {
    match error {
        Error::Session(why) => failed(unled::CODE_REFUSED)(why),
        other => failed(unled::NOT_STARTED)(other),
    }
}

pub(super) fn unstepped(error: Error) -> Ended {
    match error {
        Error::Session(why) => failed(unled::TOO_LARGE)(why),
        other => other.into(),
    }
}

pub(super) fn untracked(code: Code) -> Ended {
    let reason = match code {
        Code::NotGranted => unled::NOT_GRANTED,
        Code::TooLarge => unled::TOO_LARGE,
        Code::BadProof
        | Code::Unknown
        | Code::Duplicate
        | Code::Malformed
        | Code::Unsupported
        | Code::Other(_) => unled::NOT_STARTED,
    };
    failed(reason)(format!(
        "the relay refused the room's own tracks: {}",
        code.as_str()
    ))
}

pub(super) async fn lead<E: Context>(
    daemon: Arc<Daemon<E>>,
    session: Session,
    turns: Turns,
) -> Ended {
    tracing::info!(target: TARGET, event = "session_leading", program = %session.program, room = %session.room, "this node leads a session");
    let ended = match Leader::start(daemon, session.clone(), turns).await {
        Ok(leader) => leader.serve().await,
        Err(ended) => ended,
    };
    tracing::info!(target: TARGET, event = "session_left", program = %session.program, room = %session.room, ?ended, "this node stopped leading a session");
    ended
}

/// What became of a voided commit while its leader told the role about it.
enum Moved {
    CommittedAgain,
    Judged,
    Refused(String),
}

struct Seat<E: Context> {
    daemon: Arc<Daemon<E>>,
    code: BlobId,
    version: u64,
    dir: PathBuf,
    process: Option<Process>,
    session: Session,
    room: Room,
}

async fn loaded<E: Context>(
    daemon: &Daemon<E>,
    process: &mut Process,
    program: &str,
    code: Vec<u8>,
    state: State,
) -> Result<Root> {
    let (limits, setting) = setting(daemon, program)?;
    process
        .start(code, setting, limits, state.into_iter().collect())
        .await
}

async fn rebuilt<E: Context>(
    daemon: &Daemon<E>,
    session: &Session,
    row: &Row,
    process: &mut Process,
) -> Result<State> {
    let Some(log) = last_log(daemon, session, row).await? else {
        return Ok(State::new());
    };
    let code = blob_body(daemon, &log.code).await?;
    let mut state: State = log.snapshot.into_iter().collect();
    loaded(daemon, process, &session.program, code, state.clone()).await?;
    for Tick { tick, inputs, .. } in log.ticks {
        let (writes, _) = process.step(tick, inputs).await?;
        super::room::applied(&mut state, &writes);
    }
    Ok(state)
}

impl<E: Context> Seat<E> {
    async fn take(daemon: Arc<Daemon<E>>, session: Session, turn: Turn) -> Led<Seat<E>> {
        let Turn { code, row, .. } = turn;
        let (_, session::Setting { version, .. }) = setting(&daemon, &session.program)?;
        let place = abi::hex(&super::decide::place(&session, &[]));
        let dir = daemon.dir.join("sessions").join(place);
        let body = blob_body(&daemon, &code)
            .await
            .map_err(failed(unled::CODE_MISSING))?;
        let mut process = Process::spawn(&dir).map_err(failed(unled::NOT_STARTED))?;
        let state = rebuilt(&daemon, &session, &row, &mut process)
            .await
            .map_err(failed(unled::HISTORY_MISSING))?;
        let root = loaded(&daemon, &mut process, &session.program, body, state.clone())
            .await
            .map_err(unloaded)?;
        if root != row.tip.root {
            return Err(failed(unled::HISTORY_MISSING)(
                "the state rebuilt from the commits is not the one they end at",
            ));
        }
        let room = Room::new(session.clone(), daemon.key.clone(), state, &row.tip);
        Ok(Seat {
            daemon,
            code,
            version,
            dir,
            process: Some(process),
            session,
            room,
        })
    }

    async fn run(&mut self, tick: u64, inputs: Vec<Input>) -> Led<(Vec<Write>, Root)> {
        let process = match self.process.take() {
            Some(process) => process,
            None => {
                let body = blob_body(&self.daemon, &self.code)
                    .await
                    .map_err(failed(unled::CODE_MISSING))?;
                let mut process = Process::spawn(&self.dir).map_err(failed(unled::NOT_STARTED))?;
                let state = self.room.state().clone();
                loaded(
                    &self.daemon,
                    &mut process,
                    &self.session.program,
                    body,
                    state,
                )
                .await
                .map_err(unloaded)?;
                process
            }
        };
        self.process
            .insert(process)
            .step(tick, inputs)
            .await
            .map_err(unstepped)
    }

    fn rest(&mut self) {
        let nobody_plays = self.room.present().is_empty() && self.room.all_committed();
        if nobody_plays {
            self.process = None;
        }
    }

    async fn recommit(&mut self, turns: &mut Turns) -> Led<u64> {
        loop {
            let row = turns.borrow_and_update().row.clone();
            let Some(&voided) = row.redo.first() else {
                return Ok(row.tip.next);
            };
            let committed = commit_at(&self.daemon, &self.session, voided)
                .await
                .map_err(failed(unled::HISTORY_MISSING))?;
            let log = log_of(&self.daemon, &committed.commit)
                .await
                .map_err(failed(unled::HISTORY_MISSING))?;
            let (log, unsigned) = self.unsigned(voided, &committed.standing, log).await?;
            if let Some(unsigned) = unsigned {
                let told = self
                    .tells(turns, voided, &committed.standing, unsigned)
                    .await?;
                let unheard = matches!(told, Moved::Refused(_));
                if !unheard {
                    continue;
                }
            }
            let mut ticks = Vec::with_capacity(log.ticks.len());
            for (tick, inputs) in again(&log, &committed.standing) {
                let (writes, root) = self.run(tick, inputs.clone()).await?;
                self.room.took(&inputs, &writes, root);
                ticks.push(Tick { tick, inputs, root });
            }
            let again = self.room.again(self.code, log.from, log.to, ticks);
            let bytes = abi::encode(&again).len();
            if !a_block_carries(commit_overhead(&self.daemon)?, bytes) {
                return Err(failed(unled::TOO_LARGE)(
                    "the room's state and a voided range are more than one block holds",
                ));
            }
            let commit = sessions::Act::Commit(again);
            let moved = self
                .tells(turns, voided, &committed.standing, commit)
                .await?;
            match moved {
                Moved::CommittedAgain => self.room.committed_again(log.to + 1),
                Moved::Judged => {
                    return Err(Ended::Interrupted(
                        "a voided range was judged anew while it was committed again".into(),
                    ));
                }
                Moved::Refused(why) => return Err(failed(unled::COMMIT_REFUSED)(why)),
            }
        }
    }

    async fn unsigned(
        &self,
        voided: u64,
        standing: &Standing,
        log: Log,
    ) -> Led<(Log, Option<sessions::Act>)> {
        let found_already = matches!(standing, Standing::Unsigned { .. });
        let judged = self.version >= Version::RoomFaults as u64;
        match judged && !found_already {
            true => Ok(unsigned_in(&self.session, voided, self.version, log).await?),
            false => Ok((log, None)),
        }
    }

    async fn tells(
        &self,
        turns: &mut Turns,
        voided: u64,
        standing: &Standing,
        act: sessions::Act,
    ) -> Led<Moved> {
        let mut telling = Telling::of(act);
        loop {
            let (height, period, first) = {
                let turn = turns.borrow_and_update();
                let first = turn.row.redo.first().copied();
                (turn.height, turn.row.declared.commit_every, first)
            };
            if first != Some(voided) {
                return Ok(Moved::CommittedAgain);
            }
            let now = commit_at(&self.daemon, &self.session, voided).await?;
            if now.standing != *standing {
                return Ok(Moved::Judged);
            }
            let refused = match telling.due(height, period) {
                true => telling.tell(&self.daemon, height).await,
                false => None,
            };
            if let Some(why) = refused {
                return Ok(Moved::Refused(why));
            }
            turns
                .changed()
                .await
                .map_err(|_| Ended::Interrupted("released while committing again".into()))?;
        }
    }
}

struct InFlight {
    since: u64,
    at: u64,
}

struct Leader<E: Context> {
    seat: Seat<E>,
    turns: Turns,
    local: Local,
    namespace: String,
    tick_micros: u64,
    overhead: usize,
    origin_tick: u64,
    origin: Instant,
    last_tick: Option<u64>,
    subscribers: u32,
    inputs: HashMap<Alias, u64>,
    holders: HashMap<(u64, Vec<u8>), bool>,
    asked: HashMap<RequestId, u64>,
    next_request: RequestId,
    up: BTreeSet<u64>,
    watched: bool,
    in_flight: Option<InFlight>,
    answer: Option<oneshot::Receiver<Handed>>,
    refused: bool,
}

pub(super) fn input_account(name: &str) -> Option<u64> {
    name.strip_prefix(INPUT_TRACKS)?
        .strip_prefix('/')?
        .parse()
        .ok()
}

fn relay_closed() -> Ended {
    Ended::Interrupted("the relay closed the session".into())
}

async fn answered(answer: &mut Option<oneshot::Receiver<Handed>>) -> Handed {
    let handed = match answer {
        Some(answer) => answer.await.unwrap_or(Handed::Unsent),
        None => std::future::pending().await,
    };
    *answer = None;
    handed
}

impl<E: Context> Leader<E> {
    async fn start(daemon: Arc<Daemon<E>>, session: Session, mut turns: Turns) -> Led<Leader<E>> {
        let overhead = commit_overhead(&daemon)?;
        let turn = turns.borrow().clone();
        let tick_micros = turn.row.declared.tick_micros;
        let mut seat = Seat::take(daemon, session, turn).await?;
        let origin_tick = seat.recommit(&mut turns).await?;
        let (local, namespace) = room_relay(&seat.daemon, &seat.session)
            .await
            .map_err(failed(unled::NO_ACCOUNT))?;
        let leader = Leader {
            seat,
            turns,
            local,
            namespace,
            tick_micros,
            overhead,
            origin_tick,
            origin: Instant::now(),
            last_tick: None,
            subscribers: 0,
            inputs: HashMap::new(),
            holders: HashMap::new(),
            asked: HashMap::new(),
            next_request: FIRST_SUBSCRIBE,
            up: BTreeSet::new(),
            watched: false,
            in_flight: None,
            answer: None,
            refused: false,
        };
        leader.open().await?;
        Ok(leader)
    }

    async fn open(&self) -> Led<()> {
        let publish = Control::Publish {
            request: STATE,
            track: Track {
                namespace: self.namespace.clone(),
                name: STATE_TRACK.into(),
            },
            mode: Mode::Stream,
            priority: 0,
        };
        let watch = Control::Watch {
            request: WATCH,
            namespace: self.namespace.clone(),
        };
        let asks = [publish, watch].map(Inbound::Control);
        self.say(asks).await
    }

    async fn say(&self, said: impl IntoIterator<Item = Inbound>) -> Led<()> {
        for said in said {
            self.local
                .inbound
                .send(said)
                .await
                .map_err(|_| relay_closed())?;
        }
        Ok(())
    }

    async fn serve(mut self) -> Ended {
        loop {
            let served = tokio::select! {
                biased;
                handed = answered(&mut self.answer) => self.handed(handed),
                outs = self.local.next() => match outs {
                    Some(outs) => self.on_outs(outs).await,
                    None => Err(relay_closed()),
                },
                changed = self.turns.changed() => match changed {
                    Ok(()) => {
                        let turn = self.turns.borrow_and_update().clone();
                        self.on_block(turn).await
                    }
                    Err(_) => Err(Ended::Interrupted("released".into())),
                },
            };
            if let Err(ended) = served {
                return ended;
            }
        }
    }

    fn handed(&mut self, handed: Handed) -> Led<()> {
        match handed {
            Handed::Taken => Ok(()),
            Handed::Unsent => {
                self.in_flight = None;
                Ok(())
            }
            Handed::Refused(why) if self.refused => Err(failed(unled::COMMIT_REFUSED)(why)),
            Handed::Refused(_) => {
                self.refused = true;
                self.in_flight = None;
                Ok(())
            }
        }
    }

    async fn on_outs(&mut self, outs: Vec<Out>) -> Led<()> {
        for out in outs {
            match out {
                Out::Control(control) => self.on_control(control).await?,
                Out::Object { header, body, .. } => self.on_input(header.alias, &body).await?,
                Out::Group {
                    header, objects, ..
                } => {
                    for body in objects.iter() {
                        self.on_input(header.alias, body).await?;
                    }
                }
                Out::GroupEnd { .. } | Out::Datagram { .. } => {}
            }
        }
        Ok(())
    }

    async fn on_control(&mut self, control: Control) -> Led<()> {
        match control {
            Control::Published { request, alias } => self.published(request, alias).await,
            Control::Subscribers { request, count } => self.counted(request, count).await,
            Control::Announce { track, by, up, .. } => self.announced(&track, by, up).await,
            Control::Subscribed {
                request, alias, by, ..
            } => {
                self.subscribed(request, alias, by);
                Ok(())
            }
            Control::Ended { request, .. } if request == STATE => {
                Err(Ended::Interrupted("the session's state track ended".into()))
            }
            Control::Refused { request, code } | Control::Waiting { request, code } => {
                self.refused(request, code)
            }
            Control::Watching { request } if request == WATCH => {
                self.watched = true;
                Ok(())
            }
            Control::Hello(_)
            | Control::Challenge(_)
            | Control::Proof(_)
            | Control::Welcome(_)
            | Control::Publish { .. }
            | Control::Unpublish { .. }
            | Control::Subscribe { .. }
            | Control::Unsubscribe { .. }
            | Control::Watch { .. }
            | Control::Unwatch { .. }
            | Control::Watching { .. }
            | Control::Ended { .. }
            | Control::GoAway { .. } => Ok(()),
        }
    }

    async fn published(&mut self, request: RequestId, alias: Alias) -> Led<()> {
        if request != STATE {
            return Ok(());
        }
        let said = self.seat.room.published(alias)?;
        self.say(said).await
    }

    async fn counted(&mut self, request: RequestId, count: u32) -> Led<()> {
        let newcomer = request == STATE && count > self.subscribers;
        self.subscribers = count;
        if !newcomer {
            return Ok(());
        }
        let said = self.seat.room.keyframe()?;
        self.say(said).await
    }

    async fn announced(&mut self, track: &Track, by: u64, up: bool) -> Led<()> {
        let its_own = input_account(&track.name).filter(|account| *account == by);
        let Some(account) = its_own else {
            return Ok(());
        };
        match up {
            true => self.joined(track.clone(), account).await,
            false => self.left(account).await,
        }
    }

    async fn joined(&mut self, track: Track, account: u64) -> Led<()> {
        self.up.insert(account);
        let request = self.next_request;
        self.next_request += 1;
        self.asked.insert(request, account);
        let subscribe = Control::Subscribe {
            request,
            track,
            from: Start::Next,
        };
        self.say([Inbound::Control(subscribe)]).await?;
        if self.seat.room.present().contains(&account) {
            return Ok(());
        }
        self.step(vec![Input {
            account,
            event: Event::Joined,
        }])
        .await
    }

    async fn left(&mut self, account: u64) -> Led<()> {
        self.up.remove(&account);
        if !self.seat.room.present().contains(&account) {
            return Ok(());
        }
        self.step(vec![Input {
            account,
            event: Event::Left,
        }])
        .await
    }

    fn subscribed(&mut self, request: RequestId, alias: Alias, by: u64) {
        let Some(&account) = self.asked.get(&request) else {
            return;
        };
        if account == by {
            self.inputs.insert(alias, account);
        }
    }

    fn refused(&mut self, request: RequestId, code: Code) -> Led<()> {
        let ours = request == STATE || request == WATCH;
        match ours {
            true => Err(untracked(code)),
            false => Ok(()),
        }
    }

    async fn on_input(&mut self, alias: Alias, body: &[u8]) -> Led<()> {
        let Some(&account) = self.inputs.get(&alias) else {
            return Ok(());
        };
        let Ok(sent) = abi::decode::<Sent>(body) else {
            return Ok(());
        };
        if !self.signed_by(account, &sent).await {
            let session = &self.seat.session;
            tracing::debug!(target: TARGET, event = "session_input_dropped", program = %session.program, room = %session.room, account, reason = "unsigned");
            return Ok(());
        }
        self.step(vec![Input {
            account,
            event: Event::Sent(sent),
        }])
        .await
    }

    async fn signed_by(&mut self, account: u64, sent: &Sent) -> bool {
        if !proven(&self.seat.session, sent, self.seat.version) {
            return false;
        }
        let pair = (account, sent.key.clone());
        if let Some(&held) = self.holders.get(&pair) {
            return held;
        }
        let held = key_account(&self.seat.daemon, &sent.key).await.ok() == Some(Some(account));
        self.holders.insert(pair, held);
        held
    }

    fn now_tick(&self) -> u64 {
        let elapsed = self.origin.elapsed().as_micros() as u64;
        self.origin_tick + elapsed / self.tick_micros
    }

    async fn step(&mut self, inputs: Vec<Input>) -> Led<()> {
        let tick = match self.last_tick {
            Some(last) => self.now_tick().max(last + 1),
            None => self.now_tick(),
        };
        let (writes, root) = self.seat.run(tick, inputs.clone()).await?;
        self.last_tick = Some(tick);
        let said = self.seat.room.ran(tick, inputs, writes, root)?;
        self.say(said).await
    }

    async fn on_block(&mut self, turn: Turn) -> Led<()> {
        let Turn { height, code, row } = turn;
        if code != self.seat.code {
            return Err(Ended::Interrupted("the room's code moved".into()));
        }
        let gone: Vec<u64> = match self.watched {
            true => self
                .seat
                .room
                .present()
                .difference(&self.up)
                .copied()
                .collect(),
            false => Vec::new(),
        };
        for account in gone {
            self.left(account).await?;
        }
        self.holders.clear();
        self.settled(height, &row);
        self.seat.rest();
        let period_over = height >= row.since.saturating_add(row.declared.commit_every);
        let due = period_over || self.seat.room.behind();
        match due && self.in_flight.is_none() {
            true => self.commit(height, &row).await,
            false => Ok(()),
        }
    }

    fn settled(&mut self, height: u64, row: &Row) {
        let Some(flight) = &self.in_flight else {
            return;
        };
        let took = row.since != flight.since;
        let unanswered = height >= flight.at.saturating_add(row.declared.commit_every);
        if took {
            self.seat.room.committed(&row.tip);
            self.refused = false;
        }
        if took || unanswered {
            self.in_flight = None;
        }
    }

    async fn commit(&mut self, height: u64, row: &Row) -> Led<()> {
        let to = self.now_tick().saturating_sub(1);
        let overhead = self.overhead;
        let log = self
            .seat
            .room
            .log(self.seat.code, row.tip.next, to, |bytes| {
                a_block_carries(overhead, bytes)
            })?;
        let act = match log {
            Some(log) => {
                self.keys_held(&log.ticks).await?;
                sessions::Act::Commit(log)
            }
            None if self.seat.room.present().is_empty() => return Ok(()),
            None => sessions::Act::Claim(self.seat.session.clone()),
        };
        let (tell, answer) = oneshot::channel();
        let daemon = self.seat.daemon.clone();
        tokio::spawn(async move {
            let _ = tell.send(submit(&daemon, act).await);
        });
        self.answer = Some(answer);
        self.in_flight = Some(InFlight {
            since: row.since,
            at: height,
        });
        Ok(())
    }

    async fn keys_held(&self, ticks: &[Tick]) -> Led<()> {
        for (account, key) in signers(ticks) {
            let held = key_account(&self.seat.daemon, &key).await? == Some(account);
            if !held {
                return Err(Ended::Interrupted(format!(
                    "a key of account {account} left it before its inputs were committed"
                )));
            }
        }
        Ok(())
    }
}

fn signers(ticks: &[Tick]) -> BTreeSet<(u64, Vec<u8>)> {
    ticks
        .iter()
        .flat_map(|tick| &tick.inputs)
        .filter_map(|input| match &input.event {
            Event::Sent(sent) => Some((input.account, sent.key.clone())),
            Event::Joined | Event::Left => None,
        })
        .collect()
}

async fn last_log<E: Context>(
    daemon: &Daemon<E>,
    session: &Session,
    row: &Row,
) -> Result<Option<Log>> {
    for index in (0..row.commits).rev() {
        let committed = commit_at(daemon, session, index).await?;
        let standing = committed.standing == Standing::Standing;
        let ends_at_the_tip = committed.commit.end_root == row.tip.root
            && committed.commit.to.saturating_add(1) == row.tip.next;
        if standing && ends_at_the_tip {
            return log_of(daemon, &committed.commit).await.map(Some);
        }
    }
    Ok(None)
}
