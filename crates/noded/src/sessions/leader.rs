//! One session this node leads: it rebuilds the state its commits end at, commits any voided
//! range again, then serves the room on the relay, running each input as the next tick and
//! committing each period, until the room's code moves and the next lead runs the new code.
use crate::DescriptorChain as _;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Instant;

use abi::role::identity;
use abi::session::{
    Commit, Committed, Declared, Event, INPUT_TRACKS, Input, Keyframe, Log, Op, PRECONF_NAMESPACE,
    Preconf, Query, Reply, Row, STATE_TRACK, Sent, Session, Signed, Standing, Tick, Update, Write,
    again, input_statement,
};
use abi::{BlobId, Origin, ProgramId, Root, role};
use bytes::Bytes;
use commonware_cryptography::{Digestible as _, Signer as _};
use host::Layer;
use keyscheme::KeyScheme;
use live_wire::{Alias, Control, GroupHeader, Mode, RequestId, Start, Track};
use tokio::sync::watch;

use super::process::Process;
use super::{TARGET, ask, submit};
use crate::live::{Inbound, Local, Network, Out};
use crate::{Context, Daemon, Error, Result};

const STATE: RequestId = 1;
const WATCH: RequestId = 2;
const FIRST_SUBSCRIBE: RequestId = 3;

type State = BTreeMap<Vec<u8>, Vec<u8>>;
type Rows = watch::Receiver<(u64, Row)>;

pub(crate) async fn lead<E: Context>(
    daemon: Arc<Daemon<E>>,
    role: ProgramId,
    session: Session,
    mut rows: Rows,
) {
    tracing::info!(target: TARGET, event = "session_leading", program = %session.program, room = %session.room, "this node leads a session");
    let ended = match Leader::start(daemon, role, session.clone(), &mut rows).await {
        Ok(leader) => leader.serve(rows).await,
        Err(error) => error,
    };
    tracing::info!(target: TARGET, event = "session_left", program = %session.program, room = %session.room, %ended, "this node stopped leading a session");
}

struct InFlight {
    since: u64,
    at: u64,
}

struct Leader<E: Context> {
    daemon: Arc<Daemon<E>>,
    role: ProgramId,
    session: Session,
    declared: Declared,
    code: BlobId,
    process: Process,
    local: Local,
    namespace: String,
    origin_tick: u64,
    origin: Instant,
    last_tick: Option<u64>,
    base: State,
    base_present: BTreeSet<u64>,
    state: State,
    present: BTreeSet<u64>,
    ran: Vec<(Tick, Vec<Write>)>,
    root: Root,
    state_alias: Option<Alias>,
    group: u64,
    object: u32,
    subscribers: u32,
    inputs: HashMap<Alias, u64>,
    holders: HashMap<(u64, Vec<u8>), bool>,
    asked: HashMap<RequestId, u64>,
    next_request: RequestId,
    up: BTreeSet<u64>,
    watched: bool,
    in_flight: Option<InFlight>,
}

fn applied(state: &mut State, writes: &[Write]) {
    for (key, value) in writes {
        match value {
            Some(value) => state.insert(key.clone(), value.clone()),
            None => state.remove(key),
        };
    }
}

fn present_after(present: &mut BTreeSet<u64>, inputs: &[Input]) {
    for input in inputs {
        match input.event {
            Event::Joined => {
                present.insert(input.account);
            }
            Event::Left => {
                present.remove(&input.account);
            }
            Event::Sent(_) => {}
        }
    }
}

fn input_account(name: &str) -> Option<u64> {
    name.strip_prefix(INPUT_TRACKS)?
        .strip_prefix('/')?
        .parse()
        .ok()
}

impl<E: Context> Leader<E> {
    async fn start(
        daemon: Arc<Daemon<E>>,
        role: ProgramId,
        session: Session,
        rows: &mut Rows,
    ) -> std::result::Result<Leader<E>, Error> {
        let row = rows.borrow().1.clone();
        let account = program_account(&daemon, &session.program).await?;
        let code = live_code(&daemon, &session.program)?;
        let (limits, network) = {
            let view = daemon.view()?;
            let source = view.source();
            (source.limits(), source.network().to_vec())
        };
        let dir = daemon
            .dir
            .join("sessions")
            .join(abi::hex(&super::decide::place(&session, &[])));
        let mut process = Process::spawn(&dir)?;
        let rebuilt = rebuilt(&daemon, &role, &session, &row).await?;
        let snapshot = rebuilt
            .as_ref()
            .map_or_else(Vec::new, |log| log.snapshot.clone());
        let mut state: State = snapshot.iter().cloned().collect();
        let ran = rebuilt.as_ref().map_or(code, |log| log.code);
        let mut root = process
            .start(
                blob_body(&daemon, &ran).await?,
                network.clone(),
                session.program.clone(),
                limits,
                snapshot,
            )
            .await?;
        for tick in rebuilt.iter().flat_map(|log| &log.ticks) {
            let (writes, ran) = process.step(tick.tick, tick.inputs.clone()).await?;
            applied(&mut state, &writes);
            root = ran;
        }
        if root != row.tip.root {
            return Err(Error::Session(
                "the state rebuilt from the commits is not the one they end at".into(),
            ));
        }
        if ran != code {
            let rebuilt_state = state.clone().into_iter().collect();
            process
                .start(
                    blob_body(&daemon, &code).await?,
                    network,
                    session.program.clone(),
                    limits,
                    rebuilt_state,
                )
                .await?;
        }
        let mut leader = Leader {
            local: daemon.live.open_local(account),
            namespace: format!(
                "{}/{}/{}",
                Network::chain_id(
                    &daemon.descriptor.network,
                    &daemon.descriptor.genesis_block().digest().0
                ),
                session.program,
                session.room
            ),
            daemon,
            role,
            declared: row.declared,
            code,
            process,
            origin_tick: row.tip.next,
            origin: Instant::now(),
            last_tick: None,
            base: state.clone(),
            base_present: row.tip.present.iter().copied().collect(),
            present: row.tip.present.iter().copied().collect(),
            state,
            ran: Vec::new(),
            root,
            state_alias: None,
            group: 0,
            object: 0,
            subscribers: 0,
            inputs: HashMap::new(),
            holders: HashMap::new(),
            asked: HashMap::new(),
            next_request: FIRST_SUBSCRIBE,
            up: BTreeSet::new(),
            watched: false,
            in_flight: None,
            session,
        };
        leader.recommit(rows).await?;
        leader.open().await?;
        Ok(leader)
    }

    /// Commits each voided range again, in order, running its same inputs from the state the
    /// commits before it end at.
    async fn recommit(&mut self, rows: &mut Rows) -> Result<()> {
        loop {
            let row = rows.borrow().1.clone();
            let Some(&voided) = row.redo.first() else {
                self.origin_tick = row.tip.next;
                return Ok(());
            };
            let committed = commit_at(&self.daemon, &self.role, &self.session, voided).await?;
            let log = log_of(&self.daemon, &committed.commit).await?;
            let snapshot: Vec<(Vec<u8>, Vec<u8>)> = self.state.clone().into_iter().collect();
            let mut ticks = Vec::with_capacity(log.ticks.len());
            for (tick, inputs) in again(&log, &committed.standing) {
                let (writes, root) = self.process.step(tick, inputs.clone()).await?;
                applied(&mut self.state, &writes);
                present_after(&mut self.present, &inputs);
                self.root = root;
                ticks.push(Tick { tick, inputs, root });
            }
            let again = Log {
                session: self.session.clone(),
                code: self.code,
                from: log.from,
                to: log.to,
                snapshot,
                present: self.base_present.iter().copied().collect(),
                ticks,
            };
            submit(&self.daemon, &self.role, &Op::Commit(again)).await;
            let taken = rows
                .wait_for(|(_, row)| row.redo.first() != Some(&voided))
                .await;
            if taken.is_err() {
                return Err(Error::Session(
                    "released while committing a voided range".into(),
                ));
            }
            self.base = self.state.clone();
            self.base_present = self.present.clone();
        }
    }

    async fn open(&mut self) -> Result<()> {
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
        self.control(publish).await?;
        self.control(watch).await
    }

    async fn control(&self, control: Control) -> Result<()> {
        self.local
            .inbound
            .send(Inbound::Control(control))
            .await
            .map_err(|_| Error::Session("the relay closed the session".into()))
    }

    async fn serve(mut self, mut rows: Rows) -> Error {
        loop {
            let served = tokio::select! {
                biased;
                outs = self.local.next() => match outs {
                    Some(outs) => self.on_outs(outs).await,
                    None => Err(Error::Session("the relay closed the session".into())),
                },
                changed = rows.changed() => match changed {
                    Ok(()) => {
                        let (height, row) = rows.borrow_and_update().clone();
                        self.on_block(height, row).await
                    }
                    Err(_) => Err(Error::Session("released".into())),
                },
            };
            if let Err(error) = served {
                return error;
            }
        }
    }

    async fn on_outs(&mut self, outs: Vec<Out>) -> Result<()> {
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

    async fn on_control(&mut self, control: Control) -> Result<()> {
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
            Control::Ended { request, .. } => self.ended(request),
            Control::Refused { request, code } => self.refused(request, code.as_str()),
            Control::Waiting { request, .. } => self.refused(request, "not_granted"),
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
            | Control::GoAway { .. } => Ok(()),
        }
    }

    async fn published(&mut self, request: RequestId, alias: Alias) -> Result<()> {
        if request != STATE {
            return Ok(());
        }
        self.state_alias = Some(alias);
        self.keyframe().await
    }

    async fn counted(&mut self, request: RequestId, count: u32) -> Result<()> {
        let newcomer = request == STATE && count > self.subscribers;
        self.subscribers = count;
        match newcomer {
            true => self.keyframe().await,
            false => Ok(()),
        }
    }

    async fn announced(&mut self, track: &Track, by: u64, up: bool) -> Result<()> {
        let Some(account) = input_account(&track.name) else {
            return Ok(());
        };
        let its_own = account == by;
        if !its_own {
            return Ok(());
        }
        match up {
            true => self.joined(track.clone(), account).await,
            false => self.left(account).await,
        }
    }

    async fn joined(&mut self, track: Track, account: u64) -> Result<()> {
        self.up.insert(account);
        let request = self.next_request;
        self.next_request += 1;
        self.asked.insert(request, account);
        let subscribe = Control::Subscribe {
            request,
            track,
            from: Start::Next,
        };
        self.control(subscribe).await?;
        if self.present.contains(&account) {
            return Ok(());
        }
        self.step(vec![Input {
            account,
            event: Event::Joined,
        }])
        .await
    }

    async fn left(&mut self, account: u64) -> Result<()> {
        self.up.remove(&account);
        if !self.present.contains(&account) {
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

    fn ended(&mut self, request: RequestId) -> Result<()> {
        if request == STATE {
            return Err(Error::Session("the session's state track ended".into()));
        }
        Ok(())
    }

    fn refused(&mut self, request: RequestId, code: &str) -> Result<()> {
        let ours = request == STATE || request == WATCH;
        if ours {
            return Err(Error::Session(format!(
                "the relay refused the session's own track: {code}; the room's program declares its session with program::session::declare"
            )));
        }
        Ok(())
    }

    async fn on_input(&mut self, alias: Alias, body: &[u8]) -> Result<()> {
        let Some(&account) = self.inputs.get(&alias) else {
            return Ok(());
        };
        let Ok(sent) = abi::decode::<Sent>(body) else {
            return Ok(());
        };
        if !self.signed_by(account, &sent).await {
            tracing::debug!(target: TARGET, event = "session_input_dropped", program = %self.session.program, room = %self.session.room, account, reason = "unsigned");
            return Ok(());
        }
        self.step(vec![Input {
            account,
            event: Event::Sent(sent),
        }])
        .await
    }

    /// Whether `sent`'s proof is its key's over the input's statement, and the key the
    /// account's: what the role checks again at the block that takes the commit, so an input
    /// this fails would void the commit holding it.
    async fn signed_by(&mut self, account: u64, sent: &Sent) -> bool {
        let statement = input_statement(&self.session, sent.seq, &sent.body);
        let proven = KeyScheme::from_scheme(sent.scheme).is_some_and(|scheme| {
            scheme.verify(
                &sent.key,
                abi::view_sign::VIEW_SIGN.as_bytes(),
                &statement,
                &sent.proof,
            )
        });
        if !proven {
            return false;
        }
        let pair = (account, sent.key.clone());
        if let Some(&held) = self.holders.get(&pair) {
            return held;
        }
        let held = key_account(&self.daemon, &sent.key).await.ok() == Some(Some(account));
        self.holders.insert(pair, held);
        held
    }

    fn now_tick(&self) -> u64 {
        let elapsed = self.origin.elapsed().as_micros() as u64;
        self.origin_tick + elapsed / self.declared.tick_micros
    }

    async fn step(&mut self, inputs: Vec<Input>) -> Result<()> {
        let tick = match self.last_tick {
            Some(last) => self.now_tick().max(last + 1),
            None => self.now_tick(),
        };
        let (writes, root) = self.process.step(tick, inputs.clone()).await?;
        applied(&mut self.state, &writes);
        present_after(&mut self.present, &inputs);
        self.root = root;
        self.last_tick = Some(tick);
        let preconf = Preconf {
            session: self.session.clone(),
            tick,
            root,
            inputs: inputs.clone(),
            writes: writes.clone(),
        };
        self.ran.push((Tick { tick, inputs, root }, writes));
        let update = Update::Preconf(self.signed(preconf));
        self.publish(&update).await
    }

    fn signed<T: borsh::BorshSerialize>(&self, body: T) -> Signed<T> {
        let signature = self
            .daemon
            .key
            .sign(PRECONF_NAMESPACE, &abi::encode(&body))
            .as_ref()
            .to_vec();
        Signed {
            body,
            key: self.daemon.identity.clone(),
            signature,
        }
    }

    async fn keyframe(&mut self) -> Result<()> {
        let Some(alias) = self.state_alias else {
            return Ok(());
        };
        let started = self.object > 0;
        if started {
            let end = Inbound::GroupEnd {
                alias,
                group: self.group,
                complete: true,
            };
            self.local
                .inbound
                .send(end)
                .await
                .map_err(|_| Error::Session("the relay closed the session".into()))?;
            self.group += 1;
            self.object = 0;
        }
        let keyframe = Keyframe {
            session: self.session.clone(),
            tick: self.last_tick.unwrap_or(self.origin_tick),
            root: self.root,
            state: self.state.clone().into_iter().collect(),
        };
        let update = Update::Keyframe(self.signed(keyframe));
        self.publish(&update).await
    }

    async fn publish(&mut self, update: &Update) -> Result<()> {
        let Some(alias) = self.state_alias else {
            return Ok(());
        };
        let object = Inbound::Object {
            header: GroupHeader {
                alias,
                group: self.group,
            },
            object: self.object,
            body: Bytes::from(abi::encode(update)),
        };
        self.object += 1;
        self.local
            .inbound
            .send(object)
            .await
            .map_err(|_| Error::Session("the relay closed the session".into()))
    }

    async fn on_block(&mut self, height: u64, row: Row) -> Result<()> {
        if live_code(&self.daemon, &self.session.program)? != self.code {
            return Err(Error::Session("the room's code moved".into()));
        }
        let gone: Vec<u64> = match self.watched {
            true => self.present.difference(&self.up).copied().collect(),
            false => Vec::new(),
        };
        for account in gone {
            self.left(account).await?;
        }
        self.holders.clear();
        self.settled(height, &row);
        let due = height >= row.since.saturating_add(self.declared.commit_every);
        let waiting = self.in_flight.is_some();
        match due && !waiting {
            true => self.commit(height, &row).await,
            false => Ok(()),
        }
    }

    /// A commit or claim this node sent took (the row's `since` moved), or went unanswered for a
    /// commit period, so the next is sent afresh.
    fn settled(&mut self, height: u64, row: &Row) {
        let Some(flight) = &self.in_flight else {
            return;
        };
        let took = row.since != flight.since;
        let unanswered = height >= flight.at.saturating_add(self.declared.commit_every);
        if took {
            self.fold(row);
        }
        if took || unanswered {
            self.in_flight = None;
        }
    }

    fn fold(&mut self, row: &Row) {
        let committed = self
            .ran
            .iter()
            .take_while(|(tick, _)| tick.tick < row.tip.next)
            .count();
        for (_, writes) in self.ran.drain(..committed) {
            applied(&mut self.base, &writes);
        }
        self.base_present = row.tip.present.iter().copied().collect();
    }

    /// Commits the ticks run before now, or claims again when there are none. A key that left
    /// its account since it signed an input here would have the role refuse the commit, so the
    /// node stops leading instead and the session goes on from its commits.
    async fn commit(&mut self, height: u64, row: &Row) -> Result<()> {
        let to = self.now_tick().saturating_sub(1);
        let ticks: Vec<Tick> = self
            .ran
            .iter()
            .take_while(|(tick, _)| tick.tick <= to)
            .map(|(tick, _)| tick.clone())
            .collect();
        for (account, key) in signers(&ticks) {
            let held = key_account(&self.daemon, &key).await? == Some(account);
            if !held {
                return Err(Error::Session(format!(
                    "a key of account {account} left it before its inputs were committed"
                )));
            }
        }
        let nothing_to_commit = ticks.is_empty() || to < row.tip.next;
        let op = match nothing_to_commit {
            true => Op::Claim(self.session.clone()),
            false => Op::Commit(Log {
                session: self.session.clone(),
                code: self.code,
                from: row.tip.next,
                to,
                snapshot: self.base.clone().into_iter().collect(),
                present: self.base_present.iter().copied().collect(),
                ticks,
            }),
        };
        submit(&self.daemon, &self.role, &op).await;
        self.in_flight = Some(InFlight {
            since: row.since,
            at: height,
        });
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

async fn key_account<E: Context>(daemon: &Daemon<E>, key: &[u8]) -> Result<Option<u64>> {
    let view = daemon.view()?;
    let source = view.source();
    let identity = source
        .roles()
        .get(role::IDENTITY)
        .cloned()
        .ok_or_else(|| Error::Session("no program is bound to the identity role".into()))?;
    let asked = abi::encode(&identity::Query::Account(key.to_vec()));
    let answer = source
        .query(
            Layer::Confirmed,
            daemon.now(),
            Origin::System,
            &identity,
            asked,
        )
        .await?
        .map_err(Error::Refused)?;
    match abi::decode(&answer).map_err(Error::Decode)? {
        identity::Reply::Account(account) => Ok(account),
        _ => Err(Error::Session(
            "the identity role answered a key with something else".into(),
        )),
    }
}

async fn program_account<E: Context>(daemon: &Daemon<E>, program: &str) -> Result<u64> {
    let view = daemon.view()?;
    let source = view.source();
    let identity = source
        .roles()
        .get(role::IDENTITY)
        .cloned()
        .ok_or_else(|| Error::Session("no program is bound to the identity role".into()))?;
    let asked = abi::encode(&identity::Query::OfProgram(program.to_owned()));
    let answer = source
        .query(
            Layer::Confirmed,
            daemon.now(),
            Origin::System,
            &identity,
            asked,
        )
        .await?
        .map_err(Error::Refused)?;
    match abi::decode(&answer).map_err(Error::Decode)? {
        identity::Reply::Account(Some(account)) => Ok(account),
        _ => Err(Error::Session(format!(
            "{program} holds no account to lead its session as"
        ))),
    }
}

fn live_code<E: Context>(daemon: &Daemon<E>, program: &ProgramId) -> Result<BlobId> {
    daemon
        .view()?
        .source()
        .programs()?
        .get(program)
        .copied()
        .ok_or_else(|| Error::Session(format!("{program} does not run")))
}

pub(super) async fn blob_body<E: Context>(daemon: &Daemon<E>, id: &BlobId) -> Result<Vec<u8>> {
    let view = daemon.view()?;
    let framed = view
        .source()
        .blob(id, daemon.now())
        .await?
        .ok_or_else(|| Error::Session(format!("this network names no blob {id:?}")))?;
    let (_, body) = blob::parse(&framed)
        .ok_or_else(|| Error::Session(format!("blob {id:?} does not parse")))?;
    Ok(body.to_vec())
}

pub(super) async fn log_of<E: Context>(daemon: &Daemon<E>, commit: &Commit) -> Result<Log> {
    abi::decode(&blob_body(daemon, &commit.log).await?).map_err(Error::Decode)
}

pub(super) async fn commit_at<E: Context>(
    daemon: &Daemon<E>,
    role: &ProgramId,
    session: &Session,
    index: u64,
) -> Result<Committed> {
    let query = Query::Commits {
        session: session.clone(),
        after: index.checked_sub(1),
        limit: 1,
    };
    match ask(daemon, role, &query).await? {
        Reply::Commits(page) => page
            .into_iter()
            .find(|(at, _)| *at == index)
            .map(|(_, committed)| committed)
            .ok_or_else(|| Error::Session(format!("commit {index} is not kept"))),
        _ => Err(Error::Session(
            "the sessions role answered commits with something else".into(),
        )),
    }
}

/// The log of the newest standing commit that ends where the session's commits end, which the
/// state there is rebuilt from; none when the session's commits end at its start.
async fn rebuilt<E: Context>(
    daemon: &Daemon<E>,
    role: &ProgramId,
    session: &Session,
    row: &Row,
) -> Result<Option<Log>> {
    for index in (0..row.commits).rev() {
        let committed = commit_at(daemon, role, session, index).await?;
        let standing = committed.standing == Standing::Standing;
        let ends_at_the_tip = committed.commit.end_root == row.tip.root
            && committed.commit.to.saturating_add(1) == row.tip.next;
        if standing && ends_at_the_tip {
            return log_of(daemon, &committed.commit).await.map(Some);
        }
    }
    Ok(None)
}
