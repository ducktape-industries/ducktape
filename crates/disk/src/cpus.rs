//! The CPUs reserved for storing blocks and those left for computing. A pool places its threads
//! as they start. A job that borrows a thread for the other kind of work gives it back as it was.

#[cfg(all(target_os = "linux", feature = "table"))]
pub use linux::part;

pub fn storing_thread() {
    #[cfg(target_os = "linux")]
    linux::storing_thread();
}

pub fn storing<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "linux")]
    let _here = linux::storing();
    work()
}

pub fn computing<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(target_os = "linux")]
    let _here = linux::computing();
    work()
}

#[cfg(feature = "blocking")]
pub fn spawn_computing<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> tokio::task::JoinHandle<T> {
    tokio::task::spawn_blocking(move || computing(work))
}

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::{Once, OnceLock};

    use rustix::thread::{CpuSet, sched_getaffinity, sched_setaffinity};

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Split {
        storing: CpuSet,
        computing: CpuSet,
    }

    static CPUS: OnceLock<Option<Split>> = OnceLock::new();

    #[cfg(feature = "table")]
    pub fn part(storing: &[usize], computing: &[usize]) -> std::io::Result<()> {
        fn set(cpus: &[usize]) -> std::io::Result<CpuSet> {
            if cpus.is_empty() {
                return Err(std::io::Error::other("a thread needs at least one CPU"));
            }
            let mut set = CpuSet::new();
            for &cpu in cpus {
                if cpu >= CpuSet::MAX_CPU {
                    return Err(std::io::Error::other(format!(
                        "CPU {cpu} is outside the CPU set"
                    )));
                }
                set.set(cpu);
            }
            Ok(set)
        }
        let asked = Split {
            storing: set(storing)?,
            computing: set(computing)?,
        };
        let placed = CPUS.get_or_init(|| fluent31::place_syncs(syncing).then_some(asked));
        match placed {
            Some(split) if *split == asked => Ok(()),
            Some(_) => Err(std::io::Error::other(
                "the process already reserved different CPUs for blocks",
            )),
            None => Err(std::io::Error::other(
                "the process already placed the database's syncs",
            )),
        }
    }

    #[cfg(feature = "table")]
    fn syncing() -> Option<fluent31::SyncGuard> {
        storing().map(|before| Box::new(before) as fluent31::SyncGuard)
    }

    pub(super) fn storing_thread() {
        if let Some(Some(cpus)) = CPUS.get() {
            pin(&cpus.storing);
        }
    }

    pub(super) fn storing() -> Option<Before> {
        enter(&CPUS.get()?.as_ref()?.storing)
    }

    pub(super) fn computing() -> Option<Before> {
        enter(&CPUS.get()?.as_ref()?.computing)
    }

    fn enter(cpus: &CpuSet) -> Option<Before> {
        let current = match sched_getaffinity(None) {
            Ok(current) => current,
            Err(error) => {
                static UNREAD: Once = Once::new();
                UNREAD.call_once(|| {
                    tracing::warn!(target: "ducktape::disk", event = "cpus_unread", %error,
                        "could not read the thread's CPUs; this is the first such failure");
                });
                return None;
            }
        };
        if current == *cpus {
            return None;
        }
        if !pin(cpus) {
            return None;
        }
        Some(Before(current))
    }

    fn pin(cpus: &CpuSet) -> bool {
        if let Err(error) = sched_setaffinity(None, cpus) {
            static UNPLACED: Once = Once::new();
            UNPLACED.call_once(|| {
                tracing::warn!(target: "ducktape::disk", event = "thread_not_placed", %error, ?cpus,
                    "could not place a thread on its CPUs; this is the first such failure");
            });
            return false;
        }
        true
    }

    pub(super) struct Before(CpuSet);

    impl Drop for Before {
        fn drop(&mut self) {
            pin(&self.0);
        }
    }
}
