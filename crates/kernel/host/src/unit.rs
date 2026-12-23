use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::AccountNumber;
use abi::kernel::awaits::{Answer, FrameId, Ticket};
use abi::kernel::ownership::{self, Write};
use abi::{
    BlobId, Cause, Env, HostOp, HostReply, Invocation, ItemRef, Message, Origin, Outcome,
    ProgramCall, ProgramId, Receipt, Refusal, Roles, reason, role,
};
use blob::{Blobs, Decoded, Layered, Stage};
use commonware_runtime::Spawner;
use commonware_storage::Context;
use runtime::{Code, Fault, Limits, Ran, Runtime, Side, Suspended};
use state::{Committed, Overlay, Reads, View};

use crate::clock::{Clock, Entered, Owner, Wait};
use crate::reads::{ReadSet, Recorder};
use crate::{Error, Result, crypto, namespace, parked};

#[derive(Clone)]
pub struct Loaded {
    runtime: Runtime,
    counted: Runtime,
    counted_depth_from: u64,
    queries: Runtime,
    query_fuel: Option<u64>,
    programs: BTreeMap<ProgramId, Slot>,
    places: Places,
    follows_from: u64,
    calls_follow_from: u64,
    prepared: Prepared,
    images: PathBuf,
}

#[derive(Clone, Default)]
struct Prepared(Arc<Mutex<BTreeMap<BlobId, Cells>>>);

#[derive(Clone, Default)]
struct Cells {
    native: Compiled,
    counted: Compiled,
}

impl Cells {
    fn compile(
        &self,
        native: &Runtime,
        counted: Option<&Runtime>,
        code: &BlobId,
        blobs: &Layered<'_>,
        images: &Path,
    ) -> Result<()> {
        compiled_once(native, &self.native, code, blobs, images)?;
        if let Some(counted) = counted {
            compiled_once(counted, &self.counted, code, blobs, images)?;
        }
        Ok(())
    }
}

impl Prepared {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<BlobId, Cells>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cells(&self, code: &BlobId) -> Cells {
        self.lock().get(code).cloned().unwrap_or_default()
    }

    fn take(&self, code: &BlobId) -> Option<Cells> {
        self.lock().remove(code)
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

    fn runs_as<'p>(&'p self, program: &'p str) -> &'p str {
        self.followed
            .get(program)
            .or_else(|| self.refused.get(program))
            .map_or(program, String::as_str)
    }

    pub(crate) fn place<'p>(&'p self, program: &'p str) -> &'p str {
        self.placed.get(program).map_or(program, String::as_str)
    }

    fn is_place(&self, program: &str) -> bool {
        self.placed.values().any(|place| place == program)
    }
}

#[derive(Clone)]
pub enum Slot {
    Running {
        code: BlobId,
        module: Code,
        counted: Compiled,
        metered: Compiled,
    },
    Awaiting {
        code: BlobId,
    },
}

type Compiled = Arc<Mutex<Option<std::result::Result<Code, Fault>>>>;

impl Loaded {
    pub fn new(
        limits: Limits,
        query_fuel: Option<u64>,
        counted_depth_from: u64,
        follows_from: u64,
        calls_follow_from: u64,
        images: PathBuf,
    ) -> Loaded {
        let metered = Limits {
            fuel: Some(u64::MAX),
            ..limits
        };
        Loaded {
            runtime: Runtime::new(limits),
            counted: Runtime::counted(limits),
            counted_depth_from,
            queries: Runtime::counted(metered),
            query_fuel,
            programs: BTreeMap::new(),
            places: Places::default(),
            follows_from,
            calls_follow_from,
            prepared: Prepared::default(),
            images,
        }
    }

    pub fn images(&self) -> &Path {
        &self.images
    }

    pub fn sweep_images(&self) -> Result<()> {
        let codes = self
            .programs
            .values()
            .map(|slot| match slot {
                Slot::Running { code, .. } | Slot::Awaiting { code } => blob::name_of(code),
            })
            .collect();
        let runtimes = [&self.runtime, &self.counted, &self.queries];
        Runtime::sweep_kept(&self.images, &runtimes, &codes).map_err(Error::Images)
    }

    pub fn limits(&self) -> Limits {
        self.runtime.limits()
    }

    pub fn runtime(&self, height: u64) -> &Runtime {
        match self.counts_depth_at(height) {
            true => &self.counted,
            false => &self.runtime,
        }
    }

    fn counts_depth_at(&self, height: u64) -> bool {
        height >= self.counted_depth_from
    }

    fn counts_depth(&self) -> bool {
        self.counted_depth_from < u64::MAX
    }

    pub fn counted_depth_from(&self) -> u64 {
        self.counted_depth_from
    }

    pub fn queries(&self) -> &Runtime {
        &self.queries
    }

    pub fn query_fuel(&self) -> Option<u64> {
        self.query_fuel
    }

    pub fn query_budget(&self) -> u64 {
        self.query_fuel.unwrap_or(u64::MAX)
    }

    pub fn meter_queries(&mut self, query_fuel: Option<u64>) {
        self.query_fuel = query_fuel;
    }

    pub fn module(&self, program: &str) -> Option<&Code> {
        match self.programs.get(program)? {
            Slot::Running { module, .. } => Some(module),
            Slot::Awaiting { .. } => None,
        }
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

    pub fn load(
        &self,
        blobs: &Layered<'_>,
        id: &BlobId,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        compiled_once(
            &self.runtime,
            &self.prepared.cells(id).native,
            id,
            blobs,
            &self.images,
        )
    }

    pub fn compile(&self, codes: &BTreeSet<BlobId>, blobs: &Layered<'_>) -> Result<()> {
        let counted = self.counts_depth().then_some(&self.counted);
        std::thread::scope(|scope| {
            let compiling: Vec<_> = codes
                .iter()
                .map(|code| {
                    let cells = self.prepared.lock().entry(*code).or_default().clone();
                    scope.spawn(move || {
                        cells.compile(&self.runtime, counted, code, blobs, &self.images)
                    })
                })
                .collect();
            compiling.into_iter().try_for_each(|compiled| {
                compiled
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
        })
    }

    pub fn prepare(&self, scheduled: &BTreeSet<BlobId>, blobs: &Blobs) {
        let mut prepared = self.prepared.lock();
        prepared.retain(|code, _| scheduled.contains(code));
        for code in scheduled {
            if prepared.contains_key(code) || !matches!(blobs.has(code), Ok(true)) {
                continue;
            }
            let cells = Cells::default();
            prepared.insert(*code, cells.clone());
            let native = self.runtime.clone();
            let counted = self.counts_depth().then(|| self.counted.clone());
            let (code, blobs, images) = (*code, blobs.clone(), self.images.clone());
            let compiling = std::thread::Builder::new()
                .name("prepare-code".to_owned())
                .spawn(move || {
                    let stage = Stage::default();
                    let layered = Layered {
                        stage: &stage,
                        blobs: &blobs,
                    };
                    let _ = cells.compile(&native, counted.as_ref(), &code, &layered, &images);
                });
            if compiling.is_err() {
                prepared.remove(&code);
            }
        }
    }

    pub fn metered(
        &self,
        program: &str,
        blobs: &Blobs,
        stage: &Stage,
    ) -> Result<Option<std::result::Result<Code, Fault>>> {
        let Some(Slot::Running { code, metered, .. }) = self.programs.get(program) else {
            return Ok(None);
        };
        let layered = Layered { stage, blobs };
        compiled_once(&self.queries, metered, code, &layered, &self.images)?
            .ok_or(Error::BlobUnavailable(*code))
            .map(Some)
    }

    pub fn module_at(
        &self,
        program: &str,
        height: u64,
        blobs: &Blobs,
        stage: &Stage,
    ) -> Result<Option<std::result::Result<Cow<'_, Code>, Fault>>> {
        let Some(Slot::Running {
            code,
            module,
            counted,
            ..
        }) = self.programs.get(program)
        else {
            return Ok(None);
        };
        if !self.counts_depth_at(height) {
            return Ok(Some(Ok(Cow::Borrowed(module))));
        }
        let layered = Layered { stage, blobs };
        let compiled = compiled_once(&self.counted, counted, code, &layered, &self.images)?
            .ok_or(Error::BlobUnavailable(*code))?;
        Ok(Some(compiled.map(Cow::Owned)))
    }

    pub fn admit(&mut self, program: ProgramId, code: BlobId, module: Code) -> Option<Slot> {
        let counted = self
            .prepared
            .take(&code)
            .map(|cells| cells.counted)
            .unwrap_or_default();
        self.programs.insert(
            program,
            Slot::Running {
                code,
                module,
                counted,
                metered: Compiled::default(),
            },
        )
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
        self.places.placed.remove(program);
    }

    pub fn place<'p>(&'p self, program: &'p str) -> &'p str {
        self.places.place(program)
    }

    pub fn places(&self) -> &Places {
        &self.places
    }

    pub fn placed(&self, program: &str) -> bool {
        self.places.placed.contains_key(program)
    }

    pub fn is_place(&self, program: &str) -> bool {
        self.places.is_place(program)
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

    pub fn calls_follow_from(&self) -> u64 {
        self.calls_follow_from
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

    pub fn refused_renames(&self) -> &BTreeMap<ProgramId, ProgramId> {
        &self.places.refused
    }

    pub fn set_refused_renames(&mut self, from_by_new_id: BTreeMap<ProgramId, ProgramId>) {
        self.places.refused = from_by_new_id;
    }

    pub fn renamed(&self) -> &BTreeMap<ProgramId, ProgramId> {
        &self.places.followed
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
        self.places.placed.remove(from);
        self.places.placed.insert(to, place);
    }

    pub fn sync(&mut self, wanted: &BTreeMap<ProgramId, BlobId>, blobs: &Blobs) -> Result<()> {
        self.programs
            .retain(|program, _| wanted.contains_key(program));
        let stale: Vec<(&ProgramId, &BlobId)> = wanted
            .iter()
            .filter(|(program, code)| self.running(program) != Some(*code))
            .collect();
        let loaded = &*self;
        let slots: Vec<Result<Slot>> = std::thread::scope(|scope| {
            let loading: Vec<_> = stale
                .iter()
                .map(|(program, code)| scope.spawn(move || loaded.slot(program, code, blobs)))
                .collect();
            loading
                .into_iter()
                .map(|slot| {
                    slot.join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        for ((program, _), slot) in stale.iter().zip(slots) {
            self.programs.insert((*program).clone(), slot?);
        }
        Ok(())
    }

    fn slot(&self, program: &ProgramId, code: &BlobId, blobs: &Blobs) -> Result<Slot> {
        let stage = Stage::default();
        let layered = Layered {
            stage: &stage,
            blobs,
        };
        let module = match self.load(&layered, code)? {
            None => return Ok(Slot::Awaiting { code: *code }),
            Some(Err(fault)) => {
                return Err(Error::Load {
                    program: program.clone(),
                    code: *code,
                    fault,
                });
            }
            Some(Ok(module)) => module,
        };
        let counted = Compiled::default();
        if self.counts_depth() {
            compiled_once(&self.counted, &counted, code, &layered, &self.images)?;
        }
        Ok(Slot::Running {
            code: *code,
            module,
            counted,
            metered: Compiled::default(),
        })
    }
}

fn compiled_once(
    runtime: &Runtime,
    cell: &Compiled,
    id: &BlobId,
    blobs: &Layered<'_>,
    images: &Path,
) -> Result<Option<std::result::Result<Code, Fault>>> {
    let mut compiled = cell.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(compiled) = &*compiled {
        return Ok(Some(compiled.clone()));
    }
    let Some(body) = code_body(id, blobs)? else {
        return Ok(None);
    };
    let loaded = runtime
        .load_kept(&body, Side::Chain, images, &blob::name_of(id))
        .map_err(Error::Images)?;
    Ok(Some(compiled.insert(loaded).clone()))
}

fn code_body(id: &BlobId, blobs: &Layered<'_>) -> Result<Option<Vec<u8>>> {
    let Some(framed) = blobs.framed(id)? else {
        return Ok(None);
    };
    let (_, body) = blob::parse(&framed).ok_or_else(|| {
        Error::Blobs(blob::Error::Corrupt(*id, "the frame does not parse".into()))
    })?;
    Ok(Some(body.to_vec()))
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
    pub loaded: &'a Loaded,
    pub network: &'a [u8],
    pub roles: &'a Roles,
    pub height: u64,
    pub time: u64,
    pub recorder: Option<&'a Recorder>,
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

    fn entered(&self, owner: Owner) -> Option<Entered<'a>> {
        self.clock.map(|clock| clock.enter(owner))
    }

    fn waiting(&self, op: &HostOp) -> Option<Entered<'a>> {
        Wait::of(op).and_then(|wait| self.entered(Owner::Wait(wait)))
    }
}

pub fn refusal_of(fault: Fault) -> Refusal {
    match fault {
        Fault::Load(sentence) => Refusal::new(reason::UNSUPPORTED, sentence),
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

fn host_fault() -> HostReply {
    HostReply::Refused(Refusal::new(
        reason::UNSUPPORTED,
        "this node cannot serve the request",
    ))
}

struct Reader<'r, E>
where
    E: Context + Spawner,
{
    world: World<'r, E>,
    layers: Vec<&'r Overlay>,
    stage: &'r Stage,
    env: &'r Env,
    stack: &'r [ProgramId],
    kept: &'r Decoded,
}

impl<'r, E> Reader<'r, E>
where
    E: Context + Spawner,
{
    fn view(&self) -> View<'r> {
        self.world.store.view(self.layers.clone())
    }

    fn confirmed(&self) -> View<'r> {
        self.world.store.view(Vec::new())
    }

    async fn readable(&self, id: &BlobId, fuel: &mut Option<u64>) -> Result<bool> {
        let rostered = self
            .view()
            .get(namespace::BLOBS, &namespace::blob(id))?
            .is_some();
        self.world
            .note(|reads| reads.point(namespace::BLOBS, &namespace::blob(id)));
        let readable = rostered
            || held(
                self.world,
                self.layers.clone(),
                self.stage,
                self.stack,
                id,
                fuel,
            )
            .await?;
        Ok(readable)
    }

    async fn blob<T>(
        &self,
        id: &BlobId,
        fuel: &mut Option<u64>,
        read: impl FnOnce(&Layered<'r>) -> blob::Result<Option<T>>,
    ) -> Result<Option<T>> {
        if !self.readable(id, fuel).await? {
            return Ok(None);
        }
        let layered = Layered {
            stage: self.stage,
            blobs: self.world.blobs,
        };
        read(&layered)?.map(Some).ok_or(Error::BlobUnavailable(*id))
    }

    fn got(&self, view: View<'r>, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let me = self.world.loaded.place(&self.env.me);
        let value = view.get(me, key)?;
        self.world.note(|reads| reads.point(me, key));
        Ok(value)
    }

    fn scanned(&self, view: View<'r>, scan: &abi::Scan) -> Result<Vec<abi::Entry>> {
        let me = self.world.loaded.place(&self.env.me);
        let entries = view.scan(me, scan)?;
        self.world.note(|reads| reads.scanned(me, scan, &entries));
        Ok(entries)
    }

    fn rooted(&self, program: &str) -> Result<Option<abi::Root>> {
        let place = self.world.loaded.place(program);
        let root = self.world.store.root(place)?;
        self.world.note(|reads| reads.whole(place));
        Ok(root)
    }

    async fn replayed(
        &self,
        replay: abi::session::Replay,
        fuel: &mut Option<u64>,
    ) -> Result<HostReply> {
        if self.env.roles.get(abi::role::SESSIONS) != Some(&self.env.me) {
            return Ok(HostReply::Refused(Refusal::new(
                reason::UNAUTHORIZED,
                "only the program bound to the sessions role replays a session's tick",
            )));
        }
        let runtime = self.world.loaded.runtime(self.env.height).clone();
        if !self.readable(&replay.code, fuel).await? {
            return Ok(HostReply::Refused(Refusal::new(
                reason::NOT_FOUND,
                "the session's code is no blob this network holds",
            )));
        }
        let layered = Layered {
            stage: self.stage,
            blobs: self.world.blobs,
        };
        let code = match code_body(&replay.code, &layered)?.map(|body| runtime.load(&body)) {
            None => return Err(Error::BlobUnavailable(replay.code)),
            Some(Err(fault)) => {
                return Ok(HostReply::Refused(Refusal::new(
                    reason::INVALID_INPUT,
                    fault.to_string(),
                )));
            }
            Some(Ok(code)) => code,
        };
        let state: session::State = replay.state.into_iter().collect();
        let starts_from_the_named_root = session::state_root(&state) == replay.prev_root;
        if !starts_from_the_named_root {
            return Ok(HostReply::Refused(Refusal::new(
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
            return Ok(HostReply::Root(Some(stepped.root)));
        };
        match engine.step_within(replay.tick, &replay.inputs, *left).await {
            Some(stepped) => {
                *left = left.saturating_sub(stepped.spent);
                Ok(HostReply::Root(Some(stepped.root)))
            }
            None => {
                *left = 0;
                Ok(HostReply::Refused(Refusal::new(
                    reason::CAPACITY,
                    "the tick's inputs need more fuel than this call has left",
                )))
            }
        }
    }

    /// Serves a read. A query it makes runs on `fuel`, the caller's.
    async fn serve(&self, op: HostOp, fuel: &mut Option<u64>) -> Result<HostReply> {
        let reply = match op {
            HostOp::Get(key) => HostReply::Value(self.got(self.view(), &key)?),
            HostOp::Scan(scan) => HostReply::Entries(self.scanned(self.view(), &scan)?),
            HostOp::CommittedGet(key) => HostReply::Value(self.got(self.confirmed(), &key)?),
            HostOp::CommittedScan(scan) => {
                HostReply::Entries(self.scanned(self.confirmed(), &scan)?)
            }
            HostOp::BlobGet(id) => {
                HostReply::Blob(self.blob(&id, fuel, |layered| layered.get(&id)).await?)
            }
            HostOp::BlobStat(id) => {
                HostReply::BlobHeader(self.blob(&id, fuel, |layered| layered.stat(&id)).await?)
            }
            HostOp::BlobRead { id, offset, len } => HostReply::Value(
                self.blob(&id, fuel, |layered| {
                    layered.read(&id, offset, len, self.kept)
                })
                .await?,
            ),
            HostOp::Root(program) => HostReply::Root(self.rooted(&program)?),
            HostOp::Query { program, request } => HostReply::Query(
                query(
                    self.world,
                    self.layers.clone(),
                    self.stage,
                    self.stack,
                    Origin::Program(self.env.me.clone()),
                    program,
                    request,
                    fuel,
                )
                .await?,
            ),
            HostOp::Resource { program, key } => HostReply::Query(
                resource(
                    self.world,
                    self.layers.clone(),
                    self.stage,
                    self.stack,
                    Origin::Program(self.env.me.clone()),
                    program,
                    key,
                    fuel,
                )
                .await?,
            ),
            HostOp::Crypto(op) => crypto::serve(op),
            HostOp::Replay(replay) => self.replayed(replay, fuel).await?,
            HostOp::Client => HostReply::Client(None),
            HostOp::Await { .. } | HostOp::Carry { .. } | HostOp::Defer | HostOp::Resume { .. } => {
                HostReply::Refused(Refusal::new(reason::UNSUPPORTED, "a query does not await"))
            }
            HostOp::Set { .. }
            | HostOp::SetOwned { .. }
            | HostOp::Delete(_)
            | HostOp::BlobPutAlone { .. }
            | HostOp::BlobRelease(_)
            | HostOp::BlobPut { .. }
            | HostOp::BlobReleaseLines { .. }
            | HostOp::BlobHold { .. }
            | HostOp::Emit(_)
            | HostOp::Event(_)
            | HostOp::Output(_)
            | HostOp::Respond(_) => {
                HostReply::Refused(Refusal::new(reason::UNSUPPORTED, "a query does not write"))
            }
        };
        Ok(reply)
    }
}

struct Query<'a, E>
where
    E: Context + Spawner,
{
    world: World<'a, E>,
    env: Env,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: Vec<ProgramId>,
    response: Vec<u8>,
    fault: Option<Error>,
    kept: Decoded,
}

#[async_trait::async_trait]
impl<E> runtime::Host for Query<'_, E>
where
    E: Context + Spawner,
{
    fn version(&self) -> u64 {
        self.world.version
    }

    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply {
        let _waiting = self.world.waiting(&op);
        let result = match op {
            HostOp::Respond(bytes) => {
                self.response.extend(bytes);
                Ok(HostReply::Done)
            }
            other => {
                let reader = Reader {
                    world: self.world,
                    layers: self.layers.clone(),
                    stage: self.stage,
                    env: &self.env,
                    stack: &self.stack,
                    kept: &self.kept,
                };
                reader.serve(other, fuel).await
            }
        };
        match result {
            Ok(reply) => reply,
            Err(error) => {
                self.fault = Some(error);
                host_fault()
            }
        }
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
async fn resource<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: &[ProgramId],
    origin: Origin,
    program: ProgramId,
    key: String,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<Vec<u8>, Refusal>>
where
    E: Context + Spawner,
{
    let call = ProgramCall::Resource(key);
    ask(world, layers, stage, stack, origin, program, call, fuel).await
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
    let cycles = stack.contains(&program);
    if cycles {
        return Ok(Err(Refusal::new(
            reason::PROTOCOL,
            format!("{program} is already answering a query on this stack"),
        )));
    }
    let env = Env {
        network: world.network.to_vec(),
        height: world.height,
        time: world.time,
        me: program,
        origin,
        // a query acts as no one: it reads, and its origin says who asks
        sender: None,
        roles: world.roles.clone(),
        cause: Cause::Direct,
    };
    let mut stack = stack.to_vec();
    stack.push(env.me.clone());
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
    world.note(|reads| reads.point(namespace::PROGRAMS, env.me.as_bytes()));
    let loading = world.entered(Owner::Wait(Wait::Loading));
    let (runtime, module) = match runner(world, &layers, stage, &env.me, env.height)? {
        Ok(runner) => runner,
        Err(refusal) => return Ok(Err(refusal)),
    };
    drop(loading);
    let invocation = Invocation {
        env: env.clone(),
        call,
    };
    let mut unit = Query {
        world,
        env,
        layers,
        stage,
        stack,
        response: Vec::new(),
        fault: None,
        kept: Decoded::default(),
    };
    let running = world.entered(Owner::Program(unit.env.me.clone()));
    let verdict = runtime.run(&module, invocation, &mut unit, fuel).await;
    drop(running);
    if let Some(fault) = unit.fault {
        return Err(fault);
    }
    Ok(match verdict {
        Ok(Ok(())) => Ok(unit.response),
        Ok(Err(refusal)) => Err(refusal),
        Err(fault) => Err(refusal_of(fault)),
    })
}

type Runner<'a> = (&'a Runtime, Cow<'a, Code>);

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
    let (runtime, code) = match world.runs {
        Runs::Chain => (
            loaded.runtime(height),
            loaded.module_at(program, height, world.blobs, stage)?,
        ),
        Runs::Query => (
            loaded.queries(),
            loaded
                .metered(program, world.blobs, stage)?
                .map(|compiled| compiled.map(Cow::Owned)),
        ),
    };
    Ok(match code {
        None => Err(unknown(&world.store.view(layers.to_vec()), program)?),
        Some(Ok(code)) => Ok((runtime, code)),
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
    Ok(told.unwrap_or(false))
}

pub(crate) async fn custody<'a, E>(
    world: World<'a, E>,
    layers: Vec<&'a Overlay>,
    stage: &'a Stage,
    stack: &[ProgramId],
    id: &BlobId,
    fuel: &mut Option<u64>,
) -> Result<std::result::Result<bool, Refusal>>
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
        blob::contract::Reply::Held(holding) => Ok(holding.is_some()),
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

pub struct Frame {
    pub fuel: Option<u64>,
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

struct Execute<'a, E>
where
    E: Context + Spawner,
{
    world: World<'a, E>,
    env: Env,
    overlay: &'a mut Overlay,
    stage: &'a mut Stage,
    frame: &'a mut Frame,
    events: Vec<Vec<u8>>,
    effects: Effects,
    output: Vec<u8>,
    fault: Option<Error>,
    guardian: Option<ProgramId>,
    touched: BTreeMap<Vec<u8>, Touch>,
    kept: Decoded,
}

struct Touch {
    existed: bool,
    recorded: bool,
    claimed: Option<String>,
}

impl<E> Execute<'_, E>
where
    E: Context + Spawner,
{
    fn note(&mut self, key: &[u8], claim: Option<String>) -> Result<()> {
        let Some(guardian) = &self.guardian else {
            return Ok(());
        };
        if let Some(touch) = self.touched.get_mut(key) {
            touch.claimed = claim.or(touch.claimed.take());
            return Ok(());
        }
        let view = View::new(self.world.store.reads(), vec![&*self.overlay]);
        let existed = view
            .get(self.world.loaded.place(&self.env.me), key)?
            .is_some();
        let records = self.world.loaded.place(guardian);
        let mut program = self.env.me.clone();
        let mut seen = std::collections::BTreeSet::new();
        let recorded = loop {
            if !seen.insert(program.clone()) {
                break false;
            }
            let record = ownership::record_key(&program, key);
            if view.get(records, &record)?.is_some() {
                break true;
            }
            let follows = view.get(records, &ownership::follows_key(&program))?;
            match follows.and_then(|from| abi::decode::<ProgramId>(&from).ok()) {
                Some(from) => program = from,
                None => break false,
            }
        };
        let touch = Touch {
            existed,
            recorded,
            claimed: claim,
        };
        self.touched.insert(key.to_vec(), touch);
        Ok(())
    }

    fn place(&self) -> String {
        self.world.loaded.place(&self.env.me).to_owned()
    }

    fn put(&mut self, hash: abi::HashKind, kind: &str, body: &[u8]) -> Result<HostReply> {
        let id = match self.stage.put(hash, kind, body) {
            Ok(id) => id,
            Err(refusal) => return Ok(HostReply::Refused(refusal)),
        };
        self.change(&id, namespace::Change::Alone)?;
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
        self.hold_on(id, line)?;
        Ok(HostReply::BlobId(id))
    }

    fn hold_on(&mut self, id: BlobId, line: &[u8]) -> Result<()> {
        let me = self.place();
        let key = namespace::line(&me, line);
        let before = namespace::latest(self.roster(&key)?.as_deref())?;
        if before == Some(id) {
            return Ok(());
        }
        self.overlay
            .set(namespace::BLOBS, key, namespace::blob(&id));
        self.overlay
            .set(namespace::BLOBS, namespace::on(&id, &me, line), Vec::new());
        self.change(&id, namespace::Change::List)?;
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
        if !reader.readable(&id, fuel).await? {
            return Ok(HostReply::Refused(Refusal::new(
                reason::NOT_FOUND,
                "no readable blob",
            )));
        }
        self.hold_on(id, line)?;
        Ok(HostReply::Done)
    }

    fn release(&mut self, id: &BlobId) -> Result<HostReply> {
        let me = self.place();
        let prefix = namespace::on_lines(id, &me);
        let held_on = View::new(self.world.store.reads(), vec![&*self.overlay])
            .scan(namespace::BLOBS, &abi::Scan::prefix(&prefix))?;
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

    fn release_lines(&mut self, prefix: &[u8]) -> Result<HostReply> {
        let me = self.place();
        let mine = namespace::lines(&me);
        let under = [mine.as_slice(), prefix].concat();
        let held = View::new(self.world.store.reads(), vec![&*self.overlay])
            .scan(namespace::BLOBS, &abi::Scan::prefix(&under))?;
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
            namespace::Roster::Dropped => self.overlay.delete(namespace::BLOBS, key),
        }
        Ok(())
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
impl<E> runtime::Host for Execute<'_, E>
where
    E: Context + Spawner,
{
    fn version(&self) -> u64 {
        self.world.version
    }

    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply {
        let _waiting = self.world.waiting(&op);
        let place = self.place();
        let result = match op {
            HostOp::Set { key, value } => self.note(&key, None).map(|()| {
                self.overlay.set(&place, key, value);
                HostReply::Done
            }),
            HostOp::SetOwned { key, value, kind } => self.note(&key, Some(kind)).map(|()| {
                self.overlay.set(&place, key, value);
                HostReply::Done
            }),
            HostOp::Delete(key) => self.note(&key, None).map(|()| {
                self.overlay.delete(&place, key);
                HostReply::Done
            }),
            HostOp::BlobPutAlone { hash, kind, body } => self.put(hash, &kind, &body),
            HostOp::BlobRelease(id) => self.release(&id),
            HostOp::BlobPut {
                hash,
                kind,
                body,
                line,
            } => self.keep(hash, &kind, &body, &line),
            HostOp::BlobReleaseLines { prefix } => self.release_lines(&prefix),
            HostOp::BlobHold { id, line } => self.hold(id, &line, fuel).await,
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
                reader.serve(other, fuel).await
            }
        };
        match result {
            Ok(reply) => reply,
            Err(error) => {
                self.fault = Some(error);
                host_fault()
            }
        }
    }
}

pub async fn execute<E>(
    world: World<'_, E>,
    overlay: &mut Overlay,
    stage: &mut Stage,
    frame: &mut Frame,
    program: &str,
    suspended: Option<Suspended>,
    invocation: Invocation,
) -> Result<(Receipt, Effects)>
where
    E: Context + Spawner,
{
    let height = invocation.env.height;
    let loading = world.entered(Owner::Wait(Wait::Loading));
    let module = match world
        .loaded
        .module_at(program, height, world.blobs, &*stage)?
    {
        None => {
            return Ok((
                crate::rejected(program, unknown(&world.store.view(vec![&*overlay]), program)?),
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
    let mut fuel = frame.fuel;
    let may_park = runs_op(&invocation.call);
    let guarded = guarded(&invocation.env, &invocation.call);
    let guardian = invocation
        .env
        .roles
        .get(role::OWNERSHIP)
        .filter(|_| guarded)
        .cloned();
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
            guardian,
            touched: BTreeMap::new(),
            kept: Decoded::default(),
        };
        let runtime = world.loaded.runtime(height);
        let _running = world.entered(Owner::Program(program.to_owned()));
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
    frame.fuel = fuel;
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
    let effects = match &outcome {
        Outcome::Applied { .. } => Effects {
            writes: written(
                world.store.reads(),
                overlay,
                world.loaded.place(program),
                touched,
            )?,
            ..effects
        },
        Outcome::Rejected(_) => {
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

fn written(
    storage: &Reads,
    overlay: &Overlay,
    program: &str,
    touched: BTreeMap<Vec<u8>, Touch>,
) -> Result<Vec<Write>> {
    let view = View::new(storage, vec![overlay]);
    let mut writes = Vec::new();
    for (key, touch) in touched {
        let kept = view.get(program, &key)?.is_some();
        let changed = touch.existed || kept;
        let created = !touch.existed && kept;
        let claims = created && touch.claimed.is_some();
        let asks = claims || (changed && touch.recorded);
        if !asks {
            continue;
        }
        writes.push(Write {
            key,
            claimed: touch.claimed,
            existed: touch.existed,
            kept,
        });
    }
    Ok(writes)
}

pub(crate) fn discard_unrostered(
    storage: &Reads,
    overlay: &Overlay,
    stage: &mut Stage,
) -> Result<()> {
    let view = View::new(storage, vec![overlay]);
    let mut kept = Vec::new();
    for id in stage.ids() {
        let rostered = view.get(namespace::BLOBS, &namespace::blob(id))?.is_some();
        if rostered {
            kept.push(*id);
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
    use std::sync::Arc;

    use abi::HashKind;
    use blob::{Blobs, Layered, Stage};
    use runtime::Limits;

    use super::{Loaded, Slot};

    const EMPTY_MODULE: &[u8] = b"\0asm\x01\0\0\0";

    fn held(dir: &tempfile::TempDir) -> (Blobs, abi::BlobId) {
        let blobs = Blobs::open(dir.path()).unwrap();
        let mut stage = Stage::default();
        let code = stage
            .put(HashKind::Sha256, "program", EMPTY_MODULE)
            .unwrap();
        blobs.promote(stage).unwrap();
        (blobs, code)
    }

    fn counted(loaded: &Loaded, program: &str) -> bool {
        match loaded.programs.get(program) {
            Some(Slot::Running { counted, .. }) => counted.lock().unwrap().is_some(),
            _ => panic!("{program} is not running"),
        }
    }

    fn loaded(dir: &tempfile::TempDir, counted_depth_from: u64) -> Loaded {
        let images = dir.path().join("images");
        Loaded::new(Limits::default(), None, counted_depth_from, 0, 0, images)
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

    #[test]
    fn a_scheduled_code_is_compiled_ahead_and_its_admission_runs_what_was_compiled() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let mut loaded = loaded(&dir, 0);
        loaded.prepare(&BTreeSet::from([code]), &blobs);
        let prepared = loaded.prepared.cells(&code);
        let unstaged = Stage::default();
        let layered = Layered {
            stage: &unstaged,
            blobs: &blobs,
        };
        let module = loaded.load(&layered, &code).unwrap().unwrap().unwrap();
        assert!(prepared.native.lock().unwrap().is_some());
        loaded.admit("p".to_owned(), code, module);
        let Some(Slot::Running { counted, .. }) = loaded.programs.get("p") else {
            panic!("p is not running");
        };
        assert!(Arc::ptr_eq(counted, &prepared.counted));
        assert!(loaded.prepared.lock().is_empty());
        let ran = loaded.module_at("p", 1, &blobs, &unstaged).unwrap();
        assert!(matches!(ran, Some(Ok(_))));
    }

    #[test]
    fn only_codes_still_scheduled_and_held_stay_prepared() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let missing = abi::BlobId::Sha256([7; 32]);
        let loaded = loaded(&dir, 0);
        loaded.prepare(&BTreeSet::from([code, missing]), &blobs);
        assert_eq!(
            loaded.prepared.lock().keys().copied().collect::<Vec<_>>(),
            vec![code]
        );
        loaded.prepare(&BTreeSet::new(), &blobs);
        assert!(loaded.prepared.lock().is_empty());
    }

    #[test]
    fn a_node_that_starts_compiles_every_running_programs_counted_module_before_its_first_block() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let mut loaded = loaded(&dir, 0);
        let wanted = BTreeMap::from([("a".to_owned(), code), ("b".to_owned(), code)]);
        loaded.sync(&wanted, &blobs).unwrap();
        assert!(counted(&loaded, "a"));
        assert!(counted(&loaded, "b"));
    }

    #[test]
    fn a_restart_reads_the_kept_modules_and_a_sweep_drops_codes_no_longer_run() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let images = dir.path().join("images");
        let wanted = BTreeMap::from([("a".to_owned(), code)]);
        let mut first = loaded(&dir, 0);
        first.sync(&wanted, &blobs).unwrap();
        let kept_first = kept(&images);
        assert_eq!(kept_first.len(), 2);
        let stamps: Vec<_> = std::fs::read_dir(&images)
            .unwrap()
            .flat_map(|engine| std::fs::read_dir(engine.unwrap().path()).unwrap())
            .map(|file| file.unwrap().metadata().unwrap().modified().unwrap())
            .collect();
        let mut again = loaded(&dir, 0);
        again.sync(&wanted, &blobs).unwrap();
        again.sweep_images().unwrap();
        assert_eq!(kept(&images), kept_first);
        let restamped: Vec<_> = std::fs::read_dir(&images)
            .unwrap()
            .flat_map(|engine| std::fs::read_dir(engine.unwrap().path()).unwrap())
            .map(|file| file.unwrap().metadata().unwrap().modified().unwrap())
            .collect();
        assert_eq!(restamped, stamps);
        let mut emptied = loaded(&dir, 0);
        emptied.sync(&BTreeMap::new(), &blobs).unwrap();
        emptied.sweep_images().unwrap();
        assert!(kept(&images).is_empty());
    }

    #[test]
    fn a_network_that_never_counts_depth_compiles_no_counted_module() {
        let dir = tempfile::tempdir().unwrap();
        let (blobs, code) = held(&dir);
        let mut loaded = loaded(&dir, u64::MAX);
        loaded
            .sync(&BTreeMap::from([("a".to_owned(), code)]), &blobs)
            .unwrap();
        assert!(!counted(&loaded, "a"));
    }

    #[test]
    fn a_frame_below_the_activation_runs_on_the_native_runtime_and_one_at_it_on_the_counted() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = loaded(&dir, 10);
        assert!(std::ptr::eq(loaded.runtime(9), &loaded.runtime));
        assert!(std::ptr::eq(loaded.runtime(10), &loaded.counted));
        assert!(std::ptr::eq(loaded.runtime(u64::MAX), &loaded.counted));
    }
}
