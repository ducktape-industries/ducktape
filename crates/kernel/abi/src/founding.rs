//! What a node and the founding.wasm a pack ships say to each other: the node hands each answer to
//! the wasm's NEXT export and takes back the next request with the founding's progress.

use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, Outcome, Refusal, Scheme};

/// The file a pack's founding folder holds the procedure in.
pub const FILE: &str = "founding.wasm";
/// The contract this module defines. A node runs a founding.wasm whose LEVEL is at most its own and
/// refuses a higher one before the first request; each change to these shapes, to the pack's founding
/// file or to the `kernel::programs::Genesis` its programs program is founded with raises it by one.
/// No app is asked for it: the setup channel an app speaks has shapes and a level of its own
/// (`node_wire::setup`), and the node turns one into the other.
pub const LEVEL: u32 = 11;
/// The first level whose Step says what it makes and each part it has started; a node reads an
/// earlier pack's steps in their earlier shape.
pub const PARTS_LEVEL: u32 = 5;
/// The first level whose founding the app opens with the network's and the founder's names alone
/// (`Opened`): no device signs in to a model provider before the network exists. Once it runs, the
/// procedure signs its first model account in itself with the generic `Open` and `Secret` inputs,
/// `Random` bytes and a node's halo `Lane`, so the client holds no fact of any program.
pub const NAMED_LEVEL: u32 = 6;
/// The first level whose founding file names the blobs a network stores (`[[blobs]]`) and whose
/// programs program is founded with them, the founder and params of its own. A node makes no new
/// genesis from an earlier pack.
pub const GENESIS_LEVEL: u32 = 7;
/// The first level whose Key names its scheme. An earlier pack writes every founder down as an
/// Ed25519 key, so a node hands it the earlier shape for such a key and refuses it any other.
pub const SCHEME_LEVEL: u32 = 8;
/// The first level whose founding is opened with the languages its founder reads (`OpenedFor`), so its
/// steps, questions and reasons come in one of them. A node opens an earlier pack with `Opened`.
pub const LANGUAGES_LEVEL: u32 = 9;
pub const CLOSED_LEVEL: u32 = 10;
pub const KINDS_LEVEL: u32 = 11;
/// `founding_level() -> u32`: the LEVEL the wasm was built against.
pub const LEVEL_EXPORT: &str = "founding_level";
/// `founding_alloc(len: u32) -> u32`: a buffer of len bytes in MEMORY, owned by the wasm, which the
/// node fills with one borsh Answer and passes to NEXT.
pub const ALLOC: &str = "founding_alloc";
/// `founding_next(ptr: u32, len: u32) -> u64`: takes back and frees the Answer buffer and answers
/// `(ptr << 32) | len` of one borsh Next in MEMORY, owned by the wasm and valid until the next call.
pub const NEXT: &str = "founding_next";
/// The wasm's exported linear memory.
pub const MEMORY: &str = "memory";

/// What the node knows as it starts a founding.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Start {
    pub halo: Vec<String>,
    pub founded: Option<Founded>,
}

/// A network this node founded already: the Found it made and what that made.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Founded {
    pub found: Found,
    pub genesis: Genesis,
}

/// What the node hands the wasm: how the founding starts, or the answer to its last request.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Answer {
    /// The founding starts.
    Start(Start),
    /// The chain's answer to a Query.
    Queried(Result<Vec<u8>, Refusal>),
    /// What a Send's op did on the chain.
    Sent(Outcome),
    /// The person's answer to an Ask.
    Answered(Reply),
    /// The founding time the node chose and the founder's public key for it.
    Keyed(Key),
    /// What Found did.
    Genesis(Result<Genesis, String>),
    /// The blobs a Put made, in the order of its paths.
    Put(Result<Vec<BlobId>, String>),
    /// The node key's consent to an account.
    Consented(Result<Consent, String>),
    /// The bytes a Read asked for, at most its len; none for a file the folder does not hold.
    Read(Result<Option<Vec<u8>>, String>),
    /// The height of the first block above a Written's after that wrote one of its program's keys.
    Written(u64),
    /// How a founding before NAMED_LEVEL starts, with the model account the device signed in to.
    Build(Build),
    /// How a founding from NAMED_LEVEL and before LANGUAGES_LEVEL starts: the names, and what a
    /// founding made already.
    Opened(Opened),
    /// The bytes a Random drew.
    Random(Vec<u8>),
    /// What a Lane's call answered, or why it was not answered.
    Laned(Result<Vec<u8>, String>),
    /// How a founding from LANGUAGES_LEVEL starts: as Opened does, with the languages of the founder
    /// who named it, the most wanted first, as `locale::pick` takes them; none where their app did not
    /// say.
    OpenedFor {
        opened: Opened,
        languages: Vec<String>,
    },
}

/// The founding time and the founder's public key bound to it, of the scheme the genesis founds the
/// founder's account with.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Key {
    pub founded: u64,
    pub scheme: Scheme,
    pub founder: Vec<u8>,
}

/// A founded network's node key, halo key and what the founder's node reads.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Genesis {
    pub node: Vec<u8>,
    pub halo: Vec<u8>,
    pub read: Vec<String>,
}

/// The node key and its proof that it consents to the account.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Consent {
    pub key: Vec<u8>,
    pub proof: Vec<u8>,
}

/// What the wasm gives back: the founding's progress and what it needs next.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Next {
    pub progress: Vec<Step>,
    pub request: Request,
}

/// One step of the founding as a person sees it: the line it says now, or once it has failed, what
/// the person has yet to get; what comes of it; and each thing it makes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Step {
    pub title: String,
    pub caption: String,
    pub progress: Progress,
    pub about: String,
    pub parts: Vec<Part>,
}

/// One thing a step makes, named as a person knows it, where it stands, and what it is (`kind`, a word).
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Part {
    pub title: String,
    pub progress: Progress,
    pub kind: String,
}

/// Where a step stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Progress {
    /// Not started.
    Waiting,
    /// Under way.
    Running,
    /// Done.
    Done,
    /// Stopped.
    Failed,
}

/// What the wasm needs next.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Request {
    /// Ask a program a query, in its own encoding.
    Query {
        program: String,
        query: Vec<u8>,
    },
    /// Send a program an op as the founder, signed on the founder's device.
    Send {
        program: String,
        op: Vec<u8>,
    },
    /// Ask the person.
    Ask(Input),
    /// Choose the founding time and have the founder's device make its key for it.
    FounderKey {
        network: String,
    },
    /// Make the genesis.
    Found(Found),
    /// Make blobs the network holds, each of the kind named.
    Put {
        kind: String,
        blobs: Vec<Blob>,
    },
    /// The node key's consent to be added to the account.
    NodeConsent {
        account: u64,
        generation: u64,
        expires_at: u64,
    },
    /// The founding is done.
    Done,
    /// The founding stopped; the sentence says why.
    Failed(String),
    /// Read at most len bytes from offset of a file of the pack's founding folder.
    Read {
        path: String,
        offset: u64,
        len: u64,
    },
    /// Wait for a block above after that writes one of the program's keys.
    Written {
        program: String,
        after: u64,
    },
    Create {
        picked: Vec<String>,
        params: Vec<(String, Vec<u8>)>,
    },
    Recover(String),
    /// From NAMED_LEVEL: len random bytes the node draws, such as a sign-in's secrets and seals.
    Random {
        len: u32,
    },
    /// From NAMED_LEVEL: one call of a halo lane on a node of the founded network, as the node's
    /// `/v1/lane/call` carries it, and the bytes it answers.
    Lane {
        node: Vec<u8>,
        lane: String,
        body: Vec<u8>,
    },
}

/// One blob a Put makes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Blob {
    /// A file of the pack's founding folder, by its path there.
    Pack(String),
    /// Bytes the wasm made.
    Bytes(Vec<u8>),
}

/// The genesis to make: the network, its founder and the params the pack's procedure built,
/// by program.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Found {
    pub network: String,
    pub founded: u64,
    pub founder: Vec<u8>,
    pub halo: String,
    pub picked: Vec<String>,
    pub params: Vec<(String, Vec<u8>)>,
}

/// One thing to ask the person.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Input {
    pub title: String,
    pub caption: String,
    pub kind: InputKind,
}

/// What kind of answer an Input takes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum InputKind {
    /// A line of text.
    Text { default: String },
    /// One choice, or several.
    Choose { choices: Vec<Choice>, many: bool },
    /// A model account the device signs in to and seals to this node key.
    ModelAccount { node: Vec<u8> },
    /// From NAMED_LEVEL: a page the person opens in their browser, answered as Text: the whole
    /// address the browser comes back to at `back`, a loopback `http://` address on the person's
    /// computer the client listens on, or what the person pastes where `back` is empty or the
    /// client cannot listen there.
    Open { url: String, back: String },
    /// From NAMED_LEVEL: a line of text, such as a key, that the client neither shows nor keeps.
    Secret,
}

/// The id of the one Choice that goes on without what is asked, which a client may set apart from the
/// others.
pub const LATER: &str = "later";

/// One choice an Input offers.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Choice {
    pub id: String,
    pub title: String,
    pub caption: String,
    pub chosen: bool,
}

/// The person's answer to an Input.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Reply {
    /// The text written.
    Text(String),
    /// The ids chosen. It answers an Open or a Secret too, from a person who chooses again among
    /// the choices they came to it from; with no id those choices are asked again.
    Chosen(Vec<String>),
    /// The model account made, sealed to the node key asked for.
    ModelAccount(ModelAccount),
}

/// A model account sealed to a node.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct ModelAccount {
    pub provider: String,
    pub name: String,
    pub base: String,
    pub kind: String,
    pub sealed: Vec<u8>,
}

/// What a founding from NAMED_LEVEL is given before it makes the network: its name and the
/// founder's. The node hands it over with the level of the procedure it runs.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Named {
    pub level: u32,
    pub network: String,
    pub name: String,
}

/// A founding from NAMED_LEVEL as the node hands it over: the names, and once the network was made,
/// what made it and how to go on.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Opened {
    pub named: Named,
    pub created: Option<Box<Created>>,
}

/// What a founding before NAMED_LEVEL is given before it makes the network.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Details {
    pub level: u32,
    pub network: String,
    pub name: String,
    pub model: String,
    pub account: ModelAccount,
    pub others: Vec<ModelAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Build {
    pub details: Details,
    pub created: Option<Box<Created>>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Created {
    pub key: Key,
    pub genesis: Genesis,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Action {
    Continue,
    Retry,
    /// Before NAMED_LEVEL: a model account the device made, to go on with.
    AddModel(ModelAccount),
}
