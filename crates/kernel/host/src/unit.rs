use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use abi::AccountNumber;
use abi::kernel::awaits::{Answer, FrameId, Ticket};
use abi::kernel::ownership::{self, Write};
use abi::stowed::{Readers, Stowage, Stowed, Unstowed};
use abi::version::Version;
use abi::{
    BlobId, Cause, Env, HostOp, HostReply, Invocation, ItemRef, Message, Origin, Outcome,
    ProgramCall, ProgramId, Receipt, Refusal, Roles, Root, reason, role,
};
use blob::contract::Holding;
use blob::contract::storage::STOWING;
use blob::{Blobs, Decoded, Layered, Stage};
use commonware_runtime::Spawner;
use commonware_storage::Context;
use runtime::{Code, Fault, Ran, Recipe, Runtime, Side, Suspended, price};
use state::{Committed, Overlay, Reads, View};

use crate::answers::{self, Answers, Question};
use crate::clock::{self, Clock, Entered, Given, Owner, Wait, Work};
use crate::held::MostHeld;
use crate::limits::{Allowance, Limits};
use crate::namespace::Body;
use crate::query::{self, Rows};
use crate::reads::{ReadSet, Recorder};
use crate::{Error, Result, crypto, namespace, parked, stowed};

#[derive(Clone)]
pub struct Loaded {
    native: Runtime,
    counted: Runtime,
    counted_depth_from: u64,
    bounded: Runtime,
    metered_from: u64,
    limits: Option<Limits>,
    query_fuel: Option<u64>,
    programs: BTreeMap<ProgramId, Slot>,
    places: Places,
    follows_from: u64,
    calls_follow_from: u64,
    before: BTreeMap<ProgramId, Slot>,
    images: PathBuf,
    most_held: Arc<MostHeld>,
}

/// The rules a run executes under: `Bounded` where the network has limits, and for every query;
/// `Counted` where it has none, and `Native` for the blocks before calls were counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Rules {
    Native,
    Counted,
    Bounded,
}

type Cell = Arc<Mutex<Option<std::result::Result<Code, Fault>>>>;

fn locked<T>(kept: &Mutex<T>) -> MutexGuard<'_, T> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One code as each rules' engine compiled it, once something ran it there.
#[derive(Clone, Default)]
pub struct Compiled {
    native: Cell,
    counted: Cell,
    bounded: Cell,
}

impl Compiled {
    fn under(&self, rules: Rules) -> &Cell {
        match rules {
            Rules::Native => &self.native,
            Rules::Counted => &self.counted,
            Rules::Bounded => &self.bounded,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    placed: BTreeMap<ProgramId, String>,
    followed: BTreeMap<ProgramId, ProgramId>,
    refused: BTreeMap<ProgramId, ProgramId>,
}

impl Places {
    pub fn new(placed: BTreeMap<ProgramId, String>) -> Places {
        Places {
            placed,
            followed: BTreeMap::new(),
            refused: BTreeMap::new(),
        }
    }

    pub fn of<'p>(&'p self, program: &'p str) -> Option<&'p str> {
        let program = self.runs_as(program);
        match self.placed.get(program) {
            Some(place) => Some(place.as_str()),
            None => match self.is_place(program) {
                true => None,
                false => Some(program),
            },
        }
    }

    pub fn ids<'p>(&'p self, place: &'p str) -> impl Iterator<Item = &'p str> {
        let known = self
            .placed
            .keys()
            .chain(self.followed.keys())
            .chain(self.refused.keys());
        let resolved = known
            .map(String::as_str)
            .filter(move |id| self.of(id) == Some(place));
        std::iter::once(place).chain(resolved)
    }

    pub fn runs_at<'p>(&'p self, place: &'p str) -> &'p str {
        let mut placed = self.placed.iter();
        let program = placed.find(|(_, held)| held.as_str() == place);
        program.map_or(place, |(program, _)| program.as_str())
    }

    pub(crate) fn runs_as<'p>(&'p self, program: &'p str) -> &'p str {
        self.followed
            .get(program)
            .or_else(|| self.refused.get(program))
            .map_or(program, String::as_str)
    }

    pub(crate) fn place<'p>(&'p self, program: &'p str) -> &'p str {
        self.placed.get(program).map_or(program, String::as_str)
    }

    pub(crate) fn place_for(&self, program: &str, height: u64) -> String {
        match self.is_place(program) {
            true => format!("{program}@{height}"),
            false => program.to_owned(),
        }
    }

    pub(crate) fn came_by_a_rename(&self, program: &str) -> bool {
        self.placed.get(program).is_some_and(|place| {
            let landed_under_its_id = place.split_once('@').is_some_and(|(id, _)| id == program);
            !landed_under_its_id
        })
    }

    fn is_place(&self, program: &str) -> bool {
        self.placed.values().any(|place| place == program)
    }
}

#[derive(Clone)]
pub enum Slot {
    Running { code: BlobId, compiled: Compiled },
    Awaiting { code: BlobId },
}

impl Slot {
    pub fn code(&self) -> BlobId {
        match self {
            Slot::Running { code, .. } | Slot::Awaiting { code } => *code,
        }
    }

    fn runs(&self, asked: &BlobId) -> Option<&Compiled> {
        match self {
            Slot::Running { code, compiled } if code == asked => Some(compiled),
            Slot::Running { .. } | Slot::Awaiting { .. } => None,
        }
    }

    fn compiled(&self) -> Compiled {
        match self {
            Slot::Running { compiled, .. } => compiled.clone(),
            Slot::Awaiting { .. } => Compiled::default(),
        }
    }
}

pub struct Rulings {
    pub counted_depth_from: u64,
    pub metered_from: u64,
    pub follows_from: u64,
    pub calls_follow_from: u64,
}

impl Loaded {
    pub fn new(
        founded: runtime::Limits,
        limits: Option<Limits>,
        rulings: Rulings,
        images: PathBuf,
    ) -> Loaded {
        Loaded {
            native: Runtime::new(founded),
            counted: Runtime::counted(founded),
            counted_depth_from: rulings.counted_depth_from,
            bounded: {
                let (fuel, memory_bytes) = budget(founded, limits);
                Runtime::bounded(fuel, memory_bytes)
            },
            metered_from: rulings.metered_from,
            limits,
            query_fuel: None,
            programs: BTreeMap::new(),
            places: Places::default(),
            follows_from: rulings.follows_from,
            calls_follow_from: rulings.calls_follow_from,
            before: BTreeMap::new(),
            images,
            most_held: Arc::default(),
        }
    }

    pub fn most_held(&self) -> BTreeMap<ProgramId, u64> {
        self.most_held.told()
    }

    pub fn images(&self) -> &Path {
        &self.images
    }

    /// Leaves the images of the codes that run, ran just before or are `named`, on the engines a code
    /// compiles on at `height`.
    pub fn sweep_images(&self, named: &BTreeSet<BlobId>, height: u64) {
        let codes = self
            .codes()
            .chain(named.iter().copied())
            .map(|code| blob::name_of(&code))
            .collect();
        let compiling = self.compiling_at(height).into_iter();
        let runtimes: Vec<&Runtime> = compiling.map(|rules| self.engine(rules)).collect();
        Runtime::sweep_kept(&self.images, &runtimes, &codes);
    }

    pub fn limits(&self) -> Option<Limits> {
        self.limits
    }

    pub fn founded_limits(&self) -> runtime::Limits {
        self.native.limits()
    }

    pub fn set_limits(&mut self, founded: runtime::Limits, limits: Option<Limits>) {
        let refounded = self.native.limits() != founded;
        if refounded {
            self.native = Runtime::new(founded);
            self.counted = Runtime::counted(founded);
            for slot in self.programs.values_mut() {
                if let Slot::Running { compiled, .. } = slot {
                    compiled.native = Cell::default();
                    compiled.counted = Cell::default();
                }
            }
        }
        let (fuel, memory_bytes) = budget(founded, limits);
        self.bounded = self.bounded.rebounded(fuel, memory_bytes);
        self.limits = limits;
    }

    pub fn frame_fuel(&self) -> Option<u64> {
        match self.limits {
            Some(limits) => Some(limits.fuel),
            None => self.native.limits().fuel,
        }
    }

    pub fn metered_at(&self, height: u64) -> bool {
        height >= self.metered_from
    }

    pub fn meter_from(&mut self, height: u64) {
        self.metered_from = height;
    }

    fn rules_at(&self, height: u64) -> Rules {
        match (self.limits, height >= self.counted_depth_from) {
            (Some(_), _) => Rules::Bounded,
            (None, true) => Rules::Counted,
            (None, false) => Rules::Native,
        }
    }

    fn admitting_at(&self, height: u64) -> Rules {
        match self.metered_at(height) {
            true => Rules::Bounded,
            false => Rules::Native,
        }
    }

    /// What code that runs is compiled on: the engine of this height, `Bounded`, which answers every
    /// query, and `Counted` in a network without limits, whose later blocks run on it. Where a vote
    /// lifts the limits, a code no module is kept of for `Counted` runs there on its `Bounded` one
    /// (`module`).
    fn running_at(&self, height: u64) -> BTreeSet<Rules> {
        let mut running = BTreeSet::from([self.rules_at(height), Rules::Bounded]);
        let runs_on_counted = self.limits.is_none() || self.counted_spends();
        if runs_on_counted {
            running.insert(Rules::Counted);
        }
        running
    }

    /// Whether a run under `Counted` spends the budget the network was founded with. Only that
    /// engine's own modules burn it as every node must.
    fn counted_spends(&self) -> bool {
        self.counted.limits().fuel.is_some()
    }

    /// What a code must compile on before no block compiles it: all it may run on, and the engine
    /// that admits it.
    fn compiling_at(&self, height: u64) -> BTreeSet<Rules> {
        let mut compiling = self.running_at(height);
        compiling.insert(self.admitting_at(height));
        compiling
    }

    pub fn recipes(&self, height: u64) -> Vec<Recipe> {
        let compiling = self.compiling_at(height).into_iter();
        compiling.map(|rules| self.engine(rules).recipe()).collect()
    }

    fn engine(&self, rules: Rules) -> &Runtime {
        match rules {
            Rules::Native => &self.native,
            Rules::Counted => &self.counted,
            Rules::Bounded => &self.bounded,
        }
    }

    pub fn runtime(&self, height: u64) -> &Runtime {
        self.engine(self.rules_at(height))
    }

    pub fn queries(&self) -> &Runtime {
        &self.bounded
    }

    pub fn query_budget(&self) -> Option<u64> {
        self.query_fuel.or(self.limits.map(|limits| limits.fuel))
    }

    pub fn standing_budget(&self) -> u64 {
        self.query_budget().unwrap_or(Limits::default().fuel)
    }

    pub fn meter_queries(&mut self, query_fuel: Option<u64>) {
        self.query_fuel = query_fuel;
    }

    pub fn code(&self, program: &str) -> Option<BlobId> {
        self.running(program).copied()
    }

    fn running(&self, program: &str) -> Option<&BlobId> {
        match self.programs.get(program)? {
            Slot::Running { code, .. } => Some(code),
            Slot::Awaiting { .. } => None,
        }
    }

    /// A program that runs, and its code, of which this computer makes no module for a block at
    /// `height` to run.
    pub fn unmade(&self, height: u64) -> Option<(&ProgramId, BlobId)> {
        let rules = self.rules_at(height);
        self.programs.iter().find_map(|(program, slot)| {
            let Slot::Running { code, compiled } = slot else {
                return None;
            };
            let made = locked(compiled.under(rules));
            matches!(&*made, Some(Err(Fault::Unmade(_)))).then_some((program, *code))
        })
    }

    pub fn awaiting(&self, program: &str) -> Option<BlobId> {
        match self.programs.get(program)? {
            Slot::Running { .. } => None,
            Slot::Awaiting { code } => Some(*code),
        }
    }

    pub fn missing(&self) -> Vec<(ProgramId, BlobId)> {
        self.programs
            .iter()
            .filter_map(|(program, slot)| match slot {
                Slot::Running { .. } => None,
                Slot::Awaiting { code } => Some((program.clone(), *code)),
            })
            .collect()
    }

    fn compile(
        &self,
        rules: Rules,
        compiled: &Compiled,
        id: &BlobId,
        blobs: &Layered<'_>,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        self.made_once(rules, compiled, id, blobs, || {
            let Some(body) = code_body(id, blobs)? else {
                return Ok(None);
            };
            let code = blob::name_of(id);
            let runtime = self.engine(rules);
            Ok(Some(runtime.load_kept(
                &body,
                Side::Chain,
                &self.images,
                &code,
            )))
        })
    }

    /// A code under `rules`: what `compiled` holds, else the kept module, else what `making` answers.
    fn made_once(
        &self,
        rules: Rules,
        compiled: &Compiled,
        id: &BlobId,
        blobs: &Layered<'_>,
        making: impl FnOnce() -> Result<Option<std::result::Result<Code, Fault>>>,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        let mut held = locked(compiled.under(rules));
        if let Some(held) = &*held {
            return Ok(Some(held.clone()));
        }
        if blobs.stat(id)?.is_none() {
            return Ok(None);
        }
        let code = blob::name_of(id);
        let kept = self.engine(rules).kept(Side::Chain, &self.images, &code);
        let made = match kept {
            Some(kept) => Some(kept),
            None => disk::cpus::computing(making)?,
        };
        Ok(made.map(|made| held.insert(made).clone()))
    }

    pub fn load(
        &self,
        blobs: &Layered<'_>,
        id: &BlobId,
        height: u64,
    ) -> Result<Option<std::result::Result<Compiled, Fault>>> {
        let compiled = Compiled::default();
        let admitted = self.compile(self.admitting_at(height), &compiled, id, blobs)?;
        Ok(admitted.map(|admitted| admitted.map(|_| compiled)))
    }

    /// Compiles what a founding runs: the founding maps the images this leaves.
    pub fn compile_all(
        &self,
        codes: &BTreeSet<BlobId>,
        height: u64,
        blobs: &Layered<'_>,
    ) -> Result<()> {
        let compiling = self.compiling_at(height);
        let codes: Vec<&BlobId> = codes.iter().collect();
        let compiled = one_a_core(&codes, |code| self.leave_images(code, &compiling, blobs));
        compiled.into_iter().collect()
    }

    /// Compiles a code that runs, for the host that runs it to map the images this leaves.
    pub fn compile_running(&self, code: &BlobId, height: u64, blobs: &Layered<'_>) -> Result<()> {
        self.leave_images(code, &self.running_at(height), blobs)
    }

    fn leave_images(
        &self,
        code: &BlobId,
        engines: &BTreeSet<Rules>,
        blobs: &Layered<'_>,
    ) -> Result<()> {
        let compiled = Compiled::default();
        engines
            .iter()
            .try_for_each(|rules| self.compile(*rules, &compiled, code, blobs).map(|_| ()))
    }

    pub fn module_at(
        &self,
        program: &str,
        height: u64,
        blobs: &Blobs,
        stage: &Stage,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        self.module(program, self.rules_at(height), blobs, stage)
    }

    pub fn queried_module(
        &self,
        program: &str,
        blobs: &Blobs,
        stage: &Stage,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        self.module(program, Rules::Bounded, blobs, stage)
    }

    /// The module a run takes. A vote that lifts the limits asks for one under `Counted` of codes
    /// compiled on `Bounded` alone, and no block waits for them to compile: they run on what is
    /// there, which counts the same depth and charges nothing in a run without limits. The next
    /// start compiles them.
    fn module(
        &self,
        program: &str,
        rules: Rules,
        blobs: &Blobs,
        stage: &Stage,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        let Some(Slot::Running { code, compiled }) = self.programs.get(program) else {
            return Ok(None);
        };
        let layered = Layered { stage, blobs };
        let lifted = rules == Rules::Counted && !self.counted_spends();
        let module = match lifted {
            true => self.made_once(rules, compiled, code, &layered, || {
                self.compile(Rules::Bounded, compiled, code, &layered)
            })?,
            false => self.compile(rules, compiled, code, &layered)?,
        };
        module.ok_or(Error::BlobUnavailable(*code)).map(Some)
    }

    pub fn admit(&mut self, program: ProgramId, code: BlobId, compiled: Compiled) -> Option<Slot> {
        self.programs
            .insert(program, Slot::Running { code, compiled })
    }

    pub fn keep_before(&mut self, program: &str, replaced: Slot) {
        self.before.insert(program.to_owned(), replaced);
    }

    pub fn before(&self, program: &str) -> Option<BlobId> {
        self.before.get(program).map(Slot::code)
    }

    /// The codes the chain itself names, whoever holds their blobs: what each program runs and
    /// what it ran just before.
    pub fn codes(&self) -> impl Iterator<Item = BlobId> + '_ {
        let slots = self.programs.values().chain(self.before.values());
        slots.map(Slot::code)
    }

    pub fn names(&self, code: &BlobId) -> bool {
        self.codes().any(|named| named == *code)
    }

    pub fn runs(&self, code: &BlobId) -> bool {
        self.programs.values().any(|slot| slot.code() == *code)
    }

    pub fn took_in(&self, program: &str, code: &BlobId) -> bool {
        self.runs(code) || self.before(program) == Some(*code)
    }

    /// `code` on the engine a query runs on, if `program` runs it or ran it just before.
    pub fn taken_in(
        &self,
        program: &str,
        code: &BlobId,
        blobs: &Layered<'_>,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        let slots = [self.programs.get(program), self.before.get(program)];
        let mut slots = slots.into_iter().flatten();
        let Some(slot) = slots.find(|slot| slot.code() == *code) else {
            return Ok(None);
        };
        let compiled = self.compile(Rules::Bounded, &slot.compiled(), code, blobs)?;
        compiled.map(Some).ok_or(Error::BlobUnavailable(*code))
    }

    pub fn put_back(&mut self, program: &str, replaced: Option<Slot>) {
        match replaced {
            Some(slot) => {
                self.programs.insert(program.to_owned(), slot);
            }
            None => {
                self.programs.remove(program);
            }
        }
    }

    pub fn unload(&mut self, program: &str) {
        self.programs.remove(program);
        self.before.remove(program);
        self.places.placed.remove(program);
    }

    pub fn place<'p>(&'p self, program: &'p str) -> &'p str {
        self.places.place(program)
    }

    pub fn places(&self) -> &Places {
        &self.places
    }

    pub fn runs_at<'p>(&'p self, place: &'p str) -> &'p str {
        self.places.runs_at(place)
    }

    pub fn placed(&self, program: &str) -> bool {
        self.places.placed.contains_key(program)
    }

    pub fn set_place(&mut self, program: ProgramId, place: String) {
        self.places.placed.insert(program, place);
    }

    pub fn set_places(&mut self, places: Places) {
        self.places.placed = places.placed;
    }

    pub fn follows_from(&self) -> u64 {
        self.follows_from
    }

    pub fn follow_from(&mut self, height: u64, calls: u64) {
        self.follows_from = height;
        self.calls_follow_from = calls;
    }

    pub fn kept_at<'p>(&'p self, program: &'p str) -> Option<&'p str> {
        let program = self.places.runs_as(program);
        let runs = self.programs.contains_key(program);
        runs.then(|| self.places.place(program))
    }

    pub fn set_refused_renames(&mut self, from_by_new_id: BTreeMap<ProgramId, ProgramId>) {
        self.places.refused = from_by_new_id;
    }

    pub fn set_renamed(&mut self, renamed: BTreeMap<ProgramId, ProgramId>) {
        self.places.followed = renamed;
    }

    pub fn current<'p>(&'p self, program: &'p str, height: u64) -> &'p str {
        let follows = height >= self.follows_from && !self.programs.contains_key(program);
        match follows {
            true => (self.places.followed.get(program)).map_or(program, String::as_str),
            false => program,
        }
    }

    pub fn called<'p>(&'p self, program: &'p str, height: u64) -> &'p str {
        match height >= self.calls_follow_from {
            true => self.current(program, height),
            false => program,
        }
    }

    pub fn rename(&mut self, from: &str, to: ProgramId, place: String) {
        if let Some(slot) = self.programs.remove(from) {
            self.programs.insert(to.clone(), slot);
        }
        if let Some(slot) = self.before.remove(from) {
            self.before.insert(to.clone(), slot);
        }
        self.places.placed.remove(from);
        self.places.placed.insert(to, place);
    }

    pub fn sync(
        &mut self,
        wanted: &BTreeMap<ProgramId, BlobId>,
        before: &BTreeMap<ProgramId, BlobId>,
        height: u64,
        blobs: &Blobs,
    ) -> Result<()> {
        self.programs
            .retain(|program, _| wanted.contains_key(program));
        self.before
            .retain(|program, _| before.contains_key(program));
        let mut stale: Vec<(&ProgramId, &BlobId)> = wanted
            .iter()
            .filter(|(program, code)| self.running(program) != Some(*code))
            .collect();
        let run_now = stale.len();
        stale.extend(before.iter().filter(|(program, code)| {
            let before = self.before.get(*program);
            before.is_none_or(|slot| slot.runs(code).is_none())
        }));
        let mut slots = self.slots(stale, height, blobs)?;
        let ran_before = slots.split_off(run_now);
        self.programs.extend(slots);
        self.before.extend(ran_before);
        Ok(())
    }

    /// Each code on each engine is a piece of its own, so the chain, which waits for a start to load
    /// them all, waits as long as the cores need for all of them and no longer.
    fn slots(
        &self,
        stale: Vec<(&ProgramId, &BlobId)>,
        height: u64,
        blobs: &Blobs,
    ) -> Result<Vec<(ProgramId, Slot)>> {
        let running = self.running_at(height);
        let compiled: Vec<Compiled> = stale.iter().map(|_| Compiled::default()).collect();
        let mut pieces = Vec::with_capacity(stale.len() * running.len());
        for ((_, code), compiled) in stale.iter().zip(&compiled) {
            pieces.extend(running.iter().map(|rules| (*code, compiled, *rules)));
        }
        let held = one_a_core(&pieces, |(code, compiled, rules)| {
            let stage = Stage::default();
            let layered = Layered {
                stage: &stage,
                blobs,
            };
            let loaded = self.compile(*rules, compiled, code, &layered);
            loaded.map(|loaded| loaded.is_some())
        });
        let held = held.into_iter().collect::<Result<Vec<bool>>>()?;
        let slots = stale.into_iter().zip(compiled);
        let slots = slots.zip(held.chunks(running.len()));
        let slots = slots.map(|(((program, code), compiled), held)| {
            let code = *code;
            let slot = match held.iter().all(|held| *held) {
                true => Slot::Running { code, compiled },
                false => Slot::Awaiting { code },
            };
            (program.clone(), slot)
        });
        Ok(slots.collect())
    }
}

pub(crate) fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, NonZeroUsize::get)
}

/// What `each` answers of every piece of `work`, in its order, with a thread at work on each core.
pub fn one_a_core<T: Sync, R: Send>(work: &[T], each: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let takes = || {
        std::iter::from_fn(|| {
            let index = next.fetch_add(1, Ordering::Relaxed);
            work.get(index).map(|piece| (index, each(piece)))
        })
        .collect::<Vec<_>>()
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let threads: Vec<_> = disk::cpus::computing(|| {
            (0..cores().min(work.len()))
                .map(|_| scope.spawn(takes))
                .collect()
        });
        threads
            .into_iter()
            .flat_map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_unstable_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, done)| done).collect()
}

fn budget(founded: runtime::Limits, limits: Option<Limits>) -> (u64, u64) {
    match limits {
        Some(limits) => (limits.fuel, limits.memory_bytes),
        None => (u64::MAX, founded.memory_bytes.unwrap_or(u64::MAX)),
    }
}

pub(crate) fn code_body(id: &BlobId, blobs: &Layered<'_>) -> Result<Option<Vec<u8>>> {
    let Some(framed) = blobs.framed(id)? else {
        return Ok(None);
    };
    let (_, body) = blob::parse(&framed).ok_or_else(|| {
        Error::Blobs(blob::Error::Corrupt(*id, "the frame does not parse".into()))
    })?;
    Ok(Some(body.to_vec()))
}

/// Whether a blob is here once its fetch has ended.
pub type Bringing<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// Fetches a blob the state names and this node lacks, while the run that reads it waits.
pub trait Brings: Send + Sync {
    fn brings(&self, id: BlobId) -> Bringing<'_>;
}

pub(crate) async fn brought(brings: Option<&dyn Brings>, id: BlobId) -> Result<()> {
    let here = match brings {
        Some(brings) => brings.brings(id).await,
        None => false,
    };
    here.then_some(()).ok_or(Error::BlobUnavailable(id))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runs {
    Chain,
    Query,
}

pub struct World<'a, E>
where
    E: Context + Spawner,
{
    pub store: Committed<'a, E>,
    pub blobs: &'a Blobs,
    /// Bodies a storage gave for this one query.
    pub lent: Option<&'a Stage>,
    /// Told where the run this serves reads a body every holder of which says no block does.
    pub seen: Option<&'a AtomicBool>,
    pub loaded: &'a Loaded,
    pub network: &'a [u8],
    pub roles: &'a Roles,
    pub height: u64,
    pub time: u64,
    pub recorder: Option<&'a Recorder>,
    pub(crate) answers: Option<&'a Answers>,
    pub brings: Option<&'a dyn Brings>,
    pub runs: Runs,
    pub clock: Option<&'a Clock>,
    pub kernel_from: u64,
    pub version: u64,
}

impl<E> Clone for World<'_, E>
where
    E: Context + Spawner,
{
    fn clone(&self) -> Self {
        *self
    }
}

impl<E> Copy for World<'_, E> where E: Context + Spawner {}

impl<'a, E> World<'a, E>
where
    E: Context + Spawner,
{
    pub fn kernel(&self) -> bool {
        kernel_at(self.height, self.kernel_from)
    }

    fn note(&self, note: impl FnOnce(&mut ReadSet)) {
        if let Some(recorder) = self.recorder {
            recorder.note(note);
        }
    }

    /// `seen`, where a block of this version keeps who read a body no block is to read.
    fn seeing<'s>(&self, seen: &'s AtomicBool) -> Option<&'s AtomicBool> {
        let keeps = self.version >= Version::Stowed as u64;
        keeps.then_some(seen)
    }

    fn saw(&self, read_unread: bool) {
        if let Some(seen) = self.seen {
            seen.fetch_or(read_unread, Ordering::Relaxed);
        }
    }

    /// Where the blobs program keeps its rows.
    fn blobs_at(&self) -> Option<&'a str> {
        let program = self.roles.get(role::BLOBS)?;
        self.loaded.places().of(program)
    }

    fn entered(&self, owner: Owner) -> Option<Entered<'a>> {
        self.clock.map(|clock| clock.enter(owner))
    }

    fn refused(&self, work: Work) {
        if let Some(clock) = self.clock {
            clock.refused(work);
        }
    }

    fn runtime(&self) -> &'a Runtime {
        match self.runs {
            Runs::Chain => self.loaded.runtime(self.height),
            Runs::Query => self.loaded.queries(),
        }
    }

    fn pays(&self, fuel: &mut Option<u64>, price: u64) -> bool {
        self.runtime().charge(fuel, price)
    }

    fn pays_for_blobs_by_bytes(&self) -> bool {
        match self.runs {
            Runs::Query => true,
            Runs::Chain => self.version >= Version::BytesDecoded as u64,
        }
    }

    fn waiting(&self, op: &HostOp) -> Option<Entered<'a>> {
        Wait::of(op).and_then(|wait| self.entered(Owner::Wait(wait)))
    }

    fn making_or_dropping_the_instance(&self) {
        if let Some(clock) = self.clock {
            clock.enter_at(Owner::Wait(Wait::Instances), Instant::now());
        }
    }

    fn made_or_dropped_the_instance(&self) {
        if let Some(clock) = self.clock {
            clock.leave_at(Instant::now());
        }
    }

    fn counts(&self, read: impl FnOnce() -> clock::Read) {
        if let Some(clock) = self.clock {
            clock.read(read());
        }
    }
}

pub fn refusal_of(fault: Fault) -> Refusal {
    match fault {
        Fault::Load(sentence) | Fault::Unmade(sentence) => {
            Refusal::new(reason::UNSUPPORTED, sentence)
        }
        Fault::Trap(sentence) => Refusal::new(reason::TRAP, sentence),
        Fault::Protocol(sentence) => Refusal::new(reason::PROTOCOL, sentence),
    }
}

pub(crate) fn unknown(view: &View<'_>, program: &str) -> Result<Refusal> {
    let key = namespace::unadmitted(program);
    let Some(row) = view.get(namespace::NETWORK, &key)? else {
        return Ok(Refusal::new(reason::UNKNOWN_PROGRAM, program));
    };
    let unadmitted: namespace::Unadmitted = abi::decode(&row).map_err(crate::corrupt)?;
    Ok(Refusal::new(
        reason::UNKNOWN_PROGRAM,
        format!(
            "{program} is on the roster at code {} but does not run: {}: {}; it is tried again \
             when the roster changes",
            abi::hex(unadmitted.code.digest()),
            unadmitted.refusal.reason,
            unadmitted.refusal.sentence
        ),
    ))
}

fn unpaid() -> Refusal {
    Refusal::new(reason::CAPACITY, runtime::OUT_OF_FUEL)
}

/// The piece of a blob one run read last: the node keeps it decoded, and a run pays for it once.
#[derive(Default)]
struct Pieces {
    decoded: Decoded,
    paid: Mutex<Option<(BlobId, u64)>>,
}

/// What a read makes a node decode of a blob: how many pieces, and the bytes in them.
#[derive(Default)]
struct Unpaid {
    pieces: u64,
    bytes: u64,
}

impl Pieces {
    fn unpaid(&self, id: &BlobId, blob_len: u64, offset: u64, len: u64) -> Unpaid {
        let end = offset.saturating_add(len).min(blob_len);
        if offset >= end {
            return Unpaid::default();
        }
        let (first, last) = (offset / blob::FRAME_BYTES, (end - 1) / blob::FRAME_BYTES);
        let mut paid = locked(&self.paid);
        let kept = paid.replace((*id, last)) == Some((*id, first));
        let from = first + u64::from(kept);
        let decoded_to = (last + 1).saturating_mul(blob::FRAME_BYTES).min(blob_len);
        Unpaid {
            pieces: last + 1 - from,
            bytes: decoded_to.saturating_sub(from * blob::FRAME_BYTES),
        }
    }
}

type Read<T> = query::Answer<T, Error>;

type Replaying = std::result::Result<(Runtime, Code), Refusal>;

struct Reader<'r, E>
where
    E: Context + Spawner,
{
    world: World<'r, E>,
    layers: Vec<&'r Overlay>,
    stage: &'r Stage,
    env: &'r Env,
    stack: &'r [ProgramId],
    kept: &'r Pieces,
}

impl<'r, E> Reader<'r, E>
where
    E: Context + Spawner,
{
    fn view(&self) -> View<'r> {
        self.rows(Rows::Newest)
    }

    fn rows(&self, rows: Rows) -> View<'r> {
        self.world.store.view(match rows {
            Rows::Newest => self.layers.clone(),
            Rows::Committed => Vec::new(),
        })
    }

    fn roster(&self, id: &BlobId) -> Result<Option<Vec<u8>>> {
        self.of_blobs(&namespace::blob(id))
    }

    fn of_blobs(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.world.note(|reads| reads.point(namespace::BLOBS, key));
        Ok(self.view().get(namespace::BLOBS, key)?)
    }

    /// What an upload the network holds says of the blob, or none where no such upload names it.
    async fn in_custody(&self, id: &BlobId, fuel: &mut Option<u64>) -> Result<Option<Holding>> {
        let told = custody(
            self.world,
            self.layers.clone(),
            self.stage,
            self.stack,
            id,
            fuel,
        );
        Ok(told.await?.ok().flatten())
    }

    fn stowed(&self, id: &BlobId) -> Result<Option<Stowed>> {
        self.world
            .note(|reads| reads.point(namespace::BLOBS, &namespace::blob(id)));
        stowed::of(&self.view(), id)
    }

    /// Why a block is refused a blob's body: members may have let go of it, and a block waits on no
    /// storage.
    fn refused(&self, id: &BlobId, roster: Option<&[u8]>) -> Result<Option<Refusal>> {
        let in_a_block = self.world.runs == Runs::Chain;
        if !in_a_block {
            return Ok(None);
        }
        let unread = stowed::refused(roster)?.is_some();
        Ok(unread.then(|| {
            Refusal::new(
                reason::WRONG_STATE,
                format!(
                    "{id:?} is held as one no block reads: read it outside a block, through $reads"
                ),
            )
        }))
    }

    /// The header of a body this run is to read, none where the network has no such blob, or why the
    /// run is refused it.
    async fn read_header(
        &self,
        id: &BlobId,
        fuel: &mut Option<u64>,
    ) -> Result<std::result::Result<Option<abi::BlobHeader>, Refusal>> {
        let roster = self.roster(id)?;
        if let Some(refusal) = self.refused(id, roster.as_deref())? {
            return Ok(Err(refusal));
        }
        let header = self.header(id, roster.as_deref(), fuel).await?;
        if let (Some(_), Some(roster), Some(header)) = (self.world.seen, roster, &header) {
            let says = |key: &[u8]| self.of_blobs(key).map(|row| row.is_some());
            let to_be_refused = stowed::no_block_reads(&roster, &header.kind, says)?;
            self.world.saw(to_be_refused);
        }
        Ok(Ok(header))
    }

    /// The programs whose blocks read such a body by the code they run now.
    fn readers(&self) -> Result<Readers> {
        let (view, scan) = (self.view(), stowed::readers());
        let rows = view.scan(namespace::BLOBS, &scan)?;
        self.world
            .note(|reads| reads.scanned(namespace::BLOBS, &scan, &rows));
        let mut programs = Vec::new();
        for row in rows {
            let place = stowed::reads_at(&row.key)?;
            let program = self.world.loaded.runs_at(&place);
            let runs = view.get(namespace::PROGRAMS, program.as_bytes())?;
            self.world
                .note(|reads| reads.point(namespace::PROGRAMS, program.as_bytes()));
            if runs.as_ref() == Some(&row.value) {
                programs.push(program.to_owned());
            }
        }
        Ok(Readers { programs })
    }

    /// What this node's own rows say, which no two nodes' need to agree on.
    fn stowage(&self) -> Read<Stowage> {
        let in_a_block = self.world.runs == Runs::Chain;
        if in_a_block {
            return Ok(Err(Refusal::new(
                reason::WRONG_STATE,
                "how a node is with the bodies no block reads is its own word, which no block hears",
            )));
        }
        Ok(Ok(self.world.blobs.stows().stowage()?))
    }

    fn blobs(&self) -> Layered<'r> {
        Layered {
            stage: self.stage,
            blobs: self.world.blobs,
        }
    }

    /// What this node keeps of a blob, what was lent to this query, or else what is brought. Nothing
    /// is waited for where no block reads the body, since every member may have let go of it.
    async fn given<T>(
        &self,
        id: &BlobId,
        read: impl Fn(&Layered<'r>) -> blob::Result<Option<T>>,
    ) -> Result<T> {
        if let Some(held) = read(&self.blobs())? {
            return Ok(held);
        }
        let blobs = self.world.blobs;
        let lent = self.world.lent.map(|stage| Layered { stage, blobs });
        let lent = lent.as_ref().map(&read).transpose()?.flatten();
        if let Some(lent) = lent {
            return Ok(lent);
        }
        let roster = self.roster(id)?;
        let unread = stowed::refused(roster.as_deref())?.is_some();
        if unread {
            return Err(Error::BlobUnavailable(*id));
        }
        brought(self.world.brings, *id).await?;
        read(&self.blobs())?.ok_or(Error::BlobUnavailable(*id))
    }

    async fn stat(&self, id: &BlobId, fuel: &mut Option<u64>) -> Result<Option<abi::BlobHeader>> {
        self.header(id, self.roster(id)?.as_deref(), fuel).await
    }

    /// The header of a blob of this roster: what the network keeps of it, or else what its body says.
    async fn header(
        &self,
        id: &BlobId,
        roster: Option<&[u8]>,
        fuel: &mut Option<u64>,
    ) -> Result<Option<abi::BlobHeader>> {
        let kept = match roster {
            Some(_) => stowed::told(roster)?.map(|stowed| abi::BlobHeader {
                kind: stowed.kind,
                len: stowed.len,
            }),
            None => match self.in_custody(id, fuel).await? {
                Some(custody) => self.receipted(custody),
                None => return Ok(None),
            },
        };
        match kept {
            Some(header) => Ok(Some(header)),
            None => {
                let header = self.given(id, |layered| layered.header(id)).await?;
                Ok(Some(header))
            }
        }
    }

    /// The header an upload gave a blob, which a quorum of the validators read in its body before
    /// they receipted it: a block needs no body for it, which may be gone from every member since.
    fn receipted(&self, custody: Holding) -> Option<abi::BlobHeader> {
        let began = self.world.version >= Version::Stowed as u64;
        let len = blob::body_len(&custody.kind, custody.len).filter(|_| began)?;
        Some(abi::BlobHeader {
            kind: custody.kind,
            len,
        })
    }

    fn pays_for_blob(
        &self,
        id: &BlobId,
        (blob_len, offset, len): (u64, u64, u64),
        fuel: &mut Option<u64>,
    ) -> bool {
        let Unpaid { pieces, bytes } = self.kept.unpaid(id, blob_len, offset, len);
        let price = match self.world.pays_for_blobs_by_bytes() {
            true => price::decoded(pieces, bytes, blob::FRAME_BYTES),
            false => price::frames_read(pieces),
        };
        self.world.pays(fuel, price)
    }

    fn taken_in(&self, replay: &abi::session::Replay) -> Result<Replaying> {
        let loaded = self.world.loaded;
        let program = loaded.current(&replay.program, self.env.height);
        let refused = match loaded.taken_in(program, &replay.code, &self.blobs())? {
            Some(Ok(code)) => return Ok(Ok((session::budgeted(loaded.queries()), code))),
            Some(Err(fault)) => Refusal::new(reason::INVALID_INPUT, fault.to_string()),
            None => Refusal::new(
                reason::WRONG_STATE,
                "the session's program neither runs this code nor ran it just before",
            ),
        };
        Ok(Err(refused))
    }

    async fn compiled(&self, code: &BlobId, len: u64, fuel: &mut Option<u64>) -> Result<Replaying> {
        if !self.world.pays(fuel, price::compiled(len)) {
            return Ok(Err(unpaid()));
        }
        let runtime = match self.world.loaded.metered_at(self.env.height) {
            true => session::bounded(),
            false => self.world.loaded.runtime(self.env.height).clone(),
        };
        let kept = self.given(code, |layered| layered.get(code)).await?;
        Ok(match runtime.load(&kept.body) {
            Ok(code) => Ok((runtime, code)),
            Err(fault) => Err(Refusal::new(reason::INVALID_INPUT, fault.to_string())),
        })
    }

    async fn replayed(
        &self,
        replay: abi::session::Replay,
        fuel: &mut Option<u64>,
    ) -> Result<std::result::Result<Root, Refusal>> {
        if self.env.roles.get(abi::role::SESSIONS) != Some(&self.env.me) {
            return Ok(Err(Refusal::new(
                reason::UNAUTHORIZED,
                "only the program bound to the sessions role replays a session's tick",
            )));
        }
        let header = match self.read_header(&replay.code, fuel).await? {
            Ok(Some(header)) => header,
            Ok(None) => {
                return Ok(Err(Refusal::new(
                    reason::NOT_FOUND,
                    "the session's code is no blob this network holds",
                )));
            }
            Err(refusal) => return Ok(Err(refusal)),
        };
        let prepared = self.world.version >= Version::Prepared as u64;
        let replaying = match prepared {
            true => self.taken_in(&replay)?,
            false => self.compiled(&replay.code, header.len, fuel).await?,
        };
        let (runtime, code) = match replaying {
            Ok(replaying) => replaying,
            Err(refused) => return Ok(Err(refused)),
        };
        let state: session::State = replay.state.into_iter().collect();
        let starts_from_the_named_root = session::state_root(&state) == replay.prev_root;
        if !starts_from_the_named_root {
            return Ok(Err(Refusal::new(
                reason::INVALID_INPUT,
                "the state named does not have the root the tick starts from",
            )));
        }
        let mut engine = session::Engine::new(
            runtime,
            code,
            session::Setting {
                network: self.env.network.clone(),
                program: replay.program,
                version: self.world.version,
            },
            crypto::serve,
            state,
        );
        let Some(left) = fuel.as_mut() else {
            let stepped = engine.step(replay.tick, &replay.inputs).await;
            return Ok(Ok(stepped.root));
        };
        match engine.step_within(replay.tick, &replay.inputs, *left).await {
            Some(stepped) => {
                *left = left.saturating_sub(stepped.spent);
                Ok(Ok(stepped.root))
            }
            None => {
                *left = 0;
                Ok(Err(Refusal::new(
                    reason::CAPACITY,
                    "the tick's inputs need more fuel than this call has left",
                )))
            }
        }
    }
}

impl<'r, E> query::Reads for Reader<'r, E>
where
    E: Context + Spawner,
{
    type Fault = Error;
    type Waiting = Option<Entered<'r>>;

    fn version(&self) -> u64 {
        self.world.version
    }

    fn waiting(&self, op: &HostOp) -> Option<Entered<'r>> {
        self.world.waiting(op)
    }

    fn making_or_dropping_the_instance(&self) {
        self.world.making_or_dropping_the_instance();
    }

    fn made_or_dropped_the_instance(&self) {
        self.world.made_or_dropped_the_instance();
    }

    fn held(&self, bytes: u64) {
        self.world.loaded.most_held.held(&self.env.me, bytes);
    }

    async fn get(&self, rows: Rows, key: &[u8]) -> Read<Option<Vec<u8>>> {
        let me = self.world.loaded.place(&self.env.me);
        let value = self.rows(rows).get(me, key)?;
        self.world.note(|reads| reads.of(rows).point(me, key));
        self.world.counts(|| clock::Read::Get(key.to_vec()));
        Ok(Ok(value))
    }

    async fn scan(
        &self,
        rows: Rows,
        scan: &abi::Scan,
        fuel: &mut Option<u64>,
    ) -> Read<Vec<abi::Entry>> {
        let me = self.world.loaded.place(&self.env.me);
        let scanned = self.rows(rows).scan_while(me, scan, |key, value| {
            self.world.pays(fuel, price::scanned(key, value))
        })?;
        let Some(entries) = scanned else {
            return Ok(Err(unpaid()));
        };
        self.world
            .note(|reads| reads.of(rows).scanned(me, scan, &entries));
        self.world.counts(|| clock::Read::Scan {
            from: scan.lo.clone(),
            rows: entries.len() as u64,
        });
        Ok(Ok(entries))
    }

    async fn blob_header(
        &self,
        id: &BlobId,
        fuel: &mut Option<u64>,
    ) -> Read<Option<abi::BlobHeader>> {
        Ok(Ok(self.stat(id, fuel).await?))
    }

    async fn blob(&self, id: &BlobId, fuel: &mut Option<u64>) -> Read<Option<abi::Blob>> {
        let header = match self.read_header(id, fuel).await? {
            Ok(Some(header)) => header,
            Ok(None) => return Ok(Ok(None)),
            Err(refusal) => return Ok(Err(refusal)),
        };
        if !self.pays_for_blob(id, (header.len, 0, header.len), fuel) {
            return Ok(Err(unpaid()));
        }
        let blob = self.given(id, |layered| layered.get(id)).await?;
        Ok(Ok(Some(blob)))
    }

    async fn blob_range(
        &self,
        id: &BlobId,
        offset: u64,
        len: u64,
        fuel: &mut Option<u64>,
    ) -> Read<Option<Vec<u8>>> {
        let header = match self.read_header(id, fuel).await? {
            Ok(Some(header)) => header,
            Ok(None) => return Ok(Ok(None)),
            Err(refusal) => return Ok(Err(refusal)),
        };
        if !self.pays_for_blob(id, (header.len, offset, len), fuel) {
            return Ok(Err(unpaid()));
        }
        let decoded = &self.kept.decoded;
        let read = |layered: &Layered<'r>| layered.read(id, offset, len, decoded);
        let bytes = self.given(id, read).await?;
        Ok(Ok(Some(bytes)))
    }

    async fn blob_stowed(&self, id: &BlobId) -> Read<Option<Stowed>> {
        Ok(Ok(self.stowed(id)?))
    }

    async fn blob_stowage(&self) -> Read<Stowage> {
        self.stowage()
    }

    async fn blob_readers(&self) -> Read<Readers> {
        Ok(Ok(self.readers()?))
    }

    async fn root(&self, program: &str) -> Read<Option<Root>> {
        let place = self.world.loaded.place(program);
        let root = self.world.store.root(place)?;
        self.world.note(|reads| reads.whole(place));
        Ok(Ok(root))
    }

    async fn ask(
        &self,
        program: ProgramId,
        call: ProgramCall,
        fuel: &mut Option<u64>,
    ) -> Read<Vec<u8>> {
        ask(
            self.world,
            self.layers.clone(),
            self.stage,
            self.stack,
            Origin::Program(self.env.me.clone()),
            program,
            call,
            fuel,
        )
        .await
    }

    async fn replay(&self, replay: abi::session::Replay, fuel: &mut Option<u64>) -> Read<Root> {
        self.replayed(replay, fuel).await
    }
}

/// Runs `program`'s query on `fuel`, leaving what it did not burn: a query
/// made inside a frame runs on the frame's budget, one made from outside on
/// a budget of its own.
#[allow(clippy::too_many_arguments)]
pub async fn query<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: &[ProgramId],
    origin: Origin,
    program: ProgramId,
    request: Vec<u8>,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let call = ProgramCall::Query(request);
    ask(world, layers, stage, stack, origin, program, call, fuel).await
}

pub async fn carried<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    origin: Origin,
    program: ProgramId,
    read: abi::carrier::Read,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let call = ProgramCall::Read(read);
    ask(world, layers, stage, &[], origin, program, call, fuel).await
}

fn kernel_at(height: u64, kernel_from: u64) -> bool {
    height >= kernel_from
}

pub(crate) fn kernel_ask(ask: abi::kernel::Ask, kernel: bool) -> ProgramCall {
    match kernel {
        true => ProgramCall::Kernel(ask),
        false => ProgramCall::Execute(ask.inner()),
    }
}

fn kernel_read_call(read: abi::kernel::Read, kernel: bool) -> ProgramCall {
    match kernel {
        true => ProgramCall::KernelRead(read),
        false => ProgramCall::Query(read.inner()),
    }
}

pub async fn kernel_read<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    read: abi::kernel::Read,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let program = crate::bound(world.roles, read.role())?.clone();
    let call = kernel_read_call(read, world.kernel());
    ask(
        world,
        layers,
        stage,
        &[],
        Origin::System,
        program,
        call,
        fuel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn ask<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: &[ProgramId],
    origin: Origin,
    program: ProgramId,
    call: ProgramCall,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let program = world.loaded.current(&program, world.height).to_owned();
    let at = query::At {
        network: world.network,
        height: world.height,
        time: world.time,
        roles: world.roles,
    };
    let (stack, env) = match query::begun(at, stack, origin, program) {
        Ok(begun) => begun,
        Err(refusal) => return Ok(Err(refusal)),
    };
    read(world, layers, stage, stack, env, call, fuel).await
}

pub async fn access<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    env: Env,
    asked: ProgramCall,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let stack = vec![env.me.clone()];
    read(world, layers, stage, stack, env, asked, fuel).await
}

async fn read<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: Vec<ProgramId>,
    env: Env,
    call: ProgramCall,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let asking = world
        .clock
        .map(|clock| clock.asking(Work::of(&env.me, &call)));
    let (answers, overlay) = match (world.answers, world.runs, layers.as_slice()) {
        (Some(answers), Runs::Chain, [overlay]) => (answers, *overlay),
        _ => {
            let reply = read_anew(world, layers, stage, stack, env, call, fuel).await?;
            clock::answered(asking, Given::First);
            return Ok(reply);
        }
    };
    let question = Question::new(&stack, &env, &call);
    if let Some(answer) = answers.again(&question, overlay, fuel) {
        world.note(|reads| reads.union(answer.reads.clone()));
        world.saw(answer.read_unread);
        clock::answered(asking, Given::Again);
        return Ok(answer.reply.clone());
    }
    let given = match answers.keeps(&question) {
        true => Given::Anew,
        false => Given::First,
    };
    let (before, writes_and_undos) = (*fuel, overlay.writes_and_undos());
    let (recorder, seen) = (Recorder::default(), AtomicBool::new(false));
    let recorded = World {
        recorder: Some(&recorder),
        seen: world.seeing(&seen),
        ..world
    };
    let reply = read_anew(recorded, layers, stage, stack, env, call, fuel).await?;
    let (reads, read_unread) = (recorder.into_reads(), seen.into_inner());
    world.note(|noted| noted.union(reads.clone()));
    world.saw(read_unread);
    if let Some(price) = answers::Price::of(before, *fuel) {
        let answer = answers::Answer {
            reply: reply.clone(),
            reads,
            read_unread,
            price,
            writes_and_undos,
        };
        answers.keep(question, answer);
    }
    clock::answered(asking, given);
    Ok(reply)
}

async fn read_anew<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: Vec<ProgramId>,
    env: Env,
    call: ProgramCall,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    world.note(|reads| reads.point(namespace::PROGRAMS, env.me.as_bytes()));
    let loading = world.entered(Owner::Wait(Wait::Loading));
    let (runtime, module) = match runner(world, &layers, stage, &env.me, env.height)? {
        Ok(runner) => runner,
        Err(refusal) => return Ok(Err(refusal)),
    };
    drop(loading);
    let work = Work::of(&env.me, &call);
    let invocation = Invocation {
        env: env.clone(),
        call,
    };
    let reader = Reader {
        world,
        layers,
        stage,
        env: &env,
        stack: &stack,
        kept: &Pieces::default(),
    };
    let _running = world.entered(Owner::Run(work.clone()));
    let answer = query::answered(&reader, runtime, &module, invocation, fuel).await?;
    if answer.is_err() {
        world.refused(work);
    }
    Ok(answer)
}

type Runner<'a> = (&'a Runtime, Code);

fn runner<'a, E>(
    world: World<'a, E>,
    layers: &[&Overlay],
    stage: &Stage,
    program: &str,
    height: u64,
) -> Result<std::result::Result<Runner<'a>, Refusal>>
where
    E: Context + Spawner,
{
    let loaded = world.loaded;
    let code = match world.runs {
        Runs::Chain => loaded.module_at(program, height, world.blobs, stage)?,
        Runs::Query => loaded.queried_module(program, world.blobs, stage)?,
    };
    Ok(match code {
        None => Err(unknown(&world.store.view(layers.to_vec()), program)?),
        Some(Ok(code)) => Ok((world.runtime(), code)),
        Some(Err(fault)) => Err(refusal_of(fault)),
    })
}

pub async fn held<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: &[ProgramId],
    id: &BlobId,
    fuel: &mut Option<u64>,
) -> Result<bool>
where
    E: Context + Spawner,
{
    let told = custody(world, layers, stage, stack, id, fuel).await?;
    Ok(told.is_ok_and(|holding| holding.is_some()))
}

pub(crate) async fn custody<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: &[ProgramId],
    id: &BlobId,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Option<Holding>, Refusal>>
where
    E: Context + Spawner,
{
    let asked = blob::contract::Query::Held { blob: *id };
    let answer = query(
        world,
        layers,
        stage,
        stack,
        Origin::System,
        crate::bound(world.roles, role::BLOBS)?.clone(),
        abi::encode(&asked),
        fuel,
    )
    .await?;
    Ok(answer.and_then(|bytes| match abi::decode(&bytes)? {
        blob::contract::Reply::Held(holding) => Ok(holding),
        _ => Err(Refusal::new(
            reason::UNEXPECTED_REPLY,
            "the blobs program answered Held with another reply",
        )),
    }))
}

/// What the frame is charged for each message a run emits, on top of the
/// run it causes: the kernel's own work of dispatching it, which a message
/// refused before any run (an unknown target, too deep) costs too.
const EMIT_FUEL: u64 = 1_000;

pub struct Frame<'a> {
    pub fuel: Allowance<'a>,
    pub first_item: u64,
    pub next_item: u64,
    pub client: Option<String>,
}

pub struct Called {
    pub ticket: Ticket,
    pub target: ProgramId,
    pub payload: Vec<u8>,
    pub acting: Option<AccountNumber>,
    pub carried: bool,
}

pub struct Resumed {
    pub frame: FrameId,
    pub ticket: Ticket,
    pub answer: Answer,
}

pub struct Emitted {
    pub item: ItemRef,
    pub message: Message,
}

impl Emitted {
    pub fn as_its_emitter(&self) -> bool {
        self.message.acting.is_none()
    }
}

#[derive(Default)]
pub struct Effects {
    pub emitted: Vec<Emitted>,
    pub calls: Vec<Called>,
    pub resumes: Vec<Resumed>,
    pub deferred: bool,
    pub parked: Option<Suspended>,
    pub writes: Vec<Write>,
}

impl Effects {
    /// Whether the run sent nothing: no message, call, resume, deferral or
    /// park.
    pub fn quiet(&self) -> bool {
        let sent = !self.emitted.is_empty() || !self.calls.is_empty() || !self.resumes.is_empty();
        !sent && !self.deferred && self.parked.is_none()
    }
}

pub(crate) fn runs_op(call: &ProgramCall) -> bool {
    let resumes = matches!(call, ProgramCall::Resume { .. });
    resumes || call.starts().is_some()
}

/// Whether the ownership role guards what a run writes: an op, or an op
/// resumed, unless the kernel runs it, the validators' vote sent it, or it
/// is the ownership role's own. A network that binds no ownership role
/// guards nothing, so its runs note no write.
pub(crate) fn guarded(env: &Env, call: &ProgramCall) -> bool {
    let runs_an_op = runs_op(call);
    let by_the_kernel = env.origin == Origin::System;
    let voted = match &env.origin {
        Origin::Program(program) => env.roles.get(role::VALIDATORS) == Some(program),
        Origin::External(_) | Origin::System => false,
    };
    let Some(guardian) = env.roles.get(role::OWNERSHIP) else {
        return false;
    };
    let guards = *guardian == env.me;
    runs_an_op && !by_the_kernel && !voted && !guards
}

struct Execute<'a, 'f, E>
where
    E: Context + Spawner,
{
    world: World<'a, E>,
    env: Env,
    overlay: &'a mut Overlay,
    stage: &'a mut Stage,
    frame: &'a mut Frame<'f>,
    events: Vec<Vec<u8>>,
    effects: Effects,
    output: Vec<u8>,
    fault: Option<Error>,
    guarded: bool,
    touched: BTreeMap<Vec<u8>, Touch>,
    kept: Pieces,
}

/// What a run did to a key: whether the key held a value before, where the block had written it by
/// then, or else none, as the store says it still; and the kind it was claimed as.
struct Touch {
    existed: Option<bool>,
    claimed: Option<String>,
}

impl<E> Execute<'_, '_, E>
where
    E: Context + Spawner,
{
    fn note(&mut self, key: &[u8], claim: Option<String>) {
        if !self.guarded {
            return;
        }
        if let Some(touch) = self.touched.get_mut(key) {
            touch.claimed = claim.or(touch.claimed.take());
            return;
        }
        let place = self.world.loaded.place(&self.env.me);
        let touch = Touch {
            existed: self.overlay.get(place, key).map(|slot| slot.is_some()),
            claimed: claim,
        };
        self.touched.insert(key.to_vec(), touch);
    }

    fn place(&self) -> String {
        self.world.loaded.place(&self.env.me).to_owned()
    }

    fn put(&mut self, hash: abi::HashKind, kind: &str, body: &[u8]) -> Result<HostReply> {
        let id = match self.stage.put(hash, kind, body) {
            Ok(id) => id,
            Err(refusal) => return Ok(HostReply::Refused(refusal)),
        };
        let unread = self.put_unread(&id, kind, body.len() as u64)?;
        self.change(&id, namespace::Change::Alone(unread))?;
        Ok(HostReply::BlobId(id))
    }

    fn keep(
        &mut self,
        hash: abi::HashKind,
        kind: &str,
        body: &[u8],
        line: &[u8],
    ) -> Result<HostReply> {
        let id = match self.stage.put(hash, kind, body) {
            Ok(id) => id,
            Err(refusal) => return Ok(HostReply::Refused(refusal)),
        };
        let unread = self.put_unread(&id, kind, body.len() as u64)?;
        self.hold_on(id, line, unread)?;
        Ok(HostReply::BlobId(id))
    }

    fn hold_on(&mut self, id: BlobId, line: &[u8], unread: Option<Body>) -> Result<()> {
        let me = self.place();
        let key = namespace::line(&me, line);
        let before = namespace::latest(self.roster(&key)?.as_deref())?;
        if before == Some(id) {
            return self.change(&id, namespace::Change::Relist(unread));
        }
        self.overlay
            .set(namespace::BLOBS, key, namespace::blob(&id));
        self.overlay
            .set(namespace::BLOBS, namespace::on(&id, &me, line), Vec::new());
        self.change(&id, namespace::Change::List(unread))?;
        if let Some(old) = before {
            self.overlay
                .delete(namespace::BLOBS, namespace::on(&old, &me, line));
            self.change(&old, namespace::Change::Unlist)?;
        }
        Ok(())
    }

    async fn hold(&mut self, id: BlobId, line: &[u8], fuel: &mut Option<u64>) -> Result<HostReply> {
        let reader = Reader {
            world: self.world,
            layers: vec![&*self.overlay],
            stage: &*self.stage,
            env: &self.env,
            stack: &[],
            kept: &self.kept,
        };
        let is_held = reader.roster(&id)?.is_some();
        if !is_held {
            let Some(custody) = reader.in_custody(&id, fuel).await? else {
                return Ok(HostReply::Refused(Refusal::new(
                    reason::NOT_FOUND,
                    "no readable blob",
                )));
            };
            if let Some(header) = reader.receipted(custody) {
                self.stage.tell(id, header);
            }
        }
        let unread = self.held_unread(&id, fuel).await?;
        self.hold_on(id, line, unread)?;
        Ok(HostReply::Done)
    }

    fn releasing(&self, prefix: &[u8], fuel: &mut Option<u64>) -> Result<Option<Vec<abi::Entry>>> {
        let view = View::new(self.world.store.reads(), vec![&*self.overlay]);
        let rows = abi::Scan::prefix(prefix);
        Ok(view.scan_while(namespace::BLOBS, &rows, |_, _| {
            self.world.pays(fuel, price::RELEASED)
        })?)
    }

    /// Pays for the rows under a prefix that this block took away already, as [`Self::releasing`] does where
    /// it passes them: what a run spends decides what a block carries, so it is no less with the store unasked.
    fn pays_for_let_go(&self, prefix: &[u8], fuel: &mut Option<u64>) -> bool {
        let rows = abi::Scan::prefix(prefix);
        let hi = rows.hi.as_deref();
        let mut gone = self
            .overlay
            .range(namespace::BLOBS, &rows.lo, hi, rows.reverse);
        gone.all(|_| self.world.pays(fuel, price::RELEASED))
    }

    fn release(&mut self, id: &BlobId, fuel: &mut Option<u64>) -> Result<HostReply> {
        let me = self.place();
        let prefix = namespace::on_lines(id, &me);
        let roster = self.roster(&namespace::blob(id))?;
        let held_on = match namespace::may_be_on_a_line(roster.as_deref(), &me)? {
            true => self.releasing(&prefix, fuel)?,
            false => {
                debug_assert!(
                    (self.releasing(&prefix, &mut None)?).is_some_and(|rows| rows.is_empty()),
                    "a line of {me} holds {id:?}, and its roster counts none"
                );
                self.pays_for_let_go(&prefix, fuel).then(Vec::new)
            }
        };
        let Some(held_on) = held_on else {
            return Ok(HostReply::Refused(unpaid()));
        };
        for entry in held_on {
            let line = namespace::line_on(&entry.key, &prefix)?;
            self.overlay.delete(namespace::BLOBS, entry.key);
            let key = namespace::line(&me, &line);
            if namespace::latest(self.roster(&key)?.as_deref())? == Some(*id) {
                self.overlay.delete(namespace::BLOBS, key);
            }
        }
        self.change(id, namespace::Change::Release)?;
        Ok(HostReply::Done)
    }

    fn release_lines(&mut self, prefix: &[u8], fuel: &mut Option<u64>) -> Result<HostReply> {
        let me = self.place();
        let mine = namespace::lines(&me);
        let under = [mine.as_slice(), prefix].concat();
        let Some(held) = self.releasing(&under, fuel)? else {
            return Ok(HostReply::Refused(unpaid()));
        };
        for entry in held {
            let id = namespace::on_line(&entry.value)?;
            let line = entry.key.get(mine.len()..).unwrap_or_default();
            let on = namespace::on(&id, &me, line);
            self.overlay.delete(namespace::BLOBS, on);
            self.overlay.delete(namespace::BLOBS, entry.key);
            self.change(&id, namespace::Change::Unlist)?;
        }
        Ok(HostReply::Done)
    }

    fn change(&mut self, id: &BlobId, change: namespace::Change) -> Result<()> {
        let key = namespace::blob(id);
        let row = self.roster(&key)?;
        match namespace::changed(row.as_deref(), &self.place(), change)? {
            namespace::Roster::Unchanged => {}
            namespace::Roster::Written(value) => self.overlay.set(namespace::BLOBS, key, value),
            namespace::Roster::Dropped => match self.left_to_an_upload(id, row.as_deref())? {
                Some(value) => self.overlay.set(namespace::BLOBS, key, value),
                None => self.overlay.delete(namespace::BLOBS, key),
            },
        }
        Ok(())
    }

    /// The roster of a stowed blob no program holds any more, while an upload still names it: what
    /// it names stays readable, and members may have let go of the body.
    fn left_to_an_upload(&self, id: &BlobId, roster: Option<&[u8]>) -> Result<Option<Vec<u8>>> {
        let (Some(body), Some(blobs)) = (stowed::refused(roster)?, self.world.blobs_at()) else {
            return Ok(None);
        };
        let uploads = abi::Scan::prefix(blob::contract::index_prefix(id)).limit(1);
        let named = !self.written().scan(blobs, &uploads)?.is_empty();
        Ok(named.then(|| stowed::uploaded(blobs, body)))
    }

    /// Whether blocks are refused the bodies their holders say no block reads.
    fn stowing(&self) -> Result<bool> {
        let began = self.world.version >= Version::Stowed as u64;
        let Some(blobs) = self.world.blobs_at().filter(|_| began) else {
            return Ok(false);
        };
        Ok(self.written().get(blobs, STOWING)?.is_some())
    }

    /// What is kept of a body this program put, where it says none of its blocks read the kind.
    fn put_unread(&self, id: &BlobId, kind: &str, len: u64) -> Result<Option<Body>> {
        if !self.stowing()? {
            return Ok(None);
        }
        let says_unread = self.roster(&stowed::kind(&self.place(), kind))?.is_some();
        if !says_unread {
            return Ok(None);
        }
        let stowed = stowed::of(&self.written(), id)?;
        Ok(Some(Body {
            kind: kind.to_owned(),
            len,
            since: stowed.map_or(self.env.height, |stowed| stowed.since),
        }))
    }

    /// What is kept of a body this program holds without putting its bytes. One that blocks are
    /// refused stays so whoever holds it: members may have let go of it. No body is read for it, so
    /// one another program holds and that is not stowed is left to a pass over such blobs, and where
    /// the last pass is done every member keeps it.
    async fn held_unread(&self, id: &BlobId, fuel: &mut Option<u64>) -> Result<Option<Body>> {
        if !self.stowing()? {
            return Ok(None);
        }
        let roster = self.roster(&namespace::blob(id))?;
        let refused = stowed::refused(roster.as_deref())?;
        if refused.is_some() {
            return Ok(refused);
        }
        let unknown = roster.is_some() && stowed::told(roster.as_deref())?.is_none();
        if unknown {
            return Ok(None);
        }
        let Some(header) = self.reader().stat(id, fuel).await? else {
            return Ok(None);
        };
        self.put_unread(id, &header.kind, header.len)
    }

    fn say_unread(&mut self, kind: &str) -> Result<HostReply> {
        let key = stowed::kind(&self.place(), kind);
        if self.roster(&key)?.is_none() {
            self.overlay.set(namespace::BLOBS, key, Vec::new());
        }
        Ok(HostReply::Done)
    }

    /// Each roster's entry of a holder whose blocks do not read the blob's kind says so from here on.
    fn stow(&mut self, blobs: Vec<Unstowed>) -> Result<HostReply> {
        let keeps_the_blobs = self.env.roles.get(role::BLOBS) == Some(&self.env.me);
        if !keeps_the_blobs {
            return Ok(HostReply::Refused(Refusal::new(
                reason::UNAUTHORIZED,
                "only the program bound to the blobs role stows what others hold",
            )));
        }
        for Unstowed { id, kind, len } in blobs {
            let key = namespace::blob(&id);
            let Some(roster) = self.roster(&key)? else {
                continue;
            };
            let Some(mut holders) = namespace::holders(&roster)? else {
                continue;
            };
            let stowed = stowed::told(Some(&roster))?;
            let body = Body {
                kind,
                len,
                since: stowed.map_or(self.env.height, |stowed| stowed.since),
            };
            let mut restowed = false;
            for (holder, held) in &mut holders {
                let to_say = held
                    .unread()
                    .is_none()
                    .then(|| self.roster(&stowed::kind(holder, &body.kind)))
                    .transpose()?;
                if to_say.flatten().is_some() {
                    *held = held.stowed(body.clone());
                    restowed = true;
                }
            }
            if restowed {
                self.overlay
                    .set(namespace::BLOBS, key, abi::encode(&holders));
            }
        }
        Ok(HostReply::Done)
    }

    fn reader(&self) -> Reader<'_, E> {
        Reader {
            world: self.world,
            layers: vec![&*self.overlay],
            stage: &*self.stage,
            env: &self.env,
            stack: &[],
            kept: &self.kept,
        }
    }

    fn written(&self) -> View<'_> {
        View::new(self.world.store.reads(), vec![&*self.overlay])
    }

    fn roster(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let view = View::new(self.world.store.reads(), vec![&*self.overlay]);
        Ok(view.get(namespace::BLOBS, key)?)
    }

    /// Keeps the message for the frame to run once this handler returns.
    fn emit(&mut self, message: Message) -> HostReply {
        let item = ItemRef {
            source: self.env.me.clone(),
            item: self.frame.next_item,
        };
        self.frame.next_item += 1;
        self.effects.emitted.push(Emitted {
            item: item.clone(),
            message,
        });
        HostReply::Item(item)
    }

    fn call(
        &mut self,
        target: ProgramId,
        payload: Vec<u8>,
        acting: Option<AccountNumber>,
        carried: bool,
    ) -> Result<HostReply> {
        let target = self
            .world
            .loaded
            .called(&target, self.world.height)
            .to_owned();
        let ticket = parked::take_ticket(self.world.store.reads(), self.overlay)?;
        self.effects.calls.push(Called {
            ticket,
            target,
            payload,
            acting,
            carried,
        });
        Ok(HostReply::Ticket(ticket))
    }

    fn defer(&mut self) -> HostReply {
        let Cause::Call { ticket } = self.env.cause else {
            return HostReply::Refused(Refusal::new(
                reason::WRONG_STATE,
                "this run answers no call",
            ));
        };
        self.effects.deferred = true;
        HostReply::Ticket(ticket)
    }

    fn resume(&mut self, frame: FrameId, ticket: Ticket, answer: Answer) -> Result<HostReply> {
        let from_the_role = self.world.roles.get(role::AWAITS) == Some(&self.env.me);
        if !from_the_role {
            return Ok(HostReply::Refused(Refusal::new(
                reason::UNAUTHORIZED,
                "only the awaits role resumes a frame",
            )));
        }
        let view = View::new(self.world.store.reads(), vec![&*self.overlay]);
        let parked = parked::record(&view, frame)?.is_some();
        let resuming = self
            .effects
            .resumes
            .iter()
            .any(|resumed| resumed.frame == frame);
        if !parked || resuming {
            return Ok(HostReply::Refused(Refusal::new(
                reason::NOT_FOUND,
                format!("frame {frame} is not parked"),
            )));
        }
        self.effects.resumes.push(Resumed {
            frame,
            ticket,
            answer,
        });
        Ok(HostReply::Done)
    }
}

#[async_trait::async_trait]
impl<E> runtime::Host for Execute<'_, '_, E>
where
    E: Context + Spawner,
{
    fn version(&self) -> u64 {
        self.world.version
    }

    fn making_or_dropping_the_instance(&self) {
        self.world.making_or_dropping_the_instance();
    }

    fn made_or_dropped_the_instance(&self) {
        self.world.made_or_dropped_the_instance();
    }

    fn held(&self, bytes: u64) {
        self.world.loaded.most_held.held(&self.env.me, bytes);
    }

    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply {
        let _waiting = self.world.waiting(&op);
        let place = self.place();
        let result = match op {
            HostOp::Set { key, value } => {
                self.note(&key, None);
                self.overlay.set(&place, key, value);
                Ok(HostReply::Done)
            }
            HostOp::SetOwned { key, value, kind } => {
                self.note(&key, Some(kind));
                self.overlay.set(&place, key, value);
                Ok(HostReply::Done)
            }
            HostOp::Delete(key) => {
                self.note(&key, None);
                self.overlay.delete(&place, key);
                Ok(HostReply::Done)
            }
            HostOp::BlobPutAlone { hash, kind, body } => self.put(hash, &kind, &body),
            HostOp::BlobRelease(id) => self.release(&id, fuel),
            HostOp::BlobPut {
                hash,
                kind,
                body,
                line,
            } => self.keep(hash, &kind, &body, &line),
            HostOp::BlobReleaseLines { prefix } => self.release_lines(&prefix, fuel),
            HostOp::BlobHold { id, line } => self.hold(id, &line, fuel).await,
            HostOp::BlobUnread { kind } => self.say_unread(&kind),
            HostOp::BlobStow { blobs } => self.stow(blobs),
            HostOp::Emit(message) => {
                *fuel = fuel.map(|left| left.saturating_sub(EMIT_FUEL));
                Ok(self.emit(message))
            }
            HostOp::Await {
                target,
                payload,
                acting,
            } => {
                *fuel = fuel.map(|left| left.saturating_sub(EMIT_FUEL));
                self.call(target, payload, acting, false)
            }
            HostOp::Carry {
                target,
                payload,
                account,
            } => {
                *fuel = fuel.map(|left| left.saturating_sub(EMIT_FUEL));
                self.call(target, payload, Some(account), true)
            }
            HostOp::Defer => Ok(self.defer()),
            HostOp::Client => Ok(HostReply::Client(self.frame.client.clone())),
            HostOp::Resume {
                frame,
                ticket,
                answer,
            } => self.resume(frame, ticket, answer),
            HostOp::Event(bytes) => {
                self.events.push(bytes);
                Ok(HostReply::Done)
            }
            HostOp::Output(bytes) => {
                self.output = bytes;
                Ok(HostReply::Done)
            }
            HostOp::Respond(_) => Ok(HostReply::Refused(Refusal::new(
                reason::UNSUPPORTED,
                "an op does not respond",
            ))),
            other => {
                let reader = Reader {
                    world: self.world,
                    layers: vec![&*self.overlay],
                    stage: &*self.stage,
                    env: &self.env,
                    stack: &[],
                    kept: &self.kept,
                };
                query::served(&reader, other, fuel).await
            }
        };
        match result {
            Ok(reply) => reply,
            Err(error) => {
                self.fault = Some(error);
                query::unserved()
            }
        }
    }
}

/// Keeps that a program's block read a body no block is to read, by the code it runs.
fn reads_unread<E>(world: World<'_, E>, overlay: &mut Overlay, program: &str) -> Result<()>
where
    E: Context + Spawner,
{
    let Some(code) = world.loaded.code(program) else {
        return Ok(());
    };
    let key = stowed::reader(world.loaded.place(program));
    let code = abi::encode(&code);
    let kept = View::new(world.store.reads(), vec![&*overlay]).get(namespace::BLOBS, &key)?;
    if kept.as_ref() != Some(&code) {
        overlay.set(namespace::BLOBS, key, code);
    }
    Ok(())
}

pub async fn execute<E>(
    world: World<'_, E>,
    overlay: &mut Overlay,
    stage: &mut Stage,
    frame: &mut Frame<'_>,
    program: &str,
    suspended: Option<Suspended>,
    invocation: Invocation,
) -> Result<(Receipt, Effects)>
where
    E: Context + Spawner,
{
    let height = invocation.env.height;
    let read_unread = AtomicBool::new(false);
    let world = World {
        seen: world.seeing(&read_unread),
        ..world
    };
    let loading = world.entered(Owner::Wait(Wait::Loading));
    let module = match world
        .loaded
        .module_at(program, height, world.blobs, &*stage)?
    {
        None => {
            return Ok((
                crate::rejected(
                    program,
                    unknown(&world.store.view(vec![&*overlay]), program)?,
                ),
                Effects::default(),
            ));
        }
        Some(Err(fault)) => {
            return Ok((
                crate::rejected(program, refusal_of(fault)),
                Effects::default(),
            ));
        }
        Some(Ok(module)) => module,
    };
    drop(loading);
    let checkpoint = overlay.checkpoint();
    let mut fuel = *frame.fuel;
    let may_park = runs_op(&invocation.call);
    let guarded = guarded(&invocation.env, &invocation.call);
    let guardian = invocation
        .env
        .roles
        .get(role::OWNERSHIP)
        .filter(|_| guarded)
        .cloned();
    let work = Work::of(program, &invocation.call);
    let (verdict, events, mut effects, output, fault, touched) = {
        let mut unit = Execute {
            world,
            env: invocation.env.clone(),
            overlay: &mut *overlay,
            stage: &mut *stage,
            frame: &mut *frame,
            events: Vec::new(),
            effects: Effects::default(),
            output: Vec::new(),
            fault: None,
            guarded,
            touched: BTreeMap::new(),
            kept: Pieces::default(),
        };
        let runtime = world.loaded.runtime(height);
        let _running = world.entered(Owner::Run(work.clone()));
        let verdict = match (suspended, may_park) {
            (Some(suspended), _) => {
                runtime
                    .resume(suspended, invocation, &mut unit, &mut fuel)
                    .await
            }
            (None, true) => {
                runtime
                    .start(&module, invocation, &mut unit, &mut fuel)
                    .await
            }
            (None, false) => runtime
                .run(&module, invocation, &mut unit, &mut fuel)
                .await
                .map(Ran::Done),
        };
        (
            verdict,
            unit.events,
            unit.effects,
            unit.output,
            unit.fault,
            unit.touched,
        )
    };
    *frame.fuel = fuel;
    if let Some(fault) = fault {
        return Err(fault);
    }
    let outcome = match verdict {
        Ok(Ran::Done(Ok(()))) => Outcome::Applied { output },
        Ok(Ran::Done(Err(refusal))) => Outcome::Rejected(refusal),
        Ok(Ran::Parked(suspended)) => {
            effects.parked = Some(suspended);
            Outcome::Applied { output }
        }
        Err(fault) => Outcome::Rejected(refusal_of(fault)),
    };
    let applied = matches!(outcome, Outcome::Applied { .. });
    let read_unread = applied && read_unread.load(Ordering::Relaxed);
    if read_unread {
        reads_unread(world, overlay, program)?;
    }
    let effects = match &outcome {
        Outcome::Applied { .. } => Effects {
            writes: match &guardian {
                Some(guardian) => written(world, overlay, program, guardian, touched)?,
                None => Vec::new(),
            },
            ..effects
        },
        Outcome::Rejected(_) => {
            world.refused(work);
            overlay.restore(checkpoint);
            Effects::default()
        }
    };
    let receipt = Receipt {
        program: program.to_owned(),
        outcome,
        events,
        nested: Vec::new(),
    };
    Ok((receipt, effects))
}

/// What `guardian` is asked of the keys a run wrote: those it claimed as it made them, and those it
/// changed that `guardian` holds a record of. No guarded run writes the guardian's rows, so they are
/// still what they were at each write.
fn written<E>(
    world: World<'_, E>,
    overlay: &Overlay,
    program: &str,
    guardian: &str,
    touched: BTreeMap<Vec<u8>, Touch>,
) -> Result<Vec<Write>>
where
    E: Context + Spawner,
{
    if touched.is_empty() {
        return Ok(Vec::new());
    }
    let (rows, records) = (world.loaded.place(program), world.loaded.place(guardian));
    let view = View::new(world.store.reads(), vec![overlay]);
    let ids = recorded_under(&view, records, program)?;
    let mut writes = Vec::new();
    for (key, Touch { existed, claimed }) in touched {
        let recorded = is_recorded(&view, records, &ids, &key)?;
        let of_no_owner = !recorded && claimed.is_none();
        if of_no_owner {
            continue;
        }
        let existed = match existed {
            Some(existed) => existed,
            None => world.store.reads().get(rows, &key)?.is_some(),
        };
        let kept = overlay.get(rows, &key).flatten().is_some();
        let changed = existed || kept;
        let created = !existed && kept;
        let claims = created && claimed.is_some();
        let asks = claims || (changed && recorded);
        if !asks {
            continue;
        }
        writes.push(Write {
            key,
            claimed,
            existed,
            kept,
        });
    }
    Ok(writes)
}

/// The ids a record of a program's key may stand under: its own, and each one it follows from.
fn recorded_under(view: &View<'_>, records: &str, program: &str) -> Result<Vec<ProgramId>> {
    let mut ids = Vec::new();
    let mut next = Some(program.to_owned());
    while let Some(id) = next.filter(|id| !ids.contains(id)) {
        let follows = view.get(records, &ownership::follows_key(&id))?;
        next = follows.and_then(|from| abi::decode(&from).ok());
        ids.push(id);
    }
    Ok(ids)
}

fn is_recorded(view: &View<'_>, records: &str, ids: &[ProgramId], key: &[u8]) -> Result<bool> {
    for id in ids {
        let record = ownership::record_key(id, key);
        if view.get(records, &record)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn discard_unrostered(
    storage: &Reads,
    overlay: &Overlay,
    stage: &mut Stage,
) -> Result<()> {
    let view = View::new(storage, vec![overlay]);
    let mut kept = BTreeSet::new();
    for id in stage.ids() {
        let rostered = view.get(namespace::BLOBS, &namespace::blob(id))?.is_some();
        if rostered {
            kept.insert(*id);
        }
    }
    stage.retain(|id| kept.contains(id));
    Ok(())
}

#[cfg(test)]
mod kernel_tests {
    use super::{kernel_ask, kernel_at, kernel_read_call};
    use abi::ProgramCall;
    use abi::kernel::{Ask, Read, awaits, programs};

    #[test]
    fn a_kernel_ask_goes_as_its_entry_from_the_activation_and_as_the_role_s_bytes_below_it() {
        let from = 10;
        assert!(!kernel_at(from - 1, from));
        assert!(kernel_at(from, from));
        let ask = Ask::Awaits(awaits::Ask::Close { frame: 4 });
        let read = Read::Programs(programs::Read::Hooks(9));
        assert_eq!(
            kernel_ask(ask.clone(), kernel_at(from, from)),
            ProgramCall::Kernel(ask.clone())
        );
        assert_eq!(
            kernel_ask(ask.clone(), kernel_at(from - 1, from)),
            ProgramCall::Execute(ask.inner())
        );
        assert_eq!(
            kernel_read_call(read.clone(), kernel_at(from, from)),
            ProgramCall::KernelRead(read.clone())
        );
        assert_eq!(
            kernel_read_call(read.clone(), kernel_at(from - 1, from)),
            ProgramCall::Query(read.inner())
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    use super::{Error, Limits, Loaded, Rules, Rulings, Slot, refusal_of};
    use abi::{HashKind, Refusal, reason};
    use blob::{Blobs, Layered, Stage};

    const EMPTY_MODULE: &[u8] = b"\0asm\x01\0\0\0";
    const EXPORTS_ITS_MEMORY: &[u8] = b"\0asm\x01\0\0\0\x05\x03\x01\0\x01\x07\x05\x01\x01m\x02\0";
    const COUNTED_FROM: u64 = 5;
    const METERED_FROM: u64 = 9;

    fn held(dir: &tempfile::TempDir) -> (Blobs, abi::BlobId) {
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let code = stage
            .put(HashKind::Sha256, "program", EMPTY_MODULE)
            .unwrap();
        blobs.promote(stage).unwrap();
        (blobs, code)
    }

    fn compiled(loaded: &Loaded, program: &str) -> Vec<Rules> {
        let Some(Slot::Running { compiled, .. }) = loaded.programs.get(program) else {
            panic!("{program} is not running");
        };
        [Rules::Native, Rules::Counted, Rules::Bounded]
            .into_iter()
            .filter(|rules| compiled.under(*rules).lock().unwrap().is_some())
            .collect()
    }

    fn loaded(dir: &tempfile::TempDir, limits: Option<Limits>) -> Loaded {
        let rulings = Rulings {
            counted_depth_from: COUNTED_FROM,
            metered_from: METERED_FROM,
            follows_from: 0,
            calls_follow_from: 0,
        };
        let images = dir.path().join("images");
        Loaded::new(runtime::Limits::default(), limits, rulings, images)
    }

    fn limited(dir: &tempfile::TempDir) -> Loaded {
        loaded(dir, Some(Limits::default()))
    }

    fn kept(images: &Path) -> Vec<String> {
        let Ok(engines) = std::fs::read_dir(images) else {
            return Vec::new();
        };
        let mut kept: Vec<String> = engines
            .flat_map(|engine| std::fs::read_dir(engine.unwrap().path()).unwrap())
            .map(|file| file.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        kept
    }

    fn stamps(images: &Path) -> Vec<std::time::SystemTime> {
        std::fs::read_dir(images)
            .unwrap()
            .flat_map(|engine| std::fs::read_dir(engine.unwrap().path()).unwrap())
            .map(|file| file.unwrap().metadata().unwrap().modified().unwrap())
            .collect()
    }

    fn prepare(loaded: &Loaded, code: &abi::BlobId, height: u64) {
        let job = runtime::prepare::Job {
            code: blob::name_of(code),
            engines: loaded.recipes(height),
            memory_bytes: u64::MAX,
            wasm: EMPTY_MODULE.to_vec(),
        };
        job.run(&loaded.images).unwrap();
    }

    #[test]
    fn a_prepared_code_lands_and_runs_under_either_limits_on_what_was_prepared() {
        let limits = Some(Limits::default());
        let cases = [
            (limits, None, false),
            (limits, None, true),
            (None, limits, false),
            (None, limits, true),
        ];
        for (landed, voted, founding) in cases {
            for height in [COUNTED_FROM - 1, COUNTED_FROM, METERED_FROM] {
                let dir = tempfile::tempdir().unwrap();
                let (blobs, code) = held(&dir);
                let mut loaded = loaded(&dir, landed);
                let unstaged = Stage::default();
                let layered = Layered {
                    stage: &unstaged,
                    blobs: &blobs,
                };
                match founding {
                    true => loaded
                        .compile_all(&BTreeSet::from([code]), height, &layered)
                        .unwrap(),
                    false => prepare(&loaded, &code, height),
                }
                let images = loaded.images.clone();
                let prepared = (kept(&images), stamps(&images));
                let compiled = loaded.load(&layered, &code, height);
                let compiled = compiled.unwrap().unwrap().unwrap();
                loaded.admit("p".to_owned(), code, compiled);
                for limits in [landed, voted] {
                    loaded.set_limits(runtime::Limits::default(), limits);
                    let ran = loaded.module_at("p", height, &blobs, &unstaged).unwrap();
                    assert!(matches!(ran, Some(Ok(_))));
                }
                assert_eq!((kept(&images), stamps(&images)), prepared);
            }
        }
    }

    #[test]
    fn a_program_has_taken_in_the_code_it_runs_and_the_one_it_ran_just_before() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let mut loaded = limited(&dir);
        let stage = Stage::default();
        let layered = Layered {
            stage: &stage,
            blobs: &blobs,
        };
        let taken_in = |loaded: &Loaded, program: &str| {
            let module = loaded.taken_in(program, &code, &layered).unwrap();
            module.is_some()
        };
        let rows = BTreeMap::from([("p".to_owned(), code)]);
        loaded.sync(&rows, &BTreeMap::new(), 1, &blobs).unwrap();
        assert!(taken_in(&loaded, "p") && !taken_in(&loaded, "q"));
        loaded.sync(&BTreeMap::new(), &rows, 1, &blobs).unwrap();
        assert!(taken_in(&loaded, "p") && loaded.took_in("p", &code));
        loaded.rename("p", "q".to_owned(), "p".to_owned());
        assert!(taken_in(&loaded, "q") && !taken_in(&loaded, "p"));
        loaded.unload("q");
        assert!(!taken_in(&loaded, "q") && !loaded.took_in("q", &code));
        let missing = abi::BlobId::Sha256([7; 32]);
        let rows = BTreeMap::from([("p".to_owned(), missing)]);
        loaded.sync(&BTreeMap::new(), &rows, 1, &blobs).unwrap();
        assert!(loaded.took_in("p", &missing));
        let unheld = loaded.taken_in("p", &missing, &layered);
        assert!(matches!(unheld, Err(Error::BlobUnavailable(id)) if id == missing));
    }

    #[test]
    fn a_node_that_starts_compiles_every_engine_a_later_block_may_run_and_nothing_older() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let wanted = BTreeMap::from([("a".to_owned(), code), ("b".to_owned(), code)]);
        let limits = Some(Limits::default());
        for (next, limits, runs) in [
            (
                COUNTED_FROM - 1,
                None,
                vec![Rules::Native, Rules::Counted, Rules::Bounded],
            ),
            (COUNTED_FROM, None, vec![Rules::Counted, Rules::Bounded]),
            (METERED_FROM, None, vec![Rules::Counted, Rules::Bounded]),
            (METERED_FROM, limits, vec![Rules::Bounded]),
        ] {
            let mut loaded = loaded(&dir, limits);
            loaded
                .sync(&wanted, &BTreeMap::new(), next, &blobs)
                .unwrap();
            assert_eq!(compiled(&loaded, "a"), runs);
            assert_eq!(compiled(&loaded, "b"), runs);
        }
    }

    /// Leaves what a compiler that gives up on every code leaves in place of its images.
    fn unmake(images: &Path) {
        for engine in std::fs::read_dir(images).unwrap() {
            for file in std::fs::read_dir(engine.unwrap().path()).unwrap() {
                let path = file.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy();
                let is_image = !name.ends_with(".sum") && !name.ends_with(".rewritten");
                if is_image {
                    std::fs::rename(&path, format!("{}.unmade", path.display())).unwrap();
                }
            }
        }
    }

    #[test]
    fn a_code_that_runs_and_this_computer_cannot_compile_is_named_and_refused_as_before() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        let started = || {
            let mut loaded = limited(&dir);
            loaded.sync(&wanted, &BTreeMap::new(), 1, &blobs).unwrap();
            loaded
        };
        let made = started();
        assert_eq!(made.unmade(1), None);
        unmake(&made.images);
        let unmade = started();
        assert_eq!(unmade.unmade(1), Some((&"a".to_owned(), code)));
        let ran = unmade.module_at("a", 1, &blobs, &Stage::default());
        let Ok(Some(Err(fault))) = ran else {
            panic!("the code compiled");
        };
        let refusal = Refusal::new(
            reason::UNSUPPORTED,
            "the code is not a wasm module this network runs",
        );
        assert_eq!(refusal_of(fault), refusal);
    }

    #[test]
    fn a_start_reads_no_code_whose_module_is_kept_and_runs_none_whose_code_it_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let lacked = abi::BlobId::Sha256([7; 32]);
        let mut loaded = limited(&dir);
        for kept in [code, lacked] {
            let job = runtime::prepare::Job {
                code: blob::name_of(&kept),
                engines: loaded.recipes(METERED_FROM),
                memory_bytes: u64::MAX,
                wasm: EXPORTS_ITS_MEMORY.to_vec(),
            };
            job.run(&loaded.images).unwrap();
        }
        let wanted = BTreeMap::from([("a".to_owned(), code), ("b".to_owned(), lacked)]);
        loaded
            .sync(&wanted, &BTreeMap::new(), METERED_FROM, &blobs)
            .unwrap();
        let stage = Stage::default();
        let ran = loaded.module_at("a", METERED_FROM, &blobs, &stage);
        let Ok(Some(Ok(ran))) = ran else {
            panic!("the kept module does not run");
        };
        assert!(ran.exports("m"), "the code was read and compiled");
        assert!(matches!(
            loaded.programs.get("b"),
            Some(Slot::Awaiting { .. })
        ));
    }

    #[test]
    fn a_restart_reads_the_kept_modules_and_a_sweep_drops_codes_no_longer_run() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let images = dir.path().join("images");
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        let mut first = limited(&dir);
        first.sync(&wanted, &BTreeMap::new(), 1, &blobs).unwrap();
        let kept_first = kept(&images);
        assert_eq!(
            kept_first.len(),
            3,
            "a module, its digest and what the code was rewritten to"
        );
        let stamped = stamps(&images);
        let mut again = limited(&dir);
        again.sync(&wanted, &BTreeMap::new(), 1, &blobs).unwrap();
        again.sweep_images(&BTreeSet::new(), 1);
        assert_eq!(kept(&images), kept_first);
        assert_eq!(stamps(&images), stamped);
        let mut emptied = limited(&dir);
        emptied
            .sync(&BTreeMap::new(), &BTreeMap::new(), 1, &blobs)
            .unwrap();
        emptied.sweep_images(&BTreeSet::new(), 1);
        assert!(kept(&images).is_empty());
    }

    #[test]
    fn a_block_runs_under_the_limits_in_force_or_else_under_the_rules_of_its_height() {
        let dir = tempfile::tempdir().unwrap();
        let free = loaded(&dir, None);
        assert!(std::ptr::eq(free.runtime(COUNTED_FROM - 1), &free.native));
        for height in [COUNTED_FROM, METERED_FROM - 1, METERED_FROM] {
            assert!(std::ptr::eq(free.runtime(height), &free.counted));
        }
        assert!(std::ptr::eq(free.queries(), &free.bounded));
        assert_eq!((free.frame_fuel(), free.query_budget()), (None, None));
        let fuel = Limits::default().fuel;
        assert_eq!(free.standing_budget(), fuel);
        let limited = limited(&dir);
        assert!(std::ptr::eq(
            limited.runtime(METERED_FROM),
            &limited.bounded
        ));
        assert_eq!(
            (limited.frame_fuel(), limited.query_budget()),
            (Some(fuel), Some(fuel))
        );
    }

    #[test]
    fn a_network_founded_with_a_frame_budget_keeps_it_until_a_vote_sets_limits() {
        let dir = tempfile::tempdir().unwrap();
        let founded = runtime::Limits {
            fuel: Some(9),
            memory_bytes: Some(1 << 20),
        };
        let mut loaded = loaded(&dir, None);
        loaded.set_limits(founded, None);
        assert_eq!(loaded.frame_fuel(), Some(9));
        assert_eq!(loaded.queries().limits().memory_bytes, Some(1 << 20));
        assert_eq!(loaded.query_budget(), None);
        let limits = Limits::default();
        loaded.set_limits(founded, Some(limits));
        assert_eq!(loaded.frame_fuel(), Some(limits.fuel));
    }

    #[test]
    fn new_limits_hold_without_compiling_a_code_again() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let mut loaded = limited(&dir);
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        loaded
            .sync(&wanted, &BTreeMap::new(), METERED_FROM, &blobs)
            .unwrap();
        let limits = Limits {
            fuel: 7,
            memory_bytes: 1 << 20,
            block_fuel: 70,
        };
        loaded.set_limits(runtime::Limits::default(), Some(limits));
        assert_eq!(
            (loaded.frame_fuel(), loaded.query_budget()),
            (Some(7), Some(7))
        );
        assert_eq!(loaded.standing_budget(), 7);
        loaded.meter_queries(Some(5));
        assert_eq!(loaded.standing_budget(), 5);
        let runtime = loaded.runtime(METERED_FROM);
        assert_eq!(runtime.limits().memory_bytes, Some(1 << 20));
        assert_eq!(compiled(&loaded, "a"), vec![Rules::Bounded]);
    }

    #[test]
    fn limits_voted_off_run_what_was_compiled_for_them_until_a_start_compiles_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let images = dir.path().join("images");
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        let none = BTreeMap::new();
        let mut voted = limited(&dir);
        voted.sync(&wanted, &none, METERED_FROM, &blobs).unwrap();
        let before = (kept(&images), stamps(&images));
        voted.set_limits(runtime::Limits::default(), None);
        for _ in 0..2 {
            let ran = voted.module_at("a", METERED_FROM, &blobs, &Stage::default());
            assert!(matches!(ran, Ok(Some(Ok(_)))));
        }
        assert_eq!((kept(&images), stamps(&images)), before);
        let mut started = loaded(&dir, None);
        started.sync(&wanted, &none, METERED_FROM, &blobs).unwrap();
        started.sweep_images(&BTreeSet::new(), METERED_FROM);
        assert_eq!(kept(&images).len(), 2 * before.0.len());
    }

    #[test]
    fn a_founded_budget_is_spent_on_the_engine_it_was_founded_on_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let founded = runtime::Limits {
            fuel: Some(9),
            memory_bytes: None,
        };
        let mut loaded = limited(&dir);
        loaded.set_limits(founded, Some(Limits::default()));
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        loaded
            .sync(&wanted, &BTreeMap::new(), METERED_FROM, &blobs)
            .unwrap();
        assert_eq!(compiled(&loaded, "a"), vec![Rules::Counted, Rules::Bounded]);
    }

    #[test]
    fn a_start_removes_the_images_of_an_engine_no_block_of_its_network_runs_on() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let images = dir.path().join("images");
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        let none = BTreeMap::new();
        let mut free = loaded(&dir, None);
        free.sync(&wanted, &none, METERED_FROM, &blobs).unwrap();
        let of_two = kept(&images).len();
        let mut started = limited(&dir);
        started.sync(&wanted, &none, METERED_FROM, &blobs).unwrap();
        started.sweep_images(&BTreeSet::new(), METERED_FROM);
        assert_eq!(2 * kept(&images).len(), of_two);
        let ran = started.module_at("a", METERED_FROM, &blobs, &Stage::default());
        assert!(matches!(ran, Ok(Some(Ok(_)))));
    }
}
