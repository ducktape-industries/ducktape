//! The CPUs halo-node.toml's `run_cpus` sets apart for what the halo runs: refused as the halo starts
//! where this computer keeps the halo from one, and left by a halo that is a process of its own.
use node_home::CpuList;

use crate::{Error, Result};

#[cfg(target_os = "linux")]
pub(crate) fn permitted(runs: CpuList) -> Result<CpuList> {
    let pinned = || node_home::cpus::pin(runs.cpus()).and_then(|()| node_home::cpus::usable());
    let given = std::thread::scope(|scope| scope.spawn(pinned).join());
    let given = given.ok().and_then(std::io::Result::ok).unwrap_or_default();
    let kept_from = (runs.cpus().iter().copied()).find(|cpu| !given.contains(cpu));
    match kept_from {
        None => Ok(runs),
        Some(cpu) => Err(Error::Setup(format!(
            "run_cpus in halo-node.toml names CPU {cpu}, which this computer does not let the halo use"
        ))),
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn permitted(_: CpuList) -> Result<CpuList> {
    Err(Error::Setup(
        "run_cpus in halo-node.toml sets the CPUs a run takes, which only Linux lets a process do"
            .to_owned(),
    ))
}

pub(crate) fn leave_to(runs: &CpuList) -> std::io::Result<()> {
    node_home::cpus::pin_first(&runs.others()?)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use node_home::cpus::usable;

    use super::*;

    fn on_a_thread_of_its_own<T: Send>(work: impl FnOnce() -> T + Send) -> T {
        std::thread::scope(|scope| scope.spawn(work).join().unwrap())
    }

    #[test]
    fn a_halo_leaves_the_run_cpus_and_every_thread_it_starts_then_leaves_them_too() {
        let all = usable().unwrap();
        let runs = CpuList::of(vec![all[0]]);
        let others = runs.others().unwrap();
        let (own, started) = on_a_thread_of_its_own(|| {
            leave_to(&runs).unwrap();
            (
                usable().unwrap(),
                on_a_thread_of_its_own(|| usable().unwrap()),
            )
        });
        assert_eq!((own, started), (others.clone(), others));
    }

    #[test]
    fn the_run_cpus_stand_though_the_halo_itself_was_started_off_them() {
        let all = usable().unwrap();
        let runs = CpuList::of(vec![all[0]]);
        let kept = on_a_thread_of_its_own(|| {
            leave_to(&runs).unwrap();
            permitted(runs.clone())
        });
        assert_eq!(kept.unwrap(), runs);
        assert_eq!(
            usable().unwrap(),
            all,
            "asking moves no thread of the halo's"
        );
    }

    #[test]
    fn a_run_cpu_this_computer_does_not_have_is_refused_by_its_number() {
        let first = usable().unwrap()[0];
        for named in ["1023".to_owned(), format!("{first},1023")] {
            let refused = permitted(CpuList::parse(&named).unwrap()).unwrap_err();
            assert!(refused.to_string().contains("CPU 1023,"), "{refused}");
        }
    }
}
