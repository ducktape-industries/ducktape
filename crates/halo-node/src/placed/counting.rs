//! What this halo did since it started, and when that was, as sums, for a program placed here that asks:
//! the runs of each program, the ops they waited to see in a block, its links and the room on its disk.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use abi::role::halo::{HaloCounted, PlacedRuns};
use abi::{ProgramId, Refusal, reason};
use halo::{Linked, Peering};

pub(crate) struct Counting {
    began: SystemTime,
    sums: Mutex<Sums>,
}

impl Default for Counting {
    fn default() -> Counting {
        Counting {
            began: SystemTime::now(),
            sums: Mutex::default(),
        }
    }
}

#[derive(Default)]
struct Sums {
    runs: BTreeMap<ProgramId, Ended>,
    landed: u64,
    landing: Duration,
}

#[derive(Clone, Copy, Default)]
struct Ended {
    ended: u64,
    refused: u64,
}

impl Counting {
    fn sums(&self) -> MutexGuard<'_, Sums> {
        self.sums.lock().expect("the sums lock is never poisoned")
    }

    pub(super) fn ran(&self, program: &str, is_refused: bool) {
        let mut sums = self.sums();
        let runs = sums.runs.entry(program.to_owned()).or_default();
        runs.ended += 1;
        runs.refused += u64::from(is_refused);
    }

    pub(super) fn landed(&self, took: Duration) {
        let mut sums = self.sums();
        sums.landed += 1;
        sums.landing += took;
    }

    pub(super) fn told(&self, peering: &Peering, home: &Path) -> Result<HaloCounted, Refusal> {
        let space = disk::space(home)
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        let links = peering.connected();
        let began = self.began.duration_since(UNIX_EPOCH).unwrap_or_default();
        let sums = self.sums();
        let runs = sums.runs.iter();
        Ok(HaloCounted {
            runs: runs
                .map(|(program, Ended { ended, refused })| PlacedRuns {
                    program: program.clone(),
                    ended: *ended,
                    refused: *refused,
                })
                .collect(),
            landed: sums.landed,
            landing_us: u64::try_from(sums.landing.as_micros()).unwrap_or(u64::MAX),
            links: links.len() as u64,
            links_relayed: links.iter().filter(|link| is_relayed(link)).count() as u64,
            links_ended: peering.links_ended(),
            disk_free: space.map(|space| space.available),
            began_ms: u64::try_from(began.as_millis()).unwrap_or(u64::MAX),
        })
    }
}

fn is_relayed(link: &Linked) -> bool {
    link.path == halo::Path::Relayed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_add_up_by_program_and_landings_as_one() {
        let counting = Counting::default();
        for (program, is_refused) in [("model", false), ("model", true), ("egress", false)] {
            counting.ran(program, is_refused);
        }
        for ms in [40, 60] {
            counting.landed(Duration::from_millis(ms));
        }
        let sums = counting.sums();
        let runs: Vec<_> = (sums.runs.iter())
            .map(|(program, runs)| (program.as_str(), runs.ended, runs.refused))
            .collect();
        assert_eq!(runs, [("egress", 1, 0), ("model", 2, 1)]);
        assert_eq!((sums.landed, sums.landing.as_millis()), (2, 100));
    }
}
