//! The commands a placed program runs through `process`: each in its own process group under its
//! placement's folder, kept by the placement that started it until its end is answered, and
//! killed with its group when the halo lets its placements go.
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::role::halo::{Confined, Ended, Phase, PlacementId, ProcessAsk, Started, Stopped, Waited};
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

struct Run {
    pid: u32,
    ended: watch::Receiver<Option<Ended>>,
}

struct Confining {
    placement: PlacementId,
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

type Key = (String, u64);

struct Table {
    runs: Mutex<BTreeMap<Key, Arc<Run>>>,
    confined: Mutex<BTreeMap<Key, Arc<Confining>>>,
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

    fn run(&self, service: &str, id: u64) -> Result<Arc<Run>, Refusal> {
        let run = self.runs().get(&(service.to_owned(), id)).cloned();
        run.ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("no command {id} on this computer"),
            )
        })
    }

    fn confining(&self) -> MutexGuard<'_, BTreeMap<Key, Arc<Confining>>> {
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
                let mut command = command(dir, &argv)?;
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                let child = command
                    .spawn()
                    .map_err(|error| failed(format!("{} could not run: {error}", argv[0])))?;
                Ok(abi::encode(&reaped(child).await))
            }
            ProcessAsk::Start { argv, background } => {
                let started = self.started(service, dir, logs, &argv, background)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Confined(confined) | ProcessAsk::Evictable(confined) => {
                let started = self
                    .confined(service, placement, dir, talk, confined)
                    .await?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Admit(admit) => {
                let queued = admit.queued.iter().map(|run| run.id);
                Ok(abi::encode(&admitted(queued)))
            }
            ProcessAsk::AdmitCores(admit) => {
                let queued = admit.queued.iter().map(|run| run.id);
                Ok(abi::encode(&admitted(queued)))
            }
            ProcessAsk::Next { id, every_ms } => {
                let key = (service.to_owned(), id);
                let confining = self.confining().get(&key).cloned();
                let waited = match confining {
                    Some(run) => self.confined_next(&key, &run, every_ms).await?,
                    None => self.next(service, id, every_ms).await?,
                };
                Ok(abi::encode(&waited))
            }
            ProcessAsk::Stop { id } => Ok(abi::encode(&self.stopped(service, id).await)),
        }
    }

    async fn cache_with_lost_runs_cleared(
        &self,
        service: &str,
        root: &Path,
    ) -> Result<Arc<Cache>, Refusal> {
        let root = root.to_path_buf();
        self.cache(service, move || lost_runs_cleared_and_opened(&root))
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
        if let Some(why) = self.0.ready.refused() {
            return Err(failed(format!(
                "this computer runs no confined work: {why}"
            )));
        }
        let root = dir.join("compute");
        super::compute::group::private_root(&root)
            .map_err(|error| failed(format!("the runs' folder is not private: {error}")))?;
        let cache = self.cache_with_lost_runs_cleared(service, &root).await?;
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
        };
        tokio::spawn(confined_run::driven(asked, said, stopped));
        let run = Confining {
            placement,
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: log.clone(),
        };
        self.confining()
            .insert((service.to_owned(), id), Arc::new(run));
        Ok(Started {
            id,
            pid: 0,
            log: Some(log.display().to_string()),
        })
    }

    async fn confined_next(
        &self,
        key: &Key,
        run: &Confining,
        every_ms: Option<u64>,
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
                Ok(Waited::Kept(kept))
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
        dir: &Path,
        logs: &Path,
        argv: &[String],
        background: bool,
    ) -> Result<Started, Refusal> {
        let id = self.numbered();
        let key = (service.to_owned(), id);
        let mut command = command(dir, argv)?;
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
        self.runs().insert(key, Arc::new(Run { pid, ended }));
        Ok(Started { id, pid, log })
    }

    async fn next(&self, service: &str, id: u64, every_ms: Option<u64>) -> Result<Waited, Refusal> {
        let run = self.run(service, id)?;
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

    pub fn let_go(&self, running: &std::collections::BTreeSet<PlacementId>) {
        self.confining()
            .retain(|_, run| running.contains(&run.placement));
    }

    pub fn let_go_of(&self, replaced: PlacementId) {
        self.confining().retain(|_, run| run.placement != replaced);
    }

    async fn stopped(&self, service: &str, id: u64) -> Option<Stopped> {
        let key = (service.to_owned(), id);
        let confining = self.confining().get(&key).cloned();
        if let Some(run) = confining {
            return Some(confined_stop(&run));
        }
        self.stop(service, id).await
    }

    async fn stop(&self, service: &str, id: u64) -> Option<Stopped> {
        let run = self.run(service, id).ok()?;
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

fn lost_runs_cleared_and_opened(root: &Path) -> Result<Cache, String> {
    let lost = |why: String| format!("the lost runs' trees were not cleared: {why}");
    super::compute::cache::removed(&root.join("runs")).map_err(lost)?;
    let at = root.join("cache");
    let unopened = |why: String| format!("the runs' cache did not open: {why}");
    std::fs::create_dir_all(&at).map_err(|error| unopened(error.to_string()))?;
    Cache::open(&at).map_err(unopened)
}

fn admitted(queued: impl Iterator<Item = u64>) -> Vec<u64> {
    let taken = Vec::from_iter(queued);
    if taken.is_empty() {
        return taken;
    }
    tracing::info!(
        target: super::compute::TARGET,
        event = "placed_admit",
        taken = ?taken,
        "this computer takes every covered queued run beside the runs it holds"
    );
    taken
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
    use std::collections::BTreeSet;

    use abi::role::halo::{AdmitCores, Wanting};

    use super::*;

    fn confining(placement: PlacementId) -> (Arc<Confining>, oneshot::Receiver<Ending>) {
        let (_, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (stop, stopped) = oneshot::channel();
        let run = Confining {
            placement,
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: PathBuf::from("log"),
        };
        (Arc::new(run), stopped)
    }

    #[test]
    fn letting_a_placement_go_drops_the_confined_runs_it_started_and_keeps_the_others() {
        let processes = Processes::new(Readiness::Ready);
        let (gone, mut gone_stop) = confining(1);
        let (kept, mut kept_stop) = confining(2);
        processes.confining().insert(("compute".into(), 1), gone);
        processes.confining().insert(("compute".into(), 2), kept);
        processes.let_go(&BTreeSet::from([2]));
        let dropped = gone_stop.try_recv();
        assert!(matches!(dropped, Err(oneshot::error::TryRecvError::Closed)));
        let waiting = kept_stop.try_recv();
        assert!(matches!(waiting, Err(oneshot::error::TryRecvError::Empty)));
        let left: Vec<u64> = processes.confining().keys().map(|(_, id)| *id).collect();
        assert_eq!(left, [2]);
    }

    #[test]
    fn replacing_a_placements_code_drops_the_confined_runs_its_old_code_started() {
        let processes = Processes::new(Readiness::Ready);
        let (old, mut old_stop) = confining(1);
        let (other, mut other_stop) = confining(2);
        processes.confining().insert(("compute".into(), 1), old);
        processes.confining().insert(("compute".into(), 2), other);
        processes.let_go_of(1);
        processes.let_go(&BTreeSet::from([1, 2]));
        let dropped = old_stop.try_recv();
        assert!(matches!(dropped, Err(oneshot::error::TryRecvError::Closed)));
        let waiting = other_stop.try_recv();
        assert!(matches!(waiting, Err(oneshot::error::TryRecvError::Empty)));
        let left: Vec<u64> = processes.confining().keys().map(|(_, id)| *id).collect();
        assert_eq!(left, [2]);
    }

    #[tokio::test]
    async fn a_process_first_run_clears_the_trees_of_runs_it_lost_and_later_runs_keep_theirs() {
        let processes = Processes::new(Readiness::Ready);
        let root = tempfile::tempdir().unwrap();
        let lost = root.path().join("runs").join("7-1");
        std::fs::create_dir_all(lost.join("work")).unwrap();
        let opened = processes
            .cache_with_lost_runs_cleared("compute", root.path())
            .await;
        assert!(opened.is_ok());
        assert!(!lost.exists());
        let held = root.path().join("runs").join("8-1");
        std::fs::create_dir_all(&held).unwrap();
        let reopened = processes
            .cache_with_lost_runs_cleared("compute", root.path())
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
                Cache::open(&gate.at)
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
        let processes = Processes::new(Readiness::Ready);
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

    #[test]
    fn a_computer_takes_every_covered_queued_run_whatever_it_holds_or_they_name() {
        let wanting = |id, cores, peak| Wanting { id, cores, peak };
        let admit = AdmitCores {
            unstarted: vec![wanting(9, None, None)],
            queued: vec![wanting(3, Some(500), Some(1 << 40)), wanting(4, None, None)],
        };
        assert_eq!(admitted(admit.queued.iter().map(|run| run.id)), [3, 4]);
        assert_eq!(admitted(std::iter::empty()), Vec::<u64>::new());
    }
}
