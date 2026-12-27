// Where a block's executing went inside its runs, by program: its own time and what it waited on
// state, blobs, queries, code loading and parking, every instant charged to the innermost owner only.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use abi::{HostOp, ProgramId};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    Program(ProgramId),
    Wait(Wait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wait {
    State,
    Blobs,
    Queries,
    Loading,
    Parking,
}

impl Wait {
    pub fn of(op: &HostOp) -> Option<Wait> {
        match op {
            HostOp::Get(_)
            | HostOp::Set { .. }
            | HostOp::Delete(_)
            | HostOp::Scan(_)
            | HostOp::CommittedGet(_)
            | HostOp::CommittedScan(_)
            | HostOp::Root(_)
            | HostOp::SetOwned { .. } => Some(Wait::State),
            HostOp::BlobPutAlone { .. }
            | HostOp::BlobGet(_)
            | HostOp::BlobStat(_)
            | HostOp::BlobRead { .. }
            | HostOp::BlobRelease(_)
            | HostOp::BlobPut { .. }
            | HostOp::BlobReleaseLines { .. }
            | HostOp::BlobHold { .. }
            | HostOp::BlobUnread { .. }
            | HostOp::BlobStowed(_)
            | HostOp::BlobStow { .. }
            | HostOp::BlobStowage
            | HostOp::BlobReaders => Some(Wait::Blobs),
            HostOp::Query { .. } | HostOp::Resource { .. } => Some(Wait::Queries),
            HostOp::Emit(_)
            | HostOp::Event(_)
            | HostOp::Output(_)
            | HostOp::Respond(_)
            | HostOp::Crypto(_)
            | HostOp::Await { .. }
            | HostOp::Defer
            | HostOp::Resume { .. }
            | HostOp::Client
            | HostOp::Replay(_)
            | HostOp::Carry { .. } => None,
        }
    }
}

/// One program's runs and their time: its own, and its waits while it was the program running. A
/// query it answers another program is a run, and so is each part of one that parked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    pub runs: u64,
    pub own: Duration,
    pub state: Duration,
    pub blobs: Duration,
    pub queries: Duration,
    pub loading: Duration,
    pub parking: Duration,
}

impl Ran {
    pub fn add(&mut self, other: &Ran) {
        self.runs += other.runs;
        self.own += other.own;
        self.state += other.state;
        self.blobs += other.blobs;
        self.queries += other.queries;
        self.loading += other.loading;
        self.parking += other.parking;
    }

    fn part(&mut self, owner: &Owner) -> &mut Duration {
        match owner {
            Owner::Program(_) => &mut self.own,
            Owner::Wait(Wait::State) => &mut self.state,
            Owner::Wait(Wait::Blobs) => &mut self.blobs,
            Owner::Wait(Wait::Queries) => &mut self.queries,
            Owner::Wait(Wait::Loading) => &mut self.loading,
            Owner::Wait(Wait::Parking) => &mut self.parking,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inside {
    pub programs: BTreeMap<ProgramId, Ran>,
    pub outside_programs: Ran,
}

impl Inside {
    pub fn busiest(&self) -> Option<(&ProgramId, Duration)> {
        self.programs
            .iter()
            .map(|(program, ran)| (program, ran.own))
            .max_by_key(|(_, own)| *own)
    }

    pub fn total(&self) -> Ran {
        let mut total = self.outside_programs.clone();
        for ran in self.programs.values() {
            total.add(ran);
        }
        total
    }
}

#[derive(Debug, Default)]
pub struct Clock(Mutex<Ticking>);

#[derive(Debug, Default)]
struct Ticking {
    mark: Option<Instant>,
    owners: Vec<Owner>,
    inside: Inside,
}

impl Ticking {
    fn charge(&mut self, at: Instant) {
        let since = self.mark.replace(at);
        let (Some(since), Some(owner)) = (since, self.owners.last()) else {
            return;
        };
        let spent = at.duration_since(since);
        let running = self.owners.iter().rev().find_map(|owner| match owner {
            Owner::Program(program) => Some(program),
            Owner::Wait(_) => None,
        });
        let ran = running
            .and_then(|program| self.inside.programs.get_mut(program))
            .unwrap_or(&mut self.inside.outside_programs);
        *ran.part(owner) += spent;
    }
}

#[must_use]
pub struct Entered<'a>(&'a Clock);

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.0.leave_at(Instant::now());
    }
}

impl Clock {
    pub fn enter(&self, owner: Owner) -> Entered<'_> {
        self.enter_at(owner, Instant::now());
        Entered(self)
    }

    pub fn enter_at(&self, owner: Owner, at: Instant) {
        let mut ticking = self.ticking();
        ticking.charge(at);
        if let Owner::Program(program) = &owner {
            let programs = &mut ticking.inside.programs;
            programs.entry(program.clone()).or_default().runs += 1;
        }
        ticking.owners.push(owner);
    }

    pub fn leave_at(&self, at: Instant) {
        let mut ticking = self.ticking();
        ticking.charge(at);
        ticking.owners.pop();
    }

    pub fn take(&self) -> Inside {
        std::mem::take(&mut *self.ticking()).inside
    }

    fn ticking(&self) -> MutexGuard<'_, Ticking> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use abi::HostOp;

    use super::{Clock, Inside, Owner, Ran, Wait};

    fn a_block() -> impl Fn(u64) -> Instant {
        let began = Instant::now();
        move |ms| began + Duration::from_millis(ms)
    }

    fn program(name: &str) -> Owner {
        Owner::Program(name.to_owned())
    }

    #[test]
    fn each_instant_is_charged_to_the_innermost_owner_only() {
        let (clock, at) = (Clock::default(), a_block());
        clock.enter_at(program("harness"), at(0));
        clock.enter_at(Owner::Wait(Wait::State), at(10));
        clock.leave_at(at(40));
        clock.enter_at(Owner::Wait(Wait::Queries), at(50));
        clock.enter_at(program("access"), at(55));
        clock.enter_at(Owner::Wait(Wait::State), at(60));
        clock.leave_at(at(67));
        clock.leave_at(at(75));
        clock.leave_at(at(80));
        clock.leave_at(at(100));
        let inside = clock.take();
        let harness = Ran {
            runs: 1,
            own: Duration::from_millis(40),
            state: Duration::from_millis(30),
            queries: Duration::from_millis(10),
            ..Ran::default()
        };
        let access = Ran {
            runs: 1,
            own: Duration::from_millis(13),
            state: Duration::from_millis(7),
            ..Ran::default()
        };
        assert_eq!(
            inside,
            Inside {
                programs: BTreeMap::from([
                    ("access".to_owned(), access),
                    ("harness".to_owned(), harness),
                ]),
                ..Inside::default()
            }
        );
        assert_eq!(
            inside.busiest(),
            Some((&"harness".to_owned(), Duration::from_millis(40)))
        );
        assert_eq!(
            inside.total(),
            Ran {
                runs: 2,
                own: Duration::from_millis(53),
                state: Duration::from_millis(37),
                queries: Duration::from_millis(10),
                ..Ran::default()
            }
        );
    }

    #[test]
    fn time_between_runs_is_charged_to_no_one_and_a_take_starts_the_next_block_clean() {
        let (clock, at) = (Clock::default(), a_block());
        clock.enter_at(program("chat"), at(0));
        clock.leave_at(at(5));
        clock.enter_at(program("forge"), at(100));
        clock.leave_at(at(103));
        assert_eq!(
            clock.take().busiest(),
            Some((&"chat".to_owned(), Duration::from_millis(5)))
        );
        clock.enter_at(Owner::Wait(Wait::Loading), at(200));
        clock.leave_at(at(207));
        clock.enter_at(Owner::Wait(Wait::Parking), at(207));
        clock.leave_at(at(210));
        assert_eq!(
            clock.take(),
            Inside {
                outside_programs: Ran {
                    loading: Duration::from_millis(7),
                    parking: Duration::from_millis(3),
                    ..Ran::default()
                },
                ..Inside::default()
            }
        );
    }

    #[test]
    fn an_entered_owner_leaves_when_it_is_dropped() {
        let (clock, at) = (Clock::default(), a_block());
        {
            let _entered = clock.enter(program("files"));
        }
        clock.enter_at(Owner::Wait(Wait::Blobs), at(0));
        clock.leave_at(at(9));
        let inside = clock.take();
        assert_eq!(
            inside.busiest().map(|(program, _)| program.as_str()),
            Some("files")
        );
        assert_eq!(inside.outside_programs.blobs, Duration::from_millis(9));
    }

    #[test]
    fn a_host_op_waits_on_what_it_reads_or_writes_and_any_other_stays_the_programs() {
        assert_eq!(Wait::of(&HostOp::Get(Vec::new())), Some(Wait::State));
        assert_eq!(Wait::of(&HostOp::Delete(Vec::new())), Some(Wait::State));
        assert_eq!(
            Wait::of(&HostOp::BlobReleaseLines { prefix: Vec::new() }),
            Some(Wait::Blobs)
        );
        assert_eq!(
            Wait::of(&HostOp::Query {
                program: "files".to_owned(),
                request: Vec::new(),
            }),
            Some(Wait::Queries)
        );
        assert_eq!(Wait::of(&HostOp::Output(Vec::new())), None);
    }
}
