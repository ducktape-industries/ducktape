//! A CPU list as node.toml or halo-node.toml names one, such as `0-3,8`: the CPUs a setting pins
//! threads to; and the calling thread's own, read and set. A process that pins its first thread keeps
//! the CPUs it started with for the program it becomes.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::sync::OnceLock;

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
        let others: Vec<usize> = usable
            .iter()
            .copied()
            .filter(|cpu| !self.0.contains(cpu))
            .collect();
        match others.is_empty() {
            true => Ok(usable),
            false => Ok(others),
        }
    }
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
