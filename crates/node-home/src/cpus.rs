//! A CPU list as node.toml names one, such as `0-3,8`: the CPUs a setting pins threads to.

use std::collections::BTreeSet;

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
