//! The founding.wasm a pack ships, run in wasmtime with no imports: the node hands it each answer
//! through its alloc and next exports and reads back the next request from its memory.

use abi::founding::{
    ALLOC, Action, Answer, Created, Details, Genesis, Key, LEVEL, LEVEL_EXPORT, MEMORY, NEXT,
    Named, Next, PARTS_LEVEL, Progress, Request, SCHEME_LEVEL, Step,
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

/// A founder's key as a pack from before SCHEME_LEVEL reads it, when every one was an Ed25519 key.
#[derive(BorshSerialize)]
struct EarlierKey {
    founded: u64,
    founder: Vec<u8>,
}

impl EarlierKey {
    fn of(key: &Key) -> Result<EarlierKey, String> {
        if key.scheme != abi::Scheme::Ed25519 {
            return Err(
                "This node's programs are from before a founder's key could be of a newer kind. Update the programs, then found again."
                    .to_owned(),
            );
        }
        Ok(EarlierKey {
            founded: key.founded,
            founder: key.founder.clone(),
        })
    }
}

#[derive(BorshSerialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
enum EarlierAnswer<'a> {
    Keyed(EarlierKey) = 4,
    Build {
        details: &'a Details,
        created: Option<EarlierCreated<'a>>,
    } = 10,
    Opened {
        named: &'a Named,
        created: Option<EarlierCreated<'a>>,
    } = 11,
}

#[derive(BorshSerialize)]
struct EarlierCreated<'a> {
    key: EarlierKey,
    genesis: &'a Genesis,
    action: &'a Action,
}

impl<'a> EarlierCreated<'a> {
    fn of(created: Option<&'a Created>) -> Result<Option<Self>, String> {
        let Some(created) = created else {
            return Ok(None);
        };
        Ok(Some(EarlierCreated {
            key: EarlierKey::of(&created.key)?,
            genesis: &created.genesis,
            action: &created.action,
        }))
    }
}

pub(super) fn encoded(level: u32, answer: &Answer) -> Result<Vec<u8>, String> {
    if level >= SCHEME_LEVEL {
        return Ok(abi::encode(answer));
    }
    let earlier = match answer {
        Answer::Keyed(key) => EarlierAnswer::Keyed(EarlierKey::of(key)?),
        Answer::Build(build) => EarlierAnswer::Build {
            details: &build.details,
            created: EarlierCreated::of(build.created.as_deref())?,
        },
        Answer::Opened(opened) => EarlierAnswer::Opened {
            named: &opened.named,
            created: EarlierCreated::of(opened.created.as_deref())?,
        },
        Answer::Start(_)
        | Answer::Queried(_)
        | Answer::Sent(_)
        | Answer::Answered(_)
        | Answer::Genesis(_)
        | Answer::Put(_)
        | Answer::Consented(_)
        | Answer::Read(_)
        | Answer::Written(_)
        | Answer::Random(_)
        | Answer::Laned(_) => return Ok(abi::encode(answer)),
    };
    Ok(abi::encode(&earlier))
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
        let bytes = encoded(self.level, answer)?;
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
