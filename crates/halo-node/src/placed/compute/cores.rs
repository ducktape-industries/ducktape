//! The cores of this computer a confined run holds: the count it names, or every core the halo may
//! run on, from the ask that starts it until its command ends; its command runs on them alone, with
//! cargo's jobs and Rust's test threads set to their count.
use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;
use tokio::process::Command;
use tokio::sync::oneshot;

/// The computer's cores, those its runs hold and the runs waiting for theirs, in ask order.
pub struct Pool {
    computer: Vec<usize>,
    pooled: Mutex<Pooled>,
}

#[derive(Default)]
struct Pooled {
    held: BTreeSet<usize>,
    waiting: VecDeque<Waiter>,
}

struct Waiter {
    count: usize,
    given: oneshot::Sender<Held>,
}

/// The cores one run holds; dropping them hands them to the runs waiting, in ask order.
pub struct Held {
    cores: Vec<usize>,
    pool: Arc<Pool>,
}

/// A run's cores as it asks: held at once, or waited for behind the runs that asked before it.
pub enum Holding {
    /// Its cores were free and no run waited ahead of it.
    Given(Held),
    /// It waits until a holder's end frees them.
    Waiting(oneshot::Receiver<Held>),
}

impl Pool {
    pub fn opened() -> Result<Arc<Pool>, String> {
        computer().map(Pool::of)
    }

    pub fn of(computer: Vec<usize>) -> Arc<Pool> {
        Arc::new(Pool {
            computer,
            pooled: Mutex::default(),
        })
    }

    pub fn cores(&self) -> usize {
        self.computer.len()
    }

    pub fn held(&self) -> usize {
        let pooled = self.pooled();
        let waited_for: usize = pooled.waiting.iter().map(|waiter| waiter.count).sum();
        pooled.held.len() + waited_for
    }

    pub fn ask(self: &Arc<Self>, count: usize) -> Holding {
        let mut pooled = self.pooled();
        let none_ahead = pooled.waiting.is_empty();
        let free_now = chosen(&self.computer, &pooled.held, count).filter(|_| none_ahead);
        let Some(cores) = free_now else {
            let (given, waiting) = oneshot::channel();
            pooled.waiting.push_back(Waiter { count, given });
            return Holding::Waiting(waiting);
        };
        pooled.held.extend(cores.iter().copied());
        let pool = self.clone();
        Holding::Given(Held { cores, pool })
    }

    fn pooled(&self) -> MutexGuard<'_, Pooled> {
        self.pooled.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn freed(self: &Arc<Self>, cores: &[usize]) {
        let handed = {
            let mut pooled = self.pooled();
            for core in cores {
                pooled.held.remove(core);
            }
            self.handed(&mut pooled)
        };
        for (given, held) in handed {
            let _ = given.send(held);
        }
    }

    fn handed(self: &Arc<Self>, pooled: &mut Pooled) -> Vec<(oneshot::Sender<Held>, Held)> {
        let mut handed = Vec::new();
        while let Some(count) = pooled.waiting.front().map(|waiter| waiter.count) {
            let Some(cores) = chosen(&self.computer, &pooled.held, count) else {
                break;
            };
            let Some(waiter) = pooled.waiting.pop_front() else {
                break;
            };
            pooled.held.extend(cores.iter().copied());
            let pool = self.clone();
            handed.push((waiter.given, Held { cores, pool }));
        }
        handed
    }
}

impl Held {
    pub fn cores(&self) -> &[usize] {
        &self.cores
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.pool.freed(&self.cores);
    }
}

impl Holding {
    pub async fn given(self) -> Result<Held, oneshot::error::RecvError> {
        match self {
            Holding::Given(held) => Ok(held),
            Holding::Waiting(waiting) => waiting.await,
        }
    }
}

pub fn computer() -> Result<Vec<usize>, String> {
    let cores = allowed()?;
    match cores.is_empty() {
        true => Err("the halo may run on no core".to_owned()),
        false => Ok(cores),
    }
}

#[cfg(target_os = "linux")]
fn allowed() -> Result<Vec<usize>, String> {
    let set = rustix::thread::sched_getaffinity(None)
        .map_err(|error| format!("the cores the halo may run on were not read: {error}"))?;
    let cores = 0..rustix::thread::CpuSet::MAX_CPU;
    Ok(cores.filter(|core| set.is_set(*core)).collect())
}

#[cfg(not(target_os = "linux"))]
fn allowed() -> Result<Vec<usize>, String> {
    let count = std::thread::available_parallelism()
        .map_err(|error| format!("the cores of this computer were not read: {error}"))?;
    Ok((0..count.get()).collect())
}

pub fn wanted(workload: &[u8]) -> Result<Option<u32>, String> {
    let asked: Value = serde_json::from_slice(workload)
        .map_err(|error| format!("the run does not read: {error}"))?;
    let count = |cores: &Value| {
        let named = cores.as_u64().and_then(|count| u32::try_from(count).ok());
        named.filter(|count| *count > 0)
    };
    match &asked["cores"] {
        Value::Null => Ok(None),
        cores => count(cores).map(Some).ok_or_else(|| {
            format!("cores is a count of cores above zero or left out, not {cores}")
        }),
    }
}

pub fn held_by(wanted: Option<u32>, computer: usize) -> usize {
    let named = wanted
        .filter(|count| *count > 0)
        .map(|count| count as usize);
    named.map_or(computer, |count| count.min(computer))
}

pub fn chosen(computer: &[usize], held: &BTreeSet<usize>, count: usize) -> Option<Vec<usize>> {
    let free = computer.iter().filter(|core| !held.contains(core)).copied();
    let chosen: Vec<usize> = free.take(count).collect();
    (chosen.len() == count).then_some(chosen)
}

pub fn env(count: usize) -> [(String, OsString); 2] {
    let count = OsString::from(count.to_string());
    [
        ("CARGO_BUILD_JOBS".to_owned(), count.clone()),
        ("RUST_TEST_THREADS".to_owned(), count),
    ]
}

#[cfg(target_os = "linux")]
pub fn pin(command: &mut Command, cores: &[usize]) {
    let mut set = rustix::thread::CpuSet::new();
    for core in cores {
        set.set(*core);
    }
    // SAFETY: the hook makes one syscall on a set built before the fork and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            rustix::thread::sched_setaffinity(None, &set)?;
            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
pub fn pin(command: &mut Command, cores: &[usize]) {
    let _ = (command, cores);
}

#[cfg(test)]
mod tests;
