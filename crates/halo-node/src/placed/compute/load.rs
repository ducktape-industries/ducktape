//! What this computer has free for confined runs and which of them it takes or evicts: idle cores,
//! the cores each run keeps busy, available memory and its pressure, free disk, and the largest run.
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use abi::role::halo::Candidate;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub total: u64,
    pub cores: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Free {
    pub idle_cores: Option<u64>,
    pub memory: Option<u64>,
    pub memory_stalled: bool,
    pub disk: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Largest {
    pub peak: u64,
    pub tree: u64,
    pub cores: u64,
}

#[derive(Debug, Default)]
pub struct Seen {
    peak: AtomicU64,
    tree: AtomicU64,
    cores: AtomicU64,
}

impl Seen {
    pub fn peaked(&self, bytes: u64) {
        self.peak.fetch_max(bytes, Ordering::Relaxed);
    }

    pub fn left(&self, bytes: u64) {
        self.tree.fetch_max(bytes, Ordering::Relaxed);
    }

    pub fn used(&self, cores: u64) {
        self.cores.fetch_max(cores, Ordering::Relaxed);
    }

    pub fn largest(&self) -> Largest {
        Largest {
            peak: self.peak.load(Ordering::Relaxed),
            tree: self.tree.load(Ordering::Relaxed),
            cores: self.cores.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: Instant,
    ticks: u64,
}

#[derive(Debug)]
pub struct Tracked {
    started: OnceLock<Option<u32>>,
    waited: OnceLock<()>,
    peak: AtomicU64,
    sample: Mutex<Option<Sample>>,
    cores: AtomicU64,
    pub evictable: bool,
}

impl Tracked {
    pub fn evictable() -> Tracked {
        Tracked::new(true)
    }

    pub fn kept_to_its_end() -> Tracked {
        Tracked::new(false)
    }

    fn new(evictable: bool) -> Tracked {
        Tracked {
            started: OnceLock::new(),
            waited: OnceLock::new(),
            peak: AtomicU64::new(0),
            sample: Mutex::new(None),
            cores: AtomicU64::new(0),
            evictable,
        }
    }

    pub fn started(&self, group: Option<u32>) {
        let _ = self.started.set(group);
    }

    pub fn waited(&self) {
        let _ = self.waited.set(());
    }

    pub fn starting(&self) -> bool {
        self.started.get().is_none() && self.waited.get().is_none()
    }

    pub fn running(&self) -> bool {
        self.started.get().is_some() && self.waited.get().is_none()
    }

    pub fn group(&self) -> Option<u32> {
        self.started.get().copied().flatten()
    }

    pub fn sampled(&self, bytes: u64) {
        self.peak.fetch_max(bytes, Ordering::Relaxed);
    }

    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    pub fn ran(&self, ticks: u64, at: Instant) -> Option<u64> {
        let now = Sample { at, ticks };
        let mut sample = self.sample.lock().unwrap_or_else(PoisonError::into_inner);
        let before = sample.replace(now)?;
        let cores = cores_used(before, now, clock_ticks())?;
        self.cores.store(cores, Ordering::Relaxed);
        Some(cores)
    }

    pub fn cores(&self) -> u64 {
        self.cores.load(Ordering::Relaxed)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Running {
    pub runs: u64,
    pub measured: u64,
    pub starting: u64,
    pub busy: Vec<u64>,
}

pub fn admitted(
    free: &Free,
    largest: Largest,
    running: Running,
    unstarted: &[Candidate],
    queued: &[Candidate],
) -> Vec<u64> {
    let held = unstarted.len() as u64 + running.starting;
    let runs_none = running.runs == 0 && held == 0;
    let unmeasured = free.idle_cores.is_none() && free.memory.is_none();
    if unmeasured {
        let first = queued.first().filter(|_| runs_none);
        return first.map(|first| vec![first.id]).unwrap_or_default();
    }
    if free.memory_stalled {
        return Vec::new();
    }
    let ramp = running.measured.max(1).saturating_sub(held);
    let run_cores = largest.cores.max(1);
    let unstarted_cores = run_cores.saturating_mul(unstarted.len() as u64);
    let short = |busy: &u64| run_cores.saturating_sub(*busy);
    let confined_cores: u64 = running.busy.iter().map(short).sum();
    let held_cores = unstarted_cores.saturating_add(confined_cores);
    let mut cores = free
        .idle_cores
        .map(|cores| cores.saturating_sub(held_cores));
    let need = |candidate: &Candidate| largest.peak.max(candidate.peak.unwrap_or(0));
    let starting_need = largest.peak.saturating_mul(running.starting);
    let unstarted_need: u64 = unstarted.iter().map(need).sum();
    let mut memory = free
        .memory
        .map(|memory| memory.saturating_sub(unstarted_need.saturating_add(starting_need)));
    let mut disk = free
        .disk
        .map(|disk| disk.saturating_sub(largest.tree.saturating_mul(held)));
    let mut taken = Vec::new();
    for candidate in queued {
        if taken.len() as u64 >= ramp {
            break;
        }
        let wanted = need(candidate);
        let alone = runs_none && taken.is_empty();
        let a_core_idle = cores.is_none_or(|cores| cores >= 1);
        let cores_cover = cores.is_none_or(|cores| cores >= run_cores);
        let memory_covers = memory.is_none_or(|memory| memory >= wanted);
        let disk_covers = disk.is_none_or(|disk| disk >= largest.tree);
        let fits = match alone {
            true => a_core_idle,
            false => cores_cover && memory_covers && disk_covers,
        };
        if !fits {
            continue;
        }
        cores = cores.map(|cores| cores.saturating_sub(run_cores));
        memory = memory.map(|memory| memory.saturating_sub(wanted));
        disk = disk.map(|disk| disk.saturating_sub(largest.tree));
        taken.push(candidate.id);
    }
    taken
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evictable {
    pub number: u64,
    pub evictable: bool,
}

pub fn victim(running: &[Evictable]) -> Option<u64> {
    let oldest = running.iter().map(|run| run.number).min()?;
    running
        .iter()
        .filter(|run| run.evictable && run.number != oldest)
        .map(|run| run.number)
        .max()
}

const STALL_WINDOW: Duration = Duration::from_secs(10);
const STALL_PERCENT: u128 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pressure {
    pub full: u64,
    pub at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stall {
    baseline: Option<Pressure>,
    stalled: bool,
    evicting: Option<u64>,
}

impl Stall {
    pub fn stalled(&self) -> bool {
        self.stalled
    }

    pub fn looked(self, now: Pressure, running: &[Evictable]) -> (Stall, Option<u64>) {
        match (self.evicting, self.baseline) {
            (Some(number), _) => still_evicting(self, number, now, running),
            (None, None) => (self.based(now), None),
            (None, Some(before)) => stalled_since(self, before, now, running),
        }
    }

    fn based(self, now: Pressure) -> Stall {
        Stall {
            baseline: Some(now),
            evicting: None,
            ..self
        }
    }
}

fn still_evicting(
    stall: Stall,
    number: u64,
    now: Pressure,
    running: &[Evictable],
) -> (Stall, Option<u64>) {
    let open = running.iter().any(|run| run.number == number);
    match open {
        true => (stall, None),
        false => (stall.based(now), None),
    }
}

fn stalled_since(
    stall: Stall,
    before: Pressure,
    now: Pressure,
    running: &[Evictable],
) -> (Stall, Option<u64>) {
    let window = now.at.saturating_duration_since(before.at);
    let measured = window >= STALL_WINDOW;
    if !measured {
        return (stall, None);
    }
    let full = u128::from(now.full.saturating_sub(before.full));
    let stalled = full.saturating_mul(100) > window.as_micros().saturating_mul(STALL_PERCENT);
    let evicting = victim(running).filter(|_| stalled);
    let next = Stall {
        baseline: Some(now),
        stalled,
        evicting,
    };
    (next, evicting)
}

pub fn cpu_times() -> Option<CpuTimes> {
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let mut lines = stat.lines();
    let first = lines.next()?.strip_prefix("cpu ")?;
    let ticks: Vec<u64> = first
        .split_whitespace()
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let idle = ticks.get(3)? + ticks.get(4)?;
    let total = ticks.iter().sum();
    let is_core = |line: &&str| {
        line.strip_prefix("cpu")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let cores = lines.filter(is_core).count() as u64;
    Some(CpuTimes { idle, total, cores })
}

pub fn idle_cores(before: CpuTimes, now: CpuTimes) -> Option<u64> {
    let total = now
        .total
        .checked_sub(before.total)
        .filter(|total| *total > 0)?;
    let idle = now.idle.checked_sub(before.idle)?;
    Some(idle.saturating_mul(now.cores) / total)
}

fn cores_used(before: Sample, now: Sample, hz: u64) -> Option<u64> {
    let elapsed = now.at.saturating_duration_since(before.at);
    let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let window = millis.saturating_mul(hz) / 1000;
    let unmeasured = window == 0;
    if unmeasured {
        return None;
    }
    let busy = now.ticks.saturating_sub(before.ticks);
    Some(busy.div_ceil(window))
}

fn clock_ticks() -> u64 {
    rustix::param::clock_ticks_per_second()
}

pub fn memory_available() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kib.saturating_mul(1024))
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

pub fn host_full_total() -> Option<u64> {
    let pressure = std::fs::read_to_string("/proc/pressure/memory").ok()?;
    full_total(&pressure)
}

pub fn full_total(text: &str) -> Option<u64> {
    let full = text.lines().find_map(|line| line.strip_prefix("full "))?;
    field(full, "total")?.parse().ok()
}

pub fn disk_free(root: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(root).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

pub fn tree_resident(group: u32) -> Option<u64> {
    let page = rustix::param::page_size() as u64;
    let mut pages = 0u64;
    let mut seen = 0usize;
    for pid in tree(group) {
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok();
        let resident = statm
            .as_deref()
            .and_then(|statm| statm.split_whitespace().nth(1)?.parse::<u64>().ok());
        pages = pages.saturating_add(resident.unwrap_or(0));
        seen += usize::from(resident.is_some());
    }
    (seen > 0).then_some(pages.saturating_mul(page))
}

const UTIME: usize = 11;
const CSTIME: usize = 14;

pub fn tree_ticks(group: u32) -> Option<u64> {
    let read: Vec<u64> = tree(group)
        .into_iter()
        .filter_map(|pid| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok())
        .filter_map(|stat| stat_ticks(&stat))
        .collect();
    let any_read = !read.is_empty();
    any_read.then(|| read.iter().sum())
}

fn stat_ticks(stat: &str) -> Option<u64> {
    let (_, fields) = stat.rsplit_once(") ")?;
    let fields: Vec<&str> = fields.split_whitespace().collect();
    let spent = fields.get(UTIME..=CSTIME)?;
    spent.iter().map(|ticks| ticks.parse::<u64>().ok()).sum()
}

fn tree(group: u32) -> Vec<u32> {
    let mut pids = Vec::new();
    let mut next = vec![group];
    while let Some(pid) = next.pop() {
        next.extend(children(pid));
        pids.push(pid);
    }
    pids
}

fn children(pid: u32) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
        return Vec::new();
    };
    let mut children = Vec::new();
    for task in tasks.flatten() {
        let listed = std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
        children.extend(
            listed
                .split_whitespace()
                .filter_map(|pid| pid.parse::<u32>().ok()),
        );
    }
    children
}

pub fn tree_bytes(dir: &Path) -> u64 {
    let mut bytes = 0u64;
    let mut next = vec![dir.to_path_buf()];
    while let Some(at) = next.pop() {
        let Ok(entries) = std::fs::read_dir(&at) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                next.push(entry.path());
                continue;
            }
            bytes = bytes.saturating_add(meta.len());
        }
    }
    bytes
}

#[cfg(test)]
mod tests;
