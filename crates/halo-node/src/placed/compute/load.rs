//! What this computer has free for confined runs and which of them it takes or evicts: a queued
//! run is taken while a core stayed idle and available memory covers its recorded peak, if any,
//! and a memory stall evicts the newest evictable run once.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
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
}

#[derive(Debug)]
pub struct Tracked {
    started: OnceLock<Option<u32>>,
    waited: OnceLock<()>,
    peak: AtomicU64,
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
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Running {
    pub runs: u64,
    pub starting: u64,
    pub settling: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Took,
    Blind,
    Starting,
    Settling,
    Saturated,
    Short,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    pub taken: Vec<u64>,
    pub verdict: Verdict,
}

pub fn admitted(
    free: &Free,
    running: Running,
    unstarted: &[Candidate],
    queued: &[Candidate],
) -> Admission {
    let held = unstarted.len() as u64 + running.starting;
    let runs_none = running.runs == 0 && held == 0;
    if let Some(verdict) = shut(free, running, held, runs_none) {
        return Admission {
            taken: Vec::new(),
            verdict,
        };
    }
    let covers = |candidate: &&Candidate| match (candidate.peak, free.memory) {
        (Some(peak), Some(memory)) => runs_none || memory >= peak,
        _ => true,
    };
    let taken = Vec::from_iter(queued.iter().find(covers).map(|candidate| candidate.id));
    let verdict = match taken.is_empty() {
        true => Verdict::Short,
        false => Verdict::Took,
    };
    Admission { taken, verdict }
}

fn shut(free: &Free, running: Running, held: u64, runs_none: bool) -> Option<Verdict> {
    let blind = free.idle_cores.is_none() && free.memory.is_none();
    if blind {
        return (!runs_none).then_some(Verdict::Blind);
    }
    if held > 0 {
        return Some(Verdict::Starting);
    }
    if running.settling {
        return Some(Verdict::Settling);
    }
    let a_core_idle = free.idle_cores.is_none_or(|cores| cores >= 1);
    (!a_core_idle).then_some(Verdict::Saturated)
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
    evicting: Option<u64>,
}

impl Stall {
    pub fn looked(self, now: Pressure, running: &[Evictable]) -> (Stall, Option<u64>) {
        match (self.evicting, self.baseline) {
            (Some(number), _) => still_evicting(self, number, now, running),
            (None, None) => (Stall::based(now), None),
            (None, Some(before)) => stalled_since(before, now, running),
        }
    }

    fn based(now: Pressure) -> Stall {
        Stall {
            baseline: Some(now),
            evicting: None,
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
        false => (Stall::based(now), None),
    }
}

fn stalled_since(before: Pressure, now: Pressure, running: &[Evictable]) -> (Stall, Option<u64>) {
    let window = now.at.saturating_duration_since(before.at);
    let measured = window >= STALL_WINDOW;
    if !measured {
        let kept = Stall {
            baseline: Some(before),
            evicting: None,
        };
        return (kept, None);
    }
    let full = u128::from(now.full.saturating_sub(before.full));
    let stalled = full.saturating_mul(100) > window.as_micros().saturating_mul(STALL_PERCENT);
    let evicting = victim(running).filter(|_| stalled);
    let next = Stall {
        baseline: Some(now),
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    cpu: CpuTimes,
    started: Vec<u64>,
}

pub fn windowed(open: Option<Window>, now: CpuTimes, started: Vec<u64>) -> (Window, Option<u64>) {
    let same = open.filter(|open| open.started == started);
    let idle = same.and_then(|open| idle_cores(open.cpu, now));
    (Window { cpu: now, started }, idle)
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

pub fn full_total(text: &str) -> Option<u64> {
    let full = text.lines().find_map(|line| line.strip_prefix("full "))?;
    field(full, "total")?.parse().ok()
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

#[cfg(test)]
mod tests;
