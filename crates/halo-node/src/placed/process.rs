//! The commands a placed program runs through `process`: a whole run in its own process group that
//! dies with the halo, or a started command or confined run kept by a keeper of its own, found again
//! by its name after a code change or a halo's restart, and stopped once asked or its slot leaves.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::role::halo::{
    Confined, Ended, KeptFiles, Phase, PlacementId, ProcessAsk, Scope, Started, Stopped, Waited,
};
use abi::{Refusal, reason};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

use super::asks::{self, Asking, Carrying, Hearing};
use super::compute::Talk;
use super::compute::backend::{blocking, log_end};
use super::compute::cache::{Cache, Lease, removed};
use super::compute::decide::{Ending, last_line};
use super::compute::group::RunsAs;
use super::compute::keep::{self, Keeping, Kept, Within};
use super::compute::ready::Readiness;
use super::compute::run::{self as confined_run, Asked, Heard};
use super::scope::{Scoped, within};

const UNCLAIMED: &str = "unclaimed";
const SEEN: &str = "seen";
const KEPT: &str = "kept";
const RECORD: &str = "command";
const COMPUTE: &str = "compute";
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
    heard: tokio::sync::Mutex<watch::Receiver<Heard>>,
    stop: Mutex<Option<oneshot::Sender<Ending>>>,
    log: PathBuf,
}

impl Confining {
    fn started(&self, id: u64) -> Started {
        Started {
            id,
            pid: 0,
            log: Some(self.log.display().to_string()),
        }
    }

    fn ended(&self, ending: Ending) -> bool {
        let stop = self
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        stop.is_some_and(|stop| stop.send(ending).is_ok())
    }
}

trait Named {
    fn name(&self) -> Option<&str>;
}

impl Named for Commanded {
    fn name(&self) -> Option<&str> {
        self.record.name.as_deref()
    }
}

impl Named for Confining {
    fn name(&self) -> Option<&str> {
        Some(&self.name)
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

fn kept_without_modes(kept: KeptFiles) -> Waited {
    Waited::Kept(kept.into())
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

    fn free(&self, service: &str, name: &str) -> Result<(), Refusal> {
        match self.named(service, name) {
            Some(_) => Err(failed(format!("{name} is held here already"))),
            None => Ok(()),
        }
    }

    fn insert(&mut self, key: Key, run: Arc<T>) {
        if let Some(name) = run.name() {
            self.named.insert((key.0.clone(), name.to_owned()), key.1);
        }
        self.runs.insert(key, run);
    }

    fn remove(&mut self, key: &Key) {
        let Some(run) = self.runs.remove(key) else {
            return;
        };
        if let Some(name) = run.name() {
            self.named.remove(&(key.0.clone(), name.to_owned()));
        }
    }
}

impl Held<Confining> {
    fn retain(&mut self, kept: &BTreeSet<PlacementId>) {
        let gone: Vec<Key> = (self.runs.iter())
            .filter(|(_, run)| !kept.contains(&run.placement))
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            if let Some(run) = self.runs.get(&key) {
                run.ended(Ending::Dropped);
            }
            self.remove(&key);
        }
    }
}

impl Held<Commanded> {
    fn left(&mut self, kept: &BTreeSet<PlacementId>) -> Vec<Arc<Commanded>> {
        let gone: Vec<Key> = (self.runs.iter())
            .filter(|(_, run)| !kept.contains(&run.placement))
            .map(|(key, _)| key.clone())
            .collect();
        let left = (gone.iter())
            .filter_map(|key| self.runs.get(key).cloned())
            .collect();
        for key in &gone {
            self.remove(key);
        }
        left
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
    owner: u64,
}

#[derive(Clone)]
pub struct Processes(Arc<Table>);

struct Starting<'a> {
    placement: PlacementId,
    name: Option<String>,
    scoped: Option<&'a Scoped>,
    logs: &'a Path,
    argv: &'a [String],
    background: bool,
}

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

fn command(dir: &Path, argv: &[String]) -> Result<Command, Refusal> {
    let Some((program, args)) = argv.split_first() else {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "a command names its program first",
        ));
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .process_group(0);
    Ok(command)
}

async fn drained(from: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut from) = from {
        let _ = from.read_to_end(&mut bytes).await;
    }
    bytes
}

async fn reaped(mut child: Child) -> Ended {
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (status, stdout, stderr) = futures::join!(child.wait(), drained(stdout), drained(stderr));
    let (exit_code, signal) = match status {
        Ok(status) => (status.code(), status.signal()),
        Err(_) => (None, None),
    };
    Ended {
        exit_code,
        signal,
        stdout,
        stderr,
    }
}

async fn ran(mut command: Command, argv: &[String]) -> Result<Ended, Refusal> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    super::compute::group::dies_with_parent(command.as_std_mut());
    let child = command
        .spawn()
        .map_err(|error| failed(format!("{} could not run: {error}", argv[0])))?;
    Ok(reaped(child).await)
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

fn unconfined_keeper(image: &Path, dir: &Path) -> std::process::Command {
    let mut keeper = std::process::Command::new(image);
    keeper.current_dir(dir);
    keeper
}

fn keeper_of(
    folder: &Path,
    record: &Record,
    image: &Path,
    dir: &Path,
    starting: &Starting<'_>,
    runs: Option<&Path>,
    asking: Option<&Asking>,
) -> Result<Launching, Refusal> {
    recorded_as(folder, record)
        .map_err(|why| failed(format!("the command was not kept in its folder: {why}")))?;
    let (mut keeper, within) = match starting.scoped {
        Some(scoped) => {
            let (keeper, within) = scoped.keeper(image)?;
            (keeper, Some(within))
        }
        None => (unconfined_keeper(image, dir), None),
    };
    let within = match asking {
        Some(asking) => {
            asking.told(&mut keeper);
            within.map(|within| asking.opened(within))
        }
        None => within,
    };
    if let Some(procs) = runs {
        keep::entering(&mut keeper, procs);
    }
    let keeping = match &record.log {
        Some(log) => Keeping::Logged(log.clone()),
        None => Keeping::Answered,
    };
    let argv: Vec<OsString> = starting.argv.iter().map(OsString::from).collect();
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

fn claimed(folder: &Path, name: &str) -> Result<bool, Refusal> {
    match std::fs::remove_file(folder.join(UNCLAIMED)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(failed(format!("{name} kept here was not claimed: {error}"))),
    }
}

impl Processes {
    pub fn new(ready: Readiness, owner: u64) -> Processes {
        Processes(Arc::new(Table {
            commands: Mutex::default(),
            confined: Mutex::default(),
            caches: tokio::sync::Mutex::default(),
            found: tokio::sync::Mutex::default(),
            starting: tokio::sync::Mutex::default(),
            placed: tokio::sync::Mutex::default(),
            numbering: Mutex::default(),
            ready,
            owner,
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

    async fn scoped_command(
        &self,
        service: &str,
        dir: &Path,
        logs: &Path,
        scope: Option<Scope>,
        id: u64,
    ) -> Result<Arc<Commanded>, Refusal> {
        let folder = match scope {
            Some(scope) => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                Some(scoped.folder().to_owned())
            }
            None => None,
        };
        self.kept_command(service, id, folder.as_deref())
    }

    fn confining(&self) -> MutexGuard<'_, Held<Confining>> {
        self.0
            .confined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn runs_leaf(&self) -> Option<&Path> {
        match &self.0.ready {
            Readiness::Ready { runs, .. } => runs.as_deref(),
            Readiness::Refused(_) => None,
        }
    }

    fn runs_as(&self, requester: u64, users: &Result<(), String>) -> Result<RunsAs, Refusal> {
        let system = super::compute::System::THIS;
        super::compute::group::runs_as(system, requester, self.0.owner, users).map_err(failed)
    }

    fn numbered(&self, dir: &Path) -> Result<u64, Refusal> {
        let _numbering = (self.0.numbering.lock()).unwrap_or_else(PoisonError::into_inner);
        numbered_in(dir).map_err(|why| failed(format!("no id was given here: {why}")))
    }

    pub async fn asked(
        &self,
        service: &str,
        dir: &Path,
        logs: &Path,
        talk: Talk,
        ask: ProcessAsk,
        placement: PlacementId,
    ) -> Result<Vec<u8>, Refusal> {
        self.commands_found(service, placement, dir).await?;
        match ask {
            ProcessAsk::Run { argv } => {
                let ended = ran(command(dir, &argv)?, &argv).await?;
                Ok(abi::encode(&ended))
            }
            ProcessAsk::RunWithin { scope, argv } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let ended = ran(scoped.command(&argv)?, &argv).await?;
                Ok(abi::encode(&ended))
            }
            ProcessAsk::Start { argv, background } => {
                let starting = Starting {
                    placement,
                    name: None,
                    scoped: None,
                    logs,
                    argv: &argv,
                    background,
                };
                Ok(abi::encode(&self.kept_start(service, dir, starting).await?))
            }
            ProcessAsk::StartWithin {
                scope,
                argv,
                background,
            } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let starting = Starting {
                    placement,
                    name: None,
                    scoped: Some(&scoped),
                    logs: scoped.logs(),
                    argv: &argv,
                    background,
                };
                Ok(abi::encode(&self.kept_start(service, dir, starting).await?))
            }
            ProcessAsk::StartKept {
                name,
                scope: Some(scope),
                argv,
                background,
            } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let starting = Starting {
                    placement,
                    name: Some(name),
                    scoped: Some(&scoped),
                    logs: scoped.logs(),
                    argv: &argv,
                    background,
                };
                Ok(abi::encode(&self.kept_start(service, dir, starting).await?))
            }
            ProcessAsk::StartKept {
                name,
                scope: None,
                argv,
                background,
            } => {
                let starting = Starting {
                    placement,
                    name: Some(name),
                    scoped: None,
                    logs,
                    argv: &argv,
                    background,
                };
                Ok(abi::encode(&self.kept_start(service, dir, starting).await?))
            }
            ProcessAsk::StartAsking {
                name,
                scope: Some(scope),
                argv,
            } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let starting = Starting {
                    placement,
                    name: Some(name),
                    scoped: Some(&scoped),
                    logs: scoped.logs(),
                    argv: &argv,
                    background: false,
                };
                let started = self.kept_launched(service, dir, starting, Carrying::Asks);
                Ok(abi::encode(&started.await?))
            }
            ProcessAsk::StartAsking {
                name,
                scope: None,
                argv,
            } => {
                let starting = Starting {
                    placement,
                    name: Some(name),
                    scoped: None,
                    logs,
                    argv: &argv,
                    background: false,
                };
                let started = self.kept_launched(service, dir, starting, Carrying::Asks);
                Ok(abi::encode(&started.await?))
            }
            ProcessAsk::Confined(confined) => {
                let started = self
                    .confined(service, placement, dir, talk, confined)
                    .await?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Next { id, every_ms } => {
                let waited = self
                    .waited(service, id, every_ms, kept_without_modes)
                    .await?;
                Ok(abi::encode(&waited))
            }
            ProcessAsk::NextFiles { id, every_ms } => {
                let waited = self
                    .waited(service, id, every_ms, Waited::KeptFiles)
                    .await?;
                Ok(abi::encode(&waited))
            }
            ProcessAsk::Stop { id } => Ok(abi::encode(&self.stopped(service, id).await)),
            ProcessAsk::NextWithin {
                scope,
                id,
                every_ms,
            } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let folder = Some(scoped.folder());
                Ok(abi::encode(
                    &self.next(service, id, every_ms, folder).await?,
                ))
            }
            ProcessAsk::StopWithin { scope, id } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let folder = Some(scoped.folder());
                Ok(abi::encode(&self.stop(service, id, folder).await))
            }
            ProcessAsk::Answer {
                scope,
                id,
                ask,
                answer,
            } => {
                let run = self.scoped_command(service, dir, logs, scope, id).await?;
                asks::answered(run.hearing.at(id)?, &ask, &answer).await?;
                Ok(abi::encode(&()))
            }
            ProcessAsk::PutAsked {
                scope,
                id,
                ask,
                kind,
            } => {
                let run = self.scoped_command(service, dir, logs, scope, id).await?;
                let put = asks::put(&talk, run.hearing.at(id)?, &ask, kind, dir).await?;
                Ok(abi::encode(&put))
            }
            ProcessAsk::Held { name } => {
                let held = self
                    .held_named(service, placement, dir, talk, &name)
                    .await?;
                Ok(abi::encode(&held))
            }
        }
    }

    async fn kept_start(
        &self,
        service: &str,
        dir: &Path,
        starting: Starting<'_>,
    ) -> Result<Started, Refusal> {
        self.kept_launched(service, dir, starting, Carrying::Nothing)
            .await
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
            self.commands().free(service, name)?;
        }
        let id = self.numbered(dir)?;
        let folder = dir.join(KEPT).join(id.to_string());
        let log = match starting.background {
            true => Some(
                log_for(starting.logs, id)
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
            scope: starting.scoped.map(|scoped| scoped.folder().to_owned()),
            log,
            asks: asking.as_ref().map(|asking| asking.at().to_owned()),
        };
        let runs = self.runs_leaf();
        let launched = match keeper_of(
            &folder,
            &record,
            &image,
            dir,
            &starting,
            runs,
            asking.as_ref(),
        ) {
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
        let commanded = self
            .commands()
            .named(service, name)
            .map(|(_, run)| run.started());
        if commanded.is_some() {
            return Ok(commanded);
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
        confined: Confined,
    ) -> Result<Started, Refusal> {
        let (xcode, runs, users) = match &self.0.ready {
            Readiness::Ready { xcode, runs, users } => (xcode.clone(), runs.clone(), users),
            Readiness::Refused(why) => {
                return Err(failed(format!(
                    "this computer runs no confined work: {why}"
                )));
            }
        };
        let runs_as = self.runs_as(confined.requester, users)?;
        let root = dir.join(COMPUTE);
        super::compute::group::private_root(&root)
            .map_err(|error| failed(format!("the runs' folder is not private: {error}")))?;
        let cache = self
            .cache_with_kept_runs(service, &root, Cache::open)
            .await?;
        let name = confined.name.clone();
        let mut confinement = self.confining();
        confinement.free(service, &name)?;
        let id = self.numbered(dir)?;
        let log = root.join("runs").join(&confined.name).join("log");
        let (said, mut heard) = watch::channel(Heard::Phase(Phase::Placing));
        heard.mark_changed();
        let (stop, stopped) = oneshot::channel();
        let asked = Asked {
            talk,
            root,
            cache: Some(cache),
            confined,
            xcode,
            runs,
            runs_as,
        };
        tokio::spawn(confined_run::driven(asked, said, stopped));
        let run = Confining {
            placement,
            name,
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: log.clone(),
        };
        confinement.insert((service.to_owned(), id), Arc::new(run));
        Ok(Started {
            id,
            pid: 0,
            log: Some(log.display().to_string()),
        })
    }

    async fn waited(
        &self,
        service: &str,
        id: u64,
        every_ms: Option<u64>,
        answered: fn(KeptFiles) -> Waited,
    ) -> Result<Waited, Refusal> {
        let key = (service.to_owned(), id);
        let confining = self.confining().get(&key).cloned();
        match confining {
            Some(run) => self.confined_next(&key, &run, every_ms, answered).await,
            None => self.next(service, id, every_ms, None).await,
        }
    }

    async fn confined_next(
        &self,
        key: &Key,
        run: &Confining,
        every_ms: Option<u64>,
        answered: fn(KeptFiles) -> Waited,
    ) -> Result<Waited, Refusal> {
        let mut heard = run.heard.lock().await;
        let changed = heard.changed();
        let moved = match every_ms {
            Some(every) => {
                match tokio::time::timeout(Duration::from_millis(every), changed).await {
                    Ok(moved) => moved,
                    Err(_) => return Ok(logged(&run.log)),
                }
            }
            None => changed.await,
        };
        moved.map_err(|_| failed(format!("run {} was let go before it kept", key.1)))?;
        let now = heard.borrow_and_update().clone();
        match now {
            Heard::Phase(phase) => Ok(Waited::Phase(phase)),
            Heard::Kept(kept) => {
                self.confining().remove(key);
                Ok(answered(kept))
            }
            Heard::LetGo => {
                self.confining().remove(key);
                Err(failed(format!(
                    "run {} was let go with its placement",
                    key.1
                )))
            }
        }
    }

    async fn next(
        &self,
        service: &str,
        id: u64,
        every_ms: Option<u64>,
        scope: Option<&Path>,
    ) -> Result<Waited, Refusal> {
        let run = self.kept_command(service, id, scope)?;
        let mut ended = run.ended.clone();
        let waited = ended.wait_for(Option::is_some);
        let heard = tokio::select! {
            biased;
            heard = waited => heard,
            asked = run.hearing.asked() => return asked.map_err(failed),
            () = beat(every_ms) => return Ok(Waited::Beat),
        };
        let said = heard
            .map_err(|_| failed(format!("command {id} was let go before it ended")))?
            .clone();
        let end = said.ok_or_else(|| failed(format!("command {id} ended unread")))?;
        self.let_go_of(service, id, &run);
        end.map(Waited::Ended).map_err(failed)
    }

    fn let_go_of(&self, service: &str, id: u64, run: &Commanded) {
        self.commands().remove(&(service.to_owned(), id));
        let _ = removed(&run.folder);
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
        let Readiness::Ready { xcode, runs, users } = &self.0.ready else {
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
        if !claimed(&folder, name)? {
            return Ok(None);
        }
        let found = confined_run::found(&folder)
            .map_err(|why| failed(format!("run {name} kept here does not read: {why}")))?;
        let runs_as = self.runs_as(found.confined.requester, users)?;
        let id = self.numbered(dir)?;
        let (said, mut heard) = watch::channel(Heard::Phase(Phase::Running));
        heard.mark_changed();
        let (stop, stopped) = oneshot::channel();
        let asked = Asked {
            talk,
            root,
            cache: Some(cache),
            confined: found.confined,
            xcode: xcode.clone(),
            runs: runs.clone(),
            runs_as,
        };
        tokio::spawn(confined_run::taken_up(asked, found.lease, said, stopped));
        let run = Arc::new(Confining {
            placement,
            name: name.to_owned(),
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: folder.join("log"),
        });
        let started = run.started(id);
        confinement.insert((service.to_owned(), id), run);
        Ok(Some(started))
    }

    async fn stopped(&self, service: &str, id: u64) -> Option<Stopped> {
        let key = (service.to_owned(), id);
        let confining = self.confining().get(&key).cloned();
        if let Some(run) = confining {
            return Some(confined_stop(&run));
        }
        self.stop(service, id, None).await
    }

    async fn stop(&self, service: &str, id: u64, scope: Option<&Path>) -> Option<Stopped> {
        let run = self.kept_command(service, id, scope).ok()?;
        let running = run.ended.borrow().is_none();
        if running {
            let _ = keep::stop(&run.folder);
        }
        let mut ended = run.ended.clone();
        let said = ended.wait_for(Option::is_some).await.ok()?.clone()?;
        self.let_go_of(service, id, &run);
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
    let read = |folder: &Path| confined_run::found(folder).ok().map(|found| found.lease);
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
        stopped: run.ended(Ending::Stopped),
        exit_code: None,
        signal: None,
    }
}

#[cfg(test)]
mod tests;
