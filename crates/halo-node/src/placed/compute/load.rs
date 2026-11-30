//! What this computer has free for confined runs and which of them it takes or evicts: idle cores,
//! available memory and its pressure, free disk, and the largest run it has seen.
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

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
}

#[derive(Debug, Default)]
pub struct Seen {
    peak: AtomicU64,
    tree: AtomicU64,
}

impl Seen {
    pub fn peaked(&self, bytes: u64) {
        self.peak.fetch_max(bytes, Ordering::Relaxed);
    }

    pub fn left(&self, bytes: u64) {
        self.tree.fetch_max(bytes, Ordering::Relaxed);
    }

    pub fn largest(&self) -> Largest {
        Largest {
            peak: self.peak.load(Ordering::Relaxed),
            tree: self.tree.load(Ordering::Relaxed),
        }
    }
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
    pub measured: u64,
    pub starting: u64,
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
    let by_cores = free.idle_cores.map(|cores| cores.saturating_sub(held));
    let most = by_cores.map_or(ramp, |cores| cores.min(ramp));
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
        if taken.len() as u64 >= most {
            break;
        }
        let wanted = need(candidate);
        let alone = runs_none && taken.is_empty();
        let memory_covers = memory.is_none_or(|memory| memory >= wanted);
        let disk_covers = disk.is_none_or(|disk| disk >= largest.tree);
        let fits = alone || (memory_covers && disk_covers);
        if !fits {
            continue;
        }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stall {
    #[default]
    Unseen,
    Seen(u64),
    Evicting(u64),
}

impl Stall {
    pub fn looked(self, full: u64, running: &[Evictable]) -> (Stall, Option<u64>) {
        match self {
            Stall::Unseen => (Stall::Seen(full), None),
            Stall::Seen(before) => stalled_since(before, full, running),
            Stall::Evicting(number) => still_evicting(number, running),
        }
    }
}

fn still_evicting(number: u64, running: &[Evictable]) -> (Stall, Option<u64>) {
    let open = running.iter().any(|run| run.number == number);
    match open {
        true => (Stall::Evicting(number), None),
        false => (Stall::Unseen, None),
    }
}

fn stalled_since(before: u64, full: u64, running: &[Evictable]) -> (Stall, Option<u64>) {
    let stalled = full > before;
    let chosen = victim(running).filter(|_| stalled);
    match chosen {
        Some(number) => (Stall::Evicting(number), Some(number)),
        None => (Stall::Seen(full), None),
    }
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

pub fn memory_available() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().next()?.parse().ok()?;
    Some(kib.saturating_mul(1024))
}

fn pressure(kind: &str) -> Option<String> {
    let pressure = std::fs::read_to_string("/proc/pressure/memory").ok()?;
    let line = pressure.lines().find_map(|line| line.strip_prefix(kind))?;
    Some(line.to_owned())
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

pub fn memory_stalled() -> bool {
    let some = pressure("some ");
    let avg10 = some.as_deref().and_then(|line| field(line, "avg10"));
    avg10
        .and_then(|avg10| avg10.parse::<f64>().ok())
        .is_some_and(|avg10| avg10 > 0.0)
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
    let mut next = vec![group];
    while let Some(pid) = next.pop() {
        let statm = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok();
        let resident = statm
            .as_deref()
            .and_then(|statm| statm.split_whitespace().nth(1)?.parse::<u64>().ok());
        pages = pages.saturating_add(resident.unwrap_or(0));
        seen += usize::from(resident.is_some());
        next.extend(children(pid));
    }
    (seen > 0).then_some(pages.saturating_mul(page))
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
