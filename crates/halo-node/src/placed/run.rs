//! One run of a placed program: the event it is handed, its host calls served for what its
//! placement grants and in flight at once, each answer resuming it at a head its halo's runs share;
//! an ask waits through the node's away state, and an aged frame is signed again.
mod carry;
mod catalog;
mod changes;
mod flying;
mod health;
mod pins;
#[cfg(test)]
mod tests;

use carry::Fate;
pub(crate) use carry::carry_taken;
use flying::Flying;
pub(crate) use pins::Since;
use pins::{Pins, Standing};

use std::collections::{BTreeMap, VecDeque};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use abi::asks::{Asked, STEP, Within};
use abi::chain::{ANCHOR_WINDOW, Preconfirm, SubmissionId, Tip};
use abi::kernel::awaits::Ticket;
use abi::open::Open;
use abi::role::halo::{
    Arrived, BLOBS, BLOBS_PUT, BLOBS_READ, BlobsAsk, BlobsPut, BlobsRead, CATALOG, Capability,
    Event, FOLLOW, FollowAsk, Given, HALO_COUNTED, HEALTH, HEALTH_COUNTED, HOLD, HTTP, HTTP_NEXT,
    HTTP_OPEN, HTTP_PACE, HTTP_WHILE, Heads, LAND, LANE, LOCK, LOG, LaneAsk, LogLine, MAX_PAGE,
    PLACEMENT, PROCESS, PROCESS_TAKES, PROVE, PROVE_CHANGES, PROVE_FROM, Placement, ProcessAsk,
    QUERY, QUERY_AS, QUERY_AT, QUERY_HERE, Row, Rows, SECRETS, SUBMIT, SUBMIT_LANDED, Seeding,
    WORKDIR, WorkdirAsk,
};
use abi::{
    Blob, BlobId, Cause, Entry, Env, HostOp, HostReply, Invocation, Origin, Outcome, ProgramCall,
    ProgramId, Refusal, Scan, reason,
};
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::ed25519::PrivateKey;
use connections::Connections;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use halo::{Links, Plane};
use node_client::wire::{Head, Located, Pinned, TxFind, TxFound};
use node_client::{Client, PinnedHead};
use node_home::program_logs::By;
use runtime::{Code, Host, Ran};
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore, mpsc, oneshot, watch};
use tokio::task::AbortHandle;

use super::aside::in_turn;
use super::blobs::Blobs;
use super::counting::{Asker, Asking, Whose};
use super::follow::Follow;
use super::lane::{Arrival, Doors, Held, Lanes, Lived};
use super::opening::{PlaceNow, Written};
use super::outside::Outside;
use super::query::Reader;
use super::tenancy::{Begun, Left, Tenancy, Work};
use super::{
    RoundTrip, Slotted, TARGET, approved, http, locks, process, retain, secrets, state, workdir,
};
use crate::attached::OwnApi;
use crate::{LightNode, Seek, Sought};

pub(crate) struct Served {
    pub(crate) client: Client,
    pub(crate) own_api: OwnApi,
    pub(crate) connections: Arc<Connections>,
    pub(crate) blobs: Blobs,
    pub(crate) key: PrivateKey,
    pub(crate) network: String,
    pub(crate) processes: process::Processes,
    pub(crate) beyond: super::beyond::Beyond,
    pub(crate) logs: PathBuf,
    pub(crate) program_logs: super::logs::ProgramLogs,
    pub(crate) home: PathBuf,
    pub(crate) plane: Plane<Arc<Links>>,
    pub(crate) peering: halo::Peering,
    pub(crate) round_trip: RoundTrip,
    pub(crate) light: Arc<LightNode>,
    pub(crate) newest: watch::Sender<Option<Head>>,
    pub(crate) rejoined: watch::Sender<u64>,
    pub(crate) carrying: carry::Carrying,
    pub(crate) counting: super::counting::Counting,
    pub(crate) in_app: bool,
    pub(crate) roles: watch::Sender<Option<abi::Roles>>,
    pub(crate) written: watch::Sender<Written>,
    pub(crate) reads: Arc<retain::Reads>,
    pub(crate) pins: Pins<Pinning>,
    pub(crate) followed: super::gone::Followed,
    pub(crate) session: Standing,
    pub(crate) doors: Doors,
}

pub(crate) struct Placed {
    pub(crate) tenancy: Arc<Tenancy>,
    pub(crate) placement: Placement,
    pub(crate) given: Given,
    pub(crate) earlier: Vec<String>,
    code: Code,
    heads: Heads,
    folder: PathBuf,
    pub(crate) handing: Arc<Handing>,
    lanes: Option<Lanes<Arc<Links>>>,
    locks: locks::Locks,
    http: http::Pool,
    asker: Asker,
    follows: std::sync::Mutex<BTreeMap<u32, (FollowAsk, AbortHandle)>>,
}

impl Placed {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        tenancy: Arc<Tenancy>,
        slotted: Slotted,
        code: Code,
        heads: Heads,
        folder: PathBuf,
        handing: Arc<Handing>,
        lanes: Option<Lanes<Arc<Links>>>,
        http: http::Pool,
        asker: Asker,
    ) -> Placed {
        let Slotted {
            placement,
            needs: _,
            given,
            earlier,
        } = slotted;
        Placed {
            tenancy,
            placement,
            given,
            earlier,
            code,
            heads,
            folder,
            handing,
            lanes,
            locks: locks::Locks::default(),
            http,
            asker,
            follows: std::sync::Mutex::default(),
        }
    }

    fn reaches(&self, target: &str) -> Result<(), Refusal> {
        let (own, given) = (&self.placement.program, self.tenancy.given());
        match unreached(own, &self.earlier, &given, target) {
            None => Ok(()),
            Some(why) => Err(Refusal::new(reason::UNAUTHORIZED, why)),
        }
    }

    fn follow(self: &Arc<Self>, served: &Arc<Served>, ask: FollowAsk) {
        let Some(_open) = self.handing.open() else {
            return;
        };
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
        let Some(started) = self.tenancy.runs.start(task) else {
            return;
        };
        follows.insert(ask.id, (ask, started));
    }

    /// Holds this code and what it began to what its computer's owner gives it now.
    pub(crate) fn allow(&self, given: &Given) {
        self.tenancy.allow(given);
        self.stays_within_unless_let();
    }

    fn stays_within_unless_let(&self) {
        let goes_abroad = self.tenancy.given().has(Capability::Abroad);
        if let Some(lanes) = self.lanes.as_ref().filter(|_| !goes_abroad) {
            lanes.stays_within();
        }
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
        let asked = self.asked();
        let handing = &self.handing;
        for work in handing.hand(&self.tenancy, &asked, self.heads, head.height) {
            spawn(served, self, work, head);
        }
    }

    fn asked(&self) -> Vec<(u32, Follow)> {
        let follows = self
            .follows
            .lock()
            .expect("the follows lock is never poisoned");
        let asks = follows.iter();
        asks.map(|(id, (ask, _))| (*id, Follow::of(ask))).collect()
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
        spawn(served, self, Work::followed(Follow::of(ask), event), head);
    }

    pub(crate) async fn retire(&self, successor: &Handing) {
        {
            let _retired = self.handing.retire(successor);
            let follows = self
                .follows
                .lock()
                .expect("the follows lock is never poisoned");
            follows.values().for_each(|(_, follow)| follow.abort());
        }
        if let Some(lanes) = &self.lanes {
            lanes.release().await;
        }
        tracing::info!(
            target: TARGET,
            event = "placement_retired",
            id = self.placement.id,
            program = %self.placement.program,
            "a replaced placement is handed nothing more; its runs finish on its code, and what they leave open goes to the code after it"
        );
    }

    pub(crate) async fn end(&self) {
        self.tenancy.end().await;
        if let Some(lanes) = &self.lanes {
            lanes.release().await;
        }
    }
}

/// What a load of a slot's code is handed. A follow's rows are new to it from after `left_until`, the
/// last block an earlier load may have left work of; heads are, from after the one it loaded at.
pub(crate) struct Handing {
    left_until: u64,
    handed: AtomicU64,
    hold: Arc<Mutex<()>>,
    gate: std::sync::Mutex<Gate>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) since: u64,
    pub(crate) after: Seeding,
}

type Windows = BTreeMap<Follow, Window>;

#[derive(Default)]
struct Gate {
    retired: bool,
    inherited: Windows,
    windows: Windows,
}

impl Gate {
    fn passed(&mut self, ask: &FollowAsk, next: Option<Window>) {
        if let Some(next) = next {
            self.windows.insert(Follow::of(ask), next);
        }
    }
}

pub(crate) type Holding = Mutex<Option<OwnedMutexGuard<()>>>;

impl Handing {
    pub(crate) fn new(loaded: u64, left_until: u64) -> Handing {
        Handing {
            left_until,
            handed: AtomicU64::new(loaded),
            hold: Arc::default(),
            gate: std::sync::Mutex::default(),
        }
    }

    pub(crate) fn hand(
        &self,
        tenancy: &Tenancy,
        asked: &[(u32, Follow)],
        heads: Heads,
        height: u64,
    ) -> Vec<Work> {
        if self.hold.try_lock().is_err() {
            return Vec::new();
        }
        let mut works = tenancy.reopened(asked);
        if heads == Heads::None {
            return works;
        }
        let since = self.handed.fetch_max(height, Ordering::AcqRel);
        if since < height {
            works.push(Work::of(Event::Head { height, since }, height));
        }
        works
    }

    pub(crate) fn window(&self, ask: &FollowAsk) -> Window {
        let mut gate = self.gate.lock().expect("the gate lock is never poisoned");
        let load = Window {
            since: self.left_until,
            after: Seeding::Load,
        };
        let follow = Follow::of(ask);
        let start = gate.inherited.get(&follow).copied().unwrap_or(load);
        gate.windows.entry(follow).or_insert(start);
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
        let handed = self.handed.load(Ordering::Acquire);
        successor.handed.fetch_min(handed, Ordering::AcqRel);
        gate
    }

    pub(crate) async fn free(&self) {
        drop(self.hold.lock().await);
    }

    pub(crate) async fn held(&self, holding: &Holding) {
        let mut held = holding.lock().await;
        if held.is_none() {
            *held = Some(self.hold.clone().lock_owned().await);
        }
    }
}

/// What a run did that is not over with it: each op it submitted, until its fate is told, and each
/// end it was told, until the run ended well.
#[derive(Default)]
struct Acts {
    submitted: Submitted,
    told: process::Told,
}

/// A call a run made of its host and waits for: its ticket, its target and what it says.
pub(super) type Awaited = (Ticket, String, Vec<u8>);

/// The fate still to come of each op a run submitted.
#[derive(Default)]
struct Submitted(std::sync::Mutex<Vec<oneshot::Receiver<Fate>>>);

impl Submitted {
    fn another(&self) -> oneshot::Sender<Fate> {
        let (tell, fate) = oneshot::channel();
        let mut fates = self.0.lock().expect("the fates lock is never poisoned");
        fates.push(fate);
        tell
    }

    async fn lost(self) -> Option<String> {
        let fates = self.0.into_inner();
        let fates = fates.expect("the fates lock is never poisoned");
        let mut told: FuturesUnordered<_> = fates.into_iter().collect();
        while let Some(fate) = told.next().await {
            match fate {
                Ok(Ok(())) => {}
                Ok(Err(why)) => return Some(why),
                Err(_) => return Some("the halo let go of an op unsaid".to_owned()),
            }
        }
        None
    }
}

/// A run its program is done with: how it ended, and what is still to come of it.
struct Finished {
    begun: Begun,
    height: u64,
    left: Option<Left>,
    ended: Result<(), String>,
    acts: Acts,
}

struct Own<'a, 'h> {
    lanes: Option<&'a Held<'h, Arc<Links>>>,
    streams: &'a http::Streams,
    outside: &'a Outside,
    holding: &'a Holding,
    taken: &'a locks::Taken<'a>,
    proving: &'a Proving<Pinning>,
    let_go: &'a LetGo,
    node: &'a Client,
    prover: &'a Client,
    acts: &'a Acts,
}

/// What a run lends an ask of its processes: the reading it places at, and the ends it answers.
struct Lent<'a> {
    placing: Option<retain::Reading>,
    told: &'a process::Told,
}

struct Hosted<'a> {
    program: &'a str,
    run: u64,
    tenancy: &'a Tenancy,
    served: &'a Served,
    outside: &'a Outside,
    awaited: VecDeque<Awaited>,
    tickets: Ticket,
}

/// The close a run's proofs are made at; a proof being made keeps the one it began at.
struct Proving<P>(Mutex<Option<Arc<P>>>);

impl<P> Proving<P> {
    fn unpinned() -> Self {
        Self(Mutex::new(None))
    }

    async fn close<F>(
        &self,
        serves: impl Fn(&P) -> bool,
        pin: impl FnOnce() -> F,
    ) -> Result<Arc<P>, Refusal>
    where
        F: std::future::Future<Output = Result<P, Refusal>>,
    {
        let mut held = self.0.lock().await;
        if let Some(close) = held.as_ref().filter(|close| serves(close)) {
            return Ok(close.clone());
        }
        let close = pin().await?;
        Ok(held.insert(Arc::new(close)).clone())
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

    /// A blob its node does not have never was, for a run that reads at `height`, only where the node
    /// still has every blob it released past that. An older node does not say, and one that takes no
    /// hold of this halo's keeps nothing for it: both are taken at their word.
    fn blobs(&self, height: u64, reaches: node_client::Result<Option<u64>>) -> Result<(), String> {
        let reaches = match reaches {
            Ok(reaches) => reaches.unwrap_or(height),
            Err(error) if unsaid(&error) => height,
            Err(error) => return Err(error.to_string()),
        };
        if reaches <= height {
            return Ok(());
        }
        let why = format!(
            "the node may have let go of blobs it released up to {reaches}, and the run reads at {height}"
        );
        let _ = self.0.set(why.clone());
        Err(why)
    }

    pub(crate) fn held(&self) -> Result<(), String> {
        let Some(why) = self.0.get() else {
            return Ok(());
        };
        Err(format!("the run read what its node let go: {why}"))
    }
}

fn unsaid(error: &node_client::Error) -> bool {
    match error {
        node_client::Error::Refused(refusal) => refusal.reason == reason::UNAUTHORIZED,
        node_client::Error::Failed { .. } => error.transient().is_none(),
        _ => false,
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
    trust: light::Trust,
    node: Client,
    held: PinnedHead,
}

impl Pinning {
    fn height(&self) -> u64 {
        self.pinned.head.height
    }

    pub(crate) fn at<'a>(&'a self, let_go: &'a LetGo) -> AtPin<'a> {
        AtPin {
            pinned: self.pinned,
            trust: &self.trust,
            let_go,
            node: &self.node,
        }
    }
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

fn granted(given: &Given, any: &[Capability]) -> Result<(), Refusal> {
    let held = any.iter().any(|capability| given.has(*capability));
    if held {
        return Ok(());
    }
    let names: Vec<&str> = any.iter().map(|capability| capability.as_str()).collect();
    Err(Refusal::new(
        reason::UNAUTHORIZED,
        format!("the placement grants no {}", names.join(" or ")),
    ))
}

/// Whether a program given this may ask it: what the ask's line in `abi::asks` lies within beside its powers is
/// judged where it is answered.
fn admitted(given: &Given, ask: &str, payload: &[u8]) -> Result<(), Refusal> {
    let line = Asked::of(ask, payload).ok_or_else(|| unlisted(ask, payload))?;
    (line.needs.iter()).try_for_each(|any| granted(given, any))?;
    match line.within {
        Within::Address if leads_abroad(&abi::decode(payload)?) => {
            granted(given, &[Capability::Abroad])
        }
        _ => Ok(()),
    }
}

/// Whether a lane's ask leads to a computer outside the network, which is told where this one is.
fn leads_abroad(ask: &LaneAsk) -> bool {
    matches!(
        ask,
        LaneAsk::Open { at: Some(_), .. } | LaneAsk::Keep { .. }
    )
}

/// Why an ask `abi::asks` has no line for is not answered: where a kind of ask has variants, that it reads as none.
fn unlisted(ask: &str, payload: &[u8]) -> Refusal {
    let unread = match ask {
        PROCESS => abi::decode::<ProcessAsk>(payload).err(),
        WORKDIR => abi::decode::<WorkdirAsk>(payload).err(),
        LANE => abi::decode::<LaneAsk>(payload).err(),
        _ => None,
    };
    unread.unwrap_or_else(|| {
        Refusal::new(
            reason::UNSUPPORTED,
            format!("a placed program's host serves no {ask}"),
        )
    })
}

/// The line of a host op answered within the step that asks it.
fn step_line(op: &HostOp) -> Option<&'static Asked> {
    struct First(Option<u8>);
    impl std::io::Write for First {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.or(bytes.first().copied());
            Err(std::io::ErrorKind::WriteZero.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut first = First(None);
    let _ = borsh::to_writer(&mut first, op);
    Asked::of(STEP, &[first.0?])
}

fn waits_on_other_than_the_node(target: &str, payload: &[u8]) -> bool {
    match target {
        HTTP | HTTP_OPEN | HTTP_WHILE | HTTP_NEXT | LANE | HOLD | WORKDIR => true,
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
        | ProcessAsk::NextIn { .. }
        | ProcessAsk::NextBeside { .. }
        | ProcessAsk::WriteApproved { .. }
        | ProcessAsk::ReadApproved { .. }
        | ProcessAsk::HearApproved { .. } => true,
        ProcessAsk::Steps(_)
        | ProcessAsk::StepsThatRead { .. }
        | ProcessAsk::Start { .. }
        | ProcessAsk::StartWithin { .. }
        | ProcessAsk::StartKept { .. }
        | ProcessAsk::StartAsking { .. }
        | ProcessAsk::KeptIn { .. }
        | ProcessAsk::AskingIn { .. }
        | ProcessAsk::Held { .. }
        | ProcessAsk::Used
        | ProcessAsk::Answer { .. }
        | ProcessAsk::AnswerIn { .. }
        | ProcessAsk::PutAsked { .. }
        | ProcessAsk::PutAskedIn { .. }
        | ProcessAsk::Stop { .. }
        | ProcessAsk::StopWithin { .. }
        | ProcessAsk::StopIn { .. }
        | ProcessAsk::StartApproved { .. }
        | ProcessAsk::AnswerApproved { .. } => false,
    }
}

/// What a host call came to, and how new a pin the step it resumes reads at.
struct Answered {
    answer: Result<Vec<u8>, Refusal>,
    since: Since,
}

impl Answered {
    fn of_a_request(asked: Result<Vec<u8>, http::Failed>) -> Answered {
        let since = match &asked {
            Err(http::Failed::LetGo(height)) => Since::Block(*height),
            Ok(_) | Err(http::Failed::Refused(_)) => Since::Heard,
        };
        Answered {
            since,
            answer: asked.map_err(http::Failed::refusal),
        }
    }

    fn of_landing(landing: Result<Located, Refusal>) -> Answered {
        match landing {
            Ok(located) => Answered {
                since: Since::Block(located.height),
                answer: verdict(located).map_err(Unlanded::refusal),
            },
            Err(refusal) => Answered {
                since: Since::Now,
                answer: Err(refusal),
            },
        }
    }
}

fn since_answered_by(target: &str) -> Since {
    match target {
        HTTP | HTTP_OPEN | HTTP_PACE | PROCESS_TAKES | WORKDIR | SECRETS | PLACEMENT | FOLLOW
        | BLOBS_READ | HOLD | LOCK | LOG | SUBMIT | QUERY_HERE | HALO_COUNTED => Since::Heard,
        _ => Since::Now,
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

fn unserved(op: &HostOp) -> Refusal {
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
        if let Err(refusal) = admitted(&self.tenancy.given(), &target, &payload) {
            return HostReply::Refused(refusal);
        }
        if target == LOG
            && let Err(refusal) = self.logs(&payload)
        {
            return HostReply::Refused(refusal);
        }
        let ticket = self.tickets;
        self.tickets += 1;
        self.awaited.push_back((ticket, target, payload));
        HostReply::Ticket(ticket)
    }

    /// Written as it is asked, so a run that ends before it next waits has said it.
    fn logs(&self, payload: &[u8]) -> Result<(), Refusal> {
        let line: LogLine = abi::decode(payload)?;
        let logs = &self.served.program_logs;
        logs.says(self.program, Some(self.run), By::Program, &line.text);
        Ok(())
    }
}

pub(super) async fn fetched(
    served: &Served,
    pinned: AtPin<'_>,
    id: BlobId,
) -> Result<Option<Blob>, Refusal> {
    let height = pinned.pinned.head.height;
    let mut read = fetched_all(served, pinned.node, height, pinned.let_go, &[id]).await?;
    Ok(read.pop().flatten())
}

async fn fetched_all(
    served: &Served,
    node: &Client,
    height: u64,
    let_go: &LetGo,
    ids: &[BlobId],
) -> Result<Vec<Option<Blob>>, Refusal> {
    let read = fetched_from(served, node, ids).await?;
    if read.iter().any(Option::is_none) {
        let holder = served.holder(node);
        let reaches = served.asked("blobs held", || holder.reaches(height));
        let refused = |why| Refusal::new(reason::WRONG_STATE, why);
        let_go.blobs(height, reaches.await).map_err(refused)?;
    }
    Ok(read)
}

pub(super) async fn fetched_from(
    served: &Served,
    node: &Client,
    ids: &[BlobId],
) -> Result<Vec<Option<Blob>>, Refusal> {
    let ask = |ids: Vec<BlobId>| async move { served.asked("blobs", || node.blobs(&ids)).await };
    served.blobs.read(ids, ask).await
}

#[async_trait::async_trait]
impl Host for Step<'_, '_> {
    fn version(&self) -> u64 {
        host::protocol::CURRENT
    }

    async fn call(&mut self, op: HostOp, _fuel: &mut Option<u64>) -> HostReply {
        let op = match op {
            HostOp::Await {
                target, payload, ..
            } => return self.hosted.awaits(target, payload),
            op => op,
        };
        if step_line(&op).is_none() {
            return HostReply::Refused(unserved(&op));
        }
        match op {
            HostOp::Output(_) => HostReply::Done,
            HostOp::Query { program, request } => {
                HostReply::Query(self.hosted.query(self.pinned, &program, request).await)
            }
            HostOp::Crypto(op) => host::serve_crypto(op),
            HostOp::BlobGet(id) => match fetched(self.hosted.served, self.pinned, id).await {
                Ok(blob) => HostReply::Blob(blob),
                Err(refusal) => HostReply::Refused(refusal),
            },
            other => HostReply::Refused(unserved(&other)),
        }
    }

    fn held(&self, bytes: u64) {
        self.hosted.outside.holds(bytes);
    }
}

pub(crate) fn spawn(served: &Arc<Served>, placed: &Arc<Placed>, work: Work, head: Head) {
    let runs = &placed.tenancy.runs;
    let begun = runs.begin();
    let (served, placed) = (served.clone(), placed.clone());
    let Work { event, left } = work;
    let acts = Acts::default();
    runs.start(async move {
        let is_news = left.as_ref().is_none_or(Left::is_news);
        let ended = logged(&served, &placed, event, head, begun, is_news, &acts).await;
        let finished = Finished {
            begun,
            height: head.height,
            left,
            ended,
            acts,
        };
        settled(&served, &placed, finished).await;
    });
}

async fn logged(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    event: Event,
    head: Head,
    begun: Begun,
    is_news: bool,
    acts: &Acts,
) -> Result<(), String> {
    let handed = handed(&event);
    let handed = Handed {
        lifecycle: handed.lifecycle && is_news,
        ..handed
    };
    started(&placed.placement, &handed, head.height, begun);
    let lifecycle = handed.lifecycle;
    if lifecycle {
        says_of(served, placed, begun, &handed.said(head.height));
    }
    let outside = Outside::new(served.connections.clone(), &placed.placement.program);
    let running = run(served, placed, event, head, begun, acts, &outside);
    let ended = outside.ended_for_room(running).await;
    served
        .counting
        .ran(&placed.placement.program, ended.is_err());
    match &ended {
        Ok(()) => ran(&placed.placement, begun, lifecycle),
        Err(why) => {
            if is_news {
                says_of(
                    served,
                    placed,
                    begun,
                    &format!("the run ended refused: {why}"),
                );
            }
            let why = told_to_all(served, placed, why);
            refused(&placed.placement, begun, why, is_news);
        }
    }
    ended
}

/// Writes what this halo says of one of a program's runs in that program's log.
fn says_of(served: &Served, placed: &Placed, begun: Begun, said: &str) {
    let logs = &served.program_logs;
    logs.says(
        &placed.placement.program,
        Some(begun.number),
        By::Halo,
        said,
    );
}

/// Why a run ended, for the halo's own log, which more people read than the program's: nothing of it where the program
/// has a log of its own, which says it.
fn told_to_all<'a>(served: &Served, placed: &Placed, why: &'a str) -> Option<&'a str> {
    let is_kept = served.program_logs.is_kept(&placed.placement.program);
    (!is_kept).then_some(why)
}

async fn settled(served: &Served, placed: &Placed, finished: Finished) {
    let Finished {
        begun,
        height,
        left,
        ended,
        acts: Acts { submitted, told },
    } = finished;
    let ended_well = ended.is_ok();
    let Some((left, why)) = still_open(left, height, ended, submitted).await else {
        if ended_well {
            served.processes.let_go_told(told);
        }
        return;
    };
    if left.is_news() {
        if ended_well {
            says_of(
                served,
                placed,
                begun,
                &format!("what the run sent did not land: {why}"),
            );
        }
        tracing::info!(
            target: TARGET,
            event = "placed_run_left_open",
            id = placed.placement.id,
            program = %placed.placement.program,
            run = begun.number,
            why = told_to_all(served, placed, &why).map(tracing::field::display),
            "a placed program's run left its work open; the slot is handed it again at its next head, a follow's while its code asks that follow"
        );
    }
    placed.tenancy.leave(left, why);
}

async fn still_open(
    left: Option<Left>,
    height: u64,
    ended: Result<(), String>,
    submitted: Submitted,
) -> Option<(Left, String)> {
    let left = match (left, ended) {
        (Some(left), Err(why)) => return Some((left, why)),
        (Some(left), Ok(())) => left,
        (None, _) => Left::window(height.saturating_sub(1), height),
    };
    submitted.lost().await.map(|why| (left, why))
}

fn refused(placement: &Placement, begun: Begun, why: Option<&str>, is_news: bool) {
    let why = why.map(tracing::field::display);
    match is_news {
        true => tracing::info!(
            target: TARGET,
            event = "placed_run_refused",
            id = placement.id,
            program = %placement.program,
            run = begun.number,
            lived_ms = begun.lived_ms(),
            why,
            "a placed program's run ended refused"
        ),
        false => tracing::debug!(
            target: TARGET,
            event = "placed_run_refused",
            id = placement.id,
            program = %placement.program,
            run = begun.number,
            lived_ms = begun.lived_ms(),
            why,
            "a placed program's run ended refused"
        ),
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

impl Handed {
    fn said(&self, at: u64) -> String {
        let began = format!("a run began at block {at}, handed {}", self.kind);
        match (self.since, self.height) {
            (Some(since), Some(height)) => format!("{began} of blocks {since} to {height}"),
            _ => began,
        }
    }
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

fn started(placement: &Placement, handed: &Handed, at: u64, begun: Begun) {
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
    acts: &Acts,
    outside: &Outside,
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
    let node = &served.node();
    let prover = &served.client.sessioned();
    let mut hosted = Hosted {
        program: &placement.program,
        run: begun.number,
        tenancy: &placed.tenancy,
        served: served.as_ref(),
        outside,
        awaited: VecDeque::new(),
        tickets: 0,
    };
    let feeds = &placed.tenancy.feeds;
    let held = placed.lanes.as_ref().map(|lanes| lanes.held(feeds));
    let streams = http::Streams::default();
    let mut fuel = None;
    let let_go = LetGo::default();
    let mut reading = Arc::new(served.began_reading(head.height));
    let pinned = served
        .pinned(Since::Heard, head.height)
        .await
        .map_err(|refusal| refusal.sentence)?;
    let mut floor = pinned.height();
    let asked = Invocation {
        env: pinned_env(&woken, &pinned.pinned),
        call: ProgramCall::Execute(abi::encode(&event)),
    };
    let mut step = Step {
        hosted: &mut hosted,
        pinned: pinned.at(&let_go),
    };
    let runtime = &placed.tenancy.runtime;
    let mut ran = runtime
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
        outside,
        holding: &holding,
        taken: &taken,
        proving: &proving,
        let_go: &let_go,
        node,
        prover,
        acts,
    };
    let (own, at) = (&own, &woken);
    let mut flying = Flying::new();
    loop {
        let suspended = match ran {
            Ok(Ran::Done(Ok(()))) => return Ok(()),
            Ok(Ran::Done(Err(refusal))) => return Err(refusal.sentence),
            Ok(Ran::Parked(suspended)) => suspended,
            Err(fault) => return Err(fault.to_string()),
        };
        let sending = outside.sends(&hosted.awaited);
        for ((ticket, target, payload), sending) in hosted.awaited.drain(..).zip(sending) {
            let placing = (target == PROCESS).then(|| reading.again());
            let reads = (!waits_on_other_than_the_node(&target, &payload)).then(|| reading.clone());
            called(placement, begun, &target);
            let asking = placed.asker.asks(&target);
            flying.push(async move {
                let _sending = sending;
                let asked = Instant::now();
                let told = process::Told::default();
                let lent = Lent {
                    placing,
                    told: &told,
                };
                let answered = match target.as_str() {
                    LAND => landed(served, own.node, placed, &payload).await,
                    LANE => lane_asked(placed, own.lanes, &payload).await,
                    HTTP_WHILE => {
                        let opened = opened_while(served, placed, own, &payload, floor).await;
                        Answered::of_a_request(opened)
                    }
                    HTTP_NEXT => {
                        let next = http::next_within(reach(placed), &payload, own.streams).await;
                        Answered::of_a_request(next)
                    }
                    _ => Answered {
                        since: since_answered_by(&target),
                        answer: answered(served, placed, at, own, &target, &payload, lent).await,
                    },
                };
                asking.answered(answered.answer.is_err());
                (ticket, target, asked, answered, reads, told)
            });
        }
        let in_flight = Arc::downgrade(&reading);
        drop(reading);
        let Some((ticket, target, asked, answered, reads, told)) = flying.next().await else {
            return Err("the program parked with nothing awaited".to_owned());
        };
        let Answered { answer, since } = answered;
        returned(placement, begun, &target, asked, &answer);
        let_go.held()?;
        let newest = (*served.newest.borrow()).map_or(floor, |head| head.height);
        reading = served.reads.resumed(reads, &in_flight, newest);
        floor = floor.max(reading.height());
        let pinned = flying
            .beside(served.pinned(since, floor))
            .await
            .map_err(|refusal| refusal.sentence)?;
        floor = pinned.height();
        let resumed = Invocation {
            env: pinned_env(&woken, &pinned.pinned),
            call: ProgramCall::Resume { ticket, answer },
        };
        let mut step = Step {
            hosted: &mut hosted,
            pinned: pinned.at(&let_go),
        };
        served.processes.handed(told, &own.acts.told);
        ran = flying
            .beside(runtime.resume(suspended, resumed, &mut step, &mut fuel))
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

fn reach(placed: &Placed) -> http::Reach {
    http::Reach::of(placed.tenancy.given())
}

async fn opened_while(
    served: &Served,
    placed: &Placed,
    own: &Own<'_, '_>,
    payload: &[u8],
    read_at: u64,
) -> Result<Vec<u8>, http::Failed> {
    let (row, head, body) = abi::decode(payload)?;
    let gone = (served.followed).gone(&served.client, &served.newest, row, read_at)?;
    let (reach, held) = (reach(placed), own.outside.asks());
    let request = (head, body);
    http::opened_while(&placed.http, reach, request, own.streams, &held, gone).await
}

async fn answered(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    at: &Env,
    own: &Own<'_, '_>,
    target: &str,
    payload: &[u8],
    lent: Lent<'_>,
) -> Result<Vec<u8>, Refusal> {
    let reader = Reader {
        served,
        tenancy: &placed.tenancy,
    };
    match target {
        HTTP => {
            let held = own.outside.asks();
            http::fetched(&placed.http, reach(placed), payload, &held).await
        }
        HTTP_OPEN => {
            let held = own.outside.asks();
            http::opened(&placed.http, reach(placed), payload, own.streams, &held).await
        }
        HTTP_PACE => http::pace(payload, own.streams),
        PROCESS => process_asked(served, placed, payload, lent).await,
        WORKDIR => workdir_asked(served, placed, payload).await,
        SECRETS => {
            let node =
                secrets::NodeKey::new(&served.key, &placed.placement.program, &placed.earlier);
            secrets::asked(placed.folder.clone(), node, payload).await
        }
        SUBMIT => submitted(served, own, placed, payload).await,
        BLOBS => (blobs_put(served, placed, payload).await).map(|(_, ids)| abi::encode(&ids)),
        BLOBS_PUT => (blobs_put(served, placed, payload).await)
            .map(|(bundle, blobs)| abi::encode(&BlobsPut { bundle, blobs })),
        HOLD => {
            placed.handing.held(own.holding).await;
            Ok(abi::encode(&()))
        }
        LOCK => own.taken.asked(payload),
        LOG => Ok(abi::encode(&())),
        PROVE => proved(served, own, payload).await,
        PROVE_FROM => proves_from(served, own, payload).await,
        PROVE_CHANGES => changes::asked(served, own.node, payload).await,
        BLOBS_READ => blobs_read(served, own, at.height, payload).await,
        PLACEMENT => Ok(abi::encode(&placed.placement)),
        PROCESS_TAKES => Ok(abi::encode(&super::process::TAKES.to_vec())),
        FOLLOW => {
            let ask: FollowAsk = abi::decode(payload)?;
            placed.follow(served, ask);
            Ok(abi::encode(&()))
        }
        CATALOG => catalog::asked(served, own.node, payload).await,
        HEALTH => health::asked(served, own.node, payload).await,
        HEALTH_COUNTED => health::counted(served, own.node, payload).await,
        HALO_COUNTED => {
            let given = placed.tenancy.given();
            let whose = Whose::told_to(&placed.placement.program, &given.powers);
            let counted = served.counting.told(served, whose)?;
            Ok(abi::encode(&Open::of(&counted)))
        }
        QUERY => super::query::asked(reader, at, own.let_go, payload).await,
        QUERY_AT => super::query::asked_at(reader, at, own.let_go, payload).await,
        QUERY_HERE => super::query::asked_here(reader, own.node, at, payload).await,
        QUERY_AS => {
            let folder = placed.folder.clone();
            super::query::asked_as(reader, at, own.let_go, folder, payload).await
        }
        other => Err(Refusal::new(
            reason::UNSUPPORTED,
            format!("a placed program's host serves no {other}"),
        )),
    }
}

fn place_of(served: &Served, placed: &Placed) -> PlaceNow {
    PlaceNow {
        tenancy: placed.tenancy.clone(),
        written: served.written.subscribe(),
        dir: placed.folder.clone(),
        home: served.home.clone(),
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
    Lent { placing, told }: Lent<'_>,
) -> Result<Vec<u8>, Refusal> {
    let ask: ProcessAsk = abi::decode(payload)?;
    let placing = match &ask {
        ProcessAsk::Steps(_) | ProcessAsk::StepsThatRead { .. } => placing,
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
        | ProcessAsk::Used
        | ProcessAsk::RunIn { .. }
        | ProcessAsk::KeptIn { .. }
        | ProcessAsk::AskingIn { .. }
        | ProcessAsk::AnswerIn { .. }
        | ProcessAsk::PutAskedIn { .. }
        | ProcessAsk::NextIn { .. }
        | ProcessAsk::NextBeside { .. }
        | ProcessAsk::StopIn { .. }
        | ProcessAsk::StartApproved { .. }
        | ProcessAsk::WriteApproved { .. }
        | ProcessAsk::ReadApproved { .. }
        | ProcessAsk::HearApproved { .. }
        | ProcessAsk::AnswerApproved { .. } => {
            drop(placing);
            None
        }
    };
    let placement = &placed.placement;
    let logs = logs_of(served, placed);
    let talk = super::compute::Talk {
        client: served.client.clone(),
        own_api: served.own_api.clone(),
        blobs: served.blobs.clone(),
        key: served.key.clone(),
        placing,
        heads: served.newest.subscribe(),
    };
    let approvals = approved::Proven(served);
    let place = place_of(served, placed);
    let slot = process::Slot {
        service: &placement.program,
        placement: placement.id,
        place: &place,
        logs: &logs,
        approvals: &approvals,
        beyond: &served.beyond,
    };
    served.processes.asked(slot, talk, ask, told).await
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
            let runs = &placed.tenancy.runs;
            let begun = runs.begin();
            let places = places.clone();
            runs.start(async move {
                let acts = Acts::default();
                let is_news = true;
                let running = logged(&served, &owned, arrival.event, head, begun, is_news, &acts);
                let running = in_turn(places, place, running);
                let ended = match arrival.life.lived(running).await {
                    Lived::Ran(ended) => ended,
                    Lived::Outlived => {
                        outlived(&owned.placement, begun);
                        served.counting.ran(&owned.placement.program, false);
                        Err("the stream it was handed ended first".to_owned())
                    }
                };
                if ended.is_ok() {
                    arrival.custody.ran();
                }
                drop(arrival.custody);
                drop(arrival.room);
                let finished = Finished {
                    begun,
                    height: head.height,
                    left: None,
                    ended,
                    acts,
                };
                settled(&served, &owned, finished).await;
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
    let pinner = served.pinner(own.prover.clone());
    let pin = || pinner.pin(Pin::Close(None));
    let pinned = own.proving.close(|_| true, pin).await?;
    let close = pinned.at(own.let_go);
    let prove = |asked: light::Prove| served.proved_at(close, asked);
    let proof = match prove(asked.clone()).await {
        Ok(proved) => served.light.proof(close.trust, &asked, proved, prove).await,
        Err(why) => Err(why),
    };
    let proof = proof.map_err(|why| Refusal::new(reason::WRONG_STATE, why))?;
    Ok(abi::encode(&proof))
}

async fn proves_from(
    served: &Served,
    own: &Own<'_, '_>,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let floor: u64 = abi::decode(payload)?;
    let serves = |close: &Pinning| close.height() >= floor;
    let pinner = served.pinner(own.prover.clone());
    let pin = || pinner.close_past(floor);
    let close = own.proving.close(serves, pin).await?;
    Ok(abi::encode(&close.height()))
}

fn since_lane(ask: &LaneAsk) -> Since {
    match ask {
        LaneAsk::Read { .. } => Since::Now,
        LaneAsk::Open { .. }
        | LaneAsk::Write { .. }
        | LaneAsk::Finish { .. }
        | LaneAsk::Reset { .. }
        | LaneAsk::Send { .. }
        | LaneAsk::Route { .. }
        | LaneAsk::Unroute { .. }
        | LaneAsk::Pipe { .. }
        | LaneAsk::Keep { .. }
        | LaneAsk::Say { .. }
        | LaneAsk::Hear { .. } => Since::Heard,
    }
}

async fn lane_asked(
    placed: &Placed,
    held: Option<&Held<'_, Arc<Links>>>,
    payload: &[u8],
) -> Answered {
    let ask = match abi::decode(payload) {
        Ok(ask) => ask,
        Err(refusal) => {
            return Answered {
                since: Since::Now,
                answer: Err(refusal),
            };
        }
    };
    let since = since_lane(&ask);
    let abroad = leads_abroad(&ask);
    let answer = match held {
        Some(held) => held.asked(ask).await,
        None => Err(Refusal::new(
            reason::UNSUPPORTED,
            "this placement binds no lanes",
        )),
    };
    if abroad {
        placed.stays_within_unless_let();
    }
    Answered { since, answer }
}

async fn workdir_asked(
    served: &Served,
    placed: &Placed,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let ask = abi::decode(payload)?;
    let placement = &placed.placement;
    let outside = super::outside(
        &served.home,
        &placement.program,
        placement.folder.as_deref(),
    )
    .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
    let logs = logs_of(served, placed);
    workdir::asked(place_of(served, placed), logs, outside, ask).await
}

async fn blobs_put(
    served: &Served,
    placed: &Placed,
    payload: &[u8],
) -> Result<(Option<u64>, Vec<BlobId>), Refusal> {
    let BlobsAsk { blobs: items } = abi::decode(payload)?;
    let talk = super::compute::Talk {
        client: served.client.clone(),
        own_api: served.own_api.clone(),
        blobs: served.blobs.clone(),
        key: served.key.clone(),
        placing: None,
        heads: served.newest.subscribe(),
    };
    let blobs = placed.folder.join(process::BLOBS);
    let put = super::compute::out::put_bytes(&talk, &blobs, items).await;
    put.map_err(|unsaid| Refusal::new(reason::WRONG_STATE, unsaid.why()))
}

async fn submitted(
    served: &Served,
    own: &Own<'_, '_>,
    placed: &Placed,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let (program, op): (String, Vec<u8>) = abi::decode(payload)?;
    placed.reaches(&program)?;
    let variant = op.first().copied();
    let landing = placed.asker.asks(SUBMIT_LANDED);
    let submitted = served
        .submit(own.node, &program, op, &own.acts.submitted, landing)
        .await;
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

async fn landed(served: &Served, node: &Client, placed: &Placed, payload: &[u8]) -> Answered {
    let landing = async {
        let (program, op): (String, Vec<u8>) = abi::decode(payload)?;
        placed.reaches(&program)?;
        let asked = Instant::now();
        let landing = served.landing(node, &program, op).await;
        if landing.is_ok() {
            let asker = &placed.placement.program;
            served.counting.landed(asker, asked.elapsed());
        }
        landing.map_err(Unlanded::refusal)
    };
    Answered::of_landing(landing.await)
}

fn unreached(own: &str, earlier: &[String], given: &Given, target: &str) -> Option<String> {
    let reached = given.reaches(own, target) || earlier.iter().any(|named| named == target);
    (!reached).then(|| {
        format!("{own}'s node code signs only for {own}, the names it had before a rename and the programs it was given to write to on this computer, and {target} is not one")
    })
}

async fn blobs_read(
    served: &Served,
    own: &Own<'_, '_>,
    height: u64,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let ask: BlobsRead = abi::decode(payload)?;
    let read = fetched_all(served, own.node, height, own.let_go, &ask.ids).await?;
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
        return Err(headless());
    }
    Ok(signable(newest)?.height)
}

impl Served {
    async fn submit(
        &self,
        node: &Client,
        program: &str,
        op: Vec<u8>,
        submitted: &Submitted,
        landing: Asking,
    ) -> Result<SubmissionId, Refusal> {
        let mut newest = self.newest.subscribe();
        let mut rejoins = self.rejoined.subscribe();
        loop {
            let head = signable(&mut newest)?;
            let frame = self.signed(head, program, op.clone());
            let send = || node.submit(frame.encode(), Preconfirm::Off);
            match sent(self.posted(send).await) {
                Sent::Landed => {
                    let run = submitted.another();
                    let submitter = carry::Submitter { run, landing };
                    return Ok(self.carried_from(frame, program, op, submitter));
                }
                Sent::Refused(refusal) => return Err(refusal),
                Sent::AgedOut => {}
            }
            let located = self.located(node, &frame, &mut newest, &mut rejoins);
            if located.await?.is_some() {
                landing.answered(false);
                return Ok(frame.body.submission().id());
            }
        }
    }

    pub(crate) async fn land(
        &self,
        node: &Client,
        program: &str,
        op: Vec<u8>,
    ) -> Result<Vec<u8>, Unlanded> {
        verdict(self.landing(node, program, op).await?)
    }

    async fn landing(
        &self,
        node: &Client,
        program: &str,
        op: Vec<u8>,
    ) -> Result<Located, Unlanded> {
        let mut newest = self.newest.subscribe();
        let mut rejoins = self.rejoined.subscribe();
        loop {
            let head = signable(&mut newest).map_err(Unlanded::Unknown)?;
            let frame = self.signed(head, program, op.clone());
            let send = || node.submit(frame.encode(), Preconfirm::Off);
            pooled(self.posted(send).await).map_err(Unlanded::Unpooled)?;
            let located = self.located(node, &frame, &mut newest, &mut rejoins);
            if let Some(located) = located.await.map_err(Unlanded::Unknown)? {
                return Ok(located);
            }
        }
    }

    async fn located(
        &self,
        node: &Client,
        frame: &Frame,
        newest: &mut watch::Receiver<Option<Head>>,
        rejoins: &mut watch::Receiver<u64>,
    ) -> Result<Option<Located>, Refusal> {
        let locating = located_by(newest, |at| self.placed(node, frame, at));
        let post = || self.posted(|| node.submit(frame.encode(), Preconfirm::Off));
        posted_until(locating, rejoins, post).await
    }

    async fn placed(&self, node: &Client, frame: &Frame, at: u64) -> Result<Placing, Refusal> {
        let submission = frame.body.submission();
        let ask = TxFind {
            hash: submission.id(),
            most: 0,
        };
        let find = || node.tx_find(ask.clone());
        let found = self.asked("tx_find", find).await.map_err(unanswered)?;
        Ok(placed_by(at, submission.anchor.height, found))
    }

    pub(crate) fn node(&self) -> Client {
        let stream_of_heads = *self.rejoined.borrow();
        let open = || self.client.sessioned();
        self.session.under(stream_of_heads, open)
    }

    pub(crate) async fn pinned(&self, since: Since, floor: u64) -> Result<Arc<Pinning>, Refusal> {
        let floor = floor.max(since.floor());
        let mut heads = self.newest.subscribe();
        let serves = |pinning: &Pinning| pinning.held.stands() && pinning.height() >= floor;
        let pin = || {
            let heard = self.heard();
            let pin = || self.pinner(self.node()).newest(heard.unwrap_or(0));
            self.pins.pinned(since, heard, serves, pin)
        };
        super::query::reaching(&mut heads, floor, pin, |pinning| pinning.height()).await
    }

    pub(crate) fn heads_moved(&self) {
        self.pins.heard(self.heard());
    }

    fn heard(&self) -> Option<u64> {
        (*self.newest.borrow()).map(|head| head.height)
    }

    fn pinner(&self, node: Client) -> Pinner {
        Pinner {
            node,
            light: self.light.clone(),
            heads: self.newest.subscribe(),
        }
    }

    pub(crate) async fn scan_at(
        &self,
        pinned: AtPin<'_>,
        program: &str,
        scan: &Scan,
    ) -> Result<Vec<Entry>, Refusal> {
        let read = || pinned.node.scan_pinned(pinned.pinned.pin, program, scan);
        let entries = self.read_at(pinned, self.asked("scan", read).await);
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
        self.read_at(pinned, self.asked("prove", prove).await)
    }

    fn read_at<T>(&self, pinned: AtPin<'_>, read: node_client::Result<T>) -> Result<T, String> {
        let read = pinned.let_go.read(read);
        let the_node_let_go = pinned.let_go.held().is_err();
        if the_node_let_go {
            let gone = |pinning: &Pinning| pinning.pinned.pin == pinned.pinned.pin;
            self.pins.let_go(gone);
        }
        read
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

    pub(super) async fn blob_unless_away(
        &self,
        node: &Client,
        id: BlobId,
    ) -> Result<Option<Blob>, Refusal> {
        let ask = |ids: Vec<BlobId>| async move { node.blobs(&ids).await };
        Ok(self.blobs.read(&[id], ask).await?.pop().flatten())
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

    async fn posted<T, F>(&self, post: impl Fn() -> F) -> node_client::Result<T>
    where
        F: std::future::Future<Output = node_client::Result<T>>,
    {
        let mut heads = self.newest.subscribe();
        state::posted(post, &mut heads).await
    }

    fn carried_from(
        &self,
        frame: Frame,
        program: &str,
        op: Vec<u8>,
        submitter: carry::Submitter,
    ) -> SubmissionId {
        let id = frame.body.submission().id();
        let carried = carry::Carried {
            frame,
            program: program.to_owned(),
            op,
        };
        self.carrying.take(carried, submitter);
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

/// What pinning a head at the halo's node takes, held apart from the run that asks.
struct Pinner {
    node: Client,
    light: Arc<LightNode>,
    heads: watch::Receiver<Option<Head>>,
}

impl Pinner {
    async fn newest(self, floor: u64) -> Result<Pinning, Refusal> {
        let mut heads = self.heads.clone();
        let head = || self.pin(Pin::Head);
        let verifies = self.light.verifies();
        let close = verifies.then_some(|floor| self.pin(Pin::Close(Some(floor))));
        super::query::floored(&mut heads, floor, head, close, Pinning::height).await
    }

    async fn close_past(&self, floor: u64) -> Result<Pinning, Refusal> {
        let mut heads = self.heads.clone();
        let close = || self.pin(Pin::Close(Some(floor)));
        super::query::reaching(&mut heads, floor, close, Pinning::height).await
    }

    async fn pin(&self, pin: Pin) -> Result<Pinning, Refusal> {
        let trusted = self.light.trusted();
        let trust = trusted.map_err(|why| Refusal::new(reason::WRONG_STATE, why))?;
        let node = &self.node;
        let pinning = || async move {
            match pin {
                Pin::Head => node.pin().await,
                Pin::Close(floor) => node.pin_close(floor).await,
            }
        };
        let mut heads = self.heads.clone();
        heads.mark_unchanged();
        let pinned = state::asked(pinning, &mut heads, "pin").await;
        let held = pinned.map_err(|error| {
            let unpinned = format!("the halo's node pinned no head for a read: {error}");
            Refusal::new(reason::WRONG_STATE, unpinned)
        })?;
        Ok(Pinning {
            pinned: held.pinned,
            trust,
            node: self.node.clone(),
            held,
        })
    }
}

#[derive(Clone, Copy)]
enum Pin {
    Head,
    /// The newest close its node proves, which the node waits for up to the height named.
    Close(Option<u64>),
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

/// Why an op this halo signed did not apply, or is not known to have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unlanded {
    /// The network ran it and refused it, as its receipt says.
    Refused(Refusal),
    /// The node took it to no block, as one of a key the network does not know yet that it would refuse.
    Unpooled(Refusal),
    /// Whether it applied is unknown.
    Unknown(Refusal),
}

impl Unlanded {
    pub(super) fn refusal(self) -> Refusal {
        match self {
            Unlanded::Refused(refusal)
            | Unlanded::Unpooled(refusal)
            | Unlanded::Unknown(refusal) => refusal,
        }
    }

    /// Whether the network refused the op because it does not read a word the op names.
    pub(super) fn names_what_is_not_read(&self) -> bool {
        match self {
            Unlanded::Refused(refusal) => {
                matches!(
                    refusal.reason.as_str(),
                    reason::PROTOCOL | reason::UNSUPPORTED
                )
            }
            Unlanded::Unpooled(_) | Unlanded::Unknown(_) => false,
        }
    }

    pub(super) fn key_stopped(&self) -> bool {
        match self {
            Unlanded::Refused(refusal) | Unlanded::Unpooled(refusal) => {
                refusal.reason == reason::UNAUTHORIZED
            }
            Unlanded::Unknown(_) => false,
        }
    }
}

fn verdict(located: Located) -> Result<Vec<u8>, Unlanded> {
    match located.tx.receipt {
        Some(receipt) => applied(receipt.outcome).map_err(Unlanded::Refused),
        None => Err(Unlanded::Unknown(Refusal::new(
            reason::WRONG_STATE,
            format!(
                "the frame landed at block {}, and the node keeps no receipt of how it applied",
                located.height
            ),
        ))),
    }
}

/// Where a node places a frame at one head.
#[derive(Debug)]
pub(super) enum Placing {
    /// This block holds it.
    InBlock(Box<Located>),
    /// A block the node does not show yet could still hold it.
    Landable,
    /// The node shows every block that could hold it, and none does.
    InNoBlock,
    /// The node cannot show whether a block holds it.
    Unknown(Refusal),
}

async fn posted_until<T, P>(
    locating: impl std::future::Future<Output = Result<Option<Located>, Refusal>>,
    rejoins: &mut watch::Receiver<u64>,
    post: impl Fn() -> P,
) -> Result<Option<Located>, Refusal>
where
    P: std::future::Future<Output = node_client::Result<T>>,
{
    tokio::select! {
        located = locating => located,
        refusal = posted_at_each_rejoin(rejoins, post) => Err(refusal),
    }
}

async fn posted_at_each_rejoin<T, P>(
    rejoins: &mut watch::Receiver<u64>,
    post: impl Fn() -> P,
) -> Refusal
where
    P: std::future::Future<Output = node_client::Result<T>>,
{
    while rejoins.changed().await.is_ok() {
        if let Err(refusal) = pooled(post().await) {
            return refusal;
        }
    }
    headless()
}

fn headless() -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        "this halo hears no more heads to sign at",
    )
}

pub(super) async fn located_by<P>(
    newest: &mut watch::Receiver<Option<Head>>,
    placed: impl Fn(u64) -> P,
) -> Result<Option<Located>, Refusal>
where
    P: std::future::Future<Output = Result<Placing, Refusal>>,
{
    loop {
        let at = newer(newest).await?;
        match placed(at).await? {
            Placing::InBlock(located) => return Ok(Some(*located)),
            Placing::Landable => {}
            Placing::InNoBlock => return Ok(None),
            Placing::Unknown(refusal) => return Err(refusal),
        }
    }
}

pub(super) fn placed_by(at: u64, anchored: u64, found: TxFound) -> Placing {
    if let Some(located) = found.located {
        return Placing::InBlock(Box::new(located));
    }
    let (first, last) = (anchored + 1, anchored + ANCHOR_WINDOW);
    if at < last {
        return Placing::Landable;
    }
    match found.covers {
        Some(covers) if covers.through < last => Placing::Landable,
        Some(covers) if covers.from <= first => Placing::InNoBlock,
        Some(_) | None => Placing::Unknown(unknown_landing(anchored)),
    }
}

fn unknown_landing(anchored: u64) -> Refusal {
    let first = anchored + 1;
    Refusal::new(
        reason::WRONG_STATE,
        format!(
            "the node does not show that no block from {first} on holds this frame, so whether it applied is unknown"
        ),
    )
}

pub(super) fn unanswered(error: node_client::Error) -> Refusal {
    Refusal::new(reason::WRONG_STATE, error.to_string())
}
