//! The commands a placed program runs through `process`: a whole run in its own process group that
//! dies with the halo, or a started command or confined run kept by a keeper of its own, found again
//! by its name after a code change or a halo's restart, stopped once asked or its slot leaves, and let
//! go, its end told, once the run it was told to ended well.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::role::halo::{
    Ended, Env, Isolation, Phase, PlacementId, ProcessAsk, Scope, Started, Steps, Stopped, Waited,
};
use abi::{Refusal, reason};
use node_home::CpuList;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};

use super::aside::aside;
use super::asks::{self, Asking, Carrying, Hearing, OfHalo};
use super::compute::Talk;
use super::compute::backend::{blocking, log_end};
use super::compute::cache::{Cache, Lease, removed};
use super::compute::cgroup::{self, Runs};
use super::compute::decide::{Ending, last_line};
use super::compute::keep::{self, Keeping, Kept, Within};
use super::compute::ready::Readiness;
use super::compute::run::{self as confined_run, Asked, Found, Heard};
use super::env::{self, Made};

const UNCLAIMED: &str = "unclaimed";
const SEEN: &str = "seen";
const KEPT: &str = "kept";
const RECORD: &str = "command";
const COMPUTE: &str = "compute";
pub(super) const TAKES: [u8; 23] = [
    0, 1, 2, 3, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28,
];
const NUMBERED: &str = "numbered";
const NUMBERED_WRITING: &str = "numbered.new";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: u64,
    name: Option<String>,
    scope: Option<PathBuf>,
    log: Option<PathBuf>,
    asks: Option<PathBuf>,
}

struct Commanded {
    folder: PathBuf,
    record: Record,
    placement: PlacementId,
    pid: u32,
    ended: watch::Receiver<Option<Result<Ended, String>>>,
    hearing: Hearing,
    told: AtomicBool,
}

impl Commanded {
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

/// The slot a program asks from: its program, its placement and its folders on this computer.
#[derive(Clone, Copy)]
pub struct Slot<'a> {
    pub service: &'a str,
    pub placement: PlacementId,
    pub dir: &'a Path,
    pub logs: &'a Path,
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
    ready: Readiness,
    run_cpus: Option<CpuList>,
}

#[derive(Clone)]
pub struct Processes(Arc<Table>);

struct Starting<'a> {
    placement: PlacementId,
    name: Option<String>,
    made: &'a Made,
    argv: &'a [String],
    background: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum AskedAs {
    In(InEnv),
    Steps(Steps),
    Next { id: u64, every_ms: Option<u64> },
    Stop { id: u64 },
    Held { name: String },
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
}

fn awaited(id: u64, every_ms: Option<u64>) -> Awaited {
    Awaited {
        id,
        every_ms,
        held: Vec::new(),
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
        ProcessAsk::Steps(steps) => AskedAs::Steps(steps),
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
        } => in_env(env, Verb::Next(Awaited { id, every_ms, held })),
        ProcessAsk::StopIn { env, id } => in_env(env, Verb::Stop { id }),
    }
}

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

async fn ran(
    mut command: std::process::Command,
    argv: &[String],
    cpus: Option<CpuList>,
) -> Result<Ended, Refusal> {
    super::compute::group::dies_with_parent(&mut command);
    let unrun = |why: String| failed(format!("{} could not run: {why}", argv[0]));
    let Output {
        status,
        stdout,
        stderr,
    } = keep::apart(move || cgroup::onto(cpus.as_ref()).and_then(|()| command.output()))
        .await
        .map_err(|lost| unrun(lost.to_string()))?
        .map_err(|error| unrun(error.to_string()))?;
    Ok(Ended {
        exit_code: status.code(),
        signal: status.signal(),
        stdout,
        stderr,
    })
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
    let env::Keeper {
        mut keeper,
        within,
        argv,
    } = starting.made.keeper(image, folder, asking, starting.argv)?;
    keep::entering(&mut keeper, runs);
    let keeping = match &record.log {
        Some(log) => Keeping::Logged(log.clone()),
        None => Keeping::Answered,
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
    Arc::new(Commanded {
        folder,
        record,
        placement,
        pid,
        ended,
        hearing,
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
            ready,
            run_cpus,
        }))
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

    fn runs(&self) -> Runs {
        let keepers = match &self.0.ready {
            Readiness::Ready { runs, .. } => runs.clone(),
            Readiness::Refused(_) | Readiness::Unconfining(_) => None,
        };
        Runs {
            keepers,
            cpus: self.0.run_cpus.clone(),
        }
    }

    fn numbered(&self, dir: &Path) -> Result<u64, Refusal> {
        let _numbering = (self.0.numbering.lock()).unwrap_or_else(PoisonError::into_inner);
        numbered_in(dir).map_err(|why| failed(format!("no id was given here: {why}")))
    }

    pub async fn asked(
        &self,
        slot: Slot<'_>,
        talk: Talk,
        ask: ProcessAsk,
        told: &Told,
    ) -> Result<Vec<u8>, Refusal> {
        let Slot {
            service,
            placement,
            dir,
            ..
        } = slot;
        self.commands_found(service, placement, dir).await?;
        match asked_as(ask) {
            AskedAs::In(asked) => self.asked_in(slot, &talk, asked, told).await,
            AskedAs::Steps(steps) => {
                let started = self.confined(service, placement, dir, talk, steps).await?;
                Ok(abi::encode(&started))
            }
            AskedAs::Next { id, every_ms } => {
                let waited = self.waited(service, id, every_ms, told).await?;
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
        }
    }

    async fn asked_in(
        &self,
        slot: Slot<'_>,
        talk: &Talk,
        asked: InEnv,
        told: &Told,
    ) -> Result<Vec<u8>, Refusal> {
        let Slot {
            service,
            placement,
            dir,
            logs,
        } = slot;
        let InEnv { env, verb } = asked;
        let located = env::located_apart(dir, logs, &env).await?;
        match verb {
            Verb::Run { argv } => {
                let made = env::made(located, env.isolation, &self.0.ready, talk).await?;
                let ended = self.run_in(service, dir, placement, &made, &argv).await?;
                Ok(abi::encode(&ended))
            }
            Verb::Kept {
                name,
                argv,
                background,
                carrying,
            } => {
                let made = env::made(located, env.isolation, &self.0.ready, talk).await?;
                let starting = Starting {
                    placement,
                    name,
                    made: &made,
                    argv: &argv,
                    background,
                };
                let started = self.kept_launched(service, dir, starting, carrying);
                Ok(abi::encode(&started.await?))
            }
            Verb::Answer { id, ask, answer } => {
                let run = self.kept_command(service, id, located.kept_as())?;
                asks::answered(run.hearing.at(id)?, &ask, &answer).await?;
                Ok(abi::encode(&()))
            }
            Verb::PutAsked { id, ask, kind } => {
                let run = self.kept_command(service, id, located.kept_as())?;
                let put = asks::put(talk, run.hearing.at(id)?, &ask, kind, dir).await?;
                Ok(abi::encode(&put))
            }
            Verb::Next(awaited) => {
                let waited = self.next(service, awaited, located.kept_as(), told);
                Ok(abi::encode(&waited.await?))
            }
            Verb::Stop { id } => {
                let stopped = self.stop(service, id, located.kept_as(), told).await;
                Ok(abi::encode(&stopped))
            }
        }
    }

    async fn run_in(
        &self,
        service: &str,
        dir: &Path,
        placement: PlacementId,
        made: &Made,
        argv: &[String],
    ) -> Result<Ended, Refusal> {
        if let Some(command) = made.command(argv)? {
            return ran(command, argv, self.0.run_cpus.clone()).await;
        }
        let starting = Starting {
            placement,
            name: None,
            made,
            argv,
            background: false,
        };
        let started = self.kept_launched(service, dir, starting, Carrying::Nothing);
        let id = started.await?.id;
        let told = Told::default();
        let ended = self.next(service, awaited(id, None), made.kept_as(), &told);
        let ended = ended.await;
        self.let_go_told(told);
        match ended? {
            Waited::Ended(ended) => Ok(ended),
            _ => Err(failed(format!("command {id} answered no end"))),
        }
    }

    async fn kept_launched(
        &self,
        service: &str,
        dir: &Path,
        starting: Starting<'_>,
        carrying: Carrying,
    ) -> Result<Started, Refusal> {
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
        let cache = Arc::new(blocking(open).await.map_err(failed)?);
        caches.insert(service.to_owned(), cache.clone());
        Ok(cache)
    }

    async fn confined(
        &self,
        service: &str,
        placement: PlacementId,
        dir: &Path,
        talk: Talk,
        steps: Steps,
    ) -> Result<Started, Refusal> {
        let (xcode, opened) = match &self.0.ready {
            Readiness::Ready { xcode, opened, .. } => (xcode.clone(), opened.clone()),
            Readiness::Refused(why) | Readiness::Unconfining(why) => {
                return Err(failed(format!(
                    "this computer runs no confined work: {why}"
                )));
            }
        };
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
        let log = root.join("runs").join(&name).join("log");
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
        tokio::spawn(aside(confined_run::driven(asked, said, stopped)));
        confinement.insert((service.to_owned(), id), run);
        Ok(started)
    }

    async fn waited(
        &self,
        service: &str,
        id: u64,
        every_ms: Option<u64>,
        told: &Told,
    ) -> Result<Waited, Refusal> {
        let key = (service.to_owned(), id);
        let confining = self.confining().get(&key).cloned();
        match confining {
            Some(run) => self.confined_next(key, &run, every_ms, told).await,
            None => self.next(service, awaited(id, every_ms), None, told).await,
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
    ) -> Result<Waited, Refusal> {
        loop {
            match run.hearing.asked(&held).await.map_err(failed)? {
                asks::Heard::OfProgram(asked) => return Ok(asked),
                asks::Heard::OfHalo { ask, asked } => {
                    self.answered_by_the_halo(service, run, &ask, asked).await?;
                    held.push(ask);
                }
            }
        }
    }

    async fn answered_by_the_halo(
        &self,
        service: &str,
        run: &Commanded,
        ask: &str,
        asked: OfHalo,
    ) -> Result<(), Refusal> {
        let answer = match asked {
            OfHalo::Left => self.of_the_commands_held(service, run, None).await,
            OfHalo::End(end) => self.of_the_commands_held(service, run, Some(end)).await,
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
        let Awaited { id, every_ms, held } = awaited;
        let run = self.kept_command(service, id, scope)?;
        let mut ended = run.ended.clone();
        let waited = ended.wait_for(Option::is_some);
        let heard = tokio::select! {
            biased;
            heard = waited => heard,
            asked = self.next_asked_of_its_program(service, &run, held) => return asked,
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
        let Readiness::Ready { xcode, opened, .. } = &self.0.ready else {
            return Ok(None);
        };
        let root = dir.join(COMPUTE);
        let cache = self
            .cache_with_kept_runs(service, &root, Cache::open)
            .await?;
        let folder = root.join("runs").join(name);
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
            None => {
                let _ = keep::stop(&folder);
                removed(&folder)?;
            }
        }
    }
    Ok(found)
}

fn command_kept(folder: &Path) -> Option<Record> {
    let record = recorded(folder).ok()?;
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
            folders(root)?
        }
    };
    let mut unplaced = Vec::new();
    for folder in (left.iter()).filter(|folder| folder.is_dir() && !placed.contains(*folder)) {
        unplaced.extend(folders(&folder.join(KEPT))?);
        unplaced.extend(folders(&folder.join(COMPUTE).join("runs"))?);
    }
    unplaced.retain(|kept| !held.contains(kept));
    Ok(unplaced)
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
    let held: Vec<Lease> = kept_folders(&root.join("runs"), read)
        .map_err(|why| format!("the runs kept here were not read: {why}"))?
        .into_iter()
        .flatten()
        .collect();
    let at = root.join("cache");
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
