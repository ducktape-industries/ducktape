//! The founding.wasm a pack ships, run in wasmtime with no imports: the node hands it each answer
//! through its alloc and next exports and reads back the next request from its memory.

use abi::founding::{
    ALLOC, Action, Answer, Created, Details, Genesis, KINDS_LEVEL, Key, LEVEL, LEVEL_EXPORT,
    MEMORY, NEXT, Named, Next, PARTS_LEVEL, Part, Progress, Request, SCHEME_LEVEL, Step,
};
use borsh::{BorshDeserialize, BorshSerialize};
use wasmtime::{Config, Engine, Instance, Memory, Module, Store, TypedFunc};

use super::words::{Both, Phrase, phrase, unread};
use super::{Procedure, unfinished};

const BEFORE_NEWER_KEYS: Both<&str> = Both::new(
    "This node's programs are from before a founder's key could be of a newer kind. Update the programs, then found again.",
    "이 노드의 프로그램은 새 종류의 창립자 키를 모르는 예전 버전입니다. 프로그램을 업데이트한 뒤 다시 만드세요.",
);

/// What an earlier pack gives back, its steps in the shape they had then.
#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct Earlier<S> {
    pub(super) progress: Vec<S>,
    pub(super) request: Request,
}

/// A step from a pack before PARTS_LEVEL.
#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct StepBeforeParts {
    pub(super) title: String,
    pub(super) caption: String,
    pub(super) progress: Progress,
}

/// A step from a pack before KINDS_LEVEL.
#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct StepBeforeKinds {
    pub(super) title: String,
    pub(super) caption: String,
    pub(super) progress: Progress,
    pub(super) about: String,
    pub(super) parts: Vec<PartBeforeKinds>,
}

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct PartBeforeKinds {
    pub(super) title: String,
    pub(super) progress: Progress,
}

impl From<StepBeforeParts> for Step {
    fn from(step: StepBeforeParts) -> Step {
        Step {
            title: step.title,
            caption: step.caption,
            progress: step.progress,
            about: String::new(),
            parts: Vec::new(),
        }
    }
}

impl From<StepBeforeKinds> for Step {
    fn from(step: StepBeforeKinds) -> Step {
        let part = |part: PartBeforeKinds| Part {
            title: part.title,
            progress: part.progress,
            kind: String::new(),
        };
        Step {
            title: step.title,
            caption: step.caption,
            progress: step.progress,
            about: step.about,
            parts: step.parts.into_iter().map(part).collect(),
        }
    }
}

/// A founder's key as a pack from before SCHEME_LEVEL reads it, when every one was an Ed25519 key.
#[derive(BorshSerialize)]
struct EarlierKey {
    founded: u64,
    founder: Vec<u8>,
}

impl EarlierKey {
    fn of(key: &Key) -> Result<EarlierKey, Phrase> {
        if key.scheme != abi::Scheme::Ed25519 {
            return Err(BEFORE_NEWER_KEYS.into());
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
    fn of(created: Option<&'a Created>) -> Result<Option<Self>, Phrase> {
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

pub(super) fn encoded(level: u32, answer: &Answer) -> Result<Vec<u8>, Phrase> {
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
        | Answer::Laned(_)
        | Answer::OpenedFor { .. } => return Ok(abi::encode(answer)),
    };
    Ok(abi::encode(&earlier))
}

pub(super) fn decoded(level: u32, bytes: &[u8]) -> Result<Next, abi::Refusal> {
    match level {
        ..PARTS_LEVEL => earlier::<StepBeforeParts>(bytes),
        PARTS_LEVEL..KINDS_LEVEL => earlier::<StepBeforeKinds>(bytes),
        KINDS_LEVEL.. => abi::decode(bytes),
    }
}

fn earlier<S: BorshDeserialize + Into<Step>>(bytes: &[u8]) -> Result<Next, abi::Refusal> {
    let Earlier::<S> { progress, request } = abi::decode(bytes)?;
    Ok(Next {
        progress: progress.into_iter().map(Into::into).collect(),
        request,
    })
}

pub(crate) struct Wasm {
    level: u32,
    store: Store<()>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    next: TypedFunc<(u32, u32), u64>,
}

impl Wasm {
    pub(crate) fn load(code: &[u8]) -> Result<Wasm, Phrase> {
        let said = |error: wasmtime::Error| {
            unread(format!("the pack's founding.wasm does not run: {error:#}"))
        };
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
            return Err(phrase(
                format!(
                    "the pack's founding.wasm speaks founding level {level} and this node at most {LEVEL}: update the node"
                ),
                format!(
                    "받은 프로그램이 이 노드보다 새 버전입니다(프로그램 {level}, 노드 {LEVEL}). 노드를 업데이트하세요."
                ),
            ));
        }
        let memory = instance
            .get_memory(&mut store, MEMORY)
            .ok_or_else(|| unread(format!("the pack's founding.wasm exports no {MEMORY}")))?;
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

    fn handed(&mut self, answer: &[u8]) -> Result<Next, String> {
        let said = |error: wasmtime::Error| format!("the pack's founding.wasm stopped: {error:#}");
        let len = u32::try_from(answer.len())
            .map_err(|_| "an answer is too large for the founding.wasm's memory".to_owned())?;
        let at = self.alloc.call(&mut self.store, len).map_err(said)?;
        self.memory
            .write(&mut self.store, at as usize, answer)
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

impl Procedure for Wasm {
    fn level(&self) -> u32 {
        self.level
    }

    fn next(&mut self, answer: &Answer) -> Result<Next, Phrase> {
        if let Answer::Build(build) = answer {
            let level = build.details.level;
            if level != self.level {
                let speaks = self.level;
                return Err(phrase(
                    format!(
                        "The app speaks founding level {level}, but the pack speaks {speaks}. Update the app or node before founding."
                    ),
                    format!(
                        "앱의 버전({level})과 받은 프로그램의 버전({speaks})이 서로 맞지 않습니다. 앱이나 노드를 업데이트한 뒤 네트워크를 만드세요."
                    ),
                ));
            }
        }
        let bytes = encoded(self.level, answer)?;
        self.handed(&bytes).map_err(unfinished)
    }
}
