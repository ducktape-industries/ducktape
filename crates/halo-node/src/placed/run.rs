//! One run of a placed program: the event it is handed, its host calls served for what its
//! placement grants and in flight at once, each answer resuming it; it asks its node on one
//! session, an ask waits through the node's away state, and an aged frame is signed again.
mod carry;
mod catalog;
mod changes;
#[cfg(test)]
mod tests;

pub(crate) use carry::carry_taken;

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use abi::chain::{ANCHOR_WINDOW, Preconfirm, SubmissionId, Tip};
use abi::kernel::awaits::Ticket;
use abi::role::halo::{
    Arrived, BLOBS, BLOBS_PUT, BLOBS_READ, BlobsAsk, BlobsPut, BlobsRead, CATALOG, Capability,
    Event, FOLLOW, FollowAsk, HOLD, HTTP, HTTP_NEXT, HTTP_OPEN, Heads, INPUT, LAND, LANE, LOCK,
    MAX_PAGE, PLACEMENT, PROCESS, PROCESS_TAKES, PROVE, PROVE_CHANGES, Placement, ProcessAsk,
    QUERY, QUERY_AS, QUERY_AT, Row, Rows, SCREEN, SECRETS, SUBMIT, Seeding, WORKDIR, WorkdirAsk,
};
use abi::{
    Blob, BlobId, Cause, Entry, Env, HostOp, HostReply, Invocation, Origin, Outcome, ProgramCall,
    ProgramId, Refusal, Scan, reason,
};
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use halo::{Links, Plane};
use node_client::wire::{FactsAsk, FactsPage, Head, Located, Pinned, TxAsk, TxRef};
use node_client::{Client, PinnedHead};
use runtime::{Code, Host, Ran, Runtime};
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore, mpsc, watch};
use tokio::task::{AbortHandle, JoinSet};

use super::aside::{aside, in_turn};
use super::lane::{Arrival, Doors, Held, Lanes, Lived};
use super::workdir::Reach;
use super::{TARGET, http, locks, process, retain, secrets, state, workdir};
use crate::mesh::vouched;
use crate::{LightNode, Seek, Sought};

pub(crate) struct Served {
    pub(crate) client: Client,
    pub(crate) key: PrivateKey,
    pub(crate) network: String,
    pub(crate) runtime: Runtime,
    pub(crate) processes: process::Processes,
    pub(crate) logs: PathBuf,
    pub(crate) plane: Plane<Arc<Links>>,
    pub(crate) peering: halo::Peering,
    pub(crate) light: Arc<LightNode>,
    pub(crate) newest: watch::Sender<Option<Head>>,
    pub(crate) rejoined: watch::Sender<u64>,
    pub(crate) carrying: carry::Carrying,
    pub(crate) roles: watch::Sender<Option<abi::Roles>>,
    pub(crate) compiled: super::query::Compiled,
    pub(crate) desktop: super::desktop::Shown,
    pub(crate) reads: Arc<retain::Reads>,
    pub(crate) doors: Doors,
}

pub(crate) struct Placed {
    pub(crate) placement: Placement,
    pub(crate) targets: Vec<String>,
    pub(crate) earlier: Vec<String>,
    code: Code,
    heads: Heads,
    folder: PathBuf,
    pub(crate) handing: Arc<Handing>,
    lanes: Option<Lanes<Arc<Links>>>,
    locks: locks::Locks,
    http: http::Pool,
    runs: Runs,
    follows: std::sync::Mutex<BTreeMap<u32, (FollowAsk, AbortHandle)>>,
}

impl Placed {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        placement: Placement,
        targets: Vec<String>,
        earlier: Vec<String>,
        code: Code,
        heads: Heads,
        folder: PathBuf,
        handing: Arc<Handing>,
        lanes: Option<Lanes<Arc<Links>>>,
    ) -> Placed {
        Placed {
            placement,
            targets,
            earlier,
            code,
            heads,
            folder,
            handing,
            lanes,
            locks: locks::Locks::default(),
            http: http::Pool::default(),
            runs: Runs::default(),
            follows: std::sync::Mutex::default(),
        }
    }

    fn reaches(&self, target: &str) -> Result<(), Refusal> {
        match unreached(
            &self.placement.program,
            &self.earlier,
            &self.targets,
            target,
        ) {
            None => Ok(()),
            Some(why) => Err(Refusal::new(reason::UNAUTHORIZED, why)),
        }
    }

    fn follow(self: &Arc<Self>, served: &Arc<Served>, ask: FollowAsk) {
        let mut follows = self
            .follows
            .lock()
            .expect("the follows lock is never poisoned");
        let followed_already = follows
            .get(&ask.id)
            .is_some_and(|(held, task)| *held == ask && !task.is_finished());
        if followed_already {
            return;
        }
        if let Some((_, task)) = follows.remove(&ask.id) {
            task.abort();
        }
        let task = super::follow::followed(served.clone(), self.clone(), ask.clone());
        let Some(started) = self.runs.start(task) else {
            return;
        };
        follows.insert(ask.id, (ask, started));
    }

    pub(crate) fn reconcile_lanes(&self) {
        if let Some(lanes) = &self.lanes {
            lanes.reconcile();
        }
    }

    pub(crate) fn hand(self: &Arc<Self>, served: &Arc<Served>, head: Head) {
        let Some(_open) = self.handing.open() else {
            return;
        };
        if let Some(event) = self.handing.hand(head.height, self.heads) {
            spawn(served, self, event, head);
        }
    }

    pub(crate) fn hand_followed(
        self: &Arc<Self>,
        served: &Arc<Served>,
        ask: &FollowAsk,
        next: Option<Window>,
        event: Event,
        head: Head,
    ) {
        let Some(mut open) = self.handing.open() else {
            return;
        };
        open.passed(ask, next);
        spawn(served, self, event, head);
    }

    pub(crate) async fn retire(&self, successor: &Arc<Handing>) {
        let runs = {
            let _retired = self.handing.retire(successor);
            let follows = self
                .follows
                .lock()
                .expect("the follows lock is never poisoned");
            follows.values().for_each(|(_, follow)| follow.abort());
            self.runs.close()
        };
        if let Some(lanes) = &self.lanes {
            lanes.release().await;
        }
        tracing::info!(
            target: TARGET,
            event = "placement_retired",
            id = self.placement.id,
            program = %self.placement.program,
            "a replaced placement is handed nothing more; its runs finish on its code"
        );
        let Some(mut runs) = runs else {
            return;
        };
        let (retired, successor) = (self.handing.clone(), successor.clone());
        let (id, program) = (self.placement.id, self.placement.program.clone());
        tokio::spawn(async move {
            drained(&mut runs, &retired, &successor).await;
            tracing::info!(
                target: TARGET,
                event = "placement_drained",
                id,
                %program,
                "a retired placement's last run ended; what it left open goes to its successor"
            );
        });
    }

    pub(crate) async fn end(&self) {
        self.runs.end().await;
        if let Some(lanes) = &self.lanes {
            lanes.release().await;
        }
    }
}

pub(crate) struct Runs {
    set: std::sync::Mutex<Option<JoinSet<()>>>,
    begun: AtomicU64,
}

impl Default for Runs {
    fn default() -> Runs {
        Runs {
            set: std::sync::Mutex::new(Some(JoinSet::new())),
            begun: AtomicU64::new(0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Begun {
    pub(crate) number: u64,
    at: Instant,
}

impl Begun {
    fn lived_ms(self) -> u64 {
        u64::try_from(self.at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Runs {
    pub(crate) fn start(
        &self,
        run: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Option<AbortHandle> {
        let mut runs = self.set.lock().expect("the runs lock is never poisoned");
        let runs = runs.as_mut()?;
        while runs.try_join_next().is_some() {}
        Some(runs.spawn(aside(run)))
    }

    pub(crate) fn begin(&self) -> Begun {
        Begun {
            number: self.begun.fetch_add(1, Ordering::Relaxed),
            at: Instant::now(),
        }
    }

    fn close(&self) -> Option<JoinSet<()>> {
        self.set
            .lock()
            .expect("the runs lock is never poisoned")
            .take()
    }

    pub(crate) async fn end(&self) {
        if let Some(mut runs) = self.close() {
            runs.shutdown().await;
        }
    }
}

pub(crate) struct Handing {
    loaded: u64,
    handed: AtomicU64,
    hold: Arc<Mutex<()>>,
    unfinished: std::sync::Mutex<VecDeque<Event>>,
    gate: std::sync::Mutex<Gate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) since: u64,
    pub(crate) after: Seeding,
}

type Windows = BTreeMap<(ProgramId, Vec<Vec<u8>>), Window>;

#[derive(Default)]
struct Gate {
    retired: bool,
    inherited: Windows,
    windows: Windows,
}

impl Gate {
    fn passed(&mut self, ask: &FollowAsk, next: Option<Window>) {
        if let Some(next) = next {
            self.windows.insert(followed(ask), next);
        }
    }
}

fn followed(ask: &FollowAsk) -> (ProgramId, Vec<Vec<u8>>) {
    (ask.program.clone(), ask.prefixes.clone())
}

pub(crate) type Holding = Mutex<Option<OwnedMutexGuard<()>>>;

impl Handing {
    pub(crate) fn new(loaded: u64) -> Handing {
        Handing {
            loaded,
            handed: AtomicU64::new(loaded),
            hold: Arc::default(),
            unfinished: std::sync::Mutex::default(),
            gate: std::sync::Mutex::default(),
        }
    }

    pub(crate) fn hand(&self, height: u64, heads: Heads) -> Option<Event> {
        if self.hold.try_lock().is_err() {
            return None;
        }
        let left = self
            .unfinished
            .lock()
            .expect("the unfinished lock is never poisoned")
            .pop_front();
        if left.is_some() {
            return left;
        }
        if heads == Heads::None {
            return None;
        }
        let since = self.handed.fetch_max(height, Ordering::AcqRel);
        (since < height).then_some(Event::Head { height, since })
    }

    pub(crate) fn window(&self, ask: &FollowAsk) -> Window {
        let mut gate = self.gate.lock().expect("the gate lock is never poisoned");
        let load = Window {
            since: self.loaded,
            after: Seeding::Load,
        };
        let start = gate.inherited.get(&followed(ask)).copied().unwrap_or(load);
        gate.windows.entry(followed(ask)).or_insert(start);
        start
    }

    fn open(&self) -> Option<std::sync::MutexGuard<'_, Gate>> {
        let gate = self.gate.lock().expect("the gate lock is never poisoned");
        (!gate.retired).then_some(gate)
    }

    fn retire(&self, successor: &Handing) -> std::sync::MutexGuard<'_, Gate> {
        let mut gate = self.gate.lock().expect("the gate lock is never poisoned");
        gate.retired = true;
        let mut windows = gate.inherited.clone();
        windows.extend(gate.windows.clone());
        let mut next = successor
            .gate
            .lock()
            .expect("the gate lock is never poisoned");
        next.inherited = windows;
        drop(next);
        gate
    }

    pub(crate) async fn free(&self) {
        drop(self.hold.lock().await);
    }

    fn leave(&self, left: Event) {
        self.unfinished
            .lock()
            .expect("the unfinished lock is never poisoned")
            .push_back(left);
    }

    pub(crate) async fn held(&self, holding: &Holding) {
        let mut held = holding.lock().await;
        if held.is_none() {
            *held = Some(self.hold.clone().lock_owned().await);
        }
    }
}

async fn drained(runs: &mut JoinSet<()>, retired: &Handing, successor: &Handing) {
    while runs.join_next().await.is_some() {}
    let mut left = retired
        .unfinished
        .lock()
        .expect("the unfinished lock is never poisoned");
    let mut next = successor
        .unfinished
        .lock()
        .expect("the unfinished lock is never poisoned");
    next.extend(left.drain(..));
}

pub(crate) enum Left {
    Window {
        since: u64,
        height: u64,
    },
    Follow {
        id: u32,
        since: u64,
        height: u64,
        writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    },
}

impl Left {
    fn with(self, why: String) -> Event {
        match self {
            Left::Window { since, height } => Event::Unfinished { since, height, why },
            Left::Follow {
                id,
                since,
                height,
                writes,
            } => Event::Unanswered {
                id,
                since,
                height,
                why,
                writes,
            },
        }
    }
}

pub(crate) fn left(event: &Event, height: u64) -> Option<Left> {
    match event {
        Event::Placed { .. } => Some(Left::Window { since: 0, height }),
        Event::Head { height, since } => Some(Left::Window {
            since: *since,
            height: *height,
        }),
        Event::Changed {
            id,
            since,
            height,
            writes,
        } => Some(Left::Follow {
            id: *id,
            since: *since,
            height: *height,
            writes: writes.clone(),
        }),
        Event::Seeded {
            id,
            since,
            height,
            entries,
            after,
        } => Some(Left::Follow {
            id: *id,
            since: match after {
                Seeding::Load => 0,
                Seeding::Cut => *since,
            },
            height: *height,
            writes: (entries.iter())
                .map(|(key, value)| (key.clone(), Some(value.clone())))
                .collect(),
        }),
        Event::Lane { .. }
        | Event::Unfinished { .. }
        | Event::Cut { .. }
        | Event::Unanswered { .. } => None,
    }
}

struct Own<'a, 'h> {
    lanes: Option<&'a Held<'h, Arc<Links>>>,
    streams: &'a http::Streams,
    holding: &'a Holding,
    taken: &'a locks::Taken<'a>,
    proving: &'a Proving<Pinning>,
    let_go: &'a LetGo,
    node: &'a Client,
}

struct Hosted<'a> {
    grants: &'a [Capability],
    served: &'a Served,
    node: &'a Client,
    awaited: VecDeque<(Ticket, String, Vec<u8>)>,
    tickets: Ticket,
}

struct Proving<P>(Mutex<Option<P>>);

impl<P> Proving<P> {
    fn unpinned() -> Self {
        Self(Mutex::new(None))
    }

    async fn close<F, T>(
        &self,
        pin: impl FnOnce() -> F,
        pinned: impl Fn(&P) -> T,
    ) -> Result<T, Refusal>
    where
        F: std::future::Future<Output = Result<P, Refusal>>,
    {
        let mut held = self.0.lock().await;
        if let Some(close) = held.as_ref() {
            return Ok(pinned(close));
        }
        let close = pin().await?;
        Ok(pinned(held.insert(close)))
    }
}

/// One step of a run: its host, and the head its node pinned for every read the step makes.
struct Step<'s, 'a> {
    hosted: &'s mut Hosted<'a>,
    pinned: AtPin<'s>,
}

#[derive(Default)]
pub(crate) struct LetGo(std::sync::OnceLock<String>);

impl LetGo {
    pub(crate) fn read<T>(&self, read: node_client::Result<T>) -> Result<T, String> {
        let error = match read {
            Ok(read) => return Ok(read),
            Err(error) => error,
        };
        let why = error.to_string();
        if unpinned(&error) {
            let _ = self.0.set(why.clone());
        }
        Err(why)
    }

    pub(crate) fn held(&self) -> Result<(), String> {
        let Some(why) = self.0.get() else {
            return Ok(());
        };
        Err(format!("the run read at a pin its node let go: {why}"))
    }
}

fn unpinned(error: &node_client::Error) -> bool {
    let node_client::Error::Refused(refusal) = error else {
        return false;
    };
    refusal.reason == reason::STALE
}

pub(crate) struct Pinning {
    pub(crate) pinned: Pinned,
    pub(crate) trust: light::Trust,
    _held: PinnedHead,
}

#[derive(Clone, Copy)]
pub(crate) struct AtPin<'a> {
    pub(crate) pinned: Pinned,
    pub(crate) trust: &'a light::Trust,
    pub(crate) let_go: &'a LetGo,
    pub(crate) node: &'a Client,
}

pub(super) fn pinned_env(env: &Env, pinned: &Pinned) -> Env {
    Env {
        height: pinned.head.height,
        time: pinned.head.time,
        ..env.clone()
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Needs {
    Every,
    AnyOf(&'static [Capability]),
    AllOf(&'static [Capability]),
}

fn needed(target: &str, payload: &[u8]) -> Result<Needs, Refusal> {
    let needs = match target {
        PLACEMENT | PROCESS_TAKES | PROVE | PROVE_CHANGES | QUERY | QUERY_AT | HOLD | LOCK
        | BLOBS_READ | FOLLOW | CATALOG => Needs::Every,
        HTTP | HTTP_OPEN | HTTP_NEXT => Needs::AnyOf(&[Capability::Http]),
        SECRETS | QUERY_AS => Needs::AnyOf(&[Capability::Secrets]),
        PROCESS => process_needs(&abi::decode(payload)?),
        WORKDIR => workdir_needs(&abi::decode(payload)?),
        SUBMIT | LAND | BLOBS | BLOBS_PUT => Needs::AnyOf(&[Capability::Submit]),
        LANE => Needs::AnyOf(&[Capability::Lane]),
        SCREEN => Needs::AnyOf(&[Capability::Screen]),
        INPUT => Needs::AnyOf(&[Capability::Input]),
        other => {
            return Err(Refusal::new(
                reason::UNSUPPORTED,
                format!("a placed program's host serves no {other}"),
            ));
        }
    };
    Ok(needs)
}

fn workdir_needs(ask: &WorkdirAsk) -> Needs {
    match ask {
        WorkdirAsk::Read { .. } | WorkdirAsk::Write { .. } | WorkdirAsk::Walk { .. } => {
            Needs::AnyOf(&[Capability::Workdir])
        }
        WorkdirAsk::ReadWithin { .. }
        | WorkdirAsk::WriteWithin { .. }
        | WorkdirAsk::WalkWithin { .. } => Needs::AnyOf(&[Capability::Shell]),
    }
}

fn process_needs(ask: &ProcessAsk) -> Needs {
    match ask {
        ProcessAsk::Steps(_) => Needs::AnyOf(&[Capability::Process]),
        ProcessAsk::Run { .. }
        | ProcessAsk::Start { .. }
        | ProcessAsk::RunWithin { .. }
        | ProcessAsk::StartWithin { .. }
        | ProcessAsk::StartKept { .. }
        | ProcessAsk::StartAsking { .. }
        | ProcessAsk::Answer { .. }
        | ProcessAsk::NextWithin { .. }
        | ProcessAsk::StopWithin { .. }
        | ProcessAsk::RunIn { .. }
        | ProcessAsk::KeptIn { .. }
        | ProcessAsk::AskingIn { .. }
        | ProcessAsk::AnswerIn { .. }
        | ProcessAsk::NextIn { .. }
        | ProcessAsk::StopIn { .. } => Needs::AnyOf(&[Capability::Shell]),
        ProcessAsk::PutAsked { .. } | ProcessAsk::PutAskedIn { .. } => {
            Needs::AllOf(&[Capability::Shell, Capability::Submit])
        }
        ProcessAsk::Next { .. }
        | ProcessAsk::NextFiles { .. }
        | ProcessAsk::Stop { .. }
        | ProcessAsk::Held { .. } => Needs::AnyOf(&[Capability::Process, Capability::Shell]),
    }
}

fn waits_on_other_than_the_node(target: &str, payload: &[u8]) -> bool {
    match target {
        HTTP | HTTP_OPEN | HTTP_NEXT | LANE | HOLD => true,
        PROCESS => abi::decode(payload).is_ok_and(|ask| waits_on_a_process(&ask)),
        _ => false,
    }
}

fn waits_on_a_process(ask: &ProcessAsk) -> bool {
    match ask {
        ProcessAsk::Run { .. }
        | ProcessAsk::RunWithin { .. }
        | ProcessAsk::RunIn { .. }
        | ProcessAsk::Next { .. }
        | ProcessAsk::NextFiles { .. }
        | ProcessAsk::NextWithin { .. }
        | ProcessAsk::NextIn { .. } => true,
        ProcessAsk::Steps(_)
        | ProcessAsk::Start { .. }
        | ProcessAsk::StartWithin { .. }
        | ProcessAsk::StartKept { .. }
        | ProcessAsk::StartAsking { .. }
        | ProcessAsk::KeptIn { .. }
        | ProcessAsk::AskingIn { .. }
        | ProcessAsk::Held { .. }
        | ProcessAsk::Answer { .. }
        | ProcessAsk::AnswerIn { .. }
        | ProcessAsk::PutAsked { .. }
        | ProcessAsk::PutAskedIn { .. }
        | ProcessAsk::Stop { .. }
        | ProcessAsk::StopWithin { .. }
        | ProcessAsk::StopIn { .. } => false,
    }
}

fn paged(asked: Scan) -> Scan {
    let most = u64::from(MAX_PAGE);
    let limit = asked.limit.map_or(most, |limit| limit.min(most));
    Scan {
        limit: Some(limit),
        ..asked
    }
}

fn page(scan: &Scan, entries: Vec<Entry>) -> (Vec<Row>, Option<Vec<u8>>) {
    let limit = scan.limit.map_or(usize::MAX, |limit| limit as usize);
    let rows: Vec<Row> = entries
        .into_iter()
        .filter(|entry| scan.admits(&entry.key))
        .take(limit)
        .map(|Entry { key, value }| Row { key, value })
        .collect();
    let full = rows.len() >= limit;
    let next = match (rows.last().filter(|_| full), scan.reverse) {
        (None, _) => None,
        (Some(last), false) => Some([last.key.as_slice(), &[0]].concat()),
        (Some(last), true) => Some(last.key.clone()),
    };
    (rows, next)
}

pub(super) fn unserved(op: &HostOp) -> Refusal {
    let name = format!("{op:?}");
    let name = name
        .split([' ', '(', '{'])
        .next()
        .unwrap_or_default()
        .to_owned();
    Refusal::new(
        reason::UNSUPPORTED,
        format!("a placed program's host serves no {name}"),
    )
}

pub(super) async fn proven_rows<P, F>(
    light: &LightNode,
    trust: &light::Trust,
    program: &str,
    rows: Vec<Row>,
    at: u64,
    prove: P,
) -> Result<Vec<Row>, String>
where
    P: Fn(light::Prove) -> F,
    F: std::future::Future<Output = Result<light::Proved, String>>,
{
    if !light.verifies() {
        return Ok(rows);
    }
    let sought: Vec<Seek> = (rows.iter())
        .map(|row| Seek {
            key: row.key.clone(),
            value: None,
        })
        .collect();
    let found = light.pinned(trust, program, &sought, at, prove).await?;
    Ok(held(program, rows, found))
}

fn held(program: &str, rows: Vec<Row>, found: Vec<Sought>) -> Vec<Row> {
    rows.into_iter()
        .zip(found)
        .filter_map(|(row, found)| match found {
            Sought::Written(value) => Some(Row {
                key: row.key,
                value,
            }),
            Sought::Missing => {
                tracing::warn!(
                    target: TARGET,
                    event = "row_unproven",
                    program,
                    key = %abi::hex(&row.key),
                    "the node listed a row the chain does not hold at the close the step's pin names"
                );
                None
            }
        })
        .collect()
}

impl Hosted<'_> {
    fn granted(&self, any: &[Capability]) -> Result<(), Refusal> {
        let held = any
            .iter()
            .any(|capability| self.grants.contains(capability));
        if held {
            return Ok(());
        }
        let names: Vec<&str> = any.iter().map(|capability| capability.as_str()).collect();
        Err(Refusal::new(
            reason::UNAUTHORIZED,
            format!("the placement grants no {}", names.join(" or ")),
        ))
    }

    fn admitted(&self, target: &str, payload: &[u8]) -> Result<(), Refusal> {
        match needed(target, payload)? {
            Needs::Every => Ok(()),
            Needs::AnyOf(any) => self.granted(any),
            Needs::AllOf(all) => (all.iter())
                .try_for_each(|capability| self.granted(std::slice::from_ref(capability))),
        }
    }

    async fn query(
        &self,
        pinned: AtPin<'_>,
        program: &ProgramId,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, Refusal> {
        let scan = paged(abi::decode(&request)?);
        let entries = self.served.scan_at(pinned, program, &scan).await?;
        let (rows, next) = page(&scan, entries);
        let rows = self.served.proven_at(pinned, program, rows).await?;
        Ok(abi::encode(&Rows { rows, next }))
    }

    fn awaits(&mut self, target: String, payload: Vec<u8>) -> HostReply {
        if let Err(refusal) = self.admitted(&target, &payload) {
            return HostReply::Refused(refusal);
        }
        let ticket = self.tickets;
        self.tickets += 1;
        self.awaited.push_back((ticket, target, payload));
        HostReply::Ticket(ticket)
    }

    async fn blob(&self, id: BlobId) -> Result<Option<Blob>, Refusal> {
        fetched(self.served, self.node, id).await
    }
}

pub(super) async fn fetched(
    served: &Served,
    node: &Client,
    id: BlobId,
) -> Result<Option<Blob>, Refusal> {
    let mut read = fetched_all(served, node, &[id]).await?;
    Ok(read.pop().flatten())
}

async fn fetched_all(
    served: &Served,
    node: &Client,
    ids: &[BlobId],
) -> Result<Vec<Option<Blob>>, Refusal> {
    let read = || node.blobs(ids);
    let framed = (served.asked("blobs", read).await)
        .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
    read_framed(ids, framed)
}

fn read_framed(
    ids: &[BlobId],
    framed: Vec<node_client::wire::Served>,
) -> Result<Vec<Option<Blob>>, Refusal> {
    let unread = |error: String| Refusal::new(reason::WRONG_STATE, error);
    if framed.len() != ids.len() {
        let short = format!("{} blobs answered for {}", framed.len(), ids.len());
        return Err(unread(short));
    }
    let read = ids.iter().zip(framed).map(|(id, served)| {
        let Some(framed) = served.held()? else {
            return Ok(None);
        };
        let kind = blob::parse(&framed).map(|(header, _)| header.kind);
        let body = vouched::joined(&[*id], vec![Some(framed)]).map_err(unread)?;
        Ok(kind.map(|kind| Blob { kind, body }))
    });
    read.collect()
}

#[async_trait::async_trait]
impl Host for Step<'_, '_> {
    fn version(&self) -> u64 {
        host::protocol::CURRENT
    }

    async fn call(&mut self, op: HostOp, _fuel: &mut Option<u64>) -> HostReply {
        match op {
            HostOp::Output(_) => HostReply::Done,
            HostOp::Query { program, request } => {
                HostReply::Query(self.hosted.query(self.pinned, &program, request).await)
            }
            HostOp::Crypto(op) => host::serve_crypto(op),
            HostOp::BlobGet(id) => match self.hosted.blob(id).await {
                Ok(blob) => HostReply::Blob(blob),
                Err(refusal) => HostReply::Refused(refusal),
            },
            HostOp::Await {
                target, payload, ..
            } => self.hosted.awaits(target, payload),
            other => HostReply::Refused(unserved(&other)),
        }
    }
}

pub(crate) fn spawn(served: &Arc<Served>, placed: &Arc<Placed>, event: Event, head: Head) {
    let begun = placed.runs.begin();
    placed
        .runs
        .start(logged(served.clone(), placed.clone(), event, head, begun));
}

async fn logged(served: Arc<Served>, placed: Arc<Placed>, event: Event, head: Head, begun: Begun) {
    started(&placed.placement, &event, head.height, begun);
    let lifecycle = handed(&event).lifecycle;
    let left = left(&event, head.height);
    let Err(why) = run(&served, &placed, event, head, begun).await else {
        ran(&placed.placement, begun, lifecycle);
        return;
    };
    tracing::info!(
        target: TARGET,
        event = "placed_run_refused",
        id = placed.placement.id,
        program = %placed.placement.program,
        run = begun.number,
        lived_ms = begun.lived_ms(),
        %why,
        "a placed program's run ended refused"
    );
    if let Some(left) = left {
        placed.handing.leave(left.with(why));
    }
}

fn ran(placement: &Placement, begun: Begun, lifecycle: bool) {
    match lifecycle {
        true => tracing::info!(
            target: TARGET,
            event = "placed_run_ran",
            id = placement.id,
            program = %placement.program,
            run = begun.number,
            lived_ms = begun.lived_ms(),
            "a placed program's run ended on its own"
        ),
        false => tracing::debug!(
            target: TARGET,
            event = "placed_run_ran",
            id = placement.id,
            program = %placement.program,
            run = begun.number,
            lived_ms = begun.lived_ms(),
            "a placed program's run ended on its own"
        ),
    }
}

fn called(placement: &Placement, begun: Begun, call: &str) {
    tracing::debug!(
        target: TARGET,
        event = "placed_call",
        id = placement.id,
        program = %placement.program,
        run = begun.number,
        call,
        "a placed program's run asked its host"
    );
}

fn returned(
    placement: &Placement,
    begun: Begun,
    call: &str,
    asked: Instant,
    answer: &Result<Vec<u8>, Refusal>,
) {
    let took_ms = u64::try_from(asked.elapsed().as_millis()).unwrap_or(u64::MAX);
    let refused = answer.as_ref().err().map(|refusal| refusal.reason.as_str());
    tracing::debug!(
        target: TARGET,
        event = "placed_call_answered",
        id = placement.id,
        program = %placement.program,
        run = begun.number,
        call,
        took_ms,
        refused,
        "a placed program's host answered its run"
    );
}

struct Handed {
    kind: &'static str,
    since: Option<u64>,
    height: Option<u64>,
    lifecycle: bool,
}

fn handed(event: &Event) -> Handed {
    let windowed = |kind, since: &u64, height: &u64, lifecycle| Handed {
        kind,
        since: Some(*since),
        height: Some(*height),
        lifecycle,
    };
    let bare = |kind, lifecycle| Handed {
        kind,
        since: None,
        height: None,
        lifecycle,
    };
    match event {
        Event::Placed { .. } => bare("placed", true),
        Event::Head { height, since } => windowed("head", since, height, false),
        Event::Lane {
            arrived: Arrived::Opened { .. },
            ..
        } => bare("lane_opened", true),
        Event::Lane {
            arrived: Arrived::Datagrams { .. },
            ..
        } => bare("lane_datagrams", false),
        Event::Lane {
            arrived: Arrived::Http { .. },
            ..
        } => bare("lane_http", true),
        Event::Unfinished { since, height, .. } => windowed("unfinished", since, height, true),
        Event::Seeded { since, height, .. } => windowed("seeded", since, height, true),
        Event::Changed { since, height, .. } => windowed("changed", since, height, false),
        Event::Cut { .. } => bare("cut", true),
        Event::Unanswered { since, height, .. } => windowed("unanswered", since, height, true),
    }
}

fn started(placement: &Placement, event: &Event, at: u64, begun: Begun) {
    let handed = handed(event);
    let (kind, since, height) = (handed.kind, handed.since, handed.height);
    match handed.lifecycle {
        true => tracing::info!(
            target: TARGET,
            event = "placed_run",
            id = placement.id,
            program = %placement.program,
            run = begun.number,
            handed = kind,
            since,
            height,
            at,
            "a placed program's run started"
        ),
        false => tracing::debug!(
            target: TARGET,
            event = "placed_run",
            id = placement.id,
            program = %placement.program,
            run = begun.number,
            handed = kind,
            since,
            height,
            at,
            "a placed program's run started"
        ),
    }
}

async fn run(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    event: Event,
    head: Head,
    begun: Begun,
) -> Result<(), String> {
    let roles = held_roles(served).await?;
    let placement = &placed.placement;
    let woken = Env {
        network: served.network.as_bytes().to_vec(),
        height: head.height,
        time: head.time,
        me: placement.program.clone(),
        origin: Origin::System,
        sender: None,
        roles,
        cause: Cause::Direct,
    };
    let node = &served.client.sessioned();
    let mut hosted = Hosted {
        grants: &placement.grants,
        served: served.as_ref(),
        node,
        awaited: VecDeque::new(),
        tickets: 0,
    };
    let held = placed.lanes.as_ref().map(Lanes::held);
    let streams = http::Streams::default();
    let mut fuel = None;
    let let_go = LetGo::default();
    let mut reading = Arc::new(served.began_reading(head.height));
    let pinned = served
        .pinned(node, head.height)
        .await
        .map_err(|refusal| refusal.sentence)?;
    let mut floor = pinned.pinned.head.height;
    let asked = Invocation {
        env: pinned_env(&woken, &pinned.pinned),
        call: ProgramCall::Execute(abi::encode(&event)),
    };
    let mut step = Step {
        hosted: &mut hosted,
        pinned: AtPin {
            pinned: pinned.pinned,
            trust: &pinned.trust,
            let_go: &let_go,
            node,
        },
    };
    let mut ran = served
        .runtime
        .start(&placed.code, asked, &mut step, &mut fuel)
        .await;
    drop(pinned);
    let_go.held()?;
    let holding = Holding::default();
    let taken = placed.locks.taken();
    let proving = Proving::unpinned();
    let own = Own {
        lanes: held.as_ref(),
        streams: &streams,
        holding: &holding,
        taken: &taken,
        proving: &proving,
        let_go: &let_go,
        node,
    };
    let (own, at) = (&own, &woken);
    let mut flying = FuturesUnordered::new();
    loop {
        let suspended = match ran {
            Ok(Ran::Done(Ok(()))) => return Ok(()),
            Ok(Ran::Done(Err(refusal))) => return Err(refusal.sentence),
            Ok(Ran::Parked(suspended)) => suspended,
            Err(fault) => return Err(fault.to_string()),
        };
        for (ticket, target, payload) in hosted.awaited.drain(..) {
            let placing = (target == PROCESS).then(|| reading.again());
            let reads = (!waits_on_other_than_the_node(&target, &payload)).then(|| reading.clone());
            called(placement, begun, &target);
            flying.push(async move {
                let asked = Instant::now();
                let answer = answered(served, placed, at, own, &target, &payload, placing).await;
                (ticket, target, asked, answer, reads)
            });
        }
        let in_flight = Arc::downgrade(&reading);
        drop(reading);
        let Some((ticket, target, asked, answer, reads)) = flying.next().await else {
            return Err("the program parked with nothing awaited".to_owned());
        };
        returned(placement, begun, &target, asked, &answer);
        let_go.held()?;
        let newest = (*served.newest.borrow()).map_or(floor, |head| head.height);
        reading = served.reads.resumed(reads, &in_flight, newest);
        floor = floor.max(reading.height());
        let pinned = served
            .pinned(node, floor)
            .await
            .map_err(|refusal| refusal.sentence)?;
        floor = pinned.pinned.head.height;
        let resumed = Invocation {
            env: pinned_env(&woken, &pinned.pinned),
            call: ProgramCall::Resume { ticket, answer },
        };
        let mut step = Step {
            hosted: &mut hosted,
            pinned: AtPin {
                pinned: pinned.pinned,
                trust: &pinned.trust,
                let_go: &let_go,
                node,
            },
        };
        ran = served
            .runtime
            .resume(suspended, resumed, &mut step, &mut fuel)
            .await;
        drop(pinned);
        let_go.held()?;
    }
}

pub(crate) async fn held_roles(served: &Served) -> Result<abi::Roles, String> {
    let mut roles = served.roles.subscribe();
    let held = roles.wait_for(Option::is_some).await;
    let held = held.map_err(|_| "the halo stopped following the network's roles".to_owned())?;
    let roles = held.clone();
    roles.ok_or_else(|| "the network's roles are not held".to_owned())
}

async fn answered(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    at: &Env,
    own: &Own<'_, '_>,
    target: &str,
    payload: &[u8],
    placing: Option<retain::Reading>,
) -> Result<Vec<u8>, Refusal> {
    match target {
        HTTP => http::fetched(&placed.http, payload).await,
        HTTP_OPEN => http::opened(&placed.http, payload, own.streams).await,
        HTTP_NEXT => http::next_chunk(payload, own.streams).await,
        PROCESS => process_asked(served, placed, payload, placing).await,
        WORKDIR => workdir_asked(served, placed, payload).await,
        SECRETS => {
            let node =
                secrets::NodeKey::new(&served.key, &placed.placement.program, &placed.earlier);
            secrets::asked(placed.folder.clone(), node, payload).await
        }
        SUBMIT => submitted(served, own.node, placed, payload).await,
        LAND => landed(served, own.node, placed, payload).await,
        BLOBS => (blobs_put(served, placed, payload).await).map(|(_, ids)| abi::encode(&ids)),
        BLOBS_PUT => (blobs_put(served, placed, payload).await)
            .map(|(bundle, blobs)| abi::encode(&BlobsPut { bundle, blobs })),
        LANE => lane_asked(own.lanes, payload).await,
        HOLD => {
            placed.handing.held(own.holding).await;
            Ok(abi::encode(&()))
        }
        LOCK => own.taken.asked(payload),
        PROVE => proved(served, own, payload).await,
        PROVE_CHANGES => changes::asked(served, own.node, payload).await,
        BLOBS_READ => blobs_read(served, own.node, payload).await,
        SCREEN => super::desktop::shot(&served.desktop, payload).await,
        INPUT => super::desktop::input(&served.desktop, payload).await,
        PLACEMENT => Ok(abi::encode(&placed.placement)),
        PROCESS_TAKES => Ok(abi::encode(&super::process::TAKES.to_vec())),
        FOLLOW => {
            let ask: FollowAsk = abi::decode(payload)?;
            placed.follow(served, ask);
            Ok(abi::encode(&()))
        }
        CATALOG => catalog::asked(served, own.node, payload).await,
        QUERY => super::query::asked(served, own.node, at, own.let_go, payload).await,
        QUERY_AT => super::query::asked_at(served, own.node, at, own.let_go, payload).await,
        QUERY_AS => {
            let folder = placed.folder.clone();
            super::query::asked_as(served, own.node, at, own.let_go, folder, payload).await
        }
        other => Err(Refusal::new(
            reason::UNSUPPORTED,
            format!("a placed program's host serves no {other}"),
        )),
    }
}

fn logs_of(served: &Served, placed: &Placed) -> PathBuf {
    let placement = &placed.placement;
    served
        .logs
        .join(placement.folder.as_deref().unwrap_or(&placement.program))
}

async fn process_asked(
    served: &Served,
    placed: &Placed,
    payload: &[u8],
    placing: Option<retain::Reading>,
) -> Result<Vec<u8>, Refusal> {
    let ask: ProcessAsk = abi::decode(payload)?;
    let placing = match &ask {
        ProcessAsk::Steps(_) => placing,
        ProcessAsk::Run { .. }
        | ProcessAsk::Start { .. }
        | ProcessAsk::Next { .. }
        | ProcessAsk::NextFiles { .. }
        | ProcessAsk::Stop { .. }
        | ProcessAsk::RunWithin { .. }
        | ProcessAsk::StartWithin { .. }
        | ProcessAsk::NextWithin { .. }
        | ProcessAsk::StopWithin { .. }
        | ProcessAsk::StartKept { .. }
        | ProcessAsk::StartAsking { .. }
        | ProcessAsk::Answer { .. }
        | ProcessAsk::PutAsked { .. }
        | ProcessAsk::Held { .. }
        | ProcessAsk::RunIn { .. }
        | ProcessAsk::KeptIn { .. }
        | ProcessAsk::AskingIn { .. }
        | ProcessAsk::AnswerIn { .. }
        | ProcessAsk::PutAskedIn { .. }
        | ProcessAsk::NextIn { .. }
        | ProcessAsk::StopIn { .. } => {
            drop(placing);
            None
        }
    };
    let placement = &placed.placement;
    let logs = logs_of(served, placed);
    let talk = super::compute::Talk {
        client: served.client.clone(),
        key: served.key.clone(),
        placing,
        heads: served.newest.subscribe(),
    };
    served
        .processes
        .asked(
            &placement.program,
            &placed.folder,
            &logs,
            talk,
            ask,
            placement.id,
        )
        .await
}

fn in_flight() -> usize {
    std::thread::available_parallelism().map_or(1, NonZeroUsize::get)
}

pub(crate) fn serve_lanes(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    mut arrivals: mpsc::UnboundedReceiver<Arrival>,
) {
    let served = served.clone();
    let placed = Arc::downgrade(placed);
    let places = Arc::new(Semaphore::new(in_flight()));
    tokio::spawn(async move {
        let mut newest = served.newest.subscribe();
        while let Some(arrival) = arrivals.recv().await {
            let Some(placed) = placed.upgrade() else {
                return;
            };
            let head = match newest.wait_for(Option::is_some).await {
                Ok(head) => *head,
                Err(_) => return,
            };
            let Some(head) = head else {
                return;
            };
            let Ok(place) = places.clone().acquire_owned().await else {
                return;
            };
            let served = served.clone();
            let owned = placed.clone();
            let begun = placed.runs.begin();
            let places = places.clone();
            placed.runs.start(async move {
                let running = logged(served, owned.clone(), arrival.event, head, begun);
                let running = in_turn(places, place, running);
                if let Lived::Outlived = arrival.life.lived(running).await {
                    outlived(&owned.placement, begun);
                }
                drop(arrival.custody);
                drop(arrival.room);
            });
        }
    });
}

fn outlived(placement: &Placement, begun: Begun) {
    tracing::info!(
        target: TARGET,
        event = "placed_run_outlived",
        id = placement.id,
        program = %placement.program,
        run = begun.number,
        lived_ms = begun.lived_ms(),
        "a placed program's run ended with the stream it was handed"
    );
}

async fn proved(served: &Served, own: &Own<'_, '_>, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let asked: light::Prove = abi::decode(payload)?;
    let pin = || served.pin(own.node, Pin::Close);
    let held = |close: &Pinning| (close.pinned, close.trust.clone());
    let (pinned, trust) = own.proving.close(pin, held).await?;
    let close = AtPin {
        pinned,
        trust: &trust,
        let_go: own.let_go,
        node: own.node,
    };
    let prove = |asked: light::Prove| served.proved_at(close, asked);
    let proof = match prove(asked.clone()).await {
        Ok(proved) => served.light.proof(&trust, &asked, proved, prove).await,
        Err(why) => Err(why),
    };
    let proof = proof.map_err(|why| Refusal::new(reason::WRONG_STATE, why))?;
    Ok(abi::encode(&proof))
}

async fn lane_asked(
    held: Option<&Held<'_, Arc<Links>>>,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    match held {
        Some(held) => held.asked(payload).await,
        None => Err(Refusal::new(
            reason::UNSUPPORTED,
            "this placement binds no lanes",
        )),
    }
}

async fn workdir_asked(
    served: &Served,
    placed: &Placed,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let ask = abi::decode(payload)?;
    let reach = Reach::of(&placed.placement.grants);
    let (dir, logs) = (placed.folder.clone(), logs_of(served, placed));
    workdir::asked(dir, logs, reach, placed.placement.id, ask).await
}

async fn blobs_put(
    served: &Served,
    placed: &Placed,
    payload: &[u8],
) -> Result<(Option<u64>, Vec<BlobId>), Refusal> {
    let BlobsAsk { blobs: items } = abi::decode(payload)?;
    let talk = super::compute::Talk {
        client: served.client.clone(),
        key: served.key.clone(),
        placing: None,
        heads: served.newest.subscribe(),
    };
    let blobs = placed.folder.join("blobs");
    let put = super::compute::out::put_bytes(&talk, &blobs, items).await;
    put.map_err(|unsaid| Refusal::new(reason::WRONG_STATE, unsaid.why()))
}

async fn submitted(
    served: &Served,
    node: &Client,
    placed: &Placed,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let (program, op): (String, Vec<u8>) = abi::decode(payload)?;
    placed.reaches(&program)?;
    let variant = op.first().copied();
    let submitted = served.submit(node, &program, op).await;
    let placement = &placed.placement;
    match &submitted {
        Ok(frame) => tracing::debug!(
            target: TARGET,
            event = "placed_submit_landed",
            id = placement.id,
            program = %placement.program,
            to = %program,
            variant,
            frame = %hex::encode(frame),
            "a placed program's op landed"
        ),
        Err(refusal) => tracing::debug!(
            target: TARGET,
            event = "placed_submit_refused",
            id = placement.id,
            program = %placement.program,
            to = %program,
            variant,
            why = %refusal.sentence,
            "a placed program's op was refused"
        ),
    }
    submitted.map(|_| Vec::new())
}

async fn landed(
    served: &Served,
    node: &Client,
    placed: &Placed,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let (program, op): (String, Vec<u8>) = abi::decode(payload)?;
    placed.reaches(&program)?;
    served.land(node, &program, op).await
}

fn unreached(own: &str, earlier: &[String], targets: &[String], target: &str) -> Option<String> {
    let reached = target == own || earlier.iter().chain(targets).any(|named| named == target);
    (!reached).then(|| {
        format!("{own}'s node code signs only for {own}, the names it had before a rename and the programs its grants row names, and {target} is not one")
    })
}

async fn blobs_read(served: &Served, node: &Client, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let ask: BlobsRead = abi::decode(payload)?;
    let read = fetched_all(served, node, &ask.ids).await?;
    Ok(abi::encode(&read))
}

fn signable(newest: &mut watch::Receiver<Option<Head>>) -> Result<Head, Refusal> {
    let Some(head) = *newest.borrow_and_update() else {
        return Err(Refusal::new(
            reason::WRONG_STATE,
            "this halo has verified no head to sign at yet",
        ));
    };
    Ok(head)
}

async fn newer(newest: &mut watch::Receiver<Option<Head>>) -> Result<u64, Refusal> {
    if newest.changed().await.is_err() {
        return Err(Refusal::new(
            reason::WRONG_STATE,
            "this halo hears no more heads to sign at",
        ));
    }
    Ok(signable(newest)?.height)
}

impl Served {
    pub(crate) async fn submit(
        &self,
        node: &Client,
        program: &str,
        op: Vec<u8>,
    ) -> Result<SubmissionId, Refusal> {
        let mut newest = self.newest.subscribe();
        loop {
            let head = signable(&mut newest)?;
            let frame = self.signed(head, program, op.clone());
            let send = || node.submit(frame.encode(), Preconfirm::Off);
            match sent(self.asked("submit", send).await) {
                Sent::Landed => return Ok(self.carried_from(frame, program, op)),
                Sent::Refused(refusal) => return Err(refusal),
                Sent::AgedOut => {}
            }
            if self.located(node, &frame, &mut newest).await?.is_some() {
                return Ok(frame.body.submission().id());
            }
        }
    }

    pub(crate) async fn land(
        &self,
        node: &Client,
        program: &str,
        op: Vec<u8>,
    ) -> Result<Vec<u8>, Refusal> {
        let mut newest = self.newest.subscribe();
        loop {
            let head = signable(&mut newest)?;
            let frame = self.signed(head, program, op.clone());
            let send = || node.submit(frame.encode(), Preconfirm::Off);
            pooled(self.asked("submit", send).await)?;
            if let Some(located) = self.located(node, &frame, &mut newest).await? {
                return verdict(located);
            }
        }
    }

    async fn located(
        &self,
        node: &Client,
        frame: &Frame,
        newest: &mut watch::Receiver<Option<Head>>,
    ) -> Result<Option<Located>, Refusal> {
        let submission = frame.body.submission();
        let ask = TxAsk {
            tx: TxRef::Hash(submission.id()),
            most: 0,
        };
        let newest_block = FactsAsk {
            before: None,
            limit: 1,
        };
        let find = || self.asked("tx", || node.tx(ask.clone()));
        let listed = || self.asked("block_facts", || node.block_facts(newest_block.clone()));
        let connection = || node.connection();
        located_by(newest, submission.anchor.height, find, listed, connection).await
    }

    pub(crate) async fn pinned(&self, node: &Client, floor: u64) -> Result<Pinning, Refusal> {
        let mut heads = self.newest.subscribe();
        let head = || self.pin(node, Pin::Head);
        let verifies = self.light.verifies();
        let close = verifies.then_some(|| self.pin(node, Pin::Close));
        let at = |pinned: &Pinning| pinned.pinned.head.height;
        super::query::floored(&mut heads, floor, head, close, at).await
    }

    async fn pin(&self, node: &Client, pin: Pin) -> Result<Pinning, Refusal> {
        let trusted = self.light.trusted();
        let trust = trusted.map_err(|why| Refusal::new(reason::WRONG_STATE, why))?;
        let pinning = || async move {
            match pin {
                Pin::Head => node.pin().await,
                Pin::Close => node.pin_close().await,
            }
        };
        let pinned = self.asked("pin", pinning).await;
        let held = pinned.map_err(|error| {
            let unpinned = format!("the halo's node pinned no head for a read: {error}");
            Refusal::new(reason::WRONG_STATE, unpinned)
        })?;
        Ok(Pinning {
            pinned: held.pinned,
            trust,
            _held: held,
        })
    }

    pub(crate) async fn scan_at(
        &self,
        pinned: AtPin<'_>,
        program: &str,
        scan: &Scan,
    ) -> Result<Vec<Entry>, Refusal> {
        let read = || pinned.node.scan_pinned(pinned.pinned.pin, program, scan);
        let entries = pinned.let_go.read(self.asked("scan", read).await);
        entries.map_err(|why| Refusal::new(reason::WRONG_STATE, why))
    }

    pub(crate) async fn sought_at(
        &self,
        pinned: AtPin<'_>,
        program: &str,
        rows: &[Seek],
    ) -> Result<Vec<Sought>, Refusal> {
        let scan = |scan: Scan| async move {
            let entries = self.scan_at(pinned, program, &scan).await;
            entries.map_err(|refusal| refusal.sentence)
        };
        let prove = |asked: light::Prove| self.proved_at(pinned, asked);
        let at = pinned.pinned.head.height;
        let sought = (self.light)
            .seek_through(pinned.trust, program, rows, at, scan, prove)
            .await;
        sought.map_err(|why| Refusal::new(reason::WRONG_STATE, why))
    }

    pub(crate) async fn proved_at(
        &self,
        pinned: AtPin<'_>,
        asked: light::Prove,
    ) -> Result<light::Proved, String> {
        let prove = || pinned.node.prove_pinned(pinned.pinned.pin, &asked);
        pinned.let_go.read(self.asked("prove", prove).await)
    }

    pub(crate) async fn proven_at(
        &self,
        pinned: AtPin<'_>,
        program: &str,
        rows: Vec<Row>,
    ) -> Result<Vec<Row>, Refusal> {
        let prove = |asked: light::Prove| self.proved_at(pinned, asked);
        let at = pinned.pinned.head.height;
        let proven = proven_rows(&self.light, pinned.trust, program, rows, at, prove).await;
        proven.map_err(|why| Refusal::new(reason::WRONG_STATE, why))
    }

    pub(crate) async fn asked<T, F>(
        &self,
        asking: &str,
        ask: impl Fn() -> F,
    ) -> node_client::Result<T>
    where
        F: std::future::Future<Output = node_client::Result<T>>,
    {
        let mut heads = self.newest.subscribe();
        state::asked(ask, &mut heads, asking).await
    }

    fn carried_from(&self, frame: Frame, program: &str, op: Vec<u8>) -> SubmissionId {
        let id = frame.body.submission().id();
        let program = program.to_owned();
        self.carrying.take(carry::Carried { frame, program, op });
        id
    }

    fn signed(&self, head: Head, program: &str, op: Vec<u8>) -> Frame {
        let anchor = Tip {
            height: head.height,
            id: head.id,
        };
        Frame::sign(
            &self.key,
            self.network.as_bytes(),
            anchor,
            None,
            program,
            op,
        )
    }
}

#[derive(Clone, Copy)]
enum Pin {
    Head,
    Close,
}

enum Sent {
    Landed,
    AgedOut,
    Refused(Refusal),
}

fn sent<T>(answered: node_client::Result<T>) -> Sent {
    let error = match node_client::known(answered) {
        Ok(()) => return Sent::Landed,
        Err(error) => error,
    };
    let aged_out = match &error {
        node_client::Error::Refused(refusal) => refusal.reason == reason::ANCHOR,
        _ => false,
    };
    match aged_out {
        true => Sent::AgedOut,
        false => Sent::Refused(Refusal::new(reason::WRONG_STATE, error.to_string())),
    }
}

fn pooled<T>(sent: node_client::Result<T>) -> Result<(), Refusal> {
    let Err(node_client::Error::Refused(refusal)) = sent else {
        return Ok(());
    };
    let held_or_aged = refusal.reason == reason::DUPLICATE || refusal.reason == reason::ANCHOR;
    match held_or_aged {
        true => Ok(()),
        false => Err(refusal),
    }
}

fn applied(outcome: Outcome) -> Result<Vec<u8>, Refusal> {
    match outcome {
        Outcome::Applied { output } => Ok(output),
        Outcome::Rejected(refusal) => Err(refusal),
    }
}

fn verdict(located: Located) -> Result<Vec<u8>, Refusal> {
    match located.tx.receipt {
        Some(receipt) => applied(receipt.outcome),
        None => Err(Refusal::new(
            reason::WRONG_STATE,
            format!(
                "the frame landed at block {}, and the node keeps no receipt of how it applied",
                located.height
            ),
        )),
    }
}

async fn located_by<F, L>(
    newest: &mut watch::Receiver<Option<Head>>,
    anchored: u64,
    find: impl Fn() -> F,
    newest_listed: impl Fn() -> L,
    connection: impl Fn() -> Option<u64>,
) -> Result<Option<Located>, Refusal>
where
    F: std::future::Future<Output = node_client::Result<Option<Located>>>,
    L: std::future::Future<Output = node_client::Result<FactsPage>>,
{
    let last = anchored + ANCHOR_WINDOW;
    loop {
        let at = newer(newest).await?;
        let on = connection();
        let listed = match at > last {
            true => Some(newest_listed().await.map_err(unanswered)?),
            false => None,
        };
        if let Some(located) = find().await.map_err(unanswered)? {
            return Ok(Some(located));
        }
        let Some(listed) = listed else {
            continue;
        };
        let Some(on) = on else {
            return Err(unshown_landing(anchored));
        };
        let through = listed.blocks.first().map_or(0, |newest| newest.height);
        if connection() == Some(on) && through > last {
            return in_no_block(listed.listed_from, anchored).map(|()| None);
        }
    }
}

fn unshown_landing(anchored: u64) -> Refusal {
    let last = anchored + ANCHOR_WINDOW;
    Refusal::new(
        reason::WRONG_STATE,
        format!(
            "this halo keeps no session with its node, so no one connection shows that no block through {last} holds this frame, and whether it applied is unknown"
        ),
    )
}

fn in_no_block(lowest_listed: Option<u64>, anchored: u64) -> Result<(), Refusal> {
    let lists_the_first_block_that_could_hold_it =
        lowest_listed.is_some_and(|lowest| lowest <= anchored + 1);
    match lists_the_first_block_that_could_hold_it {
        true => Ok(()),
        false => Err(unknown_landing(anchored)),
    }
}

fn unknown_landing(anchored: u64) -> Refusal {
    let first = anchored + 1;
    Refusal::new(
        reason::WRONG_STATE,
        format!(
            "the node no longer lists block {first}, the first that could hold this frame, so whether it applied is unknown"
        ),
    )
}

fn unanswered(error: node_client::Error) -> Refusal {
    Refusal::new(reason::WRONG_STATE, error.to_string())
}
