//! A CPU list as node.toml or halo-node.toml names one, such as `0-3,8`: the CPUs a setting pins
//! threads to, and the CPUs it leaves to other threads; and the calling thread's own, read and set. A
//! process that pins its first thread keeps the CPUs it started with for the program it becomes.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::OnceLock;

const TOPOLOGY: &str = "/sys/devices/system/cpu";

static STARTED_WITH: OnceLock<Vec<usize>> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CpuList(Vec<usize>);

impl CpuList {
    pub fn of(cpus: Vec<usize>) -> CpuList {
        CpuList(cpus)
    }

    pub fn parse(text: &str) -> Result<CpuList, String> {
        let mut cpus = BTreeSet::new();
        for part in text.split(',') {
            let part = part.trim();
            let (first, last) = part.split_once('-').unwrap_or((part, part));
            let cpu = |end: &str| {
                end.trim()
                    .parse::<usize>()
                    .map_err(|_| format!("{part:?} is not a CPU or a range of CPUs such as 0-5"))
            };
            let (first, last) = (cpu(first)?, cpu(last)?);
            if first > last {
                return Err(format!("{part:?} runs from a higher CPU to a lower one"));
            }
            let past = past_every_cpu()?;
            if last >= past {
                return Err(format!(
                    "{part:?} names CPU {last}, past the {past} CPUs a CPU set holds"
                ));
            }
            cpus.extend(first..=last);
        }
        Ok(CpuList(cpus.into_iter().collect()))
    }

    pub fn cpus(&self) -> &[usize] {
        &self.0
    }

    pub fn others(&self) -> io::Result<Vec<usize>> {
        let usable = usable()?;
        Ok(left(&usable, &self.0).unwrap_or(usable))
    }

    /// The CPUs this process may use on the cores this list takes no thread of, since the threads of
    /// one core slow each other; the `others` where it takes one of every core.
    pub fn on_other_cores(&self) -> io::Result<Vec<usize>> {
        Ok(self.apart(usable()?, Path::new(TOPOLOGY)))
    }

    fn apart(&self, usable: Vec<usize>, topology: &Path) -> Vec<usize> {
        let cores: Vec<usize> = self
            .0
            .iter()
            .flat_map(|cpu| core_of(*cpu, topology))
            .collect();
        left(&usable, &cores)
            .or_else(|| left(&usable, &self.0))
            .unwrap_or(usable)
    }
}

fn left(usable: &[usize], taken: &[usize]) -> Option<Vec<usize>> {
    let left: Vec<usize> = usable
        .iter()
        .copied()
        .filter(|cpu| !taken.contains(cpu))
        .collect();
    (!left.is_empty()).then_some(left)
}

/// Every CPU that is a thread of `cpu`'s core, as Linux lists them, or `cpu` alone where nothing
/// lists any.
fn core_of(cpu: usize, topology: &Path) -> Vec<usize> {
    let threads = topology.join(format!("cpu{cpu}/topology/thread_siblings_list"));
    std::fs::read_to_string(threads)
        .ok()
        .and_then(|listed| CpuList::parse(&listed).ok())
        .map_or_else(|| vec![cpu], |core| core.0)
}

impl fmt::Display for CpuList {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let named: Vec<String> = self.0.iter().map(usize::to_string).collect();
        write!(f, "{}", named.join(","))
    }
}

/// Pins this process's first thread to `cpus`, and with it every thread it starts.
pub fn pin_first(cpus: &[usize]) -> io::Result<()> {
    let started_with = usable()?;
    STARTED_WITH.get_or_init(|| started_with);
    pin(cpus)
}

/// Gives this thread back the CPUs the process started with, since a program it becomes starts with
/// the thread's own.
pub(crate) fn unpin_first() -> io::Result<()> {
    STARTED_WITH.get().map_or(Ok(()), |cpus| pin(cpus))
}

#[cfg(target_os = "linux")]
pub fn usable() -> io::Result<Vec<usize>> {
    use rustix::thread::{CpuSet, sched_getaffinity};
    let allowed = sched_getaffinity(None)?;
    Ok((0..CpuSet::MAX_CPU)
        .filter(|cpu| allowed.is_set(*cpu))
        .collect())
}

#[cfg(target_os = "linux")]
pub fn pin(cpus: &[usize]) -> io::Result<()> {
    use rustix::thread::{CpuSet, sched_setaffinity};
    let mut set = CpuSet::new();
    for cpu in cpus {
        set.set(*cpu);
    }
    Ok(sched_setaffinity(None, &set)?)
}

#[cfg(not(target_os = "linux"))]
pub fn usable() -> io::Result<Vec<usize>> {
    Ok((0..std::thread::available_parallelism()?.get()).collect())
}

#[cfg(not(target_os = "linux"))]
pub fn pin(_: &[usize]) -> io::Result<()> {
    Ok(())
}

#[cfg(target_os = "linux")]
fn past_every_cpu() -> Result<usize, String> {
    Ok(rustix::thread::CpuSet::MAX_CPU)
}

#[cfg(not(target_os = "linux"))]
fn past_every_cpu() -> Result<usize, String> {
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cpu_list_reads_cpus_and_ranges_in_order_without_repeats() {
        let list = CpuList::parse("8, 0-3,2").unwrap();
        assert_eq!(list.cpus(), &[0, 1, 2, 3, 8]);
        for refused in ["", "a", "3-1", "0-", "-2", "1,,2"] {
            assert!(CpuList::parse(refused).is_err(), "{refused:?}");
        }
        assert_eq!(CpuList::parse(&list.to_string()).unwrap(), list);
    }

    #[test]
    fn the_others_are_every_cpu_a_list_leaves_or_all_where_it_leaves_none() {
        let all = usable().unwrap();
        assert_eq!(CpuList::of(all.clone()).others().unwrap(), all);
        let rest: Vec<usize> = all[1..].to_vec();
        let left = if rest.is_empty() { all.clone() } else { rest };
        assert_eq!(CpuList::of(vec![all[0]]).others().unwrap(), left);
    }

    #[test]
    fn a_second_thread_of_a_listed_core_is_left_out_while_another_core_is_left() {
        let topology = tempfile::tempdir().unwrap();
        for (cpu, core) in [(0, "0,2\n"), (1, "1,3\n"), (2, "0,2\n"), (3, "1,3\n")] {
            let folder = topology.path().join(format!("cpu{cpu}/topology"));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("thread_siblings_list"), core).unwrap();
        }
        let left_by = |block: &[usize], usable: &[usize]| {
            CpuList::of(block.to_vec()).apart(usable.to_vec(), topology.path())
        };
        assert_eq!(left_by(&[0], &[0, 1, 2, 3]), [1, 3]);
        assert_eq!(left_by(&[0], &[0, 2]), [2], "no other core is usable");
        assert_eq!(left_by(&[0, 1], &[0, 1, 2, 3]), [2, 3]);
        assert_eq!(left_by(&[0, 1, 2, 3], &[0, 1, 2, 3]), [0, 1, 2, 3]);
    }

    #[test]
    fn a_computer_that_lists_no_threads_leaves_every_cpu_a_list_does() {
        let bare = tempfile::tempdir().unwrap();
        let left = CpuList::of(vec![0]).apart(vec![0, 1, 2, 3], bare.path());
        assert_eq!(left, [1, 2, 3]);
    }

    #[test]
    fn a_cpu_no_cpu_set_holds_is_refused_before_any_range_is_counted_out() {
        let past = past_every_cpu().unwrap();
        let refusal = CpuList::parse(&format!("0-{past}")).unwrap_err();
        assert!(refusal.contains(&format!("CPU {past}")), "{refusal}");
        assert!(CpuList::parse("0-4000000000").is_err());
        assert_eq!(
            CpuList::parse(&format!("{}", past - 1)).unwrap().cpus(),
            &[past - 1]
        );
    }
}
