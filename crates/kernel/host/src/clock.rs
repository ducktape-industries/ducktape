// Where a block's executing went inside its runs: each program's own time and the host's state,
// blob, query and code-loading waits, every instant charged to the innermost owner only.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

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
            | HostOp::BlobHold { .. } => Some(Wait::Blobs),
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
            | HostOp::EmitForeign { .. }
            | HostOp::Replay(_)
            | HostOp::Carry { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inside {
    pub program: Option<(ProgramId, Duration)>,
    pub programs: Duration,
    pub state: Duration,
    pub blobs: Duration,
    pub queries: Duration,
    pub loading: Duration,
    pub parking: Duration,
}

#[derive(Debug, Default)]
pub struct Clock(Mutex<Ticking>);

#[derive(Debug, Default)]
struct Ticking {
    mark: Option<SystemTime>,
    owners: Vec<Owner>,
    spent: BTreeMap<Owner, Duration>,
}

impl Ticking {
    fn charge(&mut self, at: SystemTime) {
        let since = self.mark.replace(at);
        let (Some(since), Some(owner)) = (since, self.owners.last()) else {
            return;
        };
        let spent = at.duration_since(since).unwrap_or_default();
        *self.spent.entry(owner.clone()).or_default() += spent;
    }
}

#[must_use]
pub struct Entered<'a>(&'a Clock);

impl Drop for Entered<'_> {
    fn drop(&mut self) {
        self.0.leave_at(SystemTime::now());
    }
}

impl Clock {
    pub fn enter(&self, owner: Owner) -> Entered<'_> {
        self.enter_at(owner, SystemTime::now());
        Entered(self)
    }

    pub fn enter_at(&self, owner: Owner, at: SystemTime) {
        let mut ticking = self.ticking();
        ticking.charge(at);
        ticking.owners.push(owner);
    }

    pub fn leave_at(&self, at: SystemTime) {
        let mut ticking = self.ticking();
        ticking.charge(at);
        ticking.owners.pop();
    }

    pub fn take(&self) -> Inside {
        let spent = std::mem::take(&mut *self.ticking()).spent;
        let waited = |wait| spent.get(&Owner::Wait(wait)).copied().unwrap_or_default();
        let own: Vec<(&ProgramId, Duration)> = spent
            .iter()
            .filter_map(|(owner, spent)| match owner {
                Owner::Program(program) => Some((program, *spent)),
                Owner::Wait(_) => None,
            })
            .collect();
        let program = own
            .iter()
            .max_by_key(|(_, spent)| *spent)
            .map(|(program, spent)| ((*program).clone(), *spent));
        Inside {
            program,
            programs: own.iter().map(|(_, spent)| *spent).sum(),
            state: waited(Wait::State),
            blobs: waited(Wait::Blobs),
            queries: waited(Wait::Queries),
            loading: waited(Wait::Loading),
            parking: waited(Wait::Parking),
        }
    }

    fn ticking(&self) -> MutexGuard<'_, Ticking> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use abi::HostOp;

    use super::{Clock, Inside, Owner, Wait};

    fn at(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(ms)
    }

    fn program(name: &str) -> Owner {
        Owner::Program(name.to_owned())
    }

    #[test]
    fn each_instant_is_charged_to_the_innermost_owner_only() {
        let clock = Clock::default();
        clock.enter_at(program("harness"), at(0));
        clock.enter_at(Owner::Wait(Wait::State), at(10));
        clock.leave_at(at(40));
        clock.enter_at(Owner::Wait(Wait::Queries), at(50));
        clock.enter_at(program("access"), at(55));
        clock.leave_at(at(75));
        clock.leave_at(at(80));
        clock.leave_at(at(100));
        assert_eq!(
            clock.take(),
            Inside {
                program: Some(("harness".to_owned(), Duration::from_millis(40))),
                programs: Duration::from_millis(60),
                state: Duration::from_millis(30),
                queries: Duration::from_millis(10),
                ..Inside::default()
            }
        );
    }

    #[test]
    fn time_between_runs_is_charged_to_no_one_and_a_take_starts_the_next_block_clean() {
        let clock = Clock::default();
        clock.enter_at(program("chat"), at(0));
        clock.leave_at(at(5));
        clock.enter_at(program("forge"), at(100));
        clock.leave_at(at(103));
        assert_eq!(
            clock.take().program,
            Some(("chat".to_owned(), Duration::from_millis(5)))
        );
        clock.enter_at(Owner::Wait(Wait::Loading), at(200));
        clock.leave_at(at(207));
        clock.enter_at(Owner::Wait(Wait::Parking), at(207));
        clock.leave_at(at(210));
        assert_eq!(
            clock.take(),
            Inside {
                loading: Duration::from_millis(7),
                parking: Duration::from_millis(3),
                ..Inside::default()
            }
        );
    }

    #[test]
    fn an_entered_owner_leaves_when_it_is_dropped() {
        let clock = Clock::default();
        {
            let _entered = clock.enter(program("files"));
        }
        clock.enter_at(Owner::Wait(Wait::Blobs), at(0));
        clock.leave_at(at(9));
        let inside = clock.take();
        assert_eq!(
            inside.program.map(|(program, _)| program),
            Some("files".to_owned())
        );
        assert_eq!(inside.blobs, Duration::from_millis(9));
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
