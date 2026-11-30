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

use abi::role::halo::{
    Admit, Confined, Ended, Phase, PlacementId, ProcessAsk, Started, Stopped, Waited,
};
use abi::{Refusal, reason};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, watch};

use super::compute::Talk;
use super::compute::backend::log_end;
use super::compute::cache::Cache;
use super::compute::cgroup::{Eviction, Group};
use super::compute::decide::{Ending, last_line};
use super::compute::load::{self, Evictable, Free, Running, Seen, Stall, Tracked};
use super::compute::run::{self as confined_run, Asked, Heard};
use super::resident::{Placing, Residents};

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
    cpu: Mutex<Option<load::CpuTimes>>,
    stall: Mutex<Stall>,
    seen: Arc<Seen>,
    eviction: Eviction,
    residents: Residents,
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
    pub fn new(eviction: Eviction, client: node_client::Client) -> Processes {
        Processes(Arc::new(Table {
            runs: Mutex::default(),
            confined: Mutex::default(),
            caches: Mutex::default(),
            count: AtomicU64::new(0),
            cpu: Mutex::default(),
            stall: Mutex::default(),
            seen: Arc::default(),
            eviction,
            residents: Residents::new(super::resident::Sandboxed::new(client)),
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
        placing: Placing<'_>,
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
                let placement = placing.placement;
                let started = self.confined(service, placement, dir, talk, confined, kept)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Evictable(confined) => {
                let evictable = Tracked::evictable();
                let placement = placing.placement;
                let started = self.confined(service, placement, dir, talk, confined, evictable)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Admit(admit) => Ok(abi::encode(&self.admitted(dir, &admit))),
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
            ProcessAsk::Resident(resident) => {
                let kept = self.0.residents.keep(placing, resident).await?;
                Ok(abi::encode(&kept))
            }
            ProcessAsk::Retire { name } => {
                let retired = self.0.residents.retire(placing.placement, name).await;
                Ok(abi::encode(&retired))
            }
        }
    }

    fn cache_of(
        &self,
        service: &str,
        root: &Path,
        bound: Option<u64>,
    ) -> Result<Arc<Cache>, Refusal> {
        let mut caches = self.0.caches.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cache) = caches.get(service) {
            return Ok(cache.clone());
        }
        let at = root.join("cache");
        let unopened = |why: String| failed(format!("the runs' cache did not open: {why}"));
        std::fs::create_dir_all(&at).map_err(|error| unopened(error.to_string()))?;
        let cache = Arc::new(Cache::open(&at).map_err(unopened)?.bounded(bound));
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
        let cache = self.cache_of(service, &root, confined.cache_bound)?;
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
            seen: self.0.seen.clone(),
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

    fn admitted(&self, dir: &Path, admit: &Admit) -> Vec<u64> {
        let refused = !self.0.eviction.admits();
        if refused {
            return Vec::new();
        }
        let now = load::cpu_times();
        let before = {
            let mut cpu = self.0.cpu.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::replace(&mut *cpu, now)
        };
        let idle_cores = before
            .zip(now)
            .and_then(|(before, now)| load::idle_cores(before, now));
        let free = Free {
            idle_cores,
            memory: load::memory_available(),
            memory_stalled: load::memory_stalled(),
            disk: load::disk_free(dir),
        };
        let largest = self.0.seen.largest();
        load::admitted(
            &free,
            largest,
            self.running(),
            &admit.unstarted,
            &admit.queued,
        )
    }

    fn running(&self) -> Running {
        let mut running = Running::default();
        for run in self.confining().values() {
            let tracked = &run.tracked;
            let measured = tracked.running() && tracked.peak() > 0;
            running.runs += u64::from(tracked.running());
            running.measured += u64::from(measured);
            running.starting += u64::from(tracked.starting());
        }
        running
    }

    fn beat(&self, run: &Confining) {
        if let Some(bytes) = run.tracked.group().and_then(load::tree_resident) {
            run.tracked.sampled(bytes);
            self.0.seen.peaked(bytes);
        }
        match &self.0.eviction {
            Eviction::On(group) => self.evict_under_stall(group),
            Eviction::Off | Eviction::Refused(_) => {}
        }
    }

    fn evict_under_stall(&self, group: &Group) {
        let Ok(full) = group.full_total() else {
            return;
        };
        let running = self.evictables();
        let evicted = {
            let mut stall = self.0.stall.lock().unwrap_or_else(PoisonError::into_inner);
            let (next, evicted) = stall.looked(full, &running);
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
        self.0.residents.let_go(running);
        self.confining()
            .retain(|_, run| running.contains(&run.placement));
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
    fn a_halo_whose_runs_cgroup_was_refused_admits_no_run() {
        let client = node_client::Client::new("http://127.0.0.1:9");
        let processes = Processes::new(Eviction::Refused("no PSI here".into()), client);
        let admit = Admit {
            unstarted: Vec::new(),
            queued: vec![abi::role::halo::Candidate { id: 1, peak: None }],
        };
        let dir = tempfile::tempdir().unwrap();
        assert!(processes.admitted(dir.path(), &admit).is_empty());
    }

    #[test]
    fn letting_a_placement_go_drops_the_confined_runs_it_started_and_keeps_the_others() {
        let client = node_client::Client::new("http://127.0.0.1:9");
        let processes = Processes::new(Eviction::Off, client);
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
}
