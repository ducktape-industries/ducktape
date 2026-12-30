//! What this halo did since it started, and when that was, for a program placed here that asks: the runs
//! of each program and what it asked of the halo by each name, the ops they waited to see in a block, its
//! links and the way to its node, and the room on its disk. What it did is told as sums, and a sum of
//! durations with their spread.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use abi::open::{Later, Open};
use abi::role::halo::{HaloCounted, PlacedAsk, PlacedRuns};
use abi::spread::Spread;
use abi::{ProgramId, Refusal, reason};
use halo::Linked;

use super::run::Served;

pub(crate) struct Counting {
    began: SystemTime,
    sums: Mutex<Sums>,
    asks: Arc<Asks>,
}

impl Default for Counting {
    fn default() -> Counting {
        Counting {
            began: SystemTime::now(),
            sums: Mutex::default(),
            asks: Arc::default(),
        }
    }
}

#[derive(Default)]
struct Sums {
    runs: BTreeMap<ProgramId, Ended>,
    landed: u64,
    landing: Duration,
    landing_spread: Spread,
}

#[derive(Clone, Copy, Default)]
struct Ended {
    ended: u64,
    refused: u64,
}

/// What programs asked, by who asked and by the name it asked by.
type ByName = BTreeMap<(ProgramId, String), Asked>;

#[derive(Default)]
struct Asks(Mutex<ByName>);

impl Asks {
    fn held(&self) -> MutexGuard<'_, ByName> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The asks of one name: those that were answered, and since when each other one waits, by its number.
#[derive(Default)]
struct Asked {
    answered: u64,
    refused: u64,
    took: Duration,
    spread: Spread,
    begun: u64,
    waiting: BTreeMap<u64, Instant>,
}

/// Counts what one placed program asks.
#[derive(Clone)]
pub(crate) struct Asker {
    program: ProgramId,
    asks: Arc<Asks>,
}

impl Asker {
    pub(crate) fn asks(&self, name: &str) -> Asking {
        let of = (self.program.clone(), name.to_owned());
        let mut asks = self.asks.held();
        let asked = asks.entry(of.clone()).or_default();
        let (number, since) = (asked.begun, Instant::now());
        asked.begun += 1;
        asked.waiting.insert(number, since);
        drop(asks);
        Asking {
            asks: self.asks.clone(),
            of,
            number,
            since,
        }
    }
}

/// An ask that waits for its answer until it is told that one came, or is let go.
pub(crate) struct Asking {
    asks: Arc<Asks>,
    of: (ProgramId, String),
    number: u64,
    since: Instant,
}

impl Asking {
    pub(crate) fn answered(self, is_refused: bool) {
        let took = self.since.elapsed();
        let mut asks = self.asks.held();
        let asked = asks.entry(self.of.clone()).or_default();
        asked.answered += 1;
        asked.refused += u64::from(is_refused);
        asked.took += took;
        asked.spread.took(took);
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        if let Some(asked) = self.asks.held().get_mut(&self.of) {
            asked.waiting.remove(&self.number);
        }
    }
}

fn micros(took: Duration) -> u64 {
    u64::try_from(took.as_micros()).unwrap_or(u64::MAX)
}

impl Counting {
    fn sums(&self) -> MutexGuard<'_, Sums> {
        self.sums.lock().expect("the sums lock is never poisoned")
    }

    pub(super) fn asker(&self, program: &str) -> Asker {
        Asker {
            program: program.to_owned(),
            asks: self.asks.clone(),
        }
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
        sums.landing_spread.took(took);
    }

    pub(super) fn asked(&self) -> Vec<PlacedAsk> {
        let asks = self.asks.held();
        let asks = asks.iter().map(|((program, ask), asked)| PlacedAsk {
            program: program.clone(),
            ask: ask.clone(),
            answered: asked.answered,
            refused: asked.refused,
            took_us: micros(asked.took),
            waiting: asked.waiting.len() as u64,
            longest_us: (asked.waiting.first_key_value())
                .map_or(0, |(_, since)| micros(since.elapsed())),
            spread: Later(asked.spread.clone()),
        });
        asks.collect()
    }

    pub(super) fn told(&self, served: &Served) -> Result<HaloCounted, Refusal> {
        let space = disk::space(&served.home)
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        let peering = &served.peering;
        let links = peering.connected();
        let carried = served.plane.traffic(None, 0).total;
        let began = self.began.duration_since(UNIX_EPOCH).unwrap_or_default();
        let asks = self.asked().iter().map(Open::of).collect();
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
            landing_us: micros(sums.landing),
            links: links.len() as u64,
            links_relayed: links.iter().filter(|link| is_relayed(link)).count() as u64,
            links_ended: peering.links_ended(),
            disk_free: space.map(|space| space.available),
            began_ms: u64::try_from(began.as_millis()).unwrap_or(u64::MAX),
            asks: Later(Some(asks)),
            links_broken: Later(Some(peering.links_broken())),
            bytes_received: Later(Some(carried.bytes_received)),
            bytes_sent: Later(Some(carried.bytes_sent)),
            round_trip_us: Later((served.round_trip)().map(micros)),
            heads_begun: Later(Some(*served.rejoined.borrow())),
            landing_spread: Later(sums.landing_spread.clone()),
        })
    }
}

fn is_relayed(link: &Linked) -> bool {
    link.path == halo::Path::Relayed
}

#[cfg(test)]
mod tests {
    use abi::spread::bucket_of;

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
        assert_eq!(
            sums.landing_spread.buckets(),
            [(bucket_of(40_000), 1), (bucket_of(60_000), 1)]
        );
    }

    #[test]
    fn an_ask_waits_until_it_is_answered_or_let_go_and_is_summed_only_where_it_was_answered() {
        let counting = Counting::default();
        let (model, egress) = (counting.asker("model"), counting.asker("egress"));
        let first = model.asks("http.next");
        std::thread::sleep(Duration::from_millis(20));
        let second = model.asks("http.next");
        egress.asks("http").answered(true);
        let asks = counting.asked();
        let seen: Vec<_> = (asks.iter())
            .map(|ask| {
                (
                    ask.program.as_str(),
                    ask.ask.as_str(),
                    ask.answered,
                    ask.refused,
                    ask.waiting,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [("egress", "http", 1, 1, 0), ("model", "http.next", 0, 0, 2)]
        );
        assert_eq!((asks[0].longest_us, asks[1].took_us), (0, 0));
        assert!(asks[1].longest_us >= 20_000, "{asks:?}");
        first.answered(false);
        let waits = &counting.asked()[1];
        assert_eq!((waits.answered, waits.refused, waits.waiting), (1, 0, 1));
        assert!(waits.took_us >= 20_000, "{waits:?}");
        assert_eq!(waits.spread.0.buckets(), [(bucket_of(waits.took_us), 1)]);
        drop(second);
        let let_go = &counting.asked()[1];
        assert_eq!(
            (let_go.answered, let_go.waiting, let_go.longest_us),
            (1, 0, 0)
        );
        assert_eq!(let_go.spread, waits.spread);
    }
}
