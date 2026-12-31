//! What this halo did since it started, and when that was, for a program placed here that asks: the runs
//! of each program and what it asked of the halo by each name, the ops they waited to see in a block, its
//! links and the way to its node, and the room on its disk. What it did is told as sums, and a sum of
//! durations with their spread. What programs did is kept by program, and one is told what the others did
//! only where it has `Capability::Counts`.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use abi::open::{Later, Open};
use abi::role::halo::{Capability, HaloCounted, PlacedAsk, PlacedRuns};
use abi::spread::Spread;
use abi::{ProgramId, Refusal, reason};
use halo::Linked;
use memory::Memory;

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
    landings: BTreeMap<ProgramId, Landings>,
}

#[derive(Clone, Copy, Default)]
struct Ended {
    ended: u64,
    refused: u64,
}

/// The ops seen in a block, and how long they took to be.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Landings {
    landed: u64,
    took: Duration,
    spread: Spread,
}

/// Whose doings a program is told.
#[derive(Clone, Copy)]
pub(crate) enum Whose<'p> {
    Everyones,
    Its(&'p str),
}

impl<'p> Whose<'p> {
    /// Whose doings `program` is told, by what it is granted here.
    pub(super) fn told_to(program: &'p str, grants: &[Capability]) -> Whose<'p> {
        match grants.contains(&Capability::Counts) {
            true => Whose::Everyones,
            false => Whose::Its(program),
        }
    }

    fn has(self, program: &str) -> bool {
        match self {
            Whose::Everyones => true,
            Whose::Its(own) => own == program,
        }
    }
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

    pub(super) fn landed(&self, program: &str, took: Duration) {
        let mut sums = self.sums();
        let landings = sums.landings.entry(program.to_owned()).or_default();
        landings.landed += 1;
        landings.took += took;
        landings.spread.took(took);
    }

    fn runs(&self, whose: Whose<'_>) -> Vec<PlacedRuns> {
        let sums = self.sums();
        let runs = sums.runs.iter().filter(|(program, _)| whose.has(program));
        runs.map(|(program, Ended { ended, refused })| PlacedRuns {
            program: program.clone(),
            ended: *ended,
            refused: *refused,
        })
        .collect()
    }

    fn landings(&self, whose: Whose<'_>) -> Landings {
        let sums = self.sums();
        let landings = (sums.landings.iter()).filter(|(program, _)| whose.has(program));
        landings.fold(Landings::default(), |mut all, (_, landings)| {
            all.landed += landings.landed;
            all.took += landings.took;
            all.spread.add(&landings.spread);
            all
        })
    }

    pub(super) fn asked(&self, whose: Whose<'_>) -> Vec<PlacedAsk> {
        let asks = self.asks.held();
        let asks = asks.iter().filter(|((program, _), _)| whose.has(program));
        let asks = asks.map(|((program, ask), asked)| PlacedAsk {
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

    pub(super) fn told(&self, served: &Served, whose: Whose<'_>) -> Result<HaloCounted, Refusal> {
        let space = disk::space(&served.home)
            .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?;
        let peering = &served.peering;
        let links = peering.connected();
        let carried = match whose {
            Whose::Everyones => Some(served.plane.traffic(None, 0).total),
            Whose::Its(_) => None,
        };
        let mut memory = of_its_process(whose, served.in_app);
        let began = self.began.duration_since(UNIX_EPOCH).unwrap_or_default();
        let asks = self.asked(whose).iter().map(Open::of).collect();
        let landings = self.landings(whose);
        Ok(HaloCounted {
            runs: self.runs(whose),
            landed: landings.landed,
            landing_us: micros(landings.took),
            links: links.len() as u64,
            links_relayed: links.iter().filter(|link| is_relayed(link)).count() as u64,
            links_ended: peering.links_ended(),
            disk_free: space.map(|space| space.available),
            began_ms: u64::try_from(began.as_millis()).unwrap_or(u64::MAX),
            asks: Later(Some(asks)),
            links_broken: Later(Some(peering.links_broken())),
            bytes_received: Later(carried.as_ref().map(|carried| carried.bytes_received)),
            bytes_sent: Later(carried.as_ref().map(|carried| carried.bytes_sent)),
            round_trip_us: Later((served.round_trip)().map(micros)),
            heads_begun: Later(Some(*served.rejoined.borrow())),
            landing_spread: Later(landings.spread),
            memory_used: Later(memory.as_mut().and_then(Memory::used)),
            memory_left: Later(memory.as_mut().and_then(Memory::left)),
        })
    }
}

/// All that is placed here runs in one process, so its memory is told as the doings of them all are. In
/// an app it is the app's.
fn of_its_process(whose: Whose<'_>, in_app: bool) -> Option<Memory> {
    match whose {
        Whose::Everyones if !in_app => Some(Memory::default()),
        Whose::Everyones | Whose::Its(_) => None,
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
    fn a_program_is_told_what_it_did_itself_and_with_counts_what_every_program_here_did() {
        let counting = Counting::default();
        for (program, is_refused) in [("model", false), ("model", true), ("egress", false)] {
            counting.ran(program, is_refused);
            counting.asker(program).asks("http").answered(is_refused);
        }
        for (program, ms) in [("model", 40), ("egress", 60)] {
            counting.landed(program, Duration::from_millis(ms));
        }
        let told = |program, grants: &[Capability]| {
            let whose = Whose::told_to(program, grants);
            let runs = counting.runs(whose).into_iter();
            let runs = runs.map(|runs| (runs.program, runs.ended, runs.refused));
            let asks = counting.asked(whose).into_iter();
            let asks = asks.map(|ask| (ask.program, ask.answered, ask.refused));
            let landings = counting.landings(whose);
            let spread = landings.spread.buckets().to_vec();
            let landings = (landings.landed, landings.took.as_millis(), spread);
            (runs.collect::<Vec<_>>(), asks.collect::<Vec<_>>(), landings)
        };
        let of = |program: &str, ended, refused| (program.to_owned(), ended, refused);
        let (short, long) = ((bucket_of(40_000), 1), (bucket_of(60_000), 1));

        let egress = vec![of("egress", 1, 0)];
        let its = (egress.clone(), egress, (1, 60, vec![long]));
        assert_eq!(told("egress", &[Capability::Submit]), its);

        let each = vec![of("egress", 1, 0), of("model", 2, 1)];
        let everyones = (each.clone(), each, (2, 100, vec![short, long]));
        assert_eq!(told("egress", &[Capability::Counts]), everyones);

        let nothing = (Vec::new(), Vec::new(), (0, 0, Vec::new()));
        assert_eq!(told("compute", &[]), nothing);
    }

    #[test]
    fn the_memory_of_a_halo_is_told_with_counts_alone_and_never_that_of_an_app_it_runs_in() {
        let told = |grants: &[Capability], in_app| {
            of_its_process(Whose::told_to("metrics", grants), in_app).is_some()
        };
        assert!(told(&[Capability::Counts], false));
        assert!(!told(&[Capability::Counts], true));
        assert!(!told(&[Capability::Submit], false));
    }

    #[test]
    fn an_ask_waits_until_it_is_answered_or_let_go_and_is_summed_only_where_it_was_answered() {
        let counting = Counting::default();
        let (model, egress) = (counting.asker("model"), counting.asker("egress"));
        let first = model.asks("http.next");
        std::thread::sleep(Duration::from_millis(20));
        let second = model.asks("http.next");
        egress.asks("http").answered(true);
        let asks = counting.asked(Whose::Everyones);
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
        let waits = &counting.asked(Whose::Everyones)[1];
        assert_eq!((waits.answered, waits.refused, waits.waiting), (1, 0, 1));
        assert!(waits.took_us >= 20_000, "{waits:?}");
        assert_eq!(waits.spread.0.buckets(), [(bucket_of(waits.took_us), 1)]);
        drop(second);
        let let_go = &counting.asked(Whose::Everyones)[1];
        assert_eq!(
            (let_go.answered, let_go.waiting, let_go.longest_us),
            (1, 0, 0)
        );
        assert_eq!(let_go.spread, waits.spread);
    }
}
