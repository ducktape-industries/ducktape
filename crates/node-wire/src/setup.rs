//! What a node that founds a network and the app founding it say to each other on `/v1/setup/ask`.
//! The shapes and their LEVEL are this channel's alone: what the node and a pack's founding.wasm say
//! is `abi::founding`, and the node turns one into the other, so a pack can move without the apps.
use abi::Scheme;
use abi::open::{Later, Open};
use borsh::{BorshDeserialize, BorshSerialize};

use crate::Offered;

/// The newest level of this channel. A shape here keeps its bytes and only ever gains a variant at its
/// end, and one gained in what an app is shown (`Setup`) takes the next level in its `level`.
pub const LEVEL: u32 = 8;
/// The level of the first app that names the state it speaks to.
pub const FIRST_LEVEL: u32 = 7;
pub const KINDS_LEVEL: u32 = 8;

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
    Watch {
        level: u32,
        watching: Watching,
    } = 14,
    Say {
        at: Watching,
        said: Said,
    } = 16,
    /// Watch and Say from an app that says who reads the answer. A node from before them refuses the
    /// ask as none of its own and does nothing, so the app asks again without the reader.
    WatchFor {
        level: u32,
        watching: Watching,
        reader: Open<Reader>,
    } = 17,
    SayFor {
        at: Watching,
        said: Said,
        reader: Open<Reader>,
    } = 18,
}

/// Whoever reads what the node answers. A field added here is a `Later`, which a node from before it
/// passes over. A `SayFor` is answered at `level`; a `WatchFor` at its own, whatever this one says.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Reader {
    /// The languages they want, the most wanted first, as `abi::locale::pick` takes them.
    pub languages: Vec<String>,
    pub level: Later<u32>,
}

impl SetupAsk {
    pub fn level(&self) -> u32 {
        match self {
            SetupAsk::Watch { level, .. } | SetupAsk::WatchFor { level, .. } => *level,
            SetupAsk::SayFor { reader, .. } => {
                let Later(level) = reader.read().unwrap_or_default().level;
                level.max(FIRST_LEVEL)
            }
            SetupAsk::Say { .. }
            | SetupAsk::Join(_)
            | SetupAsk::Catalog
            | SetupAsk::Onboarding(_)
            | SetupAsk::Shapes(_) => FIRST_LEVEL,
        }
    }

    /// The languages of whoever reads the answer, none where the ask does not say.
    pub fn languages(&self) -> Vec<String> {
        let reader = match self {
            SetupAsk::WatchFor { reader, .. } | SetupAsk::SayFor { reader, .. } => reader.read(),
            SetupAsk::Join(_)
            | SetupAsk::Catalog
            | SetupAsk::Onboarding(_)
            | SetupAsk::Shapes(_)
            | SetupAsk::Watch { .. }
            | SetupAsk::Say { .. } => None,
        };
        reader.unwrap_or_default().languages
    }
}

/// What the founder says to the state named beside it, which the node takes only while that state
/// stands.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Said {
    Reply(Reply),
    Keyed {
        scheme: Scheme,
        key: Vec<u8>,
    },
    /// The proof over the body the state shows.
    Signed(Vec<u8>),
    Restart,
    OpenDesk,
    Name(Named),
}

/// One state of one founding: the last one seen, or the one spoken to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Watching {
    pub founding: u64,
    pub seen: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Setup<P = Part> {
    pub founding: u64,
    pub seen: u64,
    pub progress: Vec<Step<P>>,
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

/// One step of the founding as a person sees it: the line it says now, or once it has failed, what
/// the person has yet to get, empty where only why it failed is known; what comes of it; and each
/// thing it makes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Step<P = Part> {
    pub title: String,
    pub caption: String,
    pub progress: Progress,
    pub about: String,
    pub parts: Vec<P>,
}

/// One thing a step makes, and what it is in the pack's word for it, empty where the pack says none.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Part {
    pub title: String,
    pub progress: Progress,
    pub kind: String,
}

/// A part as an app before `KINDS_LEVEL` reads it.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EarlierPart {
    pub title: String,
    pub progress: Progress,
}

impl From<Part> for EarlierPart {
    fn from(part: Part) -> EarlierPart {
        EarlierPart {
            title: part.title,
            progress: part.progress,
        }
    }
}

impl From<EarlierPart> for Part {
    fn from(part: EarlierPart) -> Part {
        Part {
            title: part.title,
            progress: part.progress,
            kind: String::new(),
        }
    }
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

/// The id of the one Choice that goes on without what is asked, which a client may set apart from the
/// others.
pub const LATER: &str = "later";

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
    /// The ids chosen. It answers an Open or a Secret too, from a person who chooses again among
    /// the choices they came to it from; with no id those choices are asked again.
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

impl<P> Setup<P> {
    pub fn with_parts<Q: From<P>>(self) -> Setup<Q> {
        let step = |step: Step<P>| Step {
            title: step.title,
            caption: step.caption,
            progress: step.progress,
            about: step.about,
            parts: step.parts.into_iter().map(Q::from).collect(),
        };
        Setup {
            founding: self.founding,
            seen: self.seen,
            progress: self.progress.into_iter().map(step).collect(),
            waiting: self.waiting,
        }
    }
}

impl Setup {
    /// The name of this state, which what the founder says to it carries.
    pub fn standing(&self) -> Watching {
        Watching {
            founding: self.founding,
            seen: self.seen,
        }
    }

    /// The lowest level whose app reads this state.
    pub fn level(&self) -> u32 {
        let parts = self.progress.iter().flat_map(|step| &step.parts);
        let steps = self.progress.iter().map(|step| step.progress.level());
        let started = parts.map(|part| part.progress.level());
        steps.chain(started).fold(self.waiting.level(), u32::max)
    }

    /// This state as an app at `level` is shown it, `Details` naming the level both speak; none
    /// where that app cannot read it.
    pub fn at(mut self, level: u32) -> Option<SetupAnswer> {
        if self.level() > level {
            return None;
        }
        if let Waiting::Details { level: spoken, .. } = &mut self.waiting {
            *spoken = level.min(LEVEL);
        }
        Some(match level < KINDS_LEVEL {
            true => SetupAnswer::State(self.with_parts()),
            false => SetupAnswer::Shown(self),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum SetupAnswer {
    Refused(String) = 2,
    Joined {
        node: Vec<u8>,
    } = 3,
    Catalog(Vec<Offered>) = 4,
    Onboarding(OnboardingPage) = 5,
    Shapes(Vec<Shape>) = 6,
    /// The founding's state, for an app before `KINDS_LEVEL`.
    State(Setup<EarlierPart>) = 7,
    /// The founding's state.
    Shown(Setup) = 8,
}
