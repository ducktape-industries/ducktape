//! Which queued runs this computer takes and which it evicts: runs are taken in queue order while
//! the next one's cores are free and available memory covers its recorded peak, if any, and a
//! memory stall evicts the newest evictable run once.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use abi::role::halo::Wanting;

use super::cores;

/// The computer as an ask weighs it: its cores, the cores its runs hold and its available memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Computer {
    pub cores: usize,
    pub held: usize,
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

/// Why an ask took what it took.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It reached the queue's end having taken the runs it names.
    Took,
    /// It stopped at a run that holds more cores than are free.
    Full,
    /// It reached the queue's end taking none, each run waiting for memory to cover its peak.
    Short,
    /// It knows none of the computer's cores, so it takes nothing.
    Blind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    pub taken: Vec<u64>,
    pub verdict: Verdict,
}

impl Admission {
    pub fn blind() -> Admission {
        Admission {
            taken: Vec::new(),
            verdict: Verdict::Blind,
        }
    }
}

struct Room {
    cores: usize,
    memory: Option<u64>,
    holds_nothing: bool,
}

impl Room {
    fn covers(&self, peak: Option<u64>) -> bool {
        match (peak, self.memory) {
            (Some(peak), Some(memory)) => self.holds_nothing || memory >= peak,
            _ => true,
        }
    }

    fn after(self, cores: usize, peak: Option<u64>) -> Room {
        let taken_memory = peak.unwrap_or(0);
        Room {
            cores: self.cores.saturating_sub(cores),
            memory: self
                .memory
                .map(|memory| memory.saturating_sub(taken_memory)),
            holds_nothing: false,
        }
    }
}

pub fn admitted(computer: Computer, unstarted: &[Wanting], queued: &[Wanting]) -> Admission {
    let holds = |wanting: &Wanting| cores::held_by(wanting.cores, computer.cores);
    let claimed = computer.held + unstarted.iter().map(holds).sum::<usize>();
    let mut room = Room {
        cores: computer.cores.saturating_sub(claimed),
        memory: computer.memory,
        holds_nothing: claimed == 0,
    };
    let mut taken = Vec::new();
    for wanting in queued {
        let cores = holds(wanting);
        let its_cores_are_free = cores <= room.cores;
        if !its_cores_are_free {
            let verdict = Verdict::Full;
            return Admission { taken, verdict };
        }
        if !room.covers(wanting.peak) {
            continue;
        }
        taken.push(wanting.id);
        room = room.after(cores, wanting.peak);
    }
    let verdict = match taken.is_empty() {
        true => Verdict::Short,
        false => Verdict::Took,
    };
    Admission { taken, verdict }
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
