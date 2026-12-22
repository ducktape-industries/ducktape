//! What a node that founds a network and the app founding it say to each other on `/v1/setup`. The
//! shapes and their LEVEL are this channel's alone: what the node and a pack's founding.wasm say is
//! `abi::founding`, and the node turns one into the other, so a pack can move without the apps.
use borsh::{BorshDeserialize, BorshSerialize};

use crate::Offered;

/// The newest level of this channel. A shape here keeps its bytes and only ever gains a variant at its
/// end, and one gained in what an app is shown (`Setup`) takes the next level in its `level`.
pub const LEVEL: u32 = 6;
/// The level of the first app that founds from the network's and the founder's names alone.
pub const FIRST_LEVEL: u32 = 6;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Join {
    pub node: String,
    pub owner: abi::AccountNumber,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct OnboardingAsk {
    pub after: Option<String>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct OnboardingPage {
    pub files: Vec<OnboardingFile>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct OnboardingFile {
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ShapesAsk {
    pub programs: Vec<String>,
}

/// A program's op, query and reply as the pack's code declares them: each the borsh of a
/// `BorshSchemaContainer` holding the definitions that root reaches.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Shape {
    pub id: String,
    pub op: Vec<u8>,
    pub query: Vec<u8>,
    pub reply: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum SetupAsk {
    Join(Join) = 2,
    Catalog = 3,
    Onboarding(OnboardingAsk) = 4,
    Shapes(ShapesAsk) = 5,
    Watch(Watching) = 6,
    Answer(Reply) = 7,
    Keyed(Vec<u8>) = 8,
    Signed(Signed) = 9,
    Restart = 10,
    Begin(Details) = 11,
    AddModel(ModelAccount) = 12,
    OpenDesk = 13,
    WatchAt { level: u32, watching: Watching } = 14,
    Name(Named) = 15,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Watching {
    pub founding: u64,
    pub seen: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Signed {
    pub body: Vec<u8>,
    pub proof: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Setup {
    pub founding: u64,
    pub seen: u64,
    pub progress: Vec<Step>,
    pub waiting: Waiting,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Waiting {
    Working,
    Input(Input),
    Key { network: String, founded: u64 },
    Sign { body: Vec<u8> },
    Done,
    Failed(String),
    Details { level: u32, node: Vec<u8> },
    Stopped { why: String, node: Vec<u8> },
}

/// One step of the founding as a person sees it: the line it says now, what it makes, and each part
/// it has started.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Step {
    pub title: String,
    pub caption: String,
    pub progress: Progress,
    pub about: String,
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Part {
    pub title: String,
    pub progress: Progress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Progress {
    Waiting,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Input {
    pub title: String,
    pub caption: String,
    pub kind: InputKind,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum InputKind {
    Text {
        default: String,
    },
    Choose {
        choices: Vec<Choice>,
        many: bool,
    },
    /// A model account the device signs in to and seals to this node key.
    ModelAccount {
        node: Vec<u8>,
    },
    /// A page the person opens in their browser, answered as Text: the whole address the browser
    /// comes back to at `back`, a loopback `http://` address on the person's computer the client
    /// listens on, or what the person pastes where `back` is empty or the client cannot listen there.
    Open {
        url: String,
        back: String,
    },
    /// A line of text, such as a key, that the client neither shows nor keeps.
    Secret,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Choice {
    pub id: String,
    pub title: String,
    pub caption: String,
    pub chosen: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Reply {
    Text(String),
    /// The ids chosen.
    Chosen(Vec<String>),
    ModelAccount(ModelAccount),
}

/// A model account sealed to a node.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ModelAccount {
    pub provider: String,
    pub name: String,
    pub base: String,
    pub kind: String,
    pub sealed: Vec<u8>,
}

/// The network's name and the founder's, and the level of the app that sends them.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Named {
    pub level: u32,
    pub network: String,
    pub name: String,
}

/// What an app before `FIRST_LEVEL` sends in place of `Named`.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Details {
    pub level: u32,
    pub network: String,
    pub name: String,
    pub model: String,
    pub account: ModelAccount,
    pub others: Vec<ModelAccount>,
}

impl Progress {
    pub fn level(self) -> u32 {
        match self {
            Progress::Waiting | Progress::Running | Progress::Done | Progress::Failed => {
                FIRST_LEVEL
            }
        }
    }
}

impl InputKind {
    pub fn level(&self) -> u32 {
        match self {
            InputKind::Text { .. }
            | InputKind::Choose { .. }
            | InputKind::ModelAccount { .. }
            | InputKind::Open { .. }
            | InputKind::Secret => FIRST_LEVEL,
        }
    }
}

impl Waiting {
    pub fn level(&self) -> u32 {
        match self {
            Waiting::Working
            | Waiting::Key { .. }
            | Waiting::Sign { .. }
            | Waiting::Done
            | Waiting::Failed(_)
            | Waiting::Details { .. }
            | Waiting::Stopped { .. } => FIRST_LEVEL,
            Waiting::Input(input) => input.kind.level(),
        }
    }
}

impl Setup {
    /// The lowest level whose app reads this state.
    pub fn level(&self) -> u32 {
        let parts = self.progress.iter().flat_map(|step| &step.parts);
        let steps = self.progress.iter().map(|step| step.progress.level());
        let started = parts.map(|part| part.progress.level());
        steps.chain(started).fold(self.waiting.level(), u32::max)
    }

    /// This state as an app at `level` is shown it, `Details` naming the level both speak; none
    /// where that app cannot read it.
    pub fn at(mut self, level: u32) -> Option<Setup> {
        if self.level() > level {
            return None;
        }
        if let Waiting::Details { level: spoken, .. } = &mut self.waiting {
            *spoken = level.min(LEVEL);
        }
        Some(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum SetupAnswer {
    Refused(String) = 2,
    Joined { node: Vec<u8> } = 3,
    Catalog(Vec<Offered>) = 4,
    Onboarding(OnboardingPage) = 5,
    Shapes(Vec<Shape>) = 6,
    State(Setup) = 7,
}
