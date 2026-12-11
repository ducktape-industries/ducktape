//! The commands a placed program runs through `process`: each in its own process group, in its
//! placement's folder or confined to the scope it names, kept through its code's changes until its
//! end is answered (a confined run found again by its name), and killed once its slot leaves.
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::role::halo::{
    Confined, Ended, KeptFiles, Phase, PlacementId, ProcessAsk, Started, Stopped, Waited,
};
use abi::{Refusal, reason};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

use super::compute::Talk;
use super::compute::backend::{blocking, log_end};
use super::compute::cache::Cache;
use super::compute::decide::{Ending, last_line};
use super::compute::ready::Readiness;
use super::compute::run::{self as confined_run, Asked, Heard};
use super::scope::within;

struct Run {
    pid: u32,
    folder: Option<PathBuf>,
    ended: watch::Receiver<Option<Ended>>,
}

struct Confining {
    placement: PlacementId,
    name: String,
    heard: tokio::sync::Mutex<watch::Receiver<Heard>>,
    stop: Mutex<Option<oneshot::Sender<Ending>>>,
    log: PathBuf,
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

#[derive(Default)]
struct Confinement {
    runs: BTreeMap<Key, Arc<Confining>>,
    named: BTreeMap<(String, String), u64>,
}

impl Confinement {
    fn get(&self, key: &Key) -> Option<&Arc<Confining>> {
        self.runs.get(key)
    }

    fn named(&self, service: &str, name: &str) -> Option<(u64, &Arc<Confining>)> {
        let id = *self.named.get(&(service.to_owned(), name.to_owned()))?;
        Some((id, self.runs.get(&(service.to_owned(), id))?))
    }

    fn free(&self, service: &str, name: &str) -> Result<(), Refusal> {
        match self.named(service, name) {
            Some(_) => Err(failed(format!(
                "a run named {name} is confined here already"
            ))),
            None => Ok(()),
        }
    }

    fn insert(&mut self, key: Key, run: Arc<Confining>) {
        self.named.insert((key.0.clone(), run.name.clone()), key.1);
        self.runs.insert(key, run);
    }

    fn remove(&mut self, key: &Key) {
        if let Some(run) = self.runs.remove(key) {
            self.named.remove(&(key.0.clone(), run.name.clone()));
        }
    }

    fn retain(&mut self, kept: &BTreeSet<PlacementId>) {
        let gone: Vec<Key> = (self.runs.iter())
            .filter(|(_, run)| !kept.contains(&run.placement))
            .map(|(key, _)| key.clone())
            .collect();
        for key in gone {
            self.remove(&key);
        }
    }
}

struct Table {
    runs: Mutex<BTreeMap<Key, Arc<Run>>>,
    confined: Mutex<Confinement>,
    caches: tokio::sync::Mutex<BTreeMap<String, Arc<Cache>>>,
    count: AtomicU64,
    ready: Readiness,
}

#[derive(Clone)]
pub struct Processes(Arc<Table>);

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

fn kill(pid: u32) {
    let group = -(pid as libc::pid_t);
    unsafe { libc::kill(group, libc::SIGKILL) };
}

impl Drop for Table {
    fn drop(&mut self) {
        let runs = self.runs.get_mut().unwrap_or_else(PoisonError::into_inner);
        for run in runs.values() {
            let running = run.ended.borrow().is_none();
            if running {
                kill(run.pid);
            }
        }
    }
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
    let child = command
        .spawn()
        .map_err(|error| failed(format!("{} could not run: {error}", argv[0])))?;
    Ok(reaped(child).await)
}

fn log_for(logs: &Path, id: u64) -> std::io::Result<(PathBuf, File)> {
    std::fs::create_dir_all(logs)?;
    let log = logs.join(format!("{id}.log"));
    let file = File::options().write(true).create_new(true).open(&log)?;
    Ok((log, file))
}

impl Processes {
    pub fn new(ready: Readiness) -> Processes {
        Processes(Arc::new(Table {
            runs: Mutex::default(),
            confined: Mutex::default(),
            caches: tokio::sync::Mutex::default(),
            count: AtomicU64::new(0),
            ready,
        }))
    }

    fn runs(&self) -> MutexGuard<'_, BTreeMap<Key, Arc<Run>>> {
        self.0.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, service: &str, id: u64, folder: Option<&Path>) -> Result<Arc<Run>, Refusal> {
        let run = self.runs().get(&(service.to_owned(), id)).cloned();
        let run = run.filter(|run| run.folder.as_deref() == folder);
        run.ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("no command {id} on this computer"),
            )
        })
    }

    fn confining(&self) -> MutexGuard<'_, Confinement> {
        self.0
            .confined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn numbered(&self) -> u64 {
        self.0.count.fetch_add(1, Ordering::Relaxed) + 1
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
                let command = command(dir, &argv)?;
                let started = self.started(service, command, logs, &argv, background, None)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::StartWithin {
                scope,
                argv,
                background,
            } => {
                let scoped = within(dir.to_owned(), logs.to_owned(), scope).await?;
                let command = scoped.command(&argv)?;
                let (logs, folder) = (scoped.logs(), Some(scoped.folder()));
                let started = self.started(service, command, logs, &argv, background, folder)?;
                Ok(abi::encode(&started))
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
            ProcessAsk::Held { name } => Ok(abi::encode(&self.held(service, &name))),
        }
    }

    async fn cache_with_lost_runs_cleared(
        &self,
        service: &str,
        root: &Path,
        open: fn(&Path) -> Result<Cache, String>,
    ) -> Result<Arc<Cache>, Refusal> {
        let root = root.to_path_buf();
        self.cache(service, move || lost_runs_cleared_and_opened(&root, open))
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
        let (xcode, runs) = match &self.0.ready {
            Readiness::Ready { xcode, runs } => (xcode.clone(), runs.clone()),
            Readiness::Refused(why) => {
                return Err(failed(format!(
                    "this computer runs no confined work: {why}"
                )));
            }
        };
        let root = dir.join("compute");
        super::compute::group::private_root(&root)
            .map_err(|error| failed(format!("the runs' folder is not private: {error}")))?;
        let cache = self
            .cache_with_lost_runs_cleared(service, &root, Cache::open)
            .await?;
        let name = confined.name.clone();
        let mut confinement = self.confining();
        confinement.free(service, &name)?;
        let id = self.numbered();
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

    fn started(
        &self,
        service: &str,
        mut command: Command,
        logs: &Path,
        argv: &[String],
        background: bool,
        folder: Option<&Path>,
    ) -> Result<Started, Refusal> {
        let id = self.numbered();
        let key = (service.to_owned(), id);
        let log = match background {
            true => {
                let (log, file) = log_for(logs, id)
                    .map_err(|error| failed(format!("the command's log was not made: {error}")))?;
                let copy = file
                    .try_clone()
                    .map_err(|error| failed(format!("the command's log was not made: {error}")))?;
                command.stdout(copy).stderr(file);
                Some(log.display().to_string())
            }
            false => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                None
            }
        };
        let child = command
            .spawn()
            .map_err(|error| failed(format!("{} could not start: {error}", argv[0])))?;
        let pid = child.id().unwrap_or_default();
        let (sent, ended) = watch::channel(None);
        tokio::spawn(async move {
            let _ = sent.send(Some(reaped(child).await));
        });
        let folder = folder.map(Path::to_path_buf);
        self.runs()
            .insert(key, Arc::new(Run { pid, folder, ended }));
        Ok(Started { id, pid, log })
    }

    async fn next(
        &self,
        service: &str,
        id: u64,
        every_ms: Option<u64>,
        folder: Option<&Path>,
    ) -> Result<Waited, Refusal> {
        let run = self.run(service, id, folder)?;
        let mut ended = run.ended.clone();
        let waited = ended.wait_for(Option::is_some);
        let heard = match every_ms {
            Some(every) => match tokio::time::timeout(Duration::from_millis(every), waited).await {
                Ok(heard) => heard,
                Err(_) => return Ok(Waited::Beat),
            },
            None => waited.await,
        };
        let said = heard
            .map_err(|_| failed(format!("command {id} was let go before it ended")))?
            .clone();
        let ended = said.ok_or_else(|| failed(format!("command {id} ended unread")))?;
        self.runs().remove(&(service.to_owned(), id));
        Ok(Waited::Ended(ended))
    }

    pub fn let_go(&self, kept: &BTreeSet<PlacementId>) {
        self.confining().retain(kept);
    }

    fn held(&self, service: &str, name: &str) -> Option<Started> {
        let confinement = self.confining();
        let (id, run) = confinement.named(service, name)?;
        Some(Started {
            id,
            pid: 0,
            log: Some(run.log.display().to_string()),
        })
    }

    async fn stopped(&self, service: &str, id: u64) -> Option<Stopped> {
        let key = (service.to_owned(), id);
        let confining = self.confining().get(&key).cloned();
        if let Some(run) = confining {
            return Some(confined_stop(&run));
        }
        self.stop(service, id, None).await
    }

    async fn stop(&self, service: &str, id: u64, folder: Option<&Path>) -> Option<Stopped> {
        let run = self.run(service, id, folder).ok()?;
        let running = run.ended.borrow().is_none();
        if running {
            kill(run.pid);
        }
        let mut ended = run.ended.clone();
        let said = ended.wait_for(Option::is_some).await.ok()?.clone()?;
        self.runs().remove(&(service.to_owned(), id));
        Some(Stopped {
            stopped: running,
            exit_code: said.exit_code,
            signal: said.signal,
        })
    }
}

fn lost_runs_cleared_and_opened(
    root: &Path,
    open: fn(&Path) -> Result<Cache, String>,
) -> Result<Cache, String> {
    let lost = |why: String| format!("the lost runs' trees were not cleared: {why}");
    super::compute::cache::removed(&root.join("runs")).map_err(lost)?;
    let at = root.join("cache");
    let unopened = |why: String| format!("the runs' cache did not open: {why}");
    std::fs::create_dir_all(&at).map_err(|error| unopened(error.to_string()))?;
    open(&at).map_err(unopened)
}

fn confined_stop(run: &Confining) -> Stopped {
    let stop = run
        .stop
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let stopped = stop.is_some_and(|stop| stop.send(Ending::Stopped).is_ok());
    Stopped {
        stopped,
        exit_code: None,
        signal: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn confining(placement: PlacementId) -> (Arc<Confining>, oneshot::Receiver<Ending>) {
        let (_, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (stop, stopped) = oneshot::channel();
        let run = Confining {
            placement,
            name: format!("run-{placement}"),
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: PathBuf::from("log"),
        };
        (Arc::new(run), stopped)
    }

    #[tokio::test]
    async fn a_run_started_in_a_scope_is_read_and_stopped_within_that_scope_alone() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let (own, other) = (Path::new("/w/21"), Path::new("/w/22"));
        let mut command = Command::new("sleep");
        command.arg("30").process_group(0);
        let argv = ["sleep".to_owned()];
        let logs = PathBuf::from("logs");
        let started = processes
            .started("workspace", command, &logs, &argv, false, Some(own))
            .unwrap();
        for folder in [Some(other), None] {
            let refused = processes
                .next("workspace", started.id, Some(0), folder)
                .await
                .unwrap_err();
            assert_eq!(refused.reason, reason::NOT_FOUND);
            assert!(
                processes
                    .stop("workspace", started.id, folder)
                    .await
                    .is_none()
            );
        }
        let stopped = processes.stop("workspace", started.id, Some(own)).await;
        assert!(stopped.unwrap().stopped);
    }

    #[test]
    fn letting_a_placement_go_drops_the_confined_runs_it_started_and_keeps_the_others() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let (gone, mut gone_stop) = confining(1);
        let (kept, mut kept_stop) = confining(2);
        processes.confining().insert(("compute".into(), 1), gone);
        processes.confining().insert(("compute".into(), 2), kept);
        processes.let_go(&BTreeSet::from([2]));
        let dropped = gone_stop.try_recv();
        assert!(matches!(dropped, Err(oneshot::error::TryRecvError::Closed)));
        let waiting = kept_stop.try_recv();
        assert!(matches!(waiting, Err(oneshot::error::TryRecvError::Empty)));
        let left: Vec<u64> = processes
            .confining()
            .runs
            .keys()
            .map(|(_, id)| *id)
            .collect();
        assert_eq!(left, [2]);
    }

    #[test]
    fn a_confined_run_outlives_its_slots_code_and_is_found_again_by_its_name() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let (run, mut stop) = confining(1);
        processes.confining().insert(("compute".into(), 7), run);
        processes.let_go(&BTreeSet::from([1]));
        let waiting = stop.try_recv();
        assert!(matches!(waiting, Err(oneshot::error::TryRecvError::Empty)));
        let held = processes.held("compute", "run-1").unwrap();
        assert_eq!((held.id, held.log), (7, Some("log".to_owned())));
        assert!(processes.held("compute", "run-2").is_none());
        assert!(processes.held("files", "run-1").is_none());
    }

    #[test]
    fn a_run_let_go_or_ended_is_held_by_its_name_no_more() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let (gone, _gone_stop) = confining(1);
        let (ended, _ended_stop) = confining(2);
        processes.confining().insert(("compute".into(), 1), gone);
        processes.confining().insert(("compute".into(), 2), ended);
        processes.let_go(&BTreeSet::from([2]));
        processes.confining().remove(&("compute".into(), 2));
        assert!(processes.held("compute", "run-1").is_none());
        assert!(processes.held("compute", "run-2").is_none());
        assert!(processes.confining().named.is_empty());
    }

    #[test]
    fn a_name_already_confined_is_refused_to_a_second_run_of_the_same_program() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let (run, _stop) = confining(1);
        processes.confining().insert(("compute".into(), 7), run);
        let refused = processes.confining().free("compute", "run-1").unwrap_err();
        assert_eq!(refused.reason, reason::WRONG_STATE);
        assert!(processes.confining().free("files", "run-1").is_ok());
        assert!(processes.confining().free("compute", "run-2").is_ok());
    }

    #[tokio::test]
    async fn a_process_first_run_clears_the_trees_of_runs_it_lost_and_later_runs_keep_theirs() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let root = tempfile::tempdir().unwrap();
        let lost = root.path().join("runs").join("7-1");
        std::fs::create_dir_all(lost.join("work")).unwrap();
        let opened = processes
            .cache_with_lost_runs_cleared("compute", root.path(), Cache::copying)
            .await;
        assert!(opened.is_ok());
        assert!(!lost.exists());
        let held = root.path().join("runs").join("8-1");
        std::fs::create_dir_all(&held).unwrap();
        let reopened = processes
            .cache_with_lost_runs_cleared("compute", root.path(), Cache::copying)
            .await;
        assert!(reopened.is_ok());
        assert!(held.exists(), "a run started since keeps its tree");
    }

    #[derive(Clone)]
    struct Gate {
        at: PathBuf,
        opens: Arc<AtomicU64>,
        entered: tokio::sync::mpsc::UnboundedSender<()>,
        released: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
    }

    impl Gate {
        fn opener(&self) -> impl FnOnce() -> Result<Cache, String> + Send + 'static {
            let gate = self.clone();
            move || {
                gate.opens.fetch_add(1, Ordering::Relaxed);
                let _ = gate.entered.send(());
                let released = gate.released.lock().unwrap_or_else(PoisonError::into_inner);
                let _ = released.recv();
                Cache::copying(&gate.at)
            }
        }
    }

    async fn status_answered() -> String {
        use std::future::IntoFuture as _;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let answered = axum::routing::get(|| async { "ok" });
        let status = axum::Router::new().route("/v1/status", answered);
        tokio::spawn(axum::serve(listener, status).into_future());
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!("http://{at}/v1/status");
        let answer = client.get(url).send().await.unwrap();
        answer.text().await.unwrap()
    }

    #[tokio::test]
    async fn status_answers_while_a_burst_of_runs_waits_on_the_cache_one_of_them_opens() {
        let processes = Processes::new(Readiness::Ready {
            xcode: None,
            runs: None,
        });
        let root = tempfile::tempdir().unwrap();
        let (entered, mut opening) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel();
        let gate = Gate {
            at: root.path().join("cache"),
            opens: Arc::new(AtomicU64::new(0)),
            entered,
            released: Arc::new(Mutex::new(released)),
        };
        let burst: Vec<_> = (0..8)
            .map(|_| {
                let processes = processes.clone();
                let open = gate.opener();
                tokio::spawn(async move { processes.cache("compute", open).await })
            })
            .collect();
        opening.recv().await.unwrap();
        assert_eq!(status_answered().await, "ok");
        assert!(burst.iter().all(|run| !run.is_finished()));
        release.send(()).unwrap();
        let mut caches = Vec::new();
        for run in burst {
            caches.push(run.await.unwrap().unwrap());
        }
        assert!(caches.iter().all(|cache| Arc::ptr_eq(cache, &caches[0])));
        assert_eq!(gate.opens.load(Ordering::Relaxed), 1);
    }
}
