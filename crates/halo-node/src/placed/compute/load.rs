//! Which queued run this computer takes and which it evicts: the queue's first covered run, only
//! while it holds none, and a memory stall evicts the newest evictable run once.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use abi::role::halo::Wanting;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Computer {
    pub runs: usize,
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

    pub fn holds(&self) -> bool {
        self.waited.get().is_none()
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
    /// It held no run and took the queue's first.
    Took,
    /// It holds a run, so it takes none.
    Holding,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Admission {
    pub taken: Vec<u64>,
    pub verdict: Verdict,
}

pub fn admitted(computer: Computer, unstarted: &[Wanting], queued: &[Wanting]) -> Admission {
    let holds_none = computer.runs == 0 && unstarted.is_empty();
    let first = queued.first().map(|wanting| wanting.id);
    match first.filter(|_| holds_none) {
        Some(id) => Admission {
            taken: vec![id],
            verdict: Verdict::Took,
        },
        None => Admission {
            taken: Vec::new(),
            verdict: Verdict::Holding,
        },
    }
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

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_whitespace()
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
}

pub fn full_total(text: &str) -> Option<u64> {
    let full = text.lines().find_map(|line| line.strip_prefix("full "))?;
    field(full, "total")?.parse().ok()
}

#[cfg(not(target_os = "macos"))]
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

#[cfg(not(target_os = "macos"))]
fn tree(group: u32) -> Vec<u32> {
    let mut pids = Vec::new();
    let mut next = vec![group];
    while let Some(pid) = next.pop() {
        next.extend(children(pid));
        pids.push(pid);
    }
    pids
}

#[cfg(not(target_os = "macos"))]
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

#[cfg(target_os = "macos")]
const PROC_PGRP_ONLY: u32 = 2;

#[cfg(target_os = "macos")]
pub fn tree_resident(group: u32) -> Option<u64> {
    let none = std::ptr::null_mut();
    let room = unsafe { libc::proc_listpids(PROC_PGRP_ONLY, group, none, 0) };
    let slots = usize::try_from(room).ok()? / std::mem::size_of::<libc::pid_t>();
    let mut pids: Vec<libc::pid_t> = vec![0; slots + 1];
    let bytes = libc::c_int::try_from(pids.len() * std::mem::size_of::<libc::pid_t>()).ok()?;
    let listed =
        unsafe { libc::proc_listpids(PROC_PGRP_ONLY, group, pids.as_mut_ptr().cast(), bytes) };
    let listed = usize::try_from(listed).ok()? / std::mem::size_of::<libc::pid_t>();
    let resident: Vec<u64> = (pids.iter().take(listed))
        .filter(|pid| **pid > 0)
        .filter_map(|pid| task_resident(*pid))
        .collect();
    (!resident.is_empty()).then(|| {
        resident
            .iter()
            .fold(0u64, |sum, bytes| sum.saturating_add(*bytes))
    })
}

#[cfg(target_os = "macos")]
fn task_resident(pid: libc::pid_t) -> Option<u64> {
    // SAFETY: proc_taskinfo is plain data, and all zeros is a valid one to be filled.
    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_taskinfo>()).ok()?;
    let into = (&mut info as *mut libc::proc_taskinfo).cast();
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTASKINFO, 0, into, size) };
    (filled == size).then_some(info.pti_resident_size)
}

#[cfg(test)]
mod tests;
