mod compile;
mod depth;
mod frames;
pub mod heap;
mod image;
mod kept;
mod perf;
pub mod prepare;
pub mod price;
mod stacks;

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use abi::{HostOp, HostReply, Invocation, ProgramReply};
use borsh::{BorshDeserialize, BorshSerialize};
use depth::{Bulk, Charges, Counted};
use futures::future::{Either, select};
use kept::{Kept, Known, Refused};
use tokio::sync::{OnceCell, mpsc, oneshot};
use wasmtime::{
    AsContextMut, Caller, Config, Engine, InstancePre, Linker, Memory, Module, OptLevel,
    ResourceLimiter, Store, StoreLimits, StoreLimitsBuilder, WasmBacktraceDetails,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Limits {
    pub fuel: Option<u64>,
    pub memory_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    Load(String),
    /// The code is valid, and this computer makes no module of it: a node's own fault, which it
    /// shares with no other.
    Unmade(String),
    Trap(String),
    Protocol(String),
}

impl core::fmt::Display for Fault {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Fault::Load(sentence) | Fault::Unmade(sentence) => {
                write!(f, "program does not load: {sentence}")
            }
            Fault::Trap(sentence) => write!(f, "program trapped: {sentence}"),
            Fault::Protocol(sentence) => write!(f, "program broke the contract: {sentence}"),
        }
    }
}

impl std::error::Error for Fault {}

/// The sentence of the trap a run takes when its budget runs out, whether
/// its own instructions spent it or the host charged it away.
pub const OUT_OF_FUEL: &str = "the run spent its fuel";

/// The sentence of the trap a run takes once its runtime was interrupted.
pub const INTERRUPTED: &str = "the run was ended while it computed";

#[async_trait::async_trait]
pub trait Host {
    fn version(&self) -> u64;
    /// Serves `op`. `fuel` is what the calling run has left (`None` when
    /// the network meters none); what the host leaves there is what the run
    /// resumes with, so the host charges its work to the run by lowering it.
    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply;
    fn making_or_dropping_the_instance(&self) {}
    fn made_or_dropped_the_instance(&self) {}
    /// What a run holds as it stops or parks: the most it held, since neither its memory nor its
    /// tables ever shrink.
    fn held(&self, _bytes: u64) {}
}

pub use depth::DEPTH_UNITS;
pub use image::{Codec, Image, PACK_LEVEL, PAGE_BYTES, Packed, Page};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Chain,
    Placed,
}

impl Side {
    pub fn export(self) -> &'static str {
        match self {
            Side::Chain => "call",
            Side::Placed => "halo_call",
        }
    }

    fn missing(self) -> &'static str {
        match self {
            Side::Chain => "program exports no call(ptr, len) -> reply",
            Side::Placed => "program exports no halo_call(ptr, len) -> reply",
        }
    }
}

/// A code as an engine compiled it. A runtime runs what its own engine made, and one without a budget
/// also what an engine that meters made of the same code: those runs count the same depth and pay
/// nothing.
#[derive(Clone)]
pub struct Code {
    module: Module,
    made_by: Recipe,
    linked: Option<InstancePre<Data>>,
    fresh: Arc<OnceCell<Vec<u8>>>,
    side: Side,
}

impl Code {
    pub fn exports(&self, name: &str) -> bool {
        self.module.get_export(name).is_some()
    }
}

pub enum Ran {
    Done(ProgramReply),
    Parked(Suspended),
}

pub struct Suspended {
    code: Code,
    store: Store<Data>,
    inbox: mpsc::UnboundedReceiver<Request>,
    instance: wasmtime::Instance,
    memory: Memory,
}

impl Suspended {
    fn held(&self) -> u64 {
        let tables = self.store.data().limiter.tables;
        (self.memory.data_size(&self.store) + tables) as u64
    }
}

impl core::fmt::Debug for Suspended {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let bytes = self.memory.data_size(&self.store);
        write!(f, "Suspended({bytes} bytes)")
    }
}

#[derive(Clone)]
pub struct Runtime {
    engine: Engine,
    engine_name: Arc<str>,
    rewriting: Arc<str>,
    limits: Limits,
    rules: Rules,
    ending: Ending,
}

/// Whether a runtime's runs can be ended while they compute, and whether they were.
#[derive(Clone)]
enum Ending {
    Never,
    Interruptible(Arc<AtomicBool>),
}

impl Ending {
    fn came(&self) -> bool {
        match self {
            Ending::Never => false,
            Ending::Interruptible(interrupted) => interrupted.load(Ordering::SeqCst),
        }
    }
}

/// What the code an engine compiles depends on: engines of one recipe load each other's images,
/// whatever each one's runs may spend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, BorshSerialize, BorshDeserialize)]
pub struct Recipe {
    metered: bool,
    rules: Rules,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, BorshSerialize, BorshDeserialize)]
enum Rules {
    Native,
    Counted,
    Bounded,
}

impl Rules {
    fn bulk(self) -> Option<Bulk> {
        match self {
            Rules::Native => None,
            Rules::Counted => Some(Bulk::Free),
            Rules::Bounded => Some(Bulk::Charged),
        }
    }
}

/// The wasm an engine compiles for a code, and what each of its functions charges if it counts.
struct Source<'b> {
    wasm: Cow<'b, [u8]>,
    charges: Option<Charges>,
}

impl Source<'_> {
    fn measured(&self, module: Module) -> Measured {
        let stack = match &self.charges {
            Some(charges) => frames::stack_needed(&module, charges),
            None => 0,
        };
        Measured { module, stack }
    }
}

/// A module, and the native stack its runs need for their count to end them first; none where
/// nothing counts.
struct Measured {
    module: Module,
    stack: usize,
}

/// What is kept of a code for an engine: what every computer finds of it, with runs that fit the
/// stack each counted run has; a module whose runs need a deeper one; or that this computer makes
/// none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prepared {
    Fits,
    TooDeep,
    Unmade,
}

const COUNTED_NATIVE_STACK: usize = 256 << 20;
const HOST_HEADROOM: usize = (2 << 20) - (512 << 10);

type Request = (
    HostOp,
    Option<u64>,
    oneshot::Sender<(HostReply, Option<u64>)>,
);

struct Data {
    requests: mpsc::UnboundedSender<Request>,
    pending: Vec<u8>,
    limiter: Held,
    parked: bool,
    served: bool,
    metered: bool,
    rules: Rules,
    version: u64,
}

struct Held {
    memories: StoreLimits,
    tables_most: usize,
    tables: usize,
}

impl ResourceLimiter for Held {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.memories.memory_growing(current, desired, maximum)
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        let added = desired
            .saturating_sub(current)
            .saturating_mul(size_of::<usize>());
        let held = self.tables.saturating_add(added);
        let most = maximum.unwrap_or(usize::MAX);
        let fits = desired <= most && held <= self.tables_most;
        if !fits {
            return Ok(false);
        }
        self.tables = held;
        Ok(true)
    }
}

fn warn_unswept(root: &Path, error: &io::Error) {
    tracing::warn!(target: "ducktape::runtime", event = "modules_unswept", root = %root.display(), %error, "compiled modules nothing runs could not be removed; the next start removes them");
}

impl Runtime {
    pub fn new(limits: Limits) -> Runtime {
        Runtime::with(limits, Rules::Native, Ending::Never)
    }

    pub fn counted(limits: Limits) -> Runtime {
        Runtime::with(limits, Rules::Counted, Ending::Never)
    }

    pub fn bounded(fuel: u64, memory_bytes: u64) -> Runtime {
        let limits = Limits {
            fuel: Some(fuel),
            memory_bytes: Some(memory_bytes),
        };
        Runtime::with(limits, Rules::Bounded, Ending::Never)
    }

    pub fn rebounded(&self, fuel: u64, memory_bytes: u64) -> Runtime {
        Runtime {
            limits: Limits {
                fuel: Some(fuel),
                memory_bytes: Some(memory_bytes),
            },
            ..self.clone()
        }
    }

    /// A runtime whose runs [`Runtime::interrupt`] ends, and whose traps keep their frames.
    pub fn interruptible(limits: Limits) -> Runtime {
        Runtime::with(limits, Rules::Native, Ending::Interruptible(Arc::default()))
    }

    /// Ends every run of an interruptible runtime, a computing one too, and lets none start after.
    pub fn interrupt(&self) {
        match &self.ending {
            Ending::Never => {}
            Ending::Interruptible(interrupted) => {
                interrupted.store(true, Ordering::SeqCst);
                self.engine.increment_epoch();
            }
        }
    }

    pub fn recipe(&self) -> Recipe {
        Recipe {
            metered: self.limits.fuel.is_some(),
            rules: self.rules,
        }
    }

    fn of(recipe: Recipe) -> Runtime {
        let limits = Limits {
            fuel: recipe.metered.then_some(u64::MAX),
            memory_bytes: None,
        };
        Runtime::with(limits, recipe.rules, Ending::Never)
    }

    fn with(limits: Limits, rules: Rules, ending: Ending) -> Runtime {
        let mut config = Config::new();
        config
            .consume_fuel(limits.fuel.is_some())
            .wasm_backtrace_details(WasmBacktraceDetails::Disable)
            .native_unwind_info(false)
            .cranelift_nan_canonicalization(true)
            .wasm_reference_types(true)
            .wasm_bulk_memory(true)
            .wasm_multi_value(true)
            .wasm_extended_const(true)
            .wasm_memory64(true)
            .wasm_simd(false)
            .wasm_relaxed_simd(false)
            .wasm_threads(false)
            .wasm_shared_everything_threads(false)
            .wasm_tail_call(false)
            .wasm_multi_memory(false)
            .wasm_function_references(false)
            .wasm_gc(false)
            .wasm_exceptions(false)
            .wasm_wide_arithmetic(false)
            .wasm_custom_page_sizes(false)
            .wasm_stack_switching(false)
            .wasm_branch_hinting(false)
            .wasm_component_model(false);
        match ending {
            Ending::Never => {
                config.wasm_backtrace_max_frames(None);
            }
            Ending::Interruptible(_) => {
                config.epoch_interruption(true);
            }
        }
        let stacks = stacks::Stacks::default();
        match rules {
            Rules::Native => {
                config.with_host_stack(Arc::new(stacks));
            }
            Rules::Counted | Rules::Bounded => {
                config
                    .cranelift_opt_level(OptLevel::None)
                    .with_host_stack(Arc::new(stacks::Assured(stacks)));
                reserve(&mut config, COUNTED_NATIVE_STACK);
            }
        }
        let engine = Engine::new(&config).expect("a fixed wasmtime configuration");
        let engine_name = match rules {
            Rules::Native | Rules::Counted => kept::engine_name(&engine),
            Rules::Bounded => format!("{}-bounded", kept::engine_name(&engine)),
        };
        Runtime {
            engine_name: engine_name.into(),
            rewriting: depth::rewriting(rules.bulk()).into(),
            engine,
            limits,
            rules,
            ending,
        }
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn load(&self, bytes: &[u8]) -> Result<Code, Fault> {
        self.load_as(bytes, Side::Chain)
    }

    pub fn load_as(&self, bytes: &[u8], side: Side) -> Result<Code, Fault> {
        let source = self.source(bytes)?;
        let module = compile::module(&self.engine, &source.wasm).map_err(load(NOT_A_MODULE))?;
        Ok(self.code(self.on_its_stack(source.measured(module)), side))
    }

    pub fn load_kept(
        &self,
        bytes: &[u8],
        side: Side,
        root: &Path,
        code: &str,
    ) -> Result<Code, Fault> {
        if let Some(kept) = self.kept(side, root, code) {
            return kept;
        }
        let place = self.place(root, code);
        let Ok(source) = self.source(bytes) else {
            place.warn_unkept(place.note(kept::UNREAD, 0));
            return self.loaded(Err(Refused::Invalid), side, code);
        };
        let (made, kept) = place.made(&self.engine, &source, compile::image);
        place.warn_unkept(kept);
        compile::give_back();
        self.loaded(made, side, code)
    }

    pub fn kept(&self, side: Side, root: &Path, code: &str) -> Option<Result<Code, Fault>> {
        let module = self.place(root, code).known_module(&self.engine)?;
        Some(self.loaded(module, side, code))
    }

    fn loaded(
        &self,
        made: Result<Measured, Refused>,
        side: Side,
        code: &str,
    ) -> Result<Code, Fault> {
        let made = made.map_err(|refused| match refused {
            Refused::Invalid => Fault::Load(NOT_A_MODULE.into()),
            Refused::Unmade => Fault::Unmade(NOT_A_MODULE.into()),
        })?;
        let module = self.on_its_stack(made);
        perf::note(&module, &self.perf_name(code));
        Ok(self.code(module, side))
    }

    fn on_its_stack(&self, Measured { module, stack }: Measured) -> Module {
        if self.gives(stack) {
            return module;
        }
        let mut config = self.engine.config().clone();
        reserve(&mut config, stack);
        let engine = Engine::new(&config).expect("a fixed wasmtime configuration");
        let image = module.serialize().expect("a loaded module serializes");
        unsafe { Module::deserialize(&engine, image) }
            .expect("an engine of the same settings loads the module")
    }

    fn gives(&self, stack: usize) -> bool {
        stack <= self.engine.get_max_wasm_stack()
    }

    fn place<'a>(&'a self, root: &'a Path, code: &'a str) -> kept::Place<'a> {
        kept::Place {
            root,
            engine: &self.engine_name,
            rewriting: &self.rewriting,
            code,
        }
    }

    fn keep_image(&self, bytes: &[u8], root: &Path, code: &str) -> io::Result<()> {
        let place = self.place(root, code);
        if place.known().is_some() {
            return Ok(());
        }
        let Ok(source) = self.source(bytes) else {
            return place.note(kept::UNREAD, 0);
        };
        let (_, kept) = place.made(&self.engine, &source, compile::image_on_one_thread);
        kept
    }

    fn prepared(&self, root: &Path, code: &str) -> Option<Prepared> {
        let Known { kept, stack } = self.place(root, code).known()?;
        let is_unmade = kept == Kept::Refused(Refused::Unmade);
        Some(match (is_unmade, self.gives(stack)) {
            (true, _) => Prepared::Unmade,
            (false, true) => Prepared::Fits,
            (false, false) => Prepared::TooDeep,
        })
    }

    fn perf_name(&self, code: &str) -> String {
        match self.rules {
            Rules::Native => code.to_owned(),
            Rules::Counted => format!("{code}~counted"),
            Rules::Bounded => format!("{code}~bounded"),
        }
    }

    pub fn sweep_kept(root: &Path, runtimes: &[&Runtime], codes: &BTreeSet<String>) {
        let engines = runtimes
            .iter()
            .map(|runtime| &*runtime.engine_name)
            .collect();
        kept::sweep(root, &engines, codes).unwrap_or_else(|error| warn_unswept(root, &error));
    }

    /// The names of the codes something is kept of under `root`.
    pub fn kept_codes(root: &Path) -> BTreeSet<String> {
        kept::codes(root).unwrap_or_else(|error| {
            warn_unswept(root, &error);
            BTreeSet::new()
        })
    }

    /// Removes what is kept of `codes` under `root`, on every engine.
    pub fn remove_kept(root: &Path, codes: &BTreeSet<String>) {
        kept::remove(root, codes).unwrap_or_else(|error| warn_unswept(root, &error));
    }

    fn source<'b>(&self, bytes: &'b [u8]) -> Result<Source<'b>, Fault> {
        let Some(bulk) = self.rules.bulk() else {
            return Ok(Source {
                wasm: Cow::Borrowed(bytes),
                charges: None,
            });
        };
        let Counted { wasm, charges } =
            depth::counted(bytes, bulk).map_err(|_| Fault::Load(NOT_A_MODULE.into()))?;
        Ok(Source {
            wasm: Cow::Owned(wasm),
            charges: Some(charges),
        })
    }

    fn code(&self, module: Module, side: Side) -> Code {
        let linked = linker(module.engine(), self.rules)
            .ok()
            .and_then(|linker| linker.instantiate_pre(&module).ok());
        Code {
            module,
            made_by: self.recipe(),
            linked,
            fresh: Arc::new(OnceCell::new()),
            side,
        }
    }

    /// Runs `invocation` on a budget: the run starts with `fuel` (`None`
    /// when the network meters none) and leaves what it did not burn there,
    /// so the runs of one frame share one budget.
    pub async fn run(
        &self,
        code: &Code,
        invocation: Invocation,
        host: &mut (impl Host + ?Sized),
        fuel: &mut Option<u64>,
    ) -> Result<ProgramReply, Fault> {
        match self.start(code, invocation, host, fuel).await? {
            Ran::Done(reply) => Ok(reply),
            Ran::Parked(_) => Err(Fault::Protocol(
                "the program parked in a run that must finish".into(),
            )),
        }
    }

    pub async fn start(
        &self,
        code: &Code,
        invocation: Invocation,
        host: &mut (impl Host + ?Sized),
        fuel: &mut Option<u64>,
    ) -> Result<Ran, Fault> {
        host.making_or_dropping_the_instance();
        let made = self.instantiate(code, fuel).await;
        host.made_or_dropped_the_instance();
        self.resume(made?, invocation, host, fuel).await
    }

    pub async fn resume(
        &self,
        mut suspended: Suspended,
        invocation: Invocation,
        host: &mut (impl Host + ?Sized),
        fuel: &mut Option<u64>,
    ) -> Result<Ran, Fault> {
        let driven = drive(&mut suspended, invocation, host, fuel).await;
        host.held(suspended.held());
        let parked = suspended.store.data().parked;
        let ran = match (parked, driven) {
            (true, Ok(Ok(()))) => return Ok(Ran::Parked(suspended)),
            (true, Ok(Err(refusal))) => Err(Fault::Protocol(format!(
                "the program parked and refused: {}",
                refusal.sentence
            ))),
            (false, Ok(reply)) => Ok(Ran::Done(reply)),
            (_, Err(fault)) => Err(fault),
        };
        host.making_or_dropping_the_instance();
        drop(suspended);
        host.made_or_dropped_the_instance();
        ran
    }

    pub async fn freeze(&self, suspended: &Suspended) -> Result<Image, Fault> {
        let fresh = self.fresh(&suspended.code).await?;
        Ok(Image::of(fresh, suspended.memory.data(&suspended.store)))
    }

    pub async fn thaw(
        &self,
        code: &Code,
        image: &Image,
        fuel: &mut Option<u64>,
    ) -> Result<Suspended, Fault> {
        let memory = image.onto(self.fresh(code).await?);
        let mut suspended = self.instantiate(code, fuel).await?;
        self.charge(fuel, price::moved(memory.len() as u64));
        restore(&mut suspended.store, suspended.memory, &memory)?;
        Ok(suspended)
    }

    pub fn charge(&self, fuel: &mut Option<u64>, price: u64) -> bool {
        if self.rules != Rules::Bounded {
            return true;
        }
        *fuel = fuel.map(|left| left.saturating_sub(price));
        *fuel != Some(0)
    }

    async fn fresh<'c>(&self, code: &'c Code) -> Result<&'c [u8], Fault> {
        let fresh = code
            .fresh
            .get_or_try_init(|| async {
                let mut unspent = match self.rules {
                    Rules::Native | Rules::Counted => None,
                    Rules::Bounded => Some(u64::MAX),
                };
                let suspended = self.instantiate(code, &mut unspent).await?;
                Ok(suspended.memory.data(&suspended.store).to_vec())
            })
            .await?;
        Ok(fresh)
    }

    async fn instantiate(&self, code: &Code, fuel: &mut Option<u64>) -> Result<Suspended, Fault> {
        self.charge(fuel, price::INSTANCE);
        if *fuel == Some(0) {
            return Err(Fault::Trap(OUT_OF_FUEL.into()));
        }
        let (requests, inbox) = mpsc::unbounded_channel();
        let mut builder = StoreLimitsBuilder::new();
        if let Some(bytes) = self.limits.memory_bytes {
            builder = builder.memory_size(bytes as usize);
        }
        let table_bytes = match self.rules {
            Rules::Native | Rules::Counted => None,
            Rules::Bounded => self.limits.memory_bytes,
        };
        let engine = code.module.engine();
        let mut store = Store::new(
            engine,
            Data {
                requests,
                pending: Vec::new(),
                limiter: Held {
                    memories: builder.build(),
                    tables_most: table_bytes.map_or(usize::MAX, |bytes| bytes as usize),
                    tables: 0,
                },
                parked: false,
                served: false,
                metered: self.limits.fuel.is_some(),
                rules: self.rules,
                version: abi::began::FIRST,
            },
        );
        store.limiter(|data| &mut data.limiter);
        store.set_epoch_deadline(1);
        if self.ending.came() {
            return Err(Fault::Trap(INTERRUPTED.into()));
        }
        if code.made_by.metered {
            let fuel = fuel.unwrap_or(u64::MAX);
            store.set_fuel(fuel).map_err(load(FUEL_UNSET))?;
        }
        let instance = match &code.linked {
            Some(linked) => linked
                .instantiate_async(&mut store)
                .await
                .map_err(instantiation),
            None => linker(engine, code.made_by.rules)?
                .instantiate_async(&mut store, &code.module)
                .await
                .map_err(instantiation),
        };
        if fuel.is_some() {
            *fuel = Some(store.get_fuel().map_err(load(FUEL_UNREAD))?);
        }
        let instance = instance?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| Fault::Load("program exports no memory".into()))?;
        let suspended = Suspended {
            code: code.clone(),
            store,
            inbox,
            instance,
            memory,
        };
        self.charge(fuel, price::moved(suspended.held()));
        Ok(suspended)
    }
}

fn reserve(config: &mut Config, stack: usize) {
    config
        .max_wasm_stack(stack)
        .async_stack_size(stack + HOST_HEADROOM);
}

async fn drive(
    suspended: &mut Suspended,
    invocation: Invocation,
    host: &mut (impl Host + ?Sized),
    fuel: &mut Option<u64>,
) -> Result<ProgramReply, Fault> {
    if *fuel == Some(0) {
        return Err(Fault::Trap(OUT_OF_FUEL.into()));
    }
    if let Some(fuel) = *fuel {
        suspended.store.set_fuel(fuel).map_err(load(FUEL_UNSET))?;
    }
    let data = suspended.store.data_mut();
    data.parked = false;
    data.served = true;
    data.version = host.version();
    let Suspended {
        code,
        store,
        inbox,
        instance,
        memory,
    } = suspended;
    let verdict = {
        let mut program = Box::pin(call(store, *instance, *memory, code.side, invocation));
        loop {
            let request = Box::pin(inbox.recv());
            match select(program, request).await {
                Either::Left((verdict, _)) => break verdict,
                Either::Right((Some((op, mut left, reply_to)), resumed)) => {
                    program = resumed;
                    let reply = host.call(op, &mut left).await;
                    let _ = reply_to.send((reply, left));
                }
                Either::Right((None, _)) => {
                    unreachable!("the store holds the request sender for the whole run")
                }
            }
        }
    };
    if fuel.is_some() {
        *fuel = Some(store.get_fuel().map_err(load(FUEL_UNREAD))?);
    }
    verdict
}

fn linker(engine: &Engine, rules: Rules) -> Result<Linker<Data>, Fault> {
    let mut linker = Linker::new(engine);
    linker
        .func_wrap_async("ducktape", "host_call", host_call)
        .and_then(|linker| linker.func_wrap("ducktape", "host_take", host_take))
        .and_then(|linker| linker.func_wrap("ducktape", "host_park", host_park))
        .map_err(load("the kernel's host functions do not link"))?;
    match rules {
        Rules::Native => {}
        Rules::Counted | Rules::Bounded => {
            linker
                .func_wrap(
                    depth::EXHAUSTED_MODULE,
                    depth::EXHAUSTED_NAME,
                    stack_exhausted,
                )
                .map_err(load("the kernel's host functions do not link"))?;
        }
    }
    if rules == Rules::Bounded {
        linker
            .func_wrap(depth::EXHAUSTED_MODULE, depth::MOVED_NAME, bytes_moved)
            .map_err(load("the kernel's host functions do not link"))?;
    }
    Ok(linker)
}

fn bytes_moved(caller: Caller<'_, Data>, bytes: i64) -> wasmtime::Result<()> {
    spend(caller, price::moved(bytes as u64))
}

fn spend(mut run: impl AsContextMut<Data = Data>, price: u64) -> wasmtime::Result<()> {
    let mut store = run.as_context_mut();
    if store.data().rules != Rules::Bounded {
        return Ok(());
    }
    let left = store.get_fuel()?.saturating_sub(price);
    store.set_fuel(left)?;
    match left {
        0 => Err(wasmtime::Trap::OutOfFuel.into()),
        _ => Ok(()),
    }
}

fn stack_exhausted(_caller: Caller<'_, Data>) -> wasmtime::Result<()> {
    Err(wasmtime::Trap::StackOverflow.into())
}

fn host_park(mut caller: Caller<'_, Data>) {
    caller.data_mut().parked = true;
}

async fn call(
    store: &mut Store<Data>,
    instance: wasmtime::Instance,
    memory: Memory,
    side: Side,
    invocation: Invocation,
) -> Result<ProgramReply, Fault> {
    let alloc = instance
        .get_typed_func::<u32, u32>(&mut *store, "alloc")
        .map_err(load("program exports no alloc(len) -> ptr"))?;
    let entry = instance
        .get_typed_func::<(u32, u32), u64>(&mut *store, side.export())
        .map_err(load(side.missing()))?;
    let request = abi::encode(&invocation);
    let ptr = alloc
        .call_async(&mut *store, request.len() as u32)
        .await
        .map_err(trap)?;
    memory
        .write(&mut *store, ptr as usize, &request)
        .map_err(|_| Fault::Protocol(format!("alloc handed back {ptr}, outside its memory")))?;
    let packed = entry
        .call_async(&mut *store, (ptr, request.len() as u32))
        .await
        .map_err(trap)?;
    let bytes = packed as u32;
    spend(&mut *store, price::asked(bytes)).map_err(trap)?;
    let reply = read(&memory, store, (packed >> 32) as u32, bytes)
        .map_err(|_| Fault::Protocol("the reply lies outside the program's memory".into()))?;
    abi::decode::<ProgramReply>(&reply).map_err(|r| Fault::Protocol(r.sentence))
}

const WASM_PAGE_BYTES: usize = 64 << 10;

fn restore(store: &mut Store<Data>, memory: Memory, restored: &[u8]) -> Result<(), Fault> {
    let pages = restored.len().div_ceil(WASM_PAGE_BYTES) as u64;
    let have = memory.size(&*store);
    if pages > have {
        memory
            .grow(&mut *store, pages - have)
            .map_err(load(IMAGE_TOO_BIG))?;
    }
    memory
        .write(&mut *store, 0, restored)
        .map_err(|_| Fault::Protocol(IMAGE_TOO_BIG.into()))
}

const NOT_A_MODULE: &str = "the code is not a wasm module this network runs";
const FUEL_UNSET: &str = "the run's fuel could not be set";
const FUEL_UNREAD: &str = "the run's fuel could not be read";
const IMAGE_TOO_BIG: &str = "the image does not fit its memory";

fn load(sentence: &'static str) -> impl FnOnce(wasmtime::Error) -> Fault {
    move |_| Fault::Load(sentence.into())
}

fn instantiation(error: wasmtime::Error) -> Fault {
    match error.downcast_ref::<wasmtime::Trap>() {
        Some(_) => trap(error),
        None => Fault::Load("the program does not instantiate on this network".into()),
    }
}

/// A trap's sentence is the kernel's, keyed on the trap kind alone: it can
/// reach state, so it never carries wasmtime's own text, which changes
/// across wasmtime versions.
fn trap(error: wasmtime::Error) -> Fault {
    use wasmtime::Trap;
    let sentence = match error.downcast_ref::<Trap>() {
        Some(Trap::OutOfFuel) => OUT_OF_FUEL,
        Some(Trap::Interrupt) => INTERRUPTED,
        Some(Trap::UnreachableCodeReached) => "the run trapped: unreachable",
        Some(Trap::MemoryOutOfBounds) => "the run trapped: out of bounds memory access",
        Some(Trap::IntegerDivisionByZero) => "the run trapped: integer divide by zero",
        Some(Trap::IntegerOverflow) => "the run trapped: integer overflow",
        Some(Trap::BadConversionToInteger) => "the run trapped: invalid conversion to integer",
        Some(Trap::StackOverflow) => "the run trapped: call stack exhausted",
        Some(Trap::TableOutOfBounds) => "the run trapped: out of bounds table access",
        Some(Trap::IndirectCallToNull) => "the run trapped: uninitialized table element",
        Some(Trap::BadSignature) => "the run trapped: indirect call type mismatch",
        _ => "the run trapped",
    };
    match trapped_in(&error) {
        Some(frames) => Fault::Trap(format!("{sentence} in {frames}")),
        None => Fault::Trap(sentence.into()),
    }
}

fn trapped_in(error: &wasmtime::Error) -> Option<String> {
    let trace = error.downcast_ref::<wasmtime::WasmBacktrace>()?;
    let frames: Vec<String> = trace.frames().iter().map(frame_named).collect();
    let traced = !frames.is_empty();
    traced.then(|| frames.join(" < "))
}

fn frame_named(frame: &wasmtime::FrameInfo) -> String {
    let index = frame.func_index();
    let name = frame.func_name().unwrap_or("?");
    match frame.module_offset() {
        Some(offset) => format!("wasm function {index} {name} at {offset:#x}"),
        None => format!("wasm function {index} {name}"),
    }
}

fn host_call<'a>(
    mut caller: Caller<'a, Data>,
    (ptr, len): (u32, u32),
) -> Box<dyn Future<Output = wasmtime::Result<u32>> + Send + 'a> {
    Box::new(async move {
        if !caller.data().served {
            return Err(wasmtime::Error::msg(
                "a program asks the kernel only inside a run",
            ));
        }
        spend(&mut caller, price::asked(len))?;
        let memory = memory_of(&mut caller)?;
        let request = read(&memory, &caller, ptr, len)?;
        let version = caller.data().version;
        let op: HostOp = abi::began::decode_at(&request, version)
            .map_err(|r| wasmtime::Error::msg(r.sentence))?;
        spend(&mut caller, price::of(&op))?;
        let (reply_to, reply) = oneshot::channel();
        // asked of an unmetered store, it answers with an error, which where `RUST_BACKTRACE` is
        // set records a stack
        let fuel = match caller.data().metered {
            true => Some(caller.get_fuel()?),
            false => None,
        };
        caller
            .data()
            .requests
            .send((op, fuel, reply_to))
            .map_err(|_| wasmtime::Error::msg("the kernel stopped listening"))?;
        let (reply, fuel) = reply
            .await
            .map_err(|_| wasmtime::Error::msg("the kernel stopped answering"))?;
        if let Some(fuel) = fuel {
            caller.set_fuel(fuel)?;
        }
        let answer = abi::encode(&reply);
        let bytes = answer.len();
        spend(&mut caller, price::answered(bytes))?;
        caller.data_mut().pending = answer;
        Ok(bytes as u32)
    })
}

fn host_take(mut caller: Caller<'_, Data>, ptr: u32) -> wasmtime::Result<()> {
    let pending = core::mem::take(&mut caller.data_mut().pending);
    let memory = memory_of(&mut caller)?;
    memory.write(&mut caller, ptr as usize, &pending)?;
    Ok(())
}

fn memory_of(caller: &mut Caller<'_, Data>) -> wasmtime::Result<Memory> {
    caller
        .get_export("memory")
        .and_then(|export| export.into_memory())
        .ok_or_else(|| wasmtime::Error::msg("program exports no memory"))
}

fn read(
    memory: &Memory,
    store: &impl wasmtime::AsContext,
    ptr: u32,
    len: u32,
) -> wasmtime::Result<Vec<u8>> {
    let start = ptr as usize;
    memory
        .data(store.as_context())
        .get(start..start.saturating_add(len as usize))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| wasmtime::Error::msg("the range lies outside the program's memory"))
}
