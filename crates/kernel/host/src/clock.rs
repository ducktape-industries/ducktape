// Where a block's executing went: each program's runs by what it was called for, with its own time and
// what it waited on, every instant charged to the innermost owner only; the frames those runs came in;
// the questions programs were asked; and the rows they read.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use abi::spread::Spread;
use abi::{HostOp, ProgramCall, ProgramId, Purpose};

/// A program, and what it is called for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Work {
    pub program: ProgramId,
    pub purpose: Purpose,
}

impl Work {
    pub(crate) fn query(program: &str, request: &[u8]) -> Work {
        Work {
            program: program.to_owned(),
            purpose: Purpose::query(request),
        }
    }

    pub fn of(program: &str, call: &ProgramCall) -> Work {
        Work {
            program: program.to_owned(),
            purpose: call.purpose(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    Run(Work),
    Wait(Wait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Wait {
    State,
    Blobs,
    Queries,
    Loading,
    Parking,
    Instances,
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

/// Runs and their time: their own, and their waits while they were what ran. A query a program answers
/// another is a run, and so is each part of one that parked. `refused` are the runs that answered a
/// refusal or faulted, `instances` is what making and dropping the instance each ran in took, and
/// `spread` how long each run took, all of that together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ran {
    pub runs: u64,
    pub refused: u64,
    pub own: Duration,
    pub state: Duration,
    pub blobs: Duration,
    pub queries: Duration,
    pub loading: Duration,
    pub parking: Duration,
    pub instances: Duration,
    pub spread: Spread,
}

impl Ran {
    pub fn add(&mut self, other: &Ran) {
        self.runs += other.runs;
        self.refused += other.refused;
        self.own += other.own;
        self.state += other.state;
        self.blobs += other.blobs;
        self.queries += other.queries;
        self.loading += other.loading;
        self.parking += other.parking;
        self.instances += other.instances;
        self.spread.add(&other.spread);
    }

    pub fn total(&self) -> Duration {
        let waited = self.state + self.blobs + self.queries + self.loading + self.parking;
        self.own + self.instances + waited
    }

    fn part(&mut self, owner: &Owner) -> &mut Duration {
        match owner {
            Owner::Run(_) => &mut self.own,
            Owner::Wait(Wait::State) => &mut self.state,
            Owner::Wait(Wait::Blobs) => &mut self.blobs,
            Owner::Wait(Wait::Queries) => &mut self.queries,
            Owner::Wait(Wait::Loading) => &mut self.loading,
            Owner::Wait(Wait::Parking) => &mut self.parking,
            Owner::Wait(Wait::Instances) => &mut self.instances,
        }
    }
}

/// How a frame came to a block: signed and sent, booked with the scheduler, as a hook told what the
/// block's frames did, or owed by one before it, as an answer or a reply is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Came {
    Sent,
    Booked,
    Hook,
    Owed,
}

/// Frames of one kind, and their time: what one leaves owed is a frame of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Framed {
    pub frames: u64,
    pub spent: Duration,
    pub spread: Spread,
}

impl Framed {
    pub fn add(&mut self, other: &Framed) {
        self.frames += other.frames;
        self.spent += other.spent;
        self.spread.add(&other.spread);
    }
}

/// A question, by the program that runs as it is asked; none where the kernel asks between runs.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Question {
    pub by: Option<ProgramId>,
    pub of: Work,
}

/// How an asking was answered: by a run, by what the block kept of the same question, or by a run
/// although the block had asked it before, since what the answer stood on moved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Given {
    First,
    Again,
    Anew,
}

/// The askings of one question, and how many of them the block had asked before.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    pub asked: u64,
    pub again: u64,
    pub anew: u64,
    pub spent: Duration,
    pub spread: Spread,
}

impl Asked {
    pub fn add(&mut self, other: &Asked) {
        self.asked += other.asked;
        self.again += other.again;
        self.anew += other.anew;
        self.spent += other.spent;
        self.spread.add(&other.spread);
    }
}

/// A read a program asked for: one key, or a scan from it and the rows it gave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Read {
    Get(Vec<u8>),
    Scan { from: Vec<u8>, rows: u64 },
}

impl Read {
    pub fn key(&self) -> &[u8] {
        match self {
            Read::Get(key) | Read::Scan { from: key, .. } => key,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inside {
    pub runs: BTreeMap<Work, Ran>,
    pub outside_programs: Ran,
    pub frames: BTreeMap<(Came, Work), Framed>,
    pub questions: BTreeMap<Question, Asked>,
    pub reads: BTreeMap<ProgramId, Vec<Read>>,
}

impl Inside {
    pub fn programs(&self) -> BTreeMap<&ProgramId, Ran> {
        let mut programs: BTreeMap<&ProgramId, Ran> = BTreeMap::new();
        for (work, ran) in &self.runs {
            programs.entry(&work.program).or_default().add(ran);
        }
        programs
    }

    pub fn busiest(&self) -> Option<(&ProgramId, Duration)> {
        self.programs()
            .into_iter()
            .map(|(program, ran)| (program, ran.own))
            .max_by_key(|(_, own)| *own)
    }

    pub fn total(&self) -> Ran {
        let mut total = self.outside_programs.clone();
        for ran in self.runs.values() {
            total.add(ran);
        }
        total
    }
}

#[derive(Debug, Default)]
pub struct Clock(Mutex<Ticking>);

/// `took` is what each run among the owners took so far, the innermost last.
#[derive(Debug, Default)]
struct Ticking {
    mark: Option<Instant>,
    owners: Vec<Owner>,
    took: Vec<Duration>,
    inside: Inside,
}

impl Ticking {
    fn charge(&mut self, at: Instant) {
        let since = self.mark.replace(at);
        let (Some(since), Some(owner)) = (since, self.owners.last()) else {
            return;
        };
        let spent = at.duration_since(since);
        let ran = running(&self.owners)
            .and_then(|work| self.inside.runs.get_mut(work))
            .unwrap_or(&mut self.inside.outside_programs);
        *ran.part(owner) += spent;
        if let Some(took) = self.took.last_mut() {
            *took += spent;
        }
    }
}

fn running(owners: &[Owner]) -> Option<&Work> {
    owners.iter().rev().find_map(|owner| match owner {
        Owner::Run(work) => Some(work),
        Owner::Wait(_) => None,
    })
}

/// A question from when it is asked until it is answered.
#[must_use]
pub struct Asking<'a> {
    clock: &'a Clock,
    of: Work,
    began: Instant,
}

pub fn answered(asking: Option<Asking>, given: Given) {
    if let Some(Asking { clock, of, began }) = asking {
        clock.asked(of, given, began.elapsed());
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
        if let Owner::Run(work) = &owner {
            ticking.inside.runs.entry(work.clone()).or_default().runs += 1;
            ticking.took.push(Duration::ZERO);
        }
        ticking.owners.push(owner);
    }

    pub fn leave_at(&self, at: Instant) {
        let mut ticking = self.ticking();
        ticking.charge(at);
        if let Some(Owner::Run(work)) = ticking.owners.pop() {
            let took = ticking.took.pop().unwrap_or_default();
            let ran = ticking.inside.runs.entry(work).or_default();
            ran.spread.took(took);
        }
    }

    pub fn refused(&self, work: Work) {
        self.ticking().inside.runs.entry(work).or_default().refused += 1;
    }

    pub fn framed(&self, came: Came, work: Work, spent: Duration) {
        let mut ticking = self.ticking();
        let framed = ticking.inside.frames.entry((came, work)).or_default();
        framed.frames += 1;
        framed.spent += spent;
        framed.spread.took(spent);
    }

    pub fn asking(&self, of: Work) -> Asking<'_> {
        Asking {
            clock: self,
            of,
            began: Instant::now(),
        }
    }

    pub fn asked(&self, of: Work, given: Given, spent: Duration) {
        let mut ticking = self.ticking();
        let by = running(&ticking.owners).map(|work| work.program.clone());
        let question = Question { by, of };
        let asked = ticking.inside.questions.entry(question).or_default();
        asked.asked += 1;
        asked.again += u64::from(given == Given::Again);
        asked.anew += u64::from(given == Given::Anew);
        asked.spent += spent;
        asked.spread.took(spent);
    }

    pub fn read(&self, read: Read) {
        let ticking = &mut *self.ticking();
        let Some(work) = running(&ticking.owners) else {
            return;
        };
        match ticking.inside.reads.get_mut(&work.program) {
            Some(reads) => reads.push(read),
            None => {
                let program = work.program.clone();
                ticking.inside.reads.insert(program, vec![read]);
            }
        }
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

    use abi::spread::Spread;
    use abi::{HostOp, Purpose};

    use super::{
        Asked, Came, Clock, Framed, Given, Inside, Owner, Question, Ran, Read, Wait, Work,
    };

    fn a_block() -> impl Fn(u64) -> Instant {
        let began = Instant::now();
        move |ms| began + Duration::from_millis(ms)
    }

    fn spread(took_ms: &[u64]) -> Spread {
        let mut spread = Spread::default();
        for ms in took_ms {
            spread.took(Duration::from_millis(*ms));
        }
        spread
    }

    fn op(program: &str, tag: u8) -> Work {
        Work {
            program: program.to_owned(),
            purpose: Purpose::Op(tag),
        }
    }

    fn program(name: &str) -> Owner {
        Owner::Run(op(name, 0))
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
            spread: spread(&[80]),
            ..Ran::default()
        };
        let access = Ran {
            runs: 1,
            own: Duration::from_millis(13),
            state: Duration::from_millis(7),
            spread: spread(&[20]),
            ..Ran::default()
        };
        assert_eq!(
            inside,
            Inside {
                runs: BTreeMap::from([(op("access", 0), access), (op("harness", 0), harness)]),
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
                spread: spread(&[20, 80]),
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
    fn runs_are_kept_by_what_they_were_called_for_and_their_instances_are_apart_from_their_own_time()
     {
        let (clock, at) = (Clock::default(), a_block());
        for (tag, from) in [(1, 0), (2, 100), (1, 200)] {
            clock.enter_at(Owner::Run(op("chat", tag)), at(from));
            clock.enter_at(Owner::Wait(Wait::Instances), at(from + 1));
            clock.leave_at(at(from + 4));
            clock.leave_at(at(from + 10));
        }
        let ran = |runs: u64| Ran {
            runs,
            own: Duration::from_millis(7 * runs),
            instances: Duration::from_millis(3 * runs),
            spread: spread(&vec![10; runs as usize]),
            ..Ran::default()
        };
        let inside = clock.take();
        let runs = BTreeMap::from([(op("chat", 1), ran(2)), (op("chat", 2), ran(1))]);
        assert_eq!(inside.runs, runs);
        assert_eq!(
            inside.programs(),
            BTreeMap::from([(&"chat".to_owned(), ran(3))])
        );
        assert_eq!(inside.total().total(), Duration::from_millis(30));
    }

    #[test]
    fn a_refused_run_is_one_of_the_runs_of_its_kind() {
        let (clock, at) = (Clock::default(), a_block());
        for from in [0, 10] {
            clock.enter_at(program("chat"), at(from));
            clock.leave_at(at(from + 5));
        }
        clock.refused(op("chat", 0));
        let inside = clock.take();
        let ran = &inside.runs[&op("chat", 0)];
        assert_eq!((ran.runs, ran.refused), (2, 1));
        assert_eq!(inside.total().refused, 1);
    }

    #[test]
    fn a_question_and_a_read_are_the_running_programs_and_the_kernels_reads_are_not_counted() {
        let ms = Duration::from_millis;
        let (clock, at) = (Clock::default(), a_block());
        let read = |key: &[u8]| Read::Get(key.to_vec());
        clock.read(read(b"kernel"));
        clock.asked(op("access", 3), Given::First, ms(9));
        clock.enter_at(program("chat"), at(0));
        clock.enter_at(Owner::Wait(Wait::State), at(1));
        clock.read(read(b"room"));
        clock.leave_at(at(2));
        clock.enter_at(Owner::Wait(Wait::Queries), at(3));
        for (given, spent) in [(Given::First, 5), (Given::Again, 0), (Given::Anew, 4)] {
            clock.asked(op("access", 3), given, ms(spent));
        }
        clock.leave_at(at(4));
        clock.leave_at(at(5));
        let inside = clock.take();
        let asked = |by: Option<&str>| Question {
            by: by.map(str::to_owned),
            of: op("access", 3),
        };
        let kernels = Asked {
            asked: 1,
            spent: ms(9),
            spread: spread(&[9]),
            ..Asked::default()
        };
        let chats = Asked {
            asked: 3,
            again: 1,
            anew: 1,
            spent: ms(9),
            spread: spread(&[5, 0, 4]),
        };
        assert_eq!(
            inside.questions,
            BTreeMap::from([(asked(None), kernels), (asked(Some("chat")), chats)])
        );
        let reads = BTreeMap::from([("chat".to_owned(), vec![read(b"room")])]);
        assert_eq!(inside.reads, reads);
    }

    #[test]
    fn frames_of_one_kind_are_one_row_and_how_they_came_tells_them_apart() {
        let clock = Clock::default();
        for (came, spent) in [(Came::Booked, 4), (Came::Sent, 2), (Came::Booked, 5)] {
            clock.framed(came, op("chat", 1), Duration::from_millis(spent));
        }
        let framed = |spent: &[u64]| Framed {
            frames: spent.len() as u64,
            spent: Duration::from_millis(spent.iter().sum()),
            spread: spread(spent),
        };
        let frames = BTreeMap::from([
            ((Came::Sent, op("chat", 1)), framed(&[2])),
            ((Came::Booked, op("chat", 1)), framed(&[4, 5])),
        ]);
        assert_eq!(clock.take().frames, frames);
        assert_eq!(clock.take(), Inside::default());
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
