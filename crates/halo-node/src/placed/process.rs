//! The commands a placed program runs through `process`, each kept by a keeper of its own and found again after a code
//! change or a halo's restart, by its name where it has one: stopped once asked, once its slot leaves, once it has open
//! what the computer's owner gives its program no longer or, where it was run whole, once the halo that asked it is
//! gone, and let go, its end told, once the run it was told to ended well. All of them are held to what the owner lends
//! the network, and what they use of it is told to a program that asks.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::open::Open;
use abi::role::halo::{
    ApprovedAsk, ApprovedSaid, ApprovedStart, Capability, Ended, Env, Given, InUse, Isolation,
    Phase, PlacementId, ProcessAsk, Reads, RunInUse, Scope, Share, Started, Steps, Stopped, Waited,
};
use abi::{Refusal, reason};
use memory::Memory;
use node_home::CpuList;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};

use crate::attached::lent::{BEGAN, Lender};

use super::approved::{self, Approvals, Rows};
use super::aside::aside;
use super::asks::{self, Asking, Carrying, Hearing, OfHalo};
use super::beyond::{self, Beyond};
use super::compute::Talk;
use super::compute::backend::{blocking, log_end};
use super::compute::cache::{Allowance, Cache, Lease, removed};
use super::compute::cgroup::{self, Runs};
use super::compute::decide::{Ending, last_line};
use super::compute::keep::{self, IMAGES, Keeping, Kept, Within};
use super::compute::ready::{Readiness, Ready};
use super::compute::run::{self as confined_run, Allowed, Asked, Found, Heard};
use super::compute::used::{self, Used};
use super::dialogue::Dialogue;
use super::env::{self, Made};
use super::opening::{Place, PlaceNow, Shown, Written};
use super::secrets::SECRETS;

const UNCLAIMED: &str = "unclaimed";
const SEEN: &str = "seen";
const KEPT: &str = "kept";
const RECORD: &str = "command";
const COMPUTE: &str = "compute";
const RUNS: &str = "runs";
const CACHE: &str = "cache";
/// Where the bytes a program or its command puts as a blob lie on their way.
pub(super) const BLOBS: &str = "blobs";
pub(super) const TAKES: [u8; 30] = [
    0, 1, 2, 3, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30,
    31, 32, 33, 34, 35,
];
const NUMBERED: &str = "numbered";
const NUMBERED_WRITING: &str = "numbered.new";

/// Whether what has this name in a placement's folder is the halo's: the program's secrets, and what it keeps there of
/// the program's commands.
pub(super) fn is_the_halos(name: &OsStr) -> bool {
    let own = [
        SECRETS,
        KEPT,
        COMPUTE,
        IMAGES,
        BLOBS,
        NUMBERED,
        NUMBERED_WRITING,
    ];
    own.iter().any(|own| name == *own)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: u64,
    name: Option<String>,
    scope: Option<PathBuf>,
    log: Option<PathBuf>,
    asks: Option<PathBuf>,
    #[serde(default)]
    approval: Option<Approval>,
    /// Whether its program waits for its end in the ask that ran it, and so not past that halo.
    #[serde(default)]
    whole: bool,
}

/// The approval a command was started under: its name, and its rows as the start read them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Approval {
    command: String,
    #[serde(flatten)]
    rows: Rows,
}

struct Commanded {
    folder: PathBuf,
    record: Record,
    placement: PlacementId,
    pid: u32,
    ended: watch::Receiver<Option<Result<Ended, String>>>,
    hearing: Hearing,
    dialogue: Option<Result<Dialogue, String>>,
    told: AtomicBool,
}

impl Commanded {
    fn dialogue(&self) -> Result<&Dialogue, Refusal> {
        let id = self.record.id;
        match &self.dialogue {
            Some(Ok(dialogue)) => Ok(dialogue),
            Some(Err(why)) => Err(failed(format!("command {id} is not heard: {why}"))),
            None => Err(Refusal::new(
                reason::INVALID_INPUT,
                format!("command {id} was started under no approval, so nothing is written to it"),
            )),
        }
    }

    fn started(&self) -> Started {
        Started {
            id: self.record.id,
            pid: self.pid,
            log: (self.record.log.as_ref()).map(|log| log.display().to_string()),
        }
    }
}

struct Confining {
    placement: PlacementId,
    name: String,
    waiting: tokio::sync::Mutex<watch::Receiver<Heard>>,
    now: watch::Receiver<Heard>,
    stop: watch::Sender<Ending>,
    log: PathBuf,
    told: AtomicBool,
}

/// How a confined run's driver tells what it came to and hears it is asked to end.
struct Driving {
    said: watch::Sender<Heard>,
    stopped: watch::Receiver<Ending>,
}

impl Confining {
    fn began(
        placement: PlacementId,
        name: String,
        log: PathBuf,
        first: Heard,
    ) -> (Arc<Confining>, Driving) {
        let (said, now) = watch::channel(first);
        let mut waiting = now.clone();
        waiting.mark_changed();
        let (stop, stopped) = watch::channel(Ending::Running);
        let run = Confining {
            placement,
            name,
            waiting: tokio::sync::Mutex::new(waiting),
            now,
            stop,
            log,
            told: AtomicBool::new(false),
        };
        (Arc::new(run), Driving { said, stopped })
    }

    fn started(&self, id: u64) -> Started {
        Started {
            id,
            pid: 0,
            log: Some(self.log.display().to_string()),
        }
    }

    fn over(&self) -> bool {
        match &*self.now.borrow() {
            Heard::Phase(_) => false,
            Heard::Kept(_) | Heard::LetGo => true,
        }
    }

    fn end(&self, ending: Ending) -> bool {
        self.stop.send_if_modified(|now| {
            let asked = now.asked(ending);
            let moved = *now != asked;
            *now = asked;
            moved
        })
    }

    fn cleared(&self) {
        if let Some(folder) = self.log.parent() {
            let _ = removed(folder);
        }
    }
}

/// The ends one ask answered, or one run was handed, each let go of once that run ended well.
#[derive(Default)]
pub struct Told(Mutex<Vec<Key>>);

impl Told {
    fn also(&self, key: Key) {
        let mut keys = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        keys.push(key);
    }

    fn keys(self) -> Vec<Key> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The slot a program asks from: its program, its placement, what it is judged by and its folders on this
/// computer, where what the computer's owner approved is read, and what lies beyond it.
#[derive(Clone, Copy)]
pub(crate) struct Slot<'a> {
    pub(crate) service: &'a str,
    pub(crate) placement: PlacementId,
    pub(crate) place: &'a PlaceNow,
    pub(crate) logs: &'a Path,
    pub(crate) approvals: &'a dyn Approvals,
    pub(crate) beyond: &'a Beyond,
}

/// A slot as what goes on there is judged.
pub(crate) struct Judged {
    pub(crate) program: String,
    pub(crate) dir: PathBuf,
    pub(crate) given: Given,
}

/// All the slots of a halo, as what goes on there is judged.
pub(crate) struct Whom<'a> {
    pub(crate) home: &'a Path,
    pub(crate) written: Written,
    pub(crate) slots: &'a [Judged],
}

/// By what a command or a run goes on.
enum By {
    Approval(Approval),
    Shown(Shown),
}

trait Named {
    fn name(&self) -> Option<&str>;
    fn told(&self) -> &AtomicBool;
}

impl Named for Commanded {
    fn name(&self) -> Option<&str> {
        self.record.name.as_deref()
    }

    fn told(&self) -> &AtomicBool {
        &self.told
    }
}

impl Named for Confining {
    fn name(&self) -> Option<&str> {
        Some(&self.name)
    }

    fn told(&self) -> &AtomicBool {
        &self.told
    }
}

fn logged(log: &Path) -> Waited {
    match log_end(log) {
        Ok((bytes, end)) => Waited::Logged {
            bytes,
            line: last_line(&end),
        },
        Err(_) => Waited::Beat,
    }
}

type Key = (String, u64);

struct Held<T> {
    runs: BTreeMap<Key, Arc<T>>,
    named: BTreeMap<(String, String), u64>,
}

impl<T> Default for Held<T> {
    fn default() -> Self {
        Held {
            runs: BTreeMap::new(),
            named: BTreeMap::new(),
        }
    }
}

impl<T: Named> Held<T> {
    fn get(&self, key: &Key) -> Option<&Arc<T>> {
        self.runs.get(key)
    }

    fn named(&self, service: &str, name: &str) -> Option<(u64, &Arc<T>)> {
        let id = *self.named.get(&(service.to_owned(), name.to_owned()))?;
        Some((id, self.runs.get(&(service.to_owned(), id))?))
    }

    fn free(&mut self, service: &str, name: &str) -> Result<Option<Arc<T>>, Refusal> {
        let Some((id, run)) = self.named(service, name) else {
            return Ok(None);
        };
        match run.told().load(Ordering::Acquire) {
            true => Ok(self.remove(&(service.to_owned(), id))),
            false => Err(failed(format!("{name} is held here already"))),
        }
    }

    fn insert(&mut self, key: Key, run: Arc<T>) {
        if let Some(name) = run.name() {
            self.named.insert((key.0.clone(), name.to_owned()), key.1);
        }
        self.runs.insert(key, run);
    }

    fn mark_a_named_one_told(&self, key: &Key) -> bool {
        let named = self.get(key).filter(|run| run.name().is_some());
        if let Some(run) = named {
            run.told().store(true, Ordering::Release);
        }
        named.is_some()
    }

    fn remove(&mut self, key: &Key) -> Option<Arc<T>> {
        let run = self.runs.remove(key)?;
        if let Some(name) = run.name() {
            self.named.remove(&(key.0.clone(), name.to_owned()));
        }
        Some(run)
    }
}

impl Held<Confining> {
    fn retain(&mut self, kept: &BTreeSet<PlacementId>) {
        let gone: Vec<Key> = (self.runs.iter())
            .filter(|(_, run)| !kept.contains(&run.placement))
            .map(|(key, _)| key.clone())
            .collect();
        for run in gone.iter().filter_map(|key| self.remove(key)) {
            run.end(Ending::Dropped);
            if run.over() {
                run.cleared();
            }
        }
    }
}

impl Held<Commanded> {
    fn running(&self, service: &str) -> BTreeSet<u64> {
        let running = self.runs.iter().filter(|(key, run)| {
            let is_its = key.0 == service;
            is_its && run.ended.borrow().is_none()
        });
        running.map(|((_, id), _)| *id).collect()
    }

    fn left(&mut self, kept: &BTreeSet<PlacementId>) -> Vec<Arc<Commanded>> {
        let gone: Vec<Key> = (self.runs.iter())
            .filter(|(_, run)| !kept.contains(&run.placement))
            .map(|(key, _)| key.clone())
            .collect();
        gone.iter().filter_map(|key| self.remove(key)).collect()
    }
}

struct Table {
    commands: Mutex<Held<Commanded>>,
    confined: Mutex<Held<Confining>>,
    caches: tokio::sync::Mutex<BTreeMap<String, Arc<Cache>>>,
    found: tokio::sync::Mutex<BTreeSet<String>>,
    starting: tokio::sync::Mutex<()>,
    placed: tokio::sync::Mutex<Option<BTreeSet<PathBuf>>>,
    numbering: Mutex<()>,
    /// The height approvals were last judged at: held as a command starts, so one withdrawn meanwhile is
    /// read again by the start or finds the command it started.
    judged: tokio::sync::Mutex<u64>,
    /// Held from where an approved command's start reads this computer's addresses until its keeper hears of
    /// the next, and as one is told, so none comes between.
    closing: tokio::sync::Mutex<()>,
    ready: Readiness,
    run_cpus: Option<CpuList>,
    /// What this computer's owner lends, once everything started here is held to it.
    share: tokio::sync::Mutex<Option<Share>>,
    allowance: Arc<Allowance>,
}

#[derive(Clone)]
pub struct Processes(Arc<Table>);

struct Starting<'a> {
    placement: PlacementId,
    name: Option<String>,
    made: &'a Made,
    argv: &'a [String],
    background: bool,
    approval: Option<Approval>,
    whole: bool,
    /// Who lends it the address it finds its node at, none for one that has no way there.
    lender: Option<&'a Lender>,
}

#[derive(Debug, PartialEq, Eq)]
enum AskedAs {
    In(InEnv),
    Steps {
        steps: Steps,
        reads: Vec<Reads>,
    },
    Next {
        id: u64,
        every_ms: Option<u64>,
    },
    Stop {
        id: u64,
    },
    Held {
        name: String,
    },
    StartApproved {
        name: String,
        command: String,
    },
    WriteApproved {
        id: u64,
        bytes: Vec<u8>,
    },
    ReadApproved {
        id: u64,
        from: u64,
    },
    HearApproved {
        id: u64,
        held: Vec<String>,
    },
    AnswerApproved {
        id: u64,
        ask: String,
        answer: Vec<u8>,
    },
    Used,
}

#[derive(Debug, PartialEq, Eq)]
struct InEnv {
    env: Env,
    verb: Verb,
}

#[derive(Debug, PartialEq, Eq)]
enum Verb {
    Run {
        argv: Vec<String>,
    },
    Kept {
        name: Option<String>,
        argv: Vec<String>,
        background: bool,
        carrying: Carrying,
    },
    Answer {
        id: u64,
        ask: String,
        answer: Vec<u8>,
    },
    PutAsked {
        id: u64,
        ask: String,
        kind: String,
    },
    Next(Awaited),
    Stop {
        id: u64,
    },
}

/// What a caller waits on of a command: its end, or an ask that is not among those `held`.
#[derive(Debug, PartialEq, Eq)]
struct Awaited {
    id: u64,
    every_ms: Option<u64>,
    held: Vec<String>,
    /// Whether the halo's own log is told to it: to a program that may read it on this computer's disk.
    reads_the_log: bool,
}

fn awaited(id: u64, every_ms: Option<u64>) -> Awaited {
    Awaited {
        id,
        every_ms,
        held: Vec::new(),
        reads_the_log: false,
    }
}

fn placements_own() -> Env {
    Env {
        scope: Scope {
            folder: String::new(),
            opened: Vec::new(),
        },
        isolation: Isolation::Unconfined,
    }
}

fn folder_env(scope: Scope) -> Env {
    Env {
        scope,
        isolation: Isolation::Folder,
    }
}

fn env_of(scope: Option<Scope>) -> Env {
    scope.map_or_else(placements_own, folder_env)
}

fn in_env(env: Env, verb: Verb) -> AskedAs {
    AskedAs::In(InEnv { env, verb })
}

fn kept(name: Option<String>, argv: Vec<String>, background: bool, carrying: Carrying) -> Verb {
    Verb::Kept {
        name,
        argv,
        background,
        carrying,
    }
}

fn asked_as(ask: ProcessAsk) -> AskedAs {
    let nothing = Carrying::Nothing;
    match ask {
        ProcessAsk::Run { argv } => in_env(placements_own(), Verb::Run { argv }),
        ProcessAsk::Start { argv, background } => {
            in_env(placements_own(), kept(None, argv, background, nothing))
        }
        ProcessAsk::Next { id, every_ms } | ProcessAsk::NextFiles { id, every_ms } => {
            AskedAs::Next { id, every_ms }
        }
        ProcessAsk::Stop { id } => AskedAs::Stop { id },
        ProcessAsk::RunWithin { scope, argv } => in_env(folder_env(scope), Verb::Run { argv }),
        ProcessAsk::StartWithin {
            scope,
            argv,
            background,
        } => in_env(folder_env(scope), kept(None, argv, background, nothing)),
        ProcessAsk::NextWithin {
            scope,
            id,
            every_ms,
        } => in_env(folder_env(scope), Verb::Next(awaited(id, every_ms))),
        ProcessAsk::StopWithin { scope, id } => in_env(folder_env(scope), Verb::Stop { id }),
        ProcessAsk::Held { name } => AskedAs::Held { name },
        ProcessAsk::StartKept {
            name,
            scope,
            argv,
            background,
        } => in_env(env_of(scope), kept(Some(name), argv, background, nothing)),
        ProcessAsk::StartAsking { name, scope, argv } => {
            in_env(env_of(scope), kept(Some(name), argv, false, Carrying::Asks))
        }
        ProcessAsk::Answer {
            scope,
            id,
            ask,
            answer,
        } => in_env(env_of(scope), Verb::Answer { id, ask, answer }),
        ProcessAsk::PutAsked {
            scope,
            id,
            ask,
            kind,
        } => in_env(env_of(scope), Verb::PutAsked { id, ask, kind }),
        ProcessAsk::Steps(steps) => {
            let reads = vec![Reads::Everything; steps.steps.len()];
            AskedAs::Steps { steps, reads }
        }
        ProcessAsk::StepsThatRead { steps, reads } => AskedAs::Steps { steps, reads },
        ProcessAsk::RunIn { env, argv } => in_env(env, Verb::Run { argv }),
        ProcessAsk::KeptIn {
            env,
            name,
            argv,
            background,
        } => in_env(env, kept(Some(name), argv, background, nothing)),
        ProcessAsk::AskingIn { env, name, argv } => {
            in_env(env, kept(Some(name), argv, false, Carrying::Asks))
        }
        ProcessAsk::AnswerIn {
            env,
            id,
            ask,
            answer,
        } => in_env(env, Verb::Answer { id, ask, answer }),
        ProcessAsk::PutAskedIn { env, id, ask, kind } => {
            in_env(env, Verb::PutAsked { id, ask, kind })
        }
        ProcessAsk::NextIn { env, id, every_ms } => in_env(env, Verb::Next(awaited(id, every_ms))),
        ProcessAsk::NextBeside {
            env,
            id,
            every_ms,
            held,
        } => {
            let awaited = awaited(id, every_ms);
            in_env(env, Verb::Next(Awaited { held, ..awaited }))
        }
        ProcessAsk::StopIn { env, id } => in_env(env, Verb::Stop { id }),
        ProcessAsk::StartApproved { name, command } => AskedAs::StartApproved { name, command },
        ProcessAsk::WriteApproved { id, bytes } => AskedAs::WriteApproved { id, bytes },
        ProcessAsk::ReadApproved { id, from } => AskedAs::ReadApproved { id, from },
        ProcessAsk::HearApproved { id, held } => AskedAs::HearApproved { id, held },
        ProcessAsk::AnswerApproved { id, ask, answer } => {
            AskedAs::AnswerApproved { id, ask, answer }
        }
        ProcessAsk::Used => AskedAs::Used,
    }
}

fn run_in_use(name: String, used: Used) -> RunInUse {
    let Used {
        cpu_us,
        memory,
        files_read,
        memory_most,
        ran_out_of_memory,
    } = used;
    RunInUse {
        name,
        cpu_us,
        memory,
        files_read,
        memory_most,
        ran_out_of_memory,
    }
}

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

fn log_for(logs: &Path, id: u64) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(logs)?;
    let log = logs.join(format!("{id}.log"));
    File::options().write(true).create_new(true).open(&log)?;
    Ok(log)
}

fn component(name: &str) -> Result<&str, Refusal> {
    let mut parts = Path::new(name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(_)), None) => Ok(name),
        _ => Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("a name kept here is one plain folder name, not {name:?}"),
        )),
    }
}

/// The folder a placed program's builds fill, none before its first. The computer's owner may have made it
/// a disk of its own.
fn cache_in(placed: &Path) -> Option<PathBuf> {
    Some(placed.join(COMPUTE).join(CACHE)).filter(|at| at.is_dir())
}

/// The bytes of the disks the builds of these programs fill, or of the halo's own disk before there are any.
fn disk_for_builds(home: &Path, placed: &BTreeSet<PathBuf>) -> Option<u64> {
    let bytes_of = |at: &Path| disk::space(at).ok().flatten().map(|space| space.total);
    let mut disks = BTreeMap::new();
    for cache in placed.iter().filter_map(|dir| cache_in(dir)) {
        disks.insert(std::fs::metadata(&cache).ok()?.dev(), bytes_of(&cache)?);
    }
    match disks.is_empty() {
        true => bytes_of(home),
        false => Some(disks.values().sum()),
    }
}

fn made_fresh(folder: &Path) -> Result<(), Refusal> {
    let unmade =
        |error: std::io::Error| failed(format!("the command's folder was not made: {error}"));
    if let Some(parent) = folder.parent() {
        std::fs::create_dir_all(parent).map_err(unmade)?;
    }
    match std::fs::create_dir(folder) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(failed(format!(
            "a command is kept at {} already",
            folder.display()
        ))),
        made => made.map_err(unmade),
    }
}

fn recorded_as(folder: &Path, record: &Record) -> Result<(), String> {
    let text = serde_json::to_vec(record).map_err(|error| error.to_string())?;
    std::fs::write(folder.join(RECORD), text).map_err(|error| error.to_string())
}

fn recorded(folder: &Path) -> Result<Record, String> {
    let text = std::fs::read(folder.join(RECORD)).map_err(|error| error.to_string())?;
    serde_json::from_slice(&text).map_err(|error| error.to_string())
}

fn keeper_of(
    folder: &Path,
    record: &Record,
    image: &Path,
    starting: &Starting<'_>,
    runs: &Runs,
    asking: Option<&Asking>,
) -> Result<Launching, Refusal> {
    recorded_as(folder, record)
        .map_err(|why| failed(format!("the command was not kept in its folder: {why}")))?;
    if let Some(shown) = starting.made.shown() {
        shown.kept(folder).map_err(failed)?;
    }
    let lends = |lender: &Lender| {
        let began = lender.began(folder)?;
        Ok(lender.lends(&began, None, Reads::Everything))
    };
    let lent = (starting.lender.map(lends).transpose()).map_err(failed)?;
    let given = env::Given {
        asking,
        lent: lent.as_ref(),
    };
    let env::Keeper {
        mut keeper,
        within,
        argv,
    } = starting.made.keeper(image, folder, &given, starting.argv)?;
    keep::entering(&mut keeper, runs);
    let keeping = match (&record.log, &record.approval) {
        (Some(log), _) => Keeping::Logged(log.clone()),
        (None, Some(_)) => Keeping::Dialogue,
        (None, None) => Keeping::Answered,
    };
    Ok(Launching {
        keeping,
        keeper,
        within,
        argv,
    })
}

struct Launching {
    keeping: Keeping,
    keeper: std::process::Command,
    within: Option<Within>,
    argv: Vec<OsString>,
}

impl Launching {
    fn launched(self, folder: &Path) -> Result<u32, String> {
        let within = self.within.as_ref();
        keep::kept_launched(folder, &self.keeping, self.keeper, within, &self.argv)
    }
}

fn ended_of(folder: &Path, kept: Kept) -> Result<Ended, String> {
    let (exit_code, signal) = match kept {
        Kept::Exited { code, signal, .. } => (code, signal),
        Kept::Unstarted(why) => return Err(format!("the command did not start: {why}")),
    };
    let (stdout, stderr) = keep::answered(folder)
        .map_err(|error| format!("the command's output was not read: {error}"))?;
    Ok(Ended {
        exit_code,
        signal,
        stdout,
        stderr,
    })
}

fn commanded(folder: PathBuf, record: Record, placement: PlacementId, pid: u32) -> Arc<Commanded> {
    let (said, ended) = watch::channel(None);
    let at = folder.clone();
    tokio::spawn(async move {
        let ending = keep::apart(move || keep::ended(&at).and_then(|kept| ended_of(&at, kept)));
        let end = ending.await.unwrap_or_else(|lost| Err(lost.to_string()));
        let _ = said.send(Some(end));
    });
    let hearing = asks::hearing(record.asks.as_deref());
    let dialogue = (record.approval.as_ref())
        .map(|_| Dialogue::opened(&folder).map_err(|error| error.to_string()));
    Arc::new(Commanded {
        folder,
        record,
        placement,
        pid,
        ended,
        hearing,
        dialogue,
        told: AtomicBool::new(false),
    })
}

async fn asked_at(dir: &Path, folder: &Path) -> Result<Asking, Refusal> {
    let (root, folder) = (dir.to_owned(), folder.to_owned());
    let made = blocking(move || Asking::made(&root, &folder)).await;
    made.map_err(failed)
}

async fn beat(every_ms: Option<u64>) {
    match every_ms {
        Some(every) => tokio::time::sleep(Duration::from_millis(every)).await,
        None => std::future::pending().await,
    }
}

fn unmarked(folder: &Path, mark: &str, name: &str) -> Result<bool, Refusal> {
    match std::fs::remove_file(folder.join(mark)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(format!("{name} kept here was not claimed: {error}"))),
    }
}

impl Processes {
    pub fn new(ready: Readiness, run_cpus: Option<CpuList>) -> Processes {
        Processes(Arc::new(Table {
            commands: Mutex::default(),
            confined: Mutex::default(),
            caches: tokio::sync::Mutex::default(),
            found: tokio::sync::Mutex::default(),
            starting: tokio::sync::Mutex::default(),
            placed: tokio::sync::Mutex::default(),
            numbering: Mutex::default(),
            judged: tokio::sync::Mutex::default(),
            closing: tokio::sync::Mutex::default(),
            ready,
            run_cpus,
            share: tokio::sync::Mutex::default(),
            allowance: Arc::default(),
        }))
    }

    /// Holds all that is started here to what this computer's owner lends, that which goes on already too.
    pub(crate) async fn lend(&self, share: Share) {
        let mut held = self.0.share.lock().await;
        if held.as_ref() == Some(&share) {
            return;
        }
        self.0.allowance.is(share.disk);
        if let Some(group) = self.runs().keepers {
            let to = share.clone();
            let held = blocking(move || cgroup::held_to(&group, &to)).await;
            if let Err(why) = held {
                tracing::warn!(
                    target: super::TARGET,
                    event = "share_unkept",
                    %why,
                    "what this computer's owner lends the network is not kept in full"
                );
            }
        }
        tokio::spawn(confined_run::caches_held_to(self.0.allowance.clone()));
        *held = Some(share);
    }

    /// The most this halo can hold what it starts to, none of a kind it can hold to nothing.
    pub(crate) async fn most(&self, home: &Path, placed: &BTreeSet<PathBuf>) -> Share {
        if self.0.ready.runs.is_err() {
            return Share::default();
        }
        let Runs { keepers, cpus } = self.runs();
        let (home, placed) = (home.to_owned(), placed.clone());
        let most = blocking(move || {
            let cpus = match &cpus {
                Some(cpus) => cpus.cpus().len(),
                None => node_home::cpus::usable().map_or(0, |cpus| cpus.len()),
            };
            let kept_by = (keepers.as_deref())
                .map(|group| cgroup::most_of(group, cpus, Memory::default().whole()));
            Ok(Share {
                disk: disk_for_builds(&home, &placed),
                ..kept_by.unwrap_or_default()
            })
        });
        most.await.unwrap_or_default()
    }

    async fn in_use(&self, service: &str, dir: &Path) -> Result<InUse, Refusal> {
        let root = dir.join(COMPUTE);
        if root.is_dir() {
            self.cache_with_kept_runs(service, &root, Cache::open)
                .await?;
        }
        let group = self.runs().keepers;
        let started = self.started_by(service);
        let cache = self.0.caches.lock().await.get(service).cloned();
        let allowance = self.0.allowance.clone();
        let dir = dir.to_owned();
        let measured = blocking(move || {
            let all = group.as_deref().map(used::of).unwrap_or_default();
            let runs = started.into_iter().map(|(name, folder)| {
                let run = used::of_the_one_in(&folder, group.as_deref());
                Open::of(&run_in_use(name, run))
            });
            let builds_in = cache_in(&dir).unwrap_or(dir);
            let space = disk::space(&builds_in).map_err(|error| error.to_string())?;
            let kept = allowance.kept()?;
            let room = cache.map(|cache| cache.room()).transpose()?;
            Ok(InUse {
                cpu_us: all.cpu_us,
                memory: all.memory,
                files_read: all.files_read,
                disk: kept,
                disk_room: room,
                disk_free: space.map(|space| space.available),
                runs: runs.collect(),
            })
        });
        measured.await.map_err(failed)
    }

    /// The runs and named commands of a program that are held here, each by its name and its folder.
    fn started_by(&self, service: &str) -> Vec<(String, PathBuf)> {
        let is_its = |key: &Key| key.0 == service;
        let mut started: Vec<(String, PathBuf)> = Vec::new();
        for (key, run) in &self.confining().runs {
            let folder = run.log.parent().filter(|_| is_its(key));
            started.extend(folder.map(|folder| (run.name.clone(), folder.to_owned())));
        }
        for (key, run) in &self.commands().runs {
            let name = run.record.name.clone().filter(|_| is_its(key));
            started.extend(name.map(|name| (name, run.folder.clone())));
        }
        started
    }

    fn commands(&self) -> MutexGuard<'_, Held<Commanded>> {
        self.0
            .commands
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn kept_command(
        &self,
        service: &str,
        id: u64,
        scope: Option<&Path>,
    ) -> Result<Arc<Commanded>, Refusal> {
        let run = self.commands().get(&(service.to_owned(), id)).cloned();
        let run = run.filter(|run| run.record.scope.as_deref() == scope);
        run.ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("no command {id} on this computer"),
            )
        })
    }

    fn confining(&self) -> MutexGuard<'_, Held<Confining>> {
        self.0
            .confined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The folders this computer's operator opened to every run.
    pub(crate) fn runs_open(&self) -> Vec<PathBuf> {
        let ready = self.0.ready.runs.as_ref();
        ready.map(|ready| ready.opened.clone()).unwrap_or_default()
    }

    fn runs(&self) -> Runs {
        let ready = self.0.ready.runs.as_ref().ok();
        let keepers = ready.and_then(|ready| ready.keepers.clone());
        Runs {
            keepers,
            cpus: self.0.run_cpus.clone(),
        }
    }

    fn numbered(&self, dir: &Path) -> Result<u64, Refusal> {
        let _numbering = (self.0.numbering.lock()).unwrap_or_else(PoisonError::into_inner);
        numbered_in(dir).map_err(|why| failed(format!("no id was given here: {why}")))
    }

    pub(crate) async fn asked(
        &self,
        slot: Slot<'_>,
        talk: Talk,
        ask: ProcessAsk,
        told: &Told,
    ) -> Result<Vec<u8>, Refusal> {
        let Slot {
            service,
            placement,
            place,
            ..
        } = slot;
        let dir = place.dir.as_path();
        self.commands_found(service, placement, dir).await?;
        match asked_as(ask) {
            AskedAs::In(asked) => self.asked_in(slot, &talk, asked, told).await,
            AskedAs::Steps { steps, reads } => {
                let started = self.confined(slot, talk, steps, reads).await?;
                Ok(abi::encode(&started))
            }
            AskedAs::Next { id, every_ms } => {
                let awaited = Awaited {
                    reads_the_log: reads_the_log(place),
                    ..awaited(id, every_ms)
                };
                let waited = self.waited(service, awaited, told).await?;
                Ok(abi::encode(&waited))
            }
            AskedAs::Stop { id } => {
                let stopped = self.stopped(service, id, told).await;
                Ok(abi::encode(&stopped))
            }
            AskedAs::Held { name } => {
                let held = self
                    .held_named(service, placement, dir, talk, &name)
                    .await?;
                Ok(abi::encode(&held))
            }
            AskedAs::StartApproved { name, command } => {
                let started = self.start_approved(slot, name, command).await?;
                Ok(abi::encode(&started))
            }
            AskedAs::WriteApproved { id, bytes } => {
                let run = self.kept_command(service, id, None)?;
                let written = run.dialogue()?.write(bytes).await;
                written
                    .map_err(|error| failed(format!("command {id} was not written to: {error}")))?;
                Ok(abi::encode(&()))
            }
            AskedAs::ReadApproved { id, from } => {
                let said = self.read_approved(service, id, from, told).await?;
                Ok(abi::encode(&said))
            }
            AskedAs::HearApproved { id, held } => {
                let heard = self.hear_approved(service, id, held).await?;
                Ok(abi::encode(&heard))
            }
            AskedAs::Used => {
                let in_use = self.in_use(service, dir).await?;
                Ok(abi::encode(&Open::of(&in_use)))
            }
            AskedAs::AnswerApproved { id, ask, answer } => {
                let run = self.kept_command(service, id, None)?;
                run.dialogue()?;
                asks::answered(run.hearing.at(id)?, &ask, &answer).await?;
                Ok(abi::encode(&()))
            }
        }
    }

    async fn asked_in(
        &self,
        slot: Slot<'_>,
        talk: &Talk,
        asked: InEnv,
        told: &Told,
    ) -> Result<Vec<u8>, Refusal> {
        let Slot { service, place, .. } = slot;
        let dir = place.dir.as_path();
        let InEnv { env, verb } = asked;
        let started_in = env::started_in_apart(dir, &env);
        match verb {
            Verb::Run { argv } => {
                let made = self.made(slot, talk, &env).await?;
                let ended = self.run_in(slot, talk, &made, &argv).await?;
                Ok(abi::encode(&ended))
            }
            Verb::Kept {
                name,
                argv,
                background,
                carrying,
            } => {
                let made = self.made(slot, talk, &env).await?;
                let starting = Starting {
                    placement: slot.placement,
                    name,
                    made: &made,
                    argv: &argv,
                    background,
                    approval: None,
                    whole: false,
                    lender: Some(&talk.own_api.lender),
                };
                let started = self.kept_launched(slot, starting, carrying);
                Ok(abi::encode(&started.await?))
            }
            Verb::Answer { id, ask, answer } => {
                let run = self.kept_command(service, id, started_in.await?.as_deref())?;
                asks::answered(run.hearing.at(id)?, &ask, &answer).await?;
                Ok(abi::encode(&()))
            }
            Verb::PutAsked { id, ask, kind } => {
                let run = self.kept_command(service, id, started_in.await?.as_deref())?;
                let put = asks::put(talk, run.hearing.at(id)?, &ask, kind, dir).await?;
                Ok(abi::encode(&put))
            }
            Verb::Next(awaited) => {
                let awaited = Awaited {
                    reads_the_log: reads_the_log(place),
                    ..awaited
                };
                let folder = started_in.await?;
                let waited = self.next(service, awaited, folder.as_deref(), told);
                Ok(abi::encode(&waited.await?))
            }
            Verb::Stop { id } => {
                let folder = started_in.await?;
                let stopped = self.stop(service, id, folder.as_deref(), told).await;
                Ok(abi::encode(&stopped))
            }
        }
    }

    async fn made(&self, slot: Slot<'_>, talk: &Talk, env: &Env) -> Result<Made, Refusal> {
        let located = env::located_apart(slot.place, slot.logs, env).await?;
        env::made(located, env.isolation.clone(), &self.0.ready, talk).await
    }

    async fn run_in(
        &self,
        slot: Slot<'_>,
        talk: &Talk,
        made: &Made,
        argv: &[String],
    ) -> Result<Ended, Refusal> {
        let starting = Starting {
            placement: slot.placement,
            name: None,
            made,
            argv,
            background: false,
            approval: None,
            whole: true,
            lender: Some(&talk.own_api.lender),
        };
        let started = self.kept_launched(slot, starting, Carrying::Nothing);
        let id = started.await?.id;
        let told = Told::default();
        let ended = self.next(slot.service, awaited(id, None), made.kept_as(), &told);
        let ended = ended.await;
        self.let_go_told(told);
        match ended? {
            Waited::Ended(ended) => Ok(ended),
            _ => Err(failed(format!("command {id} answered no end"))),
        }
    }

    async fn start_approved(
        &self,
        slot: Slot<'_>,
        name: String,
        command: String,
    ) -> Result<ApprovedStart, Refusal> {
        let judged = self.0.judged.lock().await;
        let rows = (slot.approvals.read(slot.service, &command, *judged).await).map_err(|why| {
            failed(format!(
                "what this computer's owner approved was not read: {why}"
            ))
        })?;
        let Some(rows) = rows else {
            return Ok(ApprovedStart::Unapproved);
        };
        let (approved, place) = rows.read()?;
        let PlaceNow {
            dir, home, written, ..
        } = slot.place.clone();
        let written = written.borrow().clone();
        let judging = tokio::task::spawn_blocking(move || {
            let found = approved::found(&approved)?;
            let is_the_approved = approved.sha256 == Some(found.sha256);
            let folder = match is_the_approved {
                true => Some(approved::folder(
                    &approved,
                    &found,
                    &own_folders(&dir, &home)?,
                    &written,
                )?),
                false => None,
            };
            Ok::<_, Refusal>((approved, found, folder))
        });
        let (approved, found, folder) =
            (judging.await).map_err(|lost| failed(lost.to_string()))??;
        let Some(folder) = folder else {
            let sha256 = found.sha256;
            return Ok(ApprovedStart::Another { sha256 });
        };
        let _none_moves = self.0.closing.lock().await;
        let made = env::approved(
            &slot.place.dir,
            &approved,
            place,
            &found,
            folder,
            slot.beyond,
            &self.0.ready,
        )?;
        let argv = found.argv(&approved)?;
        let starting = Starting {
            placement: slot.placement,
            name: Some(name),
            made: &made,
            argv: &argv,
            background: false,
            approval: Some(Approval { command, rows }),
            whole: false,
            lender: None,
        };
        let started = self.kept_launched(slot, starting, Carrying::Asks);
        started.await.map(ApprovedStart::Started)
    }

    async fn hear_approved(
        &self,
        service: &str,
        id: u64,
        held: Vec<String>,
    ) -> Result<Option<ApprovedAsk>, Refusal> {
        let run = self.kept_command(service, id, None)?;
        run.dialogue()?;
        let mut ended = run.ended.clone();
        let over = async { ended.wait_for(Option::is_some).await.is_ok() };
        tokio::select! {
            biased;
            _ = over => Ok(None),
            asked = self.next_asked_of_its_program(service, &run, held, false) => asked.map(Some),
        }
    }

    async fn read_approved(
        &self,
        service: &str,
        id: u64,
        from: u64,
        told: &Told,
    ) -> Result<ApprovedSaid, Refusal> {
        let unread = |error: std::io::Error| failed(format!("command {id} was not read: {error}"));
        let run = self.kept_command(service, id, None)?;
        let dialogue = run.dialogue()?;
        let mut ended = run.ended.clone();
        let over = async { ended.wait_for(Option::is_some).await.is_ok() };
        let said = tokio::select! {
            biased;
            said = dialogue.said(from) => said,
            _ = over => dialogue.past(from).await,
        };
        let said = said.map_err(unread)?;
        if !said.is_empty() {
            return Ok(ApprovedSaid::Output(said));
        }
        let end = ended.borrow().clone();
        let end = end.ok_or_else(|| failed(format!("command {id} was let go before it ended")))?;
        told.also((service.to_owned(), id));
        let Ended {
            exit_code,
            signal,
            stderr,
            ..
        } = end.map_err(failed)?;
        Ok(ApprovedSaid::Ended {
            exit_code,
            signal,
            stderr,
        })
    }

    /// Stops what goes on where it is let no longer, whichever halo started it: a command whose approval is not, as of
    /// `moved`, the one it was started under, or whose program holds `command` here no more, and any other command or
    /// run that has open what this computer's owner does not give its program now. It reads their folders and marks
    /// nothing there: that a halo saw a command is said as its program finds it. What it could not judge or stop it
    /// names, once it is through the others.
    pub(crate) async fn no_longer_let_stopped(
        &self,
        moved: u64,
        whom: Whom<'_>,
        approvals: &dyn Approvals,
    ) -> Result<(), String> {
        let Whom {
            home,
            written,
            slots,
        } = whom;
        let mut judged = self.0.judged.lock().await;
        *judged = moved.max(*judged);
        let mut undone = Vec::new();
        for slot in slots {
            let dir = slot.dir.clone();
            let going_on = match blocking(move || going_on(&dir)).await {
                Ok(going_on) => going_on,
                Err(why) => {
                    undone.push(format!(
                        "the commands of {} were not read: {why}",
                        slot.program
                    ));
                    continue;
                }
            };
            for (folder, by) in going_on {
                let is_let = match by {
                    By::Approval(Approval { command, rows }) => {
                        let now = match slot.given.has(Capability::Command) {
                            true => approvals.read(&slot.program, &command, *judged).await?,
                            false => None,
                        };
                        now == Some(rows)
                    }
                    By::Shown(shown) => {
                        let (given, dir) = (slot.given.clone(), slot.dir.clone());
                        let (home, written) = (home.to_owned(), written.clone());
                        let lets = move || {
                            let place = Place {
                                given: &given,
                                written: &written,
                                dir: &dir,
                                home: &home,
                            };
                            Ok(place.lets(&shown))
                        };
                        blocking(lets).await?
                    }
                };
                if is_let {
                    continue;
                }
                if let Err(error) = self.stopped_in(&folder) {
                    undone.push(format!("{} was not stopped: {error}", folder.display()));
                }
            }
        }
        all_done(undone)
    }

    /// Stops the command or the run kept in `folder`, which its program hears as if it had stopped it.
    fn stopped_in(&self, folder: &Path) -> std::io::Result<()> {
        let confining = self.confining();
        let run = (confining.runs.values()).find(|run| run.log.parent() == Some(folder));
        match run {
            Some(run) => {
                run.end(Ending::Stopped);
                Ok(())
            }
            None => keep::stop(folder),
        }
    }

    /// Closes the addresses this computer has now to each command that runs led beyond it in the folders of
    /// `slots`, and stops one that can't be told.
    pub(crate) async fn closed_to_the_running(
        &self,
        slots: BTreeSet<PathBuf>,
        beyond: &Beyond,
    ) -> Result<(), String> {
        let _none_starts = self.0.closing.lock().await;
        let here = beyond.here();
        blocking(move || {
            let mut undone = Vec::new();
            for slot in slots {
                let kept = folders(&slot.join(KEPT)).unwrap_or_else(|why| {
                    undone.push(format!("{}: {why}", slot.display()));
                    Vec::new()
                });
                for folder in kept {
                    let Err(why) = beyond::closed(&folder, &here) else {
                        continue;
                    };
                    undone.push(format!("{} was not told: {why}", folder.display()));
                    if let Err(error) = keep::stop(&folder) {
                        undone.push(format!("nor stopped: {error}"));
                    }
                }
            }
            all_done(undone)
        })
        .await
    }

    async fn kept_launched(
        &self,
        slot: Slot<'_>,
        starting: Starting<'_>,
        carrying: Carrying,
    ) -> Result<Started, Refusal> {
        let Slot { service, place, .. } = slot;
        let dir = place.dir.as_path();
        if starting.argv.is_empty() {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                "a command names its program first",
            ));
        }
        if let Some(name) = &starting.name {
            component(name)?;
        }
        let image = keep::own_image()
            .map_err(|error| failed(format!("this halo's own program is not found: {error}")))?;
        let _starting = self.0.starting.lock().await;
        if let Some(name) = &starting.name {
            let replaced = self.commands().free(service, name)?;
            if let Some(run) = replaced {
                let _ = removed(&run.folder);
            }
        }
        let id = self.numbered(dir)?;
        let folder = dir.join(KEPT).join(id.to_string());
        let log = match starting.background {
            true => Some(
                log_for(starting.made.logs(), id)
                    .map_err(|error| failed(format!("the command's log was not made: {error}")))?,
            ),
            false => None,
        };
        made_fresh(&folder)?;
        let asking = match carrying {
            Carrying::Nothing => None,
            Carrying::Asks => match asked_at(dir, &folder).await {
                Ok(asking) => Some(asking),
                Err(why) => {
                    let _ = removed(&folder);
                    return Err(why);
                }
            },
        };
        let record = Record {
            id,
            name: starting.name.clone(),
            scope: starting.made.kept_as().map(Path::to_path_buf),
            log,
            asks: asking.as_ref().map(|asking| asking.at().to_owned()),
            approval: starting.approval.clone(),
            whole: starting.whole,
        };
        let runs = self.runs();
        let launched = match keeper_of(&folder, &record, &image, &starting, &runs, asking.as_ref())
        {
            Ok(launching) => {
                let at = folder.clone();
                blocking(move || launching.launched(&at))
                    .await
                    .map_err(failed)
            }
            Err(why) => Err(why),
        };
        let pid = match launched {
            Ok(pid) => pid,
            Err(why) => {
                let _ = removed(&folder);
                return Err(why);
            }
        };
        if !still_let(place, starting.made.shown()).await? {
            drop(cleared(folder));
            return Err(Refusal::new(
                reason::UNAUTHORIZED,
                "this computer's owner changed what the program may do here as the command started, so it was stopped",
            ));
        }
        let run = commanded(folder, record, starting.placement, pid);
        let started = run.started();
        self.commands().insert((service.to_owned(), id), run);
        Ok(started)
    }

    async fn commands_found(
        &self,
        service: &str,
        placement: PlacementId,
        dir: &Path,
    ) -> Result<(), Refusal> {
        let mut found = self.0.found.lock().await;
        if found.contains(service) {
            return Ok(());
        }
        let kept = dir.join(KEPT);
        let records = blocking(move || commands_kept(&kept))
            .await
            .map_err(|why| failed(format!("the commands kept here were not read: {why}")))?;
        let mut commands = self.commands();
        for (folder, record) in records {
            let key = (service.to_owned(), record.id);
            let pid = keep::pid(&folder).unwrap_or(0);
            commands.insert(key, commanded(folder, record, placement, pid));
        }
        found.insert(service.to_owned());
        Ok(())
    }

    async fn held_named(
        &self,
        service: &str,
        placement: PlacementId,
        dir: &Path,
        talk: Talk,
        name: &str,
    ) -> Result<Option<Started>, Refusal> {
        let name = component(name)?;
        if let Some(held) = self.held(service, name) {
            return Ok(Some(held));
        }
        let commanded = (self.commands().named(service, name)).map(|(_, run)| run.clone());
        if let Some(run) = commanded {
            unmarked(&run.folder, SEEN, name)?;
            return Ok(Some(run.started()));
        }
        match dir.join(COMPUTE).exists() {
            true => self.taken_up(service, placement, dir, talk, name).await,
            false => Ok(None),
        }
    }

    async fn cache_with_kept_runs(
        &self,
        service: &str,
        root: &Path,
        open: fn(&Path, &[Lease]) -> Result<Cache, String>,
    ) -> Result<Arc<Cache>, Refusal> {
        let root = root.to_path_buf();
        self.cache(service, move || runs_kept_and_opened(&root, open))
            .await
    }

    async fn cache(
        &self,
        service: &str,
        open: impl FnOnce() -> Result<Cache, String> + Send + 'static,
    ) -> Result<Arc<Cache>, Refusal> {
        let mut caches = self.0.caches.lock().await;
        if let Some(cache) = caches.get(service) {
            return Ok(cache.clone());
        }
        let allowance = self.0.allowance.clone();
        let opened = blocking(move || open()?.within(allowance)).await;
        let cache = Arc::new(opened.map_err(failed)?);
        tokio::spawn(confined_run::settled(Some(cache.clone())));
        caches.insert(service.to_owned(), cache.clone());
        Ok(cache)
    }

    async fn confined(
        &self,
        slot: Slot<'_>,
        talk: Talk,
        steps: Steps,
        reads: Vec<Reads>,
    ) -> Result<Started, Refusal> {
        let Slot {
            service,
            placement,
            place,
            ..
        } = slot;
        let dir = place.dir.as_path();
        if reads.len() != steps.steps.len() {
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                format!(
                    "a run says of each of its steps what it reads: {} for {} steps",
                    reads.len(),
                    steps.steps.len()
                ),
            ));
        }
        let ready = self.0.ready.runs.as_ref();
        let Ready { xcode, opened, .. } = ready
            .cloned()
            .map_err(|why| failed(format!("this computer runs no confined work: {why}")))?;
        let root = dir.join(COMPUTE);
        super::compute::group::private_root(&root)
            .map_err(|error| failed(format!("the runs' folder is not private: {error}")))?;
        let cache = self
            .cache_with_kept_runs(service, &root, Cache::open)
            .await?;
        let name = steps.name.clone();
        let mut confinement = self.confining();
        if let Some(replaced) = confinement.free(service, &name)? {
            replaced.cleared();
        }
        let id = self.numbered(dir)?;
        let log = root.join(RUNS).join(&name).join("log");
        let first = Heard::Phase(Phase::Placing);
        let (run, Driving { said, stopped }) = Confining::began(placement, name, log, first);
        let started = run.started(id);
        let asked = Asked {
            talk,
            root,
            cache: Some(cache),
            steps,
            opened,
            xcode,
            runs: self.runs(),
        };
        let allowed = Allowed {
            reads,
            place: place.clone(),
        };
        let driven = confined_run::driven(asked, allowed, said, stopped);
        tokio::spawn(aside(driven));
        confinement.insert((service.to_owned(), id), run);
        Ok(started)
    }

    async fn waited(
        &self,
        service: &str,
        awaited: Awaited,
        told: &Told,
    ) -> Result<Waited, Refusal> {
        let key = (service.to_owned(), awaited.id);
        let confining = self.confining().get(&key).cloned();
        match confining {
            Some(run) => (self.confined_next(key, &run, awaited.every_ms, told)).await,
            None => self.next(service, awaited, None, told).await,
        }
    }

    async fn confined_next(
        &self,
        key: Key,
        run: &Confining,
        every_ms: Option<u64>,
        told: &Told,
    ) -> Result<Waited, Refusal> {
        let mut waiting = run.waiting.lock().await;
        if !run.over() {
            let moved = tokio::select! {
                biased;
                moved = waiting.changed() => moved,
                () = beat(every_ms) => return Ok(logged(&run.log)),
            };
            moved.map_err(|_| failed(format!("run {} was let go before it kept", key.1)))?;
        }
        let now = waiting.borrow_and_update().clone();
        match now {
            Heard::Phase(phase) => Ok(Waited::Phase(phase)),
            Heard::Kept(kept) => {
                told.also(key);
                Ok(Waited::KeptFiles(kept))
            }
            Heard::LetGo => {
                self.confining().remove(&key);
                Err(failed(format!(
                    "run {} was let go with its placement",
                    key.1
                )))
            }
        }
    }

    async fn next_asked_of_its_program(
        &self,
        service: &str,
        run: &Commanded,
        mut held: Vec<String>,
        reads_the_log: bool,
    ) -> Result<ApprovedAsk, Refusal> {
        loop {
            match run.hearing.asked(&held).await.map_err(failed)? {
                asks::Heard::OfProgram(asked) => return Ok(asked),
                asks::Heard::OfHalo { ask, asked } => {
                    let answered =
                        self.answered_by_the_halo(service, run, (&ask, asked), reads_the_log);
                    answered.await?;
                    held.push(ask);
                }
            }
        }
    }

    async fn answered_by_the_halo(
        &self,
        service: &str,
        run: &Commanded,
        (ask, asked): (&str, OfHalo),
        reads_the_log: bool,
    ) -> Result<(), Refusal> {
        let answer = match asked {
            _ if run.record.approval.is_some() => {
                Err("an approved command asks its program alone, nothing of the halo".to_owned())
            }
            OfHalo::Left => self.of_the_commands_held(service, run, None).await,
            OfHalo::End(end) => self.of_the_commands_held(service, run, Some(end)).await,
            OfHalo::Logs { .. } if !reads_the_log => Err(
                "the halo's log is told to the commands of a program its computer's owner lets run as the owner".to_owned(),
            ),
            OfHalo::Logs { newest } => blocking(move || asks::logged(newest)).await,
        };
        let told = asks::answered_here(run.hearing.at(run.record.id)?, ask, answer).await;
        if let Err(refusal) = told {
            tracing::warn!(
                target: super::TARGET,
                event = "ask_unanswered",
                why = %refusal.sentence,
                "a command asked the halo that runs it and did not hear the answer"
            );
        }
        Ok(())
    }

    /// A command that is still being started counts as one the halo holds, so its start is waited for.
    async fn of_the_commands_held(
        &self,
        service: &str,
        run: &Commanded,
        end: Option<asks::End>,
    ) -> Result<serde_json::Value, String> {
        let (folder, asker) = (run.record.scope.clone(), run.folder.clone());
        let _each_started_is_held = self.0.starting.lock().await;
        let running = self.commands().running(service);
        blocking(move || asks::earlier(end.as_ref(), folder.as_deref(), &asker, &running)).await
    }

    async fn next(
        &self,
        service: &str,
        awaited: Awaited,
        scope: Option<&Path>,
        told: &Told,
    ) -> Result<Waited, Refusal> {
        let Awaited {
            id,
            every_ms,
            held,
            reads_the_log,
        } = awaited;
        let run = self.kept_command(service, id, scope)?;
        let mut ended = run.ended.clone();
        let waited = ended.wait_for(Option::is_some);
        let heard = tokio::select! {
            biased;
            heard = waited => heard,
            asked = self.next_asked_of_its_program(service, &run, held, reads_the_log) => {
                return asked.map(|ApprovedAsk { ask, body }| Waited::Asked { ask, body });
            }
            () = beat(every_ms) => return Ok(Waited::Beat),
        };
        let said = heard
            .map_err(|_| failed(format!("command {id} was let go before it ended")))?
            .clone();
        let end = said.ok_or_else(|| failed(format!("command {id} ended unread")))?;
        told.also((service.to_owned(), id));
        end.map(Waited::Ended).map_err(failed)
    }

    pub fn handed(&self, told: Told, run: &Told) {
        for key in told.keys() {
            let command = self.commands().mark_a_named_one_told(&key);
            let confined = self.confining().mark_a_named_one_told(&key);
            match command || confined {
                true => run.also(key),
                false => self.let_go_of(&key),
            }
        }
    }

    fn let_go_of(&self, key: &Key) {
        let command = self.commands().remove(key);
        if let Some(run) = command {
            let _ = removed(&run.folder);
        }
        let mut confinement = self.confining();
        if let Some(run) = confinement.remove(key) {
            run.cleared();
        }
    }

    pub fn let_go_told(&self, told: Told) {
        for key in told.keys() {
            self.let_go_of(&key);
        }
    }

    pub fn let_go(&self, kept: &BTreeSet<PlacementId>) -> Vec<oneshot::Receiver<()>> {
        self.confining().retain(kept);
        let left = self.commands().left(kept);
        (left.into_iter())
            .map(|run| cleared(run.folder.clone()))
            .collect()
    }

    pub async fn unplaced_cleared(
        &self,
        root: &Path,
        logs: &Path,
        placed: BTreeSet<PathBuf>,
    ) -> Result<Vec<oneshot::Receiver<()>>, String> {
        let mut last = self.0.placed.lock().await;
        if last.as_ref() == Some(&placed) {
            return Ok(Vec::new());
        }
        let left = (last.as_ref()).map(|earlier| earlier.difference(&placed).cloned().collect());
        let held = self.held_folders();
        let (root, logs, now) = (root.to_owned(), logs.to_owned(), placed.clone());
        let unplaced = blocking(move || unplaced(&root, &logs, &now, left, &held)).await?;
        *last = Some(placed);
        Ok(unplaced.into_iter().map(cleared).collect())
    }

    fn held_folders(&self) -> BTreeSet<PathBuf> {
        let mut held: BTreeSet<PathBuf> = (self.commands().runs.values())
            .map(|run| run.folder.clone())
            .collect();
        let confined = self.confining();
        let runs = confined.runs.values();
        held.extend(runs.filter_map(|run| Some(run.log.parent()?.to_owned())));
        held
    }

    fn held(&self, service: &str, name: &str) -> Option<Started> {
        let confinement = self.confining();
        let (id, run) = confinement.named(service, name)?;
        Some(run.started(id))
    }

    async fn taken_up(
        &self,
        service: &str,
        placement: PlacementId,
        dir: &Path,
        talk: Talk,
        name: &str,
    ) -> Result<Option<Started>, Refusal> {
        if let Some(held) = self.held(service, name) {
            return Ok(Some(held));
        }
        let Ok(Ready { xcode, opened, .. }) = &self.0.ready.runs else {
            return Ok(None);
        };
        let root = dir.join(COMPUTE);
        let cache = self
            .cache_with_kept_runs(service, &root, Cache::open)
            .await?;
        let folder = root.join(RUNS).join(name);
        let mut confinement = self.confining();
        if let Some((id, run)) = confinement.named(service, name) {
            return Ok(Some(run.started(id)));
        }
        if !unmarked(&folder, UNCLAIMED, name)? {
            return Ok(None);
        }
        let found = confined_run::found(&folder)
            .map_err(|why| failed(format!("run {name} kept here does not read: {why}")))?;
        let id = self.numbered(dir)?;
        let first = match &found {
            Found::Running { .. } => Heard::Phase(Phase::Running),
            Found::Ended(kept) => Heard::Kept(kept.clone()),
        };
        let log = folder.join("log");
        let (run, driving) = Confining::began(placement, name.to_owned(), log, first);
        if let Found::Running { steps, leases } = found {
            let Driving { said, stopped } = driving;
            let asked = Asked {
                talk,
                root,
                cache: Some(cache),
                steps,
                opened: opened.clone(),
                xcode: xcode.clone(),
                runs: self.runs(),
            };
            let taken_up = confined_run::taken_up(asked, leases, said, stopped);
            tokio::spawn(aside(taken_up));
        }
        let started = run.started(id);
        confinement.insert((service.to_owned(), id), run);
        Ok(Some(started))
    }

    async fn stopped(&self, service: &str, id: u64, told: &Told) -> Option<Stopped> {
        let key = (service.to_owned(), id);
        let confining = self.confining().get(&key).cloned();
        if let Some(run) = confining {
            return Some(confined_stop(&run));
        }
        self.stop(service, id, None, told).await
    }

    async fn stop(
        &self,
        service: &str,
        id: u64,
        scope: Option<&Path>,
        told: &Told,
    ) -> Option<Stopped> {
        let run = self.kept_command(service, id, scope).ok()?;
        let running = run.ended.borrow().is_none();
        if running {
            let _ = keep::stop(&run.folder);
        }
        let mut ended = run.ended.clone();
        let said = ended.wait_for(Option::is_some).await.ok()?.clone()?;
        told.also((service.to_owned(), id));
        let (exit_code, signal) = match said {
            Ok(ended) => (ended.exit_code, ended.signal),
            Err(_) => (None, None),
        };
        Some(Stopped {
            stopped: running,
            exit_code,
            signal,
        })
    }
}

fn reads_the_log(place: &PlaceNow) -> bool {
    place.now(|place| place.given.has(Capability::Shell))
}

/// Whether what a command was shown as it started may stay open to it, since what stops the commands that go on as
/// their computer's owner changes that finds only those that run.
async fn still_let(place: &PlaceNow, shown: Option<&Shown>) -> Result<bool, Refusal> {
    let Some(shown) = shown.cloned() else {
        return Ok(true);
    };
    let place = place.clone();
    let lets = blocking(move || Ok(place.now(|place| place.lets(&shown)))).await;
    lets.map_err(failed)
}

fn own_folders(dir: &Path, home: &Path) -> Result<[PathBuf; 2], Refusal> {
    let canonical = |at: &Path| {
        std::fs::canonicalize(at).map_err(|error| failed(format!("{}: {error}", at.display())))
    };
    Ok([canonical(dir)?, canonical(home)?])
}

fn folders(at: &Path) -> Result<Vec<PathBuf>, String> {
    match std::fs::read_dir(at) {
        Ok(entries) => (entries.map(|entry| entry.map(|entry| entry.path())))
            .collect::<std::io::Result<_>>()
            .map_err(|error| error.to_string()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.to_string()),
    }
}

fn kept_folders<T>(at: &Path, read: impl Fn(&Path) -> Option<T>) -> Result<Vec<T>, String> {
    let mut kept = Vec::new();
    for folder in folders(at)? {
        match kept_folder(&folder, &read) {
            Some(found) => kept.push(found),
            None => {
                let _ = keep::stop(&folder);
                removed(&folder)?;
            }
        }
    }
    Ok(kept)
}

fn kept_folder<T>(folder: &Path, read: &impl Fn(&Path) -> Option<T>) -> Option<T> {
    let unclaimed = folder.join(UNCLAIMED);
    if unclaimed.exists() {
        return None;
    }
    let found = read(folder)?;
    std::fs::write(&unclaimed, []).ok()?;
    Some(found)
}

fn commands_kept(kept: &Path) -> Result<Vec<(PathBuf, Record)>, String> {
    let mut found = Vec::new();
    for folder in folders(kept)? {
        match command_kept(&folder) {
            Some(record) => found.push((folder, record)),
            None if keep::running(&folder) => drop(cleared(folder)),
            None => removed(&folder)?,
        }
    }
    Ok(found)
}

/// Each command and run kept in a placement's folder that goes on, and by what. One whose record does not read is
/// stopped as its program's commands are found.
fn going_on(dir: &Path) -> Result<Vec<(PathBuf, By)>, String> {
    let commands = folders(&dir.join(KEPT))?.into_iter().filter_map(|folder| {
        let by = match recorded(&folder).ok()?.approval {
            Some(approval) => By::Approval(approval),
            None => By::Shown(Shown::of(&folder).unwrap_or_else(Shown::unconfined)),
        };
        Some((folder, by))
    });
    let runs = folders(&dir.join(COMPUTE).join(RUNS))?
        .into_iter()
        .map(|folder| {
            let shown = Shown::of(&folder).unwrap_or_else(|| Shown::of_a_run(Vec::new()));
            (folder, By::Shown(shown))
        });
    Ok(commands
        .chain(runs)
        .filter(|(folder, _)| keep::running(folder))
        .collect())
}

/// Something a halo from before started in a placement under `root` that goes on and was told no address of its own.
/// A command its computer's owner approved never has a way to its node.
pub(crate) fn started_with_no_address(root: &Path) -> Result<Option<PathBuf>, String> {
    for slot in slot_folders(root)?.iter().filter(|slot| slot.is_dir()) {
        let commands = folders(&slot.join(KEPT))?.into_iter().filter(|folder| {
            let approval = recorded(folder).ok().and_then(|record| record.approval);
            approval.is_none()
        });
        let runs = folders(&slot.join(COMPUTE).join(RUNS))?;
        let mut kept = commands.chain(runs);
        let told_none = |folder: &PathBuf| !folder.join(BEGAN).exists() && keep::running(folder);
        if let Some(folder) = kept.find(told_none) {
            return Ok(Some(folder));
        }
    }
    Ok(None)
}

fn all_done(undone: Vec<String>) -> Result<(), String> {
    match undone.is_empty() {
        true => Ok(()),
        false => Err(undone.join("; ")),
    }
}

fn command_kept(folder: &Path) -> Option<Record> {
    let record = recorded(folder).ok()?;
    if record.whole {
        return None;
    }
    let seen = folder.join(SEEN);
    let running = keep::running(folder);
    if seen.exists() {
        return running.then_some(record);
    }
    std::fs::write(&seen, []).ok()?;
    Some(record)
}

fn cleared(folder: PathBuf) -> oneshot::Receiver<()> {
    let _ = keep::stop(&folder);
    keep::apart(move || {
        let _ = keep::ended(&folder);
        let _ = removed(&folder);
    })
}

fn unplaced(
    root: &Path,
    logs: &Path,
    placed: &BTreeSet<PathBuf>,
    left: Option<Vec<PathBuf>>,
    held: &BTreeSet<PathBuf>,
) -> Result<Vec<PathBuf>, String> {
    let left = match left {
        Some(left) => left,
        None => {
            logs_without_a_folder_removed(root, logs)?;
            slot_folders(root)?
        }
    };
    let mut unplaced = Vec::new();
    for folder in (left.iter()).filter(|folder| folder.is_dir() && !placed.contains(*folder)) {
        unplaced.extend(folders(&folder.join(KEPT))?);
        unplaced.extend(folders(&folder.join(COMPUTE).join(RUNS))?);
    }
    unplaced.retain(|kept| !held.contains(kept));
    Ok(unplaced)
}

/// Each folder under `root` a slot may have kept something in: its program's name, or the name in the
/// folder of its owner, where a halo numbered what ran.
fn slot_folders(root: &Path) -> Result<Vec<PathBuf>, String> {
    let ran = |folder: &Path| folder.join(NUMBERED).is_file();
    let mut found = folders(root)?;
    let mut owned = Vec::new();
    for owner in (found.iter()).filter(|folder| folder.is_dir() && !ran(folder)) {
        let programs = folders(owner)?.into_iter();
        owned.extend(programs.filter(|folder| !folder.is_symlink() && ran(folder)));
    }
    found.extend(owned);
    Ok(found)
}

fn logs_without_a_folder_removed(root: &Path, logs: &Path) -> Result<(), String> {
    for named in folders(logs)? {
        let folder = named.file_name().map(|name| root.join(name));
        if !folder.is_some_and(|folder| folder.is_dir()) {
            removed(&named)?;
        }
    }
    Ok(())
}

fn numbered_in(dir: &Path) -> Result<u64, String> {
    let at = dir.join(NUMBERED);
    let last = match std::fs::read_to_string(&at) {
        Ok(text) => (text.trim().parse::<u64>()).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => kept_ids(dir)?,
        Err(error) => return Err(error.to_string()),
    };
    let id = last + 1;
    let writing = dir.join(NUMBERED_WRITING);
    std::fs::write(&writing, id.to_string()).map_err(|error| error.to_string())?;
    std::fs::rename(&writing, &at).map_err(|error| error.to_string())?;
    Ok(id)
}

fn kept_ids(dir: &Path) -> Result<u64, String> {
    let kept = folders(&dir.join(KEPT))?;
    let ids = (kept.iter()).filter_map(|folder| folder.file_name()?.to_str()?.parse::<u64>().ok());
    Ok(ids.max().unwrap_or(0))
}

fn runs_kept_and_opened(
    root: &Path,
    open: fn(&Path, &[Lease]) -> Result<Cache, String>,
) -> Result<Cache, String> {
    let read = |folder: &Path| match confined_run::found(folder).ok()? {
        Found::Running { leases, .. } => Some(leases),
        Found::Ended(_) => Some(Vec::new()),
    };
    let held: Vec<Lease> = kept_folders(&root.join(RUNS), read)
        .map_err(|why| format!("the runs kept here were not read: {why}"))?
        .into_iter()
        .flatten()
        .collect();
    let at = root.join(CACHE);
    let unopened = |why: String| format!("the runs' cache did not open: {why}");
    std::fs::create_dir_all(&at).map_err(|error| unopened(error.to_string()))?;
    open(&at, &held).map_err(unopened)
}

fn confined_stop(run: &Confining) -> Stopped {
    Stopped {
        stopped: !run.over() && run.end(Ending::Stopped),
        exit_code: None,
        signal: None,
    }
}

#[cfg(test)]
mod tests;
