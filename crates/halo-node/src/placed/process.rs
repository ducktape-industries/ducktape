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
use std::time::{Duration, Instant};

use abi::role::halo::{
    Candidate, Confined, Ended, Phase, PlacementId, ProcessAsk, Started, Stopped, Waited, Wanting,
};
use abi::{Refusal, reason};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

use super::compute::Talk;
use super::compute::backend::log_end;
use super::compute::cache::Cache;
use super::compute::cgroup::Eviction;
use super::compute::decide::{Ending, last_line};
use super::compute::load::{
    self, Admission, Computer, Evictable, Pressure, Stall, Tracked, Verdict,
};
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
    tracked: Arc<Tracked>,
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
    caches: Mutex<BTreeMap<String, Arc<Cache>>>,
    count: AtomicU64,
    told: Mutex<Option<Verdict>>,
    stall: Mutex<Stall>,
    eviction: Eviction,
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
    pub fn new(eviction: Eviction) -> Processes {
        Processes(Arc::new(Table {
            runs: Mutex::default(),
            confined: Mutex::default(),
            caches: Mutex::default(),
            count: AtomicU64::new(0),
            told: Mutex::default(),
            stall: Mutex::default(),
            eviction,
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
            ProcessAsk::Confined(confined) => {
                let kept = Tracked::kept_to_its_end();
                let started = self.confined(service, placement, dir, talk, confined, kept)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Evictable(confined) => {
                let evictable = Tracked::evictable();
                let started = self.confined(service, placement, dir, talk, confined, evictable)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Admit(admit) => {
                let unstarted = Vec::from_iter(admit.unstarted.iter().map(every_core));
                let queued = Vec::from_iter(admit.queued.iter().map(every_core));
                Ok(abi::encode(&self.admitted(&unstarted, &queued)))
            }
            ProcessAsk::AdmitCores(admit) => {
                Ok(abi::encode(&self.admitted(&admit.unstarted, &admit.queued)))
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

    fn cache_with_lost_runs_cleared(
        &self,
        service: &str,
        root: &Path,
    ) -> Result<Arc<Cache>, Refusal> {
        let mut caches = self.0.caches.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cache) = caches.get(service) {
            return Ok(cache.clone());
        }
        let lost = |why: String| failed(format!("the lost runs' trees were not cleared: {why}"));
        super::compute::cache::removed(&root.join("runs")).map_err(lost)?;
        let at = root.join("cache");
        let unopened = |why: String| failed(format!("the runs' cache did not open: {why}"));
        std::fs::create_dir_all(&at).map_err(|error| unopened(error.to_string()))?;
        let cache = Arc::new(Cache::open(&at).map_err(unopened)?);
        caches.insert(service.to_owned(), cache.clone());
        Ok(cache)
    }

    fn confined(
        &self,
        service: &str,
        placement: PlacementId,
        dir: &Path,
        talk: Talk,
        confined: Confined,
        tracked: Tracked,
    ) -> Result<Started, Refusal> {
        let group = self.0.eviction.placing().map_err(failed)?;
        let tracked = Arc::new(tracked);
        let root = dir.join("compute");
        super::compute::group::private_root(&root)
            .map_err(|error| failed(format!("the runs' folder is not private: {error}")))?;
        let cache = self.cache_with_lost_runs_cleared(service, &root)?;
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
            group,
            tracked: tracked.clone(),
        };
        tokio::spawn(confined_run::driven(asked, said, stopped));
        let run = Confining {
            placement,
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: log.clone(),
            tracked,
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
                    Err(_) => {
                        self.beat(run);
                        return Ok(logged(&run.log));
                    }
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
            Heard::Evicted(evicted) => {
                self.confining().remove(key);
                Ok(Waited::Evicted(evicted))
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

    fn admitted(&self, unstarted: &[Wanting], queued: &[Wanting]) -> Vec<u64> {
        let computer = Computer {
            runs: self.held_runs(),
        };
        let admission = load::admitted(computer, unstarted, queued);
        self.told(computer, &admission);
        admission.taken
    }

    fn held_runs(&self) -> usize {
        let confining = self.confining();
        confining.values().filter(|run| run.tracked.holds()).count()
    }

    fn told(&self, computer: Computer, admission: &Admission) {
        let mut told = self.0.told.lock().unwrap_or_else(PoisonError::into_inner);
        let same = *told == Some(admission.verdict) && admission.taken.is_empty();
        if same {
            return;
        }
        *told = Some(admission.verdict);
        tracing::info!(
            target: super::compute::TARGET,
            event = "placed_admit",
            verdict = ?admission.verdict,
            taken = ?admission.taken,
            computer = ?computer,
            "what this computer takes from compute's queue now, and why"
        );
    }

    fn beat(&self, run: &Confining) {
        if let Some(group) = run.tracked.group() {
            self.measure(run, group);
        }
        self.looked_at_stall();
    }

    fn measure(&self, run: &Confining, group: u32) {
        if let Some(bytes) = load::tree_resident(group) {
            run.tracked.sampled(bytes);
        }
    }

    fn looked_at_stall(&self) {
        let Some(full) = self.0.eviction.full_total() else {
            return;
        };
        let running = self.evictables();
        let evicted = {
            let mut stall = self.0.stall.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Pressure {
                full,
                at: Instant::now(),
            };
            let (next, evicted) = stall.looked(now, &running);
            *stall = next;
            evicted
        };
        if let Some(number) = evicted {
            self.evict(number);
        }
    }

    fn evictables(&self) -> Vec<Evictable> {
        let confining = self.confining();
        let running = confining.iter().filter(|(_, run)| run.tracked.running());
        running
            .map(|((_, number), run)| Evictable {
                number: *number,
                evictable: run.tracked.evictable && stoppable(run),
            })
            .collect()
    }

    fn evict(&self, number: u64) {
        let found = (self.confining().iter())
            .find(|((_, id), _)| *id == number)
            .map(|(_, run)| run.clone());
        let Some(run) = found else {
            return;
        };
        let stop = run
            .stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let sent = stop.is_some_and(|stop| stop.send(Ending::Evicted).is_ok());
        tracing::warn!(
            target: super::compute::TARGET,
            event = "run_evicted",
            run = number,
            peak = run.tracked.peak(),
            sent,
            "every task of this computer's runs stalled on memory: the newest run it may evict goes back to compute's queue"
        );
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

fn every_core(candidate: &Candidate) -> Wanting {
    Wanting {
        id: candidate.id,
        cores: None,
        peak: candidate.peak,
    }
}

fn stoppable(run: &Confining) -> bool {
    let stop = run.stop.lock().unwrap_or_else(PoisonError::into_inner);
    stop.is_some()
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

    use super::*;

    fn confining(placement: PlacementId) -> (Arc<Confining>, oneshot::Receiver<Ending>) {
        let (_, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (stop, stopped) = oneshot::channel();
        let run = Confining {
            placement,
            heard: tokio::sync::Mutex::new(heard),
            stop: Mutex::new(Some(stop)),
            log: PathBuf::from("log"),
            tracked: Arc::new(Tracked::kept_to_its_end()),
        };
        (Arc::new(run), stopped)
    }

    #[test]
    fn letting_a_placement_go_drops_the_confined_runs_it_started_and_keeps_the_others() {
        let processes = Processes::new(Eviction::Off);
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
        let processes = Processes::new(Eviction::Off);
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

    #[test]
    fn a_process_first_run_clears_the_trees_of_runs_it_lost_and_later_runs_keep_theirs() {
        let processes = Processes::new(Eviction::Off);
        let root = tempfile::tempdir().unwrap();
        let lost = root.path().join("runs").join("7-1");
        std::fs::create_dir_all(lost.join("work")).unwrap();
        let opened = processes.cache_with_lost_runs_cleared("compute", root.path());
        assert!(opened.is_ok());
        assert!(!lost.exists());
        let held = root.path().join("runs").join("8-1");
        std::fs::create_dir_all(&held).unwrap();
        let reopened = processes.cache_with_lost_runs_cleared("compute", root.path());
        assert!(reopened.is_ok());
        assert!(held.exists(), "a run started since keeps its tree");
    }
}
