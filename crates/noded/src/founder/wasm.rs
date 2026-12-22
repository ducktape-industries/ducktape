//! The founding.wasm a pack ships, run in wasmtime with no imports: the node hands it each answer
//! through its alloc and next exports and reads back the next request from its memory.

use abi::founding::{
    ALLOC, Answer, LEVEL, LEVEL_EXPORT, MEMORY, NEXT, Next, PARTS_LEVEL, Progress, Request, Step,
};
use borsh::{BorshDeserialize, BorshSerialize};
use wasmtime::{Config, Engine, Instance, Memory, Module, Store, TypedFunc};

use super::Procedure;

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct Earlier {
    pub(super) progress: Vec<EarlierStep>,
    pub(super) request: Request,
}

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct EarlierStep {
    pub(super) title: String,
    pub(super) caption: String,
    pub(super) progress: Progress,
}

pub(super) fn decoded(level: u32, bytes: &[u8]) -> Result<Next, abi::Refusal> {
    if level >= PARTS_LEVEL {
        return abi::decode(bytes);
    }
    let Earlier { progress, request } = abi::decode(bytes)?;
    let progress = progress
        .into_iter()
        .map(|step| Step {
            title: step.title,
            caption: step.caption,
            progress: step.progress,
            about: String::new(),
            parts: Vec::new(),
        })
        .collect();
    Ok(Next { progress, request })
}

pub(crate) struct Wasm {
    level: u32,
    store: Store<()>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    next: TypedFunc<(u32, u32), u64>,
}

impl Wasm {
    pub(crate) fn load(code: &[u8]) -> Result<Wasm, String> {
        let said =
            |error: wasmtime::Error| format!("the pack's founding.wasm does not run: {error:#}");
        let engine = Engine::new(Config::new().native_unwind_info(false)).map_err(said)?;
        let module = Module::new(&engine, code).map_err(said)?;
        let mut store = Store::new(&engine, ());
        let instance = Instance::new(&mut store, &module, &[]).map_err(said)?;
        let level = instance
            .get_typed_func::<(), u32>(&mut store, LEVEL_EXPORT)
            .map_err(said)?
            .call(&mut store, ())
            .map_err(said)?;
        let newer_than_this_node = level > LEVEL;
        if newer_than_this_node {
            return Err(format!(
                "the pack's founding.wasm speaks founding level {level} and this node at most {LEVEL}: update the node"
            ));
        }
        let memory = instance
            .get_memory(&mut store, MEMORY)
            .ok_or_else(|| format!("the pack's founding.wasm exports no {MEMORY}"))?;
        let alloc = instance
            .get_typed_func::<u32, u32>(&mut store, ALLOC)
            .map_err(said)?;
        let next = instance
            .get_typed_func::<(u32, u32), u64>(&mut store, NEXT)
            .map_err(said)?;
        Ok(Wasm {
            level,
            store,
            memory,
            alloc,
            next,
        })
    }
}

impl Procedure for Wasm {
    fn level(&self) -> u32 {
        self.level
    }

    fn next(&mut self, answer: &Answer) -> Result<Next, String> {
        if let Answer::Build(build) = answer {
            let level = build.details.level;
            if level != self.level {
                return Err(format!(
                    "The app speaks founding level {level}, but the pack speaks {}. Update the app or node before founding.",
                    self.level
                ));
            }
        }
        let said = |error: wasmtime::Error| format!("the pack's founding.wasm stopped: {error:#}");
        let bytes = abi::encode(answer);
        let len = u32::try_from(bytes.len())
            .map_err(|_| "an answer is too large for the founding.wasm's memory".to_owned())?;
        let at = self.alloc.call(&mut self.store, len).map_err(said)?;
        self.memory
            .write(&mut self.store, at as usize, &bytes)
            .map_err(|error| format!("the founding.wasm's memory takes no answer: {error}"))?;
        let placed = self.next.call(&mut self.store, (at, len)).map_err(said)?;
        let (at, len) = ((placed >> 32) as usize, (placed & 0xffff_ffff) as usize);
        let mut next = vec![0u8; len];
        self.memory
            .read(&self.store, at, &mut next)
            .map_err(|error| {
                format!("the founding.wasm's next request lies outside its memory: {error}")
            })?;
        decoded(self.level, &next).map_err(|refusal| {
            format!(
                "the founding.wasm's next request does not decode: {}",
                refusal.sentence
            )
        })
    }
}
