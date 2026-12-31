use std::collections::BTreeMap;

use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

pub mod asks;
pub mod began;
pub mod bulk;
pub mod carrier;
pub mod chain;
pub mod founding;
pub mod given;
pub mod kernel;
pub mod lane_follow;
pub mod locale;
pub mod open;
pub mod protocol;
pub mod prove;
pub mod section;
pub mod session;
pub mod spread;
pub mod stowed;
pub mod version;
pub mod view_sign;
pub mod web;

pub type ProgramId = String;

pub fn program_id_shaped(id: &str) -> bool {
    if id.contains('@') {
        return false;
    }
    match id.split_once('/') {
        None => !id.is_empty(),
        Some((owner, name)) => !owner.is_empty() && !name.is_empty() && !name.contains('/'),
    }
}

pub const fn is_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        if !matches!(bytes[i], b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_') {
            return false;
        }
        i += 1;
    }
    true
}

pub fn is_id(id: &str) -> bool {
    match id.split_once('/') {
        Some((owner, name)) => is_name(owner) && is_name(name),
        None => is_name(id),
    }
}

pub const KERNEL_OWNER: &str = "kernel";

pub fn owned_by_the_kernel(id: &str) -> bool {
    id.split_once('/')
        .is_some_and(|(owner, _)| owner == KERNEL_OWNER)
}

pub const KERNEL_NAMES: [(&str, &str); 9] = [
    ("$programs", "kernel/programs"),
    ("$network", "kernel/config"),
    ("$blobs", "kernel/blobs"),
    ("$recent", "kernel/anchors"),
    ("$spent", "kernel/replay"),
    ("$parked", "kernel/async"),
    (role::reads::PROGRAM, "kernel/reads"),
    (carrier::PROGRAM, "kernel/carrier"),
    (bulk::PROGRAM, "kernel/bulk"),
];

pub fn shown_name(program: &str) -> &str {
    KERNEL_NAMES
        .iter()
        .find(|(kernel, _)| *kernel == program)
        .map_or(program, |&(_, shown)| shown)
}

pub const BLOCK_BYTES: usize = 16 << 20;

#[derive(
    Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, BorshSerialize, BorshDeserialize, BorshSchema,
)]
pub struct Root(pub [u8; 32]);

impl Root {
    pub const ZERO: Root = Root([0; 32]);
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct ProgramRoot {
    pub program: ProgramId,
    pub root: Root,
    pub size: u64,
}

impl core::fmt::Debug for Root {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Root({})", hex(&self.0))
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    BorshSerialize,
    BorshDeserialize,
    BorshSchema,
)]
pub enum HashKind {
    Sha256,
    Sha1,
}

#[derive(
    Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, BorshSerialize, BorshDeserialize, BorshSchema,
)]
pub enum BlobId {
    Sha256([u8; 32]),
    Sha1([u8; 20]),
}

impl BlobId {
    pub fn digest(&self) -> &[u8] {
        match self {
            BlobId::Sha256(digest) => digest,
            BlobId::Sha1(digest) => digest,
        }
    }

    pub fn kind(&self) -> HashKind {
        match self {
            BlobId::Sha256(_) => HashKind::Sha256,
            BlobId::Sha1(_) => HashKind::Sha1,
        }
    }
}

impl core::fmt::Debug for BlobId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "BlobId({:?}:{})", self.kind(), hex(self.digest()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Blob {
    pub kind: String,
    pub body: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BlobHeader {
    pub kind: String,
    pub len: u64,
}

pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: u8| (byte as char).to_digit(16).map(|d| d as u8);
    let text = text.as_bytes();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.chunks(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: [u8; 16] = *b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Origin {
    External(Vec<u8>),
    Program(ProgramId),
    System,
}

impl Origin {
    pub fn unsigned() -> Origin {
        Origin::External(Vec::new())
    }
}

pub type NetworkId = [u8; 32];

#[derive(
    Clone,
    Debug,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    BorshSerialize,
    BorshDeserialize,
    BorshSchema,
)]
pub enum Principal {
    Account(AccountNumber),
    System,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Roles(BTreeMap<String, ProgramId>);

impl Roles {
    pub fn get(&self, role: &str) -> Option<&ProgramId> {
        self.0.get(role)
    }

    pub fn bound(&self, role: &str) -> Result<&ProgramId, Refusal> {
        self.get(role).ok_or_else(|| {
            Refusal::new(
                reason::UNSUPPORTED,
                format!("this network binds no program to the {role} role"),
            )
        })
    }

    pub fn declared<'d>(
        declarations: impl IntoIterator<Item = (&'d str, &'d str)>,
    ) -> Result<Roles, Refusal> {
        let mut roles = Roles::default();
        for (role, program) in declarations {
            let Some(first) = roles.0.insert(role.to_owned(), program.to_owned()) else {
                continue;
            };
            return Err(Refusal::new(
                reason::INVALID_INPUT,
                format!(
                    "the {role} role names both {first} and {program}: a role names one program"
                ),
            ));
        }
        Ok(roles)
    }

    pub fn filled(&self) -> Result<(), Refusal> {
        match self.unfilled() {
            Some(role) => Err(Refusal::new(
                reason::INVALID_INPUT,
                format!("no program fills the {role} role, which a network always fills"),
            )),
            None => Ok(()),
        }
    }

    pub fn unfilled(&self) -> Option<&'static str> {
        role::REQUIRED
            .iter()
            .copied()
            .find(|role| !self.0.contains_key(*role))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &ProgramId)> {
        self.0
            .iter()
            .map(|(role, program)| (role.as_str(), program))
    }
}

impl<R: Into<String>, P: Into<ProgramId>> FromIterator<(R, P)> for Roles {
    fn from_iter<I: IntoIterator<Item = (R, P)>>(rows: I) -> Self {
        Roles(
            rows.into_iter()
                .map(|(role, program)| (role.into(), program.into()))
                .collect(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, BorshSerialize, BorshDeserialize)]
pub struct ItemRef {
    pub source: ProgramId,
    pub item: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Refusal {
    pub reason: String,
    pub sentence: String,
}

impl Refusal {
    pub fn new(reason: impl Into<String>, sentence: impl Into<String>) -> Self {
        Refusal {
            reason: reason.into(),
            sentence: sentence.into(),
        }
    }
}

impl core::fmt::Display for Refusal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}: {}", self.reason, self.sentence)
    }
}

impl std::error::Error for Refusal {}

/// A refusal's `reason` names the class of failure, which is the same as
/// naming how a caller recovers: two refusals share a token exactly when a
/// caller does the same thing about them.
pub mod reason {
    /// the host: no program by that id runs on this network.
    pub const UNKNOWN_PROGRAM: &str = "unknown_program";
    /// the host: the program faulted (a trap, the fuel or memory limit).
    pub const TRAP: &str = "trap";
    /// the host: bytes that do not decode, or an op the call's kind refuses.
    pub const PROTOCOL: &str = "protocol";
    pub const ANCHOR: &str = "anchor";
    pub const DUPLICATE: &str = "duplicate";
    /// naming a thing that exists (id, key, path, account, sibling program).
    pub const NOT_FOUND: &str = "not_found";
    /// creating under a different id, or treating the create as done.
    pub const ALREADY_EXISTS: &str = "already_exists";
    /// re-reading and retrying: what the caller sent is behind the program.
    pub const STALE: &str = "stale";
    /// changing the thing's state first: it exists, in a state that refuses this.
    pub const WRONG_STATE: &str = "wrong_state";
    /// fixing the request: retrying it unchanged can never succeed.
    pub const INVALID_INPUT: &str = "invalid_input";
    /// sending less or removing something: a count, size or work bound is hit.
    pub const CAPACITY: &str = "capacity";
    /// waiting: the same request succeeds after a point the sentence names.
    pub const NOT_YET: &str = "not_yet";
    /// nothing here: the computer asked for is off or cut off, and the same request succeeds once it
    /// is back.
    pub const AWAY: &str = "away";
    /// nothing: a monotonic counter cannot advance again; permanent.
    pub const EXHAUSTED: &str = "exhausted";
    /// acting as someone else: the actor may not do this to this thing.
    pub const UNAUTHORIZED: &str = "unauthorized";
    /// configuring: the program or this deployment does not provide the op.
    pub const UNSUPPORTED: &str = "unsupported";
    /// an operator: stored state or an index failed an invariant.
    pub const CORRUPT: &str = "corrupt";
    /// an operator: a sibling program answered a shape or value this one refuses.
    pub const UNEXPECTED_REPLY: &str = "unexpected_reply";
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Outcome {
    Applied { output: Vec<u8> },
    Rejected(Refusal),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Receipt {
    pub program: ProgramId,
    pub outcome: Outcome,
    pub events: Vec<Vec<u8>>,
    pub nested: Vec<Receipt>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Cause {
    Direct,
    Message(ItemRef),
    Completion { item: ItemRef, outcome: Outcome },
    Call { ticket: kernel::awaits::Ticket },
    Scheduled { entry: kernel::scheduler::EntryId },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Env {
    pub network: Vec<u8>,
    pub height: u64,
    pub time: u64,
    pub me: ProgramId,
    pub origin: Origin,
    /// `None` for a query, and for a frame whose key or program holds no
    /// account.
    pub sender: Option<Principal>,
    pub roles: Roles,
    pub cause: Cause,
}

/// What a program emits: `target` runs `payload` in the same frame once
/// the emitting handler returns, and with `reply` its outcome comes back
/// as a [`Cause::Completion`].
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Message {
    pub target: ProgramId,
    pub payload: Vec<u8>,
    pub reply: bool,
    pub acting: Option<AccountNumber>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Scan {
    pub lo: Vec<u8>,
    pub hi: Option<Vec<u8>>,
    pub reverse: bool,
    pub limit: Option<u64>,
}

impl Scan {
    pub fn range(lo: impl Into<Vec<u8>>, hi: Option<Vec<u8>>) -> Self {
        Scan {
            lo: lo.into(),
            hi,
            reverse: false,
            limit: None,
        }
    }

    pub fn prefix(prefix: impl AsRef<[u8]>) -> Self {
        let prefix = prefix.as_ref();
        Scan::range(prefix.to_vec(), prefix_end(prefix))
    }

    pub fn after(mut self, key: impl AsRef<[u8]>) -> Self {
        let mut lo = key.as_ref().to_vec();
        lo.push(0);
        self.lo = lo;
        self
    }

    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn reverse(mut self) -> Self {
        self.reverse = true;
        self
    }

    pub fn admits(&self, key: &[u8]) -> bool {
        let above_lo = key >= self.lo.as_slice();
        let below_hi = self.hi.as_ref().is_none_or(|hi| key < hi.as_slice());
        above_lo && below_hi
    }
}

pub fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let last_bumpable = prefix.iter().rposition(|&b| b != 0xff)?;
    let mut end = prefix[..=last_bumpable].to_vec();
    end[last_bumpable] += 1;
    Some(end)
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Entry {
    pub key: Vec<u8>,
    pub value: Vec<u8>,
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, BorshSerialize, BorshDeserialize, BorshSchema,
)]
#[borsh(use_discriminant = true)]
pub enum Scheme {
    Ed25519 = 0,
    Secp256k1 = 1,
    Secp256r1 = 2,
    Bls12381 = 3,
    MlDsa65 = 5,
    SlhDsaSha2_192s = 6,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum CryptoOp {
    Sha256(Vec<u8>),
    Verify {
        scheme: Scheme,
        key: Vec<u8>,
        namespace: Vec<u8>,
        message: Vec<u8>,
        signature: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum CryptoReply {
    Digest([u8; 32]),
    Verified(bool),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum HostOp {
    Get(Vec<u8>) = 0,
    Set {
        key: Vec<u8>,
        value: Vec<u8>,
    } = 1,
    Delete(Vec<u8>) = 2,
    Scan(Scan) = 3,
    CommittedGet(Vec<u8>) = 4,
    CommittedScan(Scan) = 5,
    BlobPutAlone {
        hash: HashKind,
        kind: String,
        body: Vec<u8>,
    } = 6,
    BlobGet(BlobId) = 7,
    BlobStat(BlobId) = 8,
    BlobRead {
        id: BlobId,
        offset: u64,
        len: u64,
    } = 9,
    Root(ProgramId) = 10,
    Query {
        program: ProgramId,
        request: Vec<u8>,
    } = 11,
    Emit(Message) = 12,
    Event(Vec<u8>) = 13,
    Output(Vec<u8>) = 14,
    Respond(Vec<u8>) = 15,
    Crypto(CryptoOp) = 16,
    Await {
        target: ProgramId,
        payload: Vec<u8>,
        acting: Option<AccountNumber>,
    } = 17,
    Defer = 18,
    Resume {
        frame: kernel::awaits::FrameId,
        ticket: kernel::awaits::Ticket,
        answer: kernel::awaits::Answer,
    } = 19,
    Resource {
        program: ProgramId,
        key: String,
    } = 20,
    SetOwned {
        key: Vec<u8>,
        value: Vec<u8>,
        kind: String,
    } = 21,
    BlobRelease(BlobId) = 22,
    BlobPut {
        hash: HashKind,
        kind: String,
        body: Vec<u8>,
        line: Vec<u8>,
    } = 23,
    BlobReleaseLines {
        prefix: Vec<u8>,
    } = 24,
    Client = 25,
    BlobHold {
        id: BlobId,
        line: Vec<u8>,
    } = 27,
    Replay(session::Replay) = 28,
    /// An op of `account`, carried by the program that runs it: its target sees no program.
    Carry {
        target: ProgramId,
        payload: Vec<u8>,
        account: AccountNumber,
    } = 29,
    /// Says that no block of this program reads the bodies of this kind it holds, for good.
    BlobUnread {
        kind: String,
    } = 30,
    /// Answers an `Open<Stowed>`, or none for a blob that is not stowed.
    BlobStowed(BlobId) = 31,
    /// Stows what programs held before their network kept bodies in storages: each of these, whose
    /// kind and length the sender vouches for, as no block reads a body for it. For the blobs role alone.
    BlobStow {
        blobs: Vec<stowed::Unstowed>,
    } = 32,
    /// How this node is with the bodies no block reads, an `Open<Stowage>`: a node's own word, so
    /// a block is refused it.
    BlobStowage = 33,
    /// The programs a network's first storage would refuse bodies their blocks read, an
    /// `Open<Readers>`.
    BlobReaders = 34,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Put<'a> {
    pub hash: HashKind,
    pub kind: &'a str,
    pub body: &'a [u8],
    pub line: Option<&'a [u8]>,
}

impl HostOp {
    pub fn put(hash: HashKind, kind: String, body: Vec<u8>, line: Option<Vec<u8>>) -> HostOp {
        match line {
            None => HostOp::BlobPutAlone { hash, kind, body },
            Some(line) => HostOp::BlobPut {
                hash,
                kind,
                body,
                line,
            },
        }
    }

    pub fn as_put(&self) -> Option<Put<'_>> {
        match self {
            HostOp::BlobPutAlone { hash, kind, body } => Some(Put {
                hash: *hash,
                kind,
                body,
                line: None,
            }),
            HostOp::BlobPut {
                hash,
                kind,
                body,
                line,
            } => Some(Put {
                hash: *hash,
                kind,
                body,
                line: Some(line),
            }),
            HostOp::Get(_)
            | HostOp::Set { .. }
            | HostOp::Delete(_)
            | HostOp::Scan(_)
            | HostOp::CommittedGet(_)
            | HostOp::CommittedScan(_)
            | HostOp::BlobGet(_)
            | HostOp::BlobStat(_)
            | HostOp::BlobRead { .. }
            | HostOp::Root(_)
            | HostOp::Query { .. }
            | HostOp::Emit(_)
            | HostOp::Event(_)
            | HostOp::Output(_)
            | HostOp::Respond(_)
            | HostOp::Crypto(_)
            | HostOp::Await { .. }
            | HostOp::Defer
            | HostOp::Resume { .. }
            | HostOp::Resource { .. }
            | HostOp::SetOwned { .. }
            | HostOp::BlobRelease(_)
            | HostOp::BlobReleaseLines { .. }
            | HostOp::Client
            | HostOp::BlobHold { .. }
            | HostOp::Replay(_)
            | HostOp::Carry { .. }
            | HostOp::BlobUnread { .. }
            | HostOp::BlobStowed(_)
            | HostOp::BlobStow { .. }
            | HostOp::BlobStowage
            | HostOp::BlobReaders => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum HostReply {
    Value(Option<Vec<u8>>),
    Entries(Vec<Entry>),
    Done,
    Item(ItemRef),
    BlobId(BlobId),
    Blob(Option<Blob>),
    BlobHeader(Option<BlobHeader>),
    Root(Option<Root>),
    Query(Result<Vec<u8>, Refusal>),
    Crypto(CryptoReply),
    Refused(Refusal),
    Ticket(kernel::awaits::Ticket),
    Client(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Invocation {
    pub env: Env,
    pub call: ProgramCall,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[non_exhaustive]
pub enum ProgramCall {
    Init(Vec<u8>),
    Execute(Vec<u8>),
    Query(Vec<u8>),
    Hook(hook::Record),
    Resume {
        ticket: kernel::awaits::Ticket,
        answer: kernel::awaits::Answer,
    },
    Access(Vec<u8>),
    Resource(String),
    Hooks(Vec<hook::Record>),
    Session(session::Call),
    Renamed {
        from: ProgramId,
        to: ProgramId,
    },
    Carrier(carrier::Act),
    Read(carrier::Read),
    CarrierAccess(carrier::Act),
    Kernel(kernel::Ask),
    KernelRead(kernel::Read),
    Upgraded {
        from: BlobId,
    },
}

/// What a program is called for, as short as naming it takes: an op or a query of its own, by the tag
/// the bytes begin with, or what the kernel calls it for, by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Purpose {
    Op(u8),
    Query(u8),
    Kernel(&'static str),
}

impl Purpose {
    pub fn op(payload: &[u8]) -> Purpose {
        let a_message_it_sent_ended = Purpose::Kernel("completion");
        payload
            .first()
            .map_or(a_message_it_sent_ended, |tag| Purpose::Op(*tag))
    }

    pub fn query(payload: &[u8]) -> Purpose {
        payload
            .first()
            .map_or(Purpose::Kernel("nothing"), |tag| Purpose::Query(*tag))
    }
}

pub enum Starts<'a> {
    Op(&'a [u8]),
    Act(&'a carrier::Act),
}

impl Starts<'_> {
    pub fn access(self) -> ProgramCall {
        match self {
            Starts::Op(payload) => ProgramCall::Access(payload.to_vec()),
            Starts::Act(act) => ProgramCall::CarrierAccess(act.clone()),
        }
    }
}

impl ProgramCall {
    pub fn purpose(&self) -> Purpose {
        match self {
            ProgramCall::Execute(payload) => Purpose::op(payload),
            ProgramCall::Query(payload) => Purpose::query(payload),
            ProgramCall::Init(_) => Purpose::Kernel("init"),
            ProgramCall::Hook(_) => Purpose::Kernel("hook"),
            ProgramCall::Hooks(_) => Purpose::Kernel("hooks"),
            ProgramCall::Resume { .. } => Purpose::Kernel("resume"),
            ProgramCall::Access(_) | ProgramCall::CarrierAccess(_) => Purpose::Kernel("access"),
            ProgramCall::Resource(_) => Purpose::Kernel("resource"),
            ProgramCall::Session(_) => Purpose::Kernel("session"),
            ProgramCall::Renamed { .. } => Purpose::Kernel("renamed"),
            ProgramCall::Carrier(_) => Purpose::Kernel("carrier_act"),
            ProgramCall::Read(_) => Purpose::Kernel("carrier_read"),
            ProgramCall::Kernel(ask) => Purpose::Kernel(ask.name()),
            ProgramCall::KernelRead(read) => Purpose::Kernel(read.name()),
            ProgramCall::Upgraded { .. } => Purpose::Kernel("upgraded"),
        }
    }

    pub fn starts(&self) -> Option<Starts<'_>> {
        match self {
            ProgramCall::Execute(payload) => Some(Starts::Op(payload)),
            ProgramCall::Carrier(act) => Some(Starts::Act(act)),
            ProgramCall::Init(_)
            | ProgramCall::Query(_)
            | ProgramCall::Hook(_)
            | ProgramCall::Resume { .. }
            | ProgramCall::Access(_)
            | ProgramCall::Resource(_)
            | ProgramCall::Hooks(_)
            | ProgramCall::Session(_)
            | ProgramCall::Renamed { .. }
            | ProgramCall::Read(_)
            | ProgramCall::CarrierAccess(_)
            | ProgramCall::Kernel(_)
            | ProgramCall::KernelRead(_)
            | ProgramCall::Upgraded { .. } => None,
        }
    }
}

pub mod hook {
    use crate::{AccountNumber, BorshDeserialize, BorshSerialize, ProgramId};

    pub const BATCH_EXPORT: &str = "hooks";

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Record {
        pub height: u64,
        pub position: u32,
        pub signer: Vec<u8>,
        pub account: Option<AccountNumber>,
        pub target: ProgramId,
        pub applied: bool,
    }
}

pub mod rename {
    pub const EXPORT: &str = "renamed";
}

pub mod upgrade {
    pub const EXPORT: &str = "upgraded";
}

pub type ProgramReply = Result<(), Refusal>;

pub type AccountNumber = u64;

pub const FOREIGN: AccountNumber = 1 << 63;

pub mod role {
    pub const PROGRAMS: &str = "programs";
    pub const VALIDATORS: &str = "validators";
    pub const IDENTITY: &str = "identity";
    pub const BLOBS: &str = "blobs";
    pub const AWAITS: &str = "awaits";
    pub const EGRESS: &str = "egress";
    pub const SCHEDULER: &str = "scheduler";
    pub const HALO: &str = "halo";
    pub const ACCESS: &str = "access";
    pub const OWNERSHIP: &str = "ownership";
    pub const CROSSPOND: &str = "crosspond";
    pub const SESSIONS: &str = "sessions";
    pub const APPROVALS: &str = "approvals";
    pub const FORGE: &str = "forge";
    pub const REQUIRED: &[&str] = &[PROGRAMS, VALIDATORS, IDENTITY, BLOBS, AWAITS, HALO];

    /// The lanes halo carries between members: each named lane's wire id, the
    /// class its streams are served at most, whether it is served and whether
    /// it is pinned. Only the validators' vote changes the table, and no vote
    /// pauses or closes a pinned lane.
    pub mod halo {
        use crate::AccountNumber;
        pub use crate::given::{Given, GivenTo, Servers};
        use crate::open::{Later, Open};
        use crate::spread::Spread;
        use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

        /// The lane byte on the wire: a stream hello's first byte, a
        /// datagram's first byte.
        pub type LaneId = u8;
        pub const UNNUMBERED: LaneId = LaneId::MAX;
        pub const MAX_NAME: usize = 64;

        /// The priority a halo stream is served at: Critical outranks
        /// Member outranks Client.
        #[derive(
            Clone,
            Copy,
            Debug,
            PartialEq,
            Eq,
            Hash,
            PartialOrd,
            Ord,
            BorshSerialize,
            BorshDeserialize,
            BorshSchema,
        )]
        pub enum Class {
            Critical,
            Member,
            Client,
        }

        impl Class {
            pub const COUNT: usize = 3;
            pub const ALL: [Class; Class::COUNT] = [Class::Critical, Class::Member, Class::Client];

            pub fn rank(self) -> usize {
                self as usize
            }
        }

        impl From<Class> for u8 {
            fn from(class: Class) -> u8 {
                class as u8
            }
        }

        impl TryFrom<u8> for Class {
            type Error = u8;

            fn try_from(byte: u8) -> Result<Class, u8> {
                Class::ALL.get(usize::from(byte)).copied().ok_or(byte)
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Lane {
            pub name: String,
            pub id: LaneId,
            pub cap: Class,
            pub enabled: bool,
            /// Set at founding and never changed: a pinned lane is served for
            /// the network's life, so a lane a node needs to apply blocks
            /// cannot be voted away from under it.
            pub pinned: bool,
            /// The block that opened it.
            pub since: u64,
        }

        /// A coordinator a network's nodes meet at: its node key and the host:port it takes
        /// halo links on over UDP.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Coordinator {
            pub key: Vec<u8>,
            pub at: String,
        }

        /// The network's coordinators and how many times the list has changed since the
        /// first node that held it: the sequence only grows.
        #[derive(
            Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct Coordinators {
            pub sequence: u64,
            pub list: Vec<Coordinator>,
        }

        crate::words! {
            /// What a placement lets its code do beyond verified chain reads.
            pub enum Capability {
                Http = 0,
                Secrets = 1,
                /// Runs sandboxed in the placement's folder and the folders the computer's operator
                /// opens to runs (`ProcessAsk::Steps`).
                Process = 2,
                /// Reads and writes files inside the placement's folder, its secrets left out.
                Workdir = 3,
                Submit = 4,
                Lane = 5,
                /// Runs commands on the computer, unconfined (`ProcessAsk::Run`, `Start`) or confined to
                /// a `Scope` (`RunWithin`, `StartWithin`, then `NextWithin`, `StopWithin`), each kept by
                /// its keeper, named with `StartKept` and found again with `Held`, and lets
                /// Workdir reach past the placement's folder: anywhere, or as far as a `Scope`
                /// (`ReadWithin`, `WriteWithin`, `WalkWithin`).
                Shell = 6,
                /// The computer's screen, which no halo shows: named still, since networks hold rows
                /// that name it and programs of earlier builds ask for it.
                Screen = 8,
                /// The computer's mouse and keyboard, which no halo moves: named still, as `Screen` is.
                Input = 9,
                /// Sends HTTP requests to servers that listen on this computer's loopback, named by
                /// its IP address.
                Loopback = 10,
                /// Starts a command the computer's owner approved for this program (`APPROVED`) and no
                /// other, writes to its input, reads its output and answers what it asks
                /// (`ProcessAsk::StartApproved`, `WriteApproved`, `ReadApproved`, `HearApproved`,
                /// `AnswerApproved`).
                Command = 11,
                /// Is told what every program placed on the computer did there, not its own doings alone
                /// (`HALO_COUNTED`), on a network whose halo program gives that by name (`COUNTS_BY_NAME`).
                Counts = 12,
                /// Runs commands confined to the program's folder and what the owner opened to it, on this
                /// computer's own network. `Shell` can all of this, and what no confinement holds.
                Confined = 13,
                /// Meets computers outside the network, which learn this computer's internet address by it
                /// (`LaneAsk::Keep`, and `LaneAsk::Open` with an address).
                Abroad = 14,
                /// Puts files of this computer on the network as blobs. A halo that reads no `GIVEN` puts them for
                /// whoever has `Submit`, and what a run of `Process` keeps.
                Upload = 15,
            }
        }

        impl Capability {
            pub const ALL: [Capability; 15] = [
                Capability::Http,
                Capability::Secrets,
                Capability::Process,
                Capability::Workdir,
                Capability::Submit,
                Capability::Lane,
                Capability::Shell,
                Capability::Screen,
                Capability::Input,
                Capability::Loopback,
                Capability::Command,
                Capability::Counts,
                Capability::Confined,
                Capability::Abroad,
                Capability::Upload,
            ];

            /// What a computer can do where its operator's settings name nothing.
            pub const BY_DEFAULT: [Capability; 13] = [
                Capability::Http,
                Capability::Secrets,
                Capability::Process,
                Capability::Workdir,
                Capability::Submit,
                Capability::Lane,
                Capability::Shell,
                Capability::Loopback,
                Capability::Command,
                Capability::Counts,
                Capability::Confined,
                Capability::Abroad,
                Capability::Upload,
            ];

            /// Whether nobody but the computer's owner gives it: a computer whose owner said nothing
            /// takes it from no one, and no vote places a program with it there.
            pub fn is_its_owners_alone(self) -> bool {
                matches!(self, Capability::Loopback | Capability::Command)
            }

            pub fn as_str(self) -> &'static str {
                match self {
                    Capability::Http => "http",
                    Capability::Secrets => "secrets",
                    Capability::Process => "process",
                    Capability::Workdir => "workdir",
                    Capability::Submit => "submit",
                    Capability::Lane => "lane",
                    Capability::Shell => "shell",
                    Capability::Screen => "screen",
                    Capability::Input => "input",
                    Capability::Loopback => "loopback",
                    Capability::Command => "command",
                    Capability::Counts => "counts",
                    Capability::Confined => "confined",
                    Capability::Abroad => "abroad",
                    Capability::Upload => "upload",
                    Capability::Other(_) => "a grant this build has no name for",
                }
            }
        }

        pub type PlacementId = u64;

        /// A slot resolved with its program's approved code: what placed code is handed.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Placement {
            pub id: PlacementId,
            pub node: Vec<u8>,
            pub program: String,
            pub code: BlobId,
            pub grants: Vec<Capability>,
            pub folder: Option<String>,
            pub by: AccountNumber,
            pub since: u64,
        }

        /// Where a program's approved halo code runs: a node, and the folder it names there.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Slot {
            pub id: PlacementId,
            pub node: Vec<u8>,
            pub program: String,
            pub folder: Option<String>,
            pub by: AccountNumber,
            pub since: u64,
        }

        /// The halo code the validators' vote approved for a program, with its grants.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Code {
            pub code: BlobId,
            pub len: u64,
            pub grants: Vec<Capability>,
        }

        impl Code {
            pub fn granted(
                &self,
                optional: &[Capability],
                accepts: &[Capability],
            ) -> Vec<Capability> {
                let accepted = optional.iter().filter(|grant| accepts.contains(grant));
                let mut grants: Vec<Capability> =
                    self.grants.iter().chain(accepted).copied().collect();
                grants.sort();
                grants.dedup();
                grants
            }
        }

        impl Slot {
            pub fn running(self, code: &Code, grants: Vec<Capability>) -> Placement {
                self.placed(code.code, grants)
            }

            pub fn placed(self, code: BlobId, grants: Vec<Capability>) -> Placement {
                Placement {
                    id: self.id,
                    node: self.node,
                    program: self.program,
                    code,
                    grants,
                    folder: self.folder,
                    by: self.by,
                    since: self.since,
                }
            }
        }

        #[derive(
            Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct Grants {
            pub grants: Vec<Capability>,
            pub targets: Vec<String>,
        }

        impl Grants {
            pub fn granted(
                &self,
                optional: &[Capability],
                accepts: &[Capability],
            ) -> Vec<Capability> {
                let accepted = optional.iter().filter(|grant| accepts.contains(grant));
                let mut grants: Vec<Capability> =
                    self.grants.iter().chain(accepted).copied().collect();
                grants.sort();
                grants.dedup();
                grants
            }

            pub fn reaches(&self, own: &str, target: &str) -> bool {
                target == own || self.targets.iter().any(|named| named == target)
            }
        }

        /// One row of a program's state, its key and value as the state holds them.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Row {
            pub key: Vec<u8>,
            pub value: Vec<u8>,
        }

        /// What a placed program's `HostOp::Query` answers, its request a borsh `Scan` of the
        /// queried program's rows: that range's rows a member holds, each proven by the halo before
        /// the program reads it, and `next`, where the next page's scan starts (its `lo` going
        /// forward, its `hi` in reverse), none once a page comes back short.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Rows {
            pub rows: Vec<Row>,
            pub next: Option<Vec<u8>>,
        }

        pub const MAX_PAGE: u32 = 100;

        pub const CATALOG: &str = "catalog";

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct CatalogAsk {
            pub after: Option<String>,
            pub limit: u32,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct CatalogPage {
            pub offered: Vec<CatalogEntry>,
            pub next: Option<String>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct CatalogEntry {
            pub id: String,
            pub title: String,
            pub summary: String,
            pub needs: Vec<String>,
        }

        pub const HEALTH: &str = "health";

        /// The halo's node's `/v1/health`, counted from block `since`, answered as an `http::Response`.
        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct HealthAsk {
            pub since: Option<u64>,
        }

        pub const HEALTH_COUNTED: &str = "health.counted";

        /// `HealthAsk` with the lists of `/v1/health?counted=` by name; a node without one answers 400.
        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct HealthCounted {
            pub since: Option<u64>,
            pub counted: Vec<String>,
        }

        pub const HALO_COUNTED: &str = "halo.counted";

        /// What a halo did since it started (`began_ms`, by its own clock), its links and what it may still
        /// write, answered in an `Open`. Of what programs placed there did, a program without
        /// `Capability::Counts` is told its own: `runs`, `asks` and the landings are its alone, and what the
        /// lanes carried, which nobody counts by program, is none.
        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct HaloCounted {
            pub runs: Vec<PlacedRuns>,
            pub landed: u64,
            pub landing_us: u64,
            pub links: u64,
            pub links_relayed: u64,
            pub links_ended: u64,
            pub disk_free: Option<u64>,
            pub began_ms: u64,
            /// What the programs placed here asked of the halo, one row for each name a program asked by.
            pub asks: Later<Option<Vec<Open<PlacedAsk>>>>,
            /// Of `links_ended`, those neither side let go: the other end had fallen silent or started over,
            /// or the relay between them broke off.
            pub links_broken: Later<Option<u64>>,
            /// What the lanes on its links carried, in bytes of payload.
            pub bytes_received: Later<Option<u64>>,
            pub bytes_sent: Later<Option<u64>>,
            /// A round trip to the member its runs go through, while they go through one.
            pub round_trip_us: Later<Option<u64>>,
            /// How many times it began to hear its node's heads: once more each time the stream of them ended.
            pub heads_begun: Later<Option<u64>>,
            /// How long each of `landed` took; empty from a halo that keeps their sum alone.
            pub landing_spread: Later<Spread>,
            /// The memory its process has, a node's in the same process too, and what more that can take below
            /// the limits it lies under and on its computer. A halo in an app says neither.
            pub memory_used: Later<Option<u64>>,
            pub memory_left: Later<Option<u64>>,
        }

        /// The runs of one program placed on this halo that ended, and how many of them ended refused.
        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct PlacedRuns {
            pub program: ProgramId,
            pub ended: u64,
            pub refused: u64,
        }

        /// What one program placed on this halo asked of it by one name, that of a host call,
        /// `HTTP_CONNECT` or `SUBMIT_LANDED`: how many were answered, how many of those refused and how
        /// long they took together; and of the ones it waits for now, how many there are and how long the
        /// one that waits longest has.
        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct PlacedAsk {
            pub program: ProgramId,
            pub ask: String,
            pub answered: u64,
            pub refused: u64,
            pub took_us: u64,
            pub waiting: u64,
            pub longest_us: u64,
            /// How long each of `answered` took; empty from a halo that keeps their sum alone.
            pub spread: Later<Spread>,
        }

        pub const HTTP: &str = "http";
        /// Refused as `not_found` or `invalid_input` when no connection to the address opened, so
        /// nothing was sent; as `wrong_state` when it broke off after.
        pub const HTTP_OPEN: &str = "http.open";
        /// `HTTP_OPEN` for as long as a row stands: takes a borsh `(http::While, http::Head, Vec<u8>)`. Once
        /// the row is gone the request is let go, whether or not the run waits on it then, and this ask or
        /// the stream's next `HTTP_NEXT` is refused `stale`, which neither is for anything else, and the run
        /// reads the row gone from then on. A halo from before this refuses it `unsupported`.
        pub const HTTP_WHILE: &str = "http.while";
        pub const HTTP_NEXT: &str = "http.next";
        /// Takes a borsh `u64`, a stream the run has open, and answers an `Open<http::Pace>`. A halo from
        /// before this refuses it `unsupported`.
        pub const HTTP_PACE: &str = "http.pace";
        /// No ask: the name `HaloCounted::asks` has for a connection that `HTTP`, `HTTP_OPEN` or
        /// `HTTP_WHILE` needed and none was open for, refused where none opened.
        pub const HTTP_CONNECT: &str = "http.connect";
        pub const SECRETS: &str = "secrets";
        pub const PROCESS: &str = "process";
        /// Answers the tags of the `ProcessAsk` variants this halo takes, a borsh `Vec<u8>` in
        /// ascending order; granted to every placement.
        pub const PROCESS_TAKES: &str = "process.takes";
        pub const WORKDIR: &str = "workdir";
        /// Answered once the node took the frame; if no block is known to hold it, the run's work
        /// is open again, and what its program answered only `LAND` tells.
        pub const SUBMIT: &str = "submit";
        /// No ask: the name `HaloCounted::asks` has for the wait of an op `SUBMIT` sent until a block held
        /// it, refused where none is known to.
        pub const SUBMIT_LANDED: &str = "submit.landed";
        pub const LAND: &str = "land";
        pub const LANE: &str = "lane";
        /// Answers the caller's own `Placement`, granted to every placement.
        pub const PLACEMENT: &str = "placement";
        /// Answers a borsh `prove::Prove` with `(u64, prove::Proved)`, the accepted height and
        /// the proof, from a close the halo's light node accepted; granted to every placement.
        pub const PROVE: &str = "prove";
        /// Takes a borsh `u64`, a height, and answers another once the halo's node proves a close at
        /// that height or past it: the height of the close every `PROVE` this run asks from then on
        /// is made at; granted to every placement.
        pub const PROVE_FROM: &str = "prove.from";
        pub const PROVE_CHANGES: &str = "prove.changes";
        pub const QUERY: &str = "query";
        /// Answers a borsh `QueryAt` as `QUERY` answers, at a head no lower than its height;
        /// granted to every placement.
        pub const QUERY_AT: &str = "query.at";
        /// Answers a borsh `QueryAs` as `QUERY` does, asked as a key `Key` made; needs `Secrets`.
        pub const QUERY_AS: &str = "query.as";
        /// Answers a borsh `QueryHere` with what the code it names answers, run on the caller's own
        /// computer with nothing of the network to read, each read refused `unsupported`. So nothing
        /// of the query reaches the halo's node, which is asked for the code's own bytes alone, once,
        /// and no ask after that waits on it. A halo from before this refuses it `unsupported`;
        /// granted to every placement.
        pub const QUERY_HERE: &str = "query.here";
        /// Answers `()` once no other run of the caller's placement holds it; this run holds it
        /// until it ends, and meanwhile the halo hands the placement no `Head`, the next one's
        /// `since` covering every height between; granted to every placement.
        pub const HOLD: &str = "hold";
        /// Answers a borsh `LockAsk` at once, never waiting: a lock named within the caller's
        /// placement, kept in the halo's memory and given back when the run that took it ends;
        /// it hands nothing differently; granted to every placement.
        pub const LOCK: &str = "lock";
        /// Takes a borsh `LogLine` and answers `()` at once: the halo writes it, as it is asked and not once
        /// the run waits, in the log it keeps on its computer of what this program says there, where the
        /// computer's owner has it kept (`LOG_KEPT`), and nowhere else. A program reads no log, its own
        /// neither. A halo from before this refuses it `unsupported`; granted to every placement.
        pub const LOG: &str = "log";
        pub const BLOBS: &str = "blobs";
        pub const BLOBS_PUT: &str = "blobs.put";
        pub const BLOBS_READ: &str = "blobs.read";
        pub const FOLLOW: &str = "follow";
        pub const HEADS: &str = "ducktape.halo.heads";

        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Heads {
            None = 0,
            Each = 1,
        }

        /// A `QUERY` ask, answered with `program`'s reply bytes at the run's head or one past it: as the
        /// halo's node answers, which is sent the whole query, or over rows proven at that head where
        /// the halo's light node verifies.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct QueryAsk {
            pub program: crate::ProgramId,
            pub query: Vec<u8>,
        }

        /// A `QUERY_HERE` ask: `query`, asked by the caller of the program `program` were it running
        /// `code`, whatever runs under that id and whether or not anything does.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct QueryHere {
            pub program: crate::ProgramId,
            pub code: crate::BlobId,
            pub query: Vec<u8>,
        }

        /// A `QUERY_AT` ask: a `QUERY` read at the run's head or past it, and never below `height`.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct QueryAt {
            pub height: u64,
            pub program: crate::ProgramId,
            pub query: Vec<u8>,
        }

        /// A `QUERY_AS` ask: a `QUERY` read as the caller's own key `key`.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct QueryAs {
            pub key: String,
            pub program: crate::ProgramId,
            pub query: Vec<u8>,
        }

        /// A `BLOBS` ask of each blob's kind and bytes, answered with their `Vec<BlobId>` in order.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct BlobsAsk {
            pub blobs: Vec<(String, Vec<u8>)>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct BlobsPut {
            pub bundle: Option<u64>,
            pub blobs: Vec<crate::BlobId>,
        }

        /// A `BLOBS_READ` ask of blob ids, answered with each one's `Option<Blob>` in order.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct BlobsRead {
            pub ids: Vec<crate::BlobId>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct FollowAsk {
            pub id: u32,
            pub program: crate::ProgramId,
            pub prefixes: Vec<Vec<u8>>,
        }

        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub enum Seeding {
            Load,
            Cut,
        }

        /// The state prefix of each listed node's own row, followed by the halo it lists.
        pub const NODES: &str = "n/";
        /// The state prefix of a node's slots, proven row by row by the halo they run on.
        pub const SLOTS: &str = "s/";
        /// The state prefix of each program's approved halo code, keyed by its name.
        pub const CODES: &str = "c/";
        pub const OPTIONAL: &str = "x/";
        pub const GRANTS: &str = "r/";
        /// The state prefix of what each computer's owner gave any program placed there, together. A halo that
        /// reads `GIVEN` holds each program to its own row instead.
        pub const OWNER_GRANTS: &str = "w/";
        /// The state prefix of what a computer's owner gave one program placed there, an `Open<GivenTo>` keyed by
        /// the node and the program. The halo program writes it, for the owner alone.
        pub const GIVEN: &str = "given/";
        /// The state key of the halo program's code that keeps a `GIVEN` row for every placement, its `BlobId`.
        /// While another code runs, or no row stands there, the rows are nobody's word and a halo reads
        /// `OWNER_GRANTS`: a network that went back to an earlier halo program goes back to what that one says.
        pub const GIVEN_BY_NAME: &str = "given-by-name";
        /// The state key by which the halo program says that it gives `Capability::Counts` by name. While no row
        /// stands there, the program is from before that grant and names it nowhere, so every placed program is
        /// told what all of them did.
        pub const COUNTS_BY_NAME: &str = "counts-by-name";
        /// The state prefix of the height each listed node was last asked to start again at, followed by the
        /// halo it lists.
        pub const STARTS_AGAIN: &str = "again/";
        /// The state key of the coordinators that may remember the network, so that its link opens it
        /// from anywhere: their node keys, each a `Vec<u8>`. No row and an empty one both say none.
        pub const OPENS_BY_LINK: &str = "opens-by-link";
        /// How many days a coordinator remembers such a network after the last on which one of its
        /// computers was connected there.
        pub const REMEMBERED_DAYS: u64 = 90;
        /// The state prefix of what each computer's owner approved a program to start there, an `Approved`
        /// keyed by the node, the program and the command's name.
        pub const APPROVED: &str = "approved/";
        /// The state prefix of the one place an approved command reaches beside its `Approved`, an
        /// `Open<ApprovedPlace>` keyed as that row is. A halo built before it starts the command, which then
        /// doesn't reach the place.
        pub const APPROVED_PLACES: &str = "approved-places/";
        /// The state prefix of how much of each computer its owner lets the network use, an `Open<Share>`
        /// keyed by the node. A computer without a row is used without a limit.
        pub const SHARES: &str = "share/";

        /// The state prefix of the programs whose log a computer keeps, by the node and the program: a row, with
        /// nothing in it, stands from when its owner let it be kept until the program leaves the computer.
        pub const LOG_KEPT: &str = "log-kept/";
        /// The state prefix of what a computer is asked of a program's log and may answer, an `Open<LogAsk>` keyed
        /// by the node and the ask's number. The halo program writes one only for whom the computer's owner lets
        /// read it, and the computer answers what stands there and nothing else.
        pub const LOG_ASKS: &str = "log-asks/";

        /// One line a program placed on a computer logs there.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct LogLine {
            pub text: String,
        }

        /// An ask for the newest `lines` of what a computer keeps of `program`'s log, or for those before the
        /// line numbered `before`.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct LogAsk {
            pub by: AccountNumber,
            pub program: ProgramId,
            pub before: Option<u64>,
            pub lines: u32,
            /// The sha256 of the text these lines were as the computer's owner was shown them ([`LogShown`]) and
            /// let them go. The computer answers that text or an error, and nothing logged since.
            pub exactly: Option<[u8; 32]>,
        }

        /// The halo's own lane, named below the halo role's program (`<that program>/logs`): each halo shows its
        /// computer's owner there what it keeps of a program's log, and the chain hears nothing of it. The stream
        /// carries a [`Followed`](crate::lane_follow::Followed) whose ask is a borsh `LogShow`, signed with a key
        /// of the owner's account. What comes back is an age file to `LogShow::to` of a borsh [`LogShown`]; for
        /// anybody else the stream ends with nothing said.
        pub const LOGS_LANE: &str = "logs";

        /// An ask, as `LogAsk` is one, of the owner's own device.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct LogShow {
            /// A one-time X25519 key of whoever asks: every node between carries the answer unread.
            pub to: [u8; 32],
            pub program: ProgramId,
            pub before: Option<u64>,
            pub lines: u32,
        }

        /// The lines, or why the computer has none to show.
        pub type LogShown = Result<crate::open::Open<LogLines>, String>;

        /// Lines of a program's log, oldest first, one a row of `text`: its number, its time in UTC, the run on
        /// that computer it was written in, who wrote it (`halo` or `program`) and what it says.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct LogLines {
            pub text: String,
            /// What `LogAsk::before` names for the lines before these, none where the computer keeps none.
            pub older: Option<u64>,
        }

        impl LogLines {
            /// The most bytes of `text` one ask is answered with.
            pub const BYTES: usize = 64 * 1024;
        }

        /// An amount of a computer: the most of it that everything its halo starts there may use together,
        /// or the most its halo can hold that to. None is no limit, or a kind it can hold to none.
        #[derive(
            Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct Share {
            /// In hundredths of a CPU.
            pub cpu: Option<u32>,
            /// In bytes. What goes past it is ended.
            pub memory: Option<u64>,
            /// The bytes its build caches may keep between runs: they are emptied to stay under it, and a
            /// run that goes on may pass it until it ends.
            pub disk: Option<u64>,
        }

        /// A command a computer's owner approved for one program: the computer reads this row at each start and
        /// takes nothing of it from the program. Its file runs with these words after it, fully confined: its
        /// home is `folder`, the one place it writes, it reads the system's folders, its file and its parts
        /// beside, and it reaches these TCP ports of the internet, its node neither: what it asks of the network
        /// the program answers (`ProcessAsk::HearApproved`). On Linux it reaches
        /// nothing of the computer or its network but their name servers and the `ApprovedPlace` its owner named
        /// beside; on macOS these ports there stay
        /// reachable, and what it serves on the computer's loopback is reached by what else runs there.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Approved {
            pub file: String,
            pub words: Vec<String>,
            /// The folder of the rest of a command that is more than one file.
            pub parts: Option<String>,
            /// Of the file or, with parts, of its checksum and every part's path and checksum together. While it
            /// is none nothing starts, and a start is told the one the computer finds (`ApprovedStart::Another`).
            pub sha256: Option<[u8; 32]>,
            pub folder: String,
            pub connect: Vec<u16>,
            /// The person who signed it.
            pub by: AccountNumber,
        }

        /// The one place an approved command reaches over TCP beside the internet's ports its `Approved` names: one
        /// port of one IPv4 address, though it stand in the computer's own network, and no other port there. macOS
        /// tells no address from another, so a halo there starts no command that has one.
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct ApprovedPlace {
            pub ip: [u8; 4],
            pub port: u16,
        }

        /// What one run of a placed program is handed.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Event {
            /// The node loaded this placement.
            Placed { id: PlacementId },
            /// The node verified a new head; what landed after `since` is new to this placement.
            Head { height: u64, since: u64 },
            /// Something arrived on one of the lanes named under the program.
            Lane { lane: String, arrived: Arrived },
            /// Blocks (`since`, `height`] no run ended well over yet, `why` from the last that did
            /// not; handed at each head until one does.
            Unfinished {
                since: u64,
                height: u64,
                why: String,
            },
            Seeded {
                id: u32,
                since: u64,
                height: u64,
                entries: Vec<(Vec<u8>, Vec<u8>)>,
                after: Seeding,
            },
            Changed {
                id: u32,
                since: u64,
                height: u64,
                writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
            },
            /// The follow `id` ended or was refused, with `why`; the halo opens it again itself.
            Cut { id: u32, why: String },
            /// A follow's writes over (`since`, `height`] no run ended well over yet, `why` from the
            /// last that did not; handed at each head until one does, by the `id` the slot's code asks
            /// that follow by now. A load seed was handed every row, so its `since` is 0.
            Unanswered {
                id: u32,
                since: u64,
                height: u64,
                why: String,
                writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
            },
        }

        /// A placed program's stream on one of its lanes, numbered by the halo it runs on.
        pub type StreamId = u64;

        /// What arrived on a placed program's lane.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Arrived {
            /// A peer opened a stream to the program, with its hello's meta; `LaneAsk::Read` reads it.
            /// `from` is empty for a relayed stream, which carries no opener's authority.
            Opened {
                stream: StreamId,
                from: Vec<u8>,
                meta: Vec<u8>,
            },
            /// Datagrams arrived; `from[i]` sent the batch's datagram `i`.
            Datagrams { from: Vec<Vec<u8>>, batch: Batch },
            /// A plain HTTP request at this halo's door for the lane, its body read on `stream`.
            Http { stream: StreamId, asked: HttpAsked },
        }

        /// The head of a plain HTTP request a lane's door hands the placement that binds the lane.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct HttpAsked {
            pub method: String,
            pub path: String,
            pub query: String,
            pub headers: Vec<(String, Vec<u8>)>,
        }

        /// The head a placement writes first on an `Arrived::Http` stream, framed by its u32 little-endian length.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct HttpAnswer {
            pub status: u16,
            pub headers: Vec<(String, Vec<u8>)>,
        }

        /// Datagrams in one buffer: datagram `i` is `bytes[ends[i - 1]..ends[i]]`, the first from 0.
        #[derive(
            Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct Batch {
            pub bytes: Vec<u8>,
            pub ends: Vec<u32>,
        }

        impl Batch {
            pub fn push(&mut self, datagram: &[u8]) {
                self.bytes.extend_from_slice(datagram);
                let end = u32::try_from(self.bytes.len()).unwrap_or(u32::MAX);
                self.ends.push(end);
            }

            pub fn len(&self) -> usize {
                self.ends.len()
            }

            pub fn is_empty(&self) -> bool {
                self.ends.is_empty()
            }

            /// Each datagram, or `None` where the ends do not rise within the bytes.
            pub fn split(&self) -> Option<Vec<&[u8]>> {
                let starts = std::iter::once(0).chain(self.ends.iter().copied());
                starts
                    .zip(self.ends.iter().copied())
                    .map(|(start, end)| self.bytes.get(start as usize..end as usize))
                    .collect()
            }
        }

        /// A node key a placement keeps, with the halo address it is reached at when known.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct KeptPeer {
            pub key: Vec<u8>,
            pub at: Option<String>,
        }

        /// What a placed program granted Lane asks of its lanes.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum LaneAsk {
            /// Opens a stream to a peer's node key, reached at the halo address `at` when given;
            /// answered with its `StreamId`. Refused as `away` where nobody answered and the peer's
            /// computer is gone: a coordinator says it holds no link to it, and none that it does.
            Open {
                lane: String,
                to: Vec<u8>,
                at: Option<String>,
                meta: Vec<u8>,
            } = 0,
            /// Answers the next bytes the far end wrote on a stream; none once it finished.
            Read { stream: StreamId } = 8,
            /// Writes bytes on an open stream.
            Write { stream: StreamId, bytes: Vec<u8> } = 1,
            /// Finishes the program's side of a stream.
            Finish { stream: StreamId } = 2,
            /// Drops a stream at once.
            Reset { stream: StreamId } = 3,
            /// Sends every datagram of the batch to every peer named.
            Send {
                lane: String,
                to: Vec<Vec<u8>>,
                batch: Batch,
            } = 4,
            /// The halo forwards the lane's datagrams starting with `prefix` to `to`, the sender
            /// left out, and hands them to no run.
            Route {
                lane: String,
                prefix: Vec<u8>,
                to: Vec<Vec<u8>>,
            } = 5,
            /// Ends the route of `prefix` on a lane.
            Unroute { lane: String, prefix: Vec<u8> } = 6,
            /// The halo copies what arrives on stream `from` to each of `to`, and finishes them
            /// when it ends; `from` is read by no ask after.
            Pipe { from: StreamId, to: Vec<StreamId> } = 7,
            /// Keeps the peers, computers of other networks, each reached at `at` or by a punch, and
            /// the coordinators they meet at, for the placement's life, in place of what its last
            /// Keep named. A placement that asks this, even naming nobody yet, is on a computer other
            /// networks meet: for the placement's life that computer tells its address to whoever is
            /// introduced to it or links in, known to its network or not. So a program asks it only on
            /// a computer its network chose for that.
            Keep {
                peers: Vec<KeptPeer>,
                coordinators: Vec<Coordinator>,
            } = 9,
            /// Adds bytes to the placement's feed named `feed`, which the first of them begins, no
            /// other run may say and this run's end ends; at most a block's bytes in one feed.
            Say { feed: Vec<u8>, bytes: Vec<u8> } = 10,
            /// The halo writes a feed on a stream from its first byte, whether a run says it yet
            /// or not, and finishes the stream as the feed ends; the run need not stay for it,
            /// and the stream takes no write of a run after.
            Hear { feed: Vec<u8>, stream: StreamId } = 11,
        }

        /// What an age file sealed to a halo's own key holds: the program it is for, the only one
        /// `SecretAsk::Open` opens it for, and the value that program is handed.
        #[derive(Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Sealed {
            pub program: crate::ProgramId,
            pub value: Vec<u8>,
        }

        /// The value a program is handed once it is opened, where the program takes one only for
        /// what it was sealed for: `to` is the name the program gives that, such as one account's
        /// one secret, so what somebody else copies off the chain is kept for nothing of theirs.
        #[derive(Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Bound {
            pub to: String,
            pub value: Vec<u8>,
        }

        impl Bound {
            pub fn value_for(self, to: &str) -> Option<Vec<u8>> {
                (self.to == to).then_some(self.value)
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum SecretAsk {
            Get {
                name: String,
            } = 0,
            Put {
                name: String,
                value: Vec<u8>,
            } = 1,
            /// Opens an age file sealed to the halo's own key, whose plain bytes are borsh of a
            /// `Sealed`; answered with its value alone, and only to the program it names.
            Open {
                sealed: Vec<u8>,
            } = 2,
            /// Seals `plain` as an age file to the X25519 recipient `to` with the halo's own
            /// randomness; answered with the file.
            Seal {
                to: Vec<u8>,
                plain: Vec<u8>,
            } = 3,
            /// `len` bytes of the halo's own randomness kept as the secret `name`, unless one is
            /// kept there already; answered with the secret kept.
            Make {
                name: String,
                len: u8,
            } = 4,
            /// `len` fresh bytes of the halo's own randomness, kept nowhere.
            Random {
                len: u8,
            } = 5,
            /// The halo's key signs `view_sign::statement(<the placed program>, purpose, message)`
            /// under `VIEW_SIGN`, the bytes a view's `key.sign` makes; answered with the signature.
            Sign {
                purpose: String,
                message: Vec<u8>,
            } = 6,
            Remove {
                name: String,
            } = 7,
            /// An Ed25519 key made once as `name`; answered with its public half, never its seed.
            Key {
                name: String,
            } = 8,
        }

        /// A lock of the caller's placement, by a name of its own, taken or given back at once.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum LockAsk {
            /// Takes the lock `name` unless a run holds it; answered with a `Lock`.
            Take { name: Vec<u8> } = 0,
            /// Gives back the lock `name` this run took; answered with `()`.
            Release { name: Vec<u8> } = 1,
        }

        /// How a `LockAsk::Take` ended.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Lock {
            /// This run holds the lock until it gives it back or ends.
            Taken = 0,
            /// A run holds it already, this one included; nothing waits for it.
            Busy = 1,
        }

        /// Tags 4, 5, 6, 7, 8 and 9 (ConfinedWithCacheBound, Admit, Evictable, AdmitCores, Confined, ConfinedWriting) are retired and never reused.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum ProcessAsk {
            Run {
                argv: Vec<String>,
            } = 0,
            Start {
                argv: Vec<String>,
                background: bool,
            } = 1,
            /// What a command came to; a named one's end is kept until a run told of it ended well.
            /// `every_ms` serves older callers: ask with none, and follow the row whose write would `Stop` it.
            Next {
                id: u64,
                every_ms: Option<u64>,
            } = 2,
            Stop {
                id: u64,
            } = 3,
            /// `every_ms` serves older callers: ask with none, and follow the row whose write would `Stop` it.
            NextFiles {
                id: u64,
                every_ms: Option<u64>,
            } = 10,
            RunWithin {
                scope: Scope,
                argv: Vec<String>,
            } = 11,
            StartWithin {
                scope: Scope,
                argv: Vec<String>,
                background: bool,
            } = 12,
            /// A run started within the same scope, any other is not found; `every_ms` as in `Next`.
            NextWithin {
                scope: Scope,
                id: u64,
                every_ms: Option<u64>,
            } = 13,
            StopWithin {
                scope: Scope,
                id: u64,
            } = 14,
            /// The command or run of this name, one that ended too while its end is still kept.
            Held {
                name: String,
            } = 15,
            StartKept {
                name: String,
                scope: Option<Scope>,
                argv: Vec<String>,
                background: bool,
            } = 16,
            StartAsking {
                name: String,
                scope: Option<Scope>,
                argv: Vec<String>,
            } = 17,
            Answer {
                scope: Option<Scope>,
                id: u64,
                ask: String,
                answer: Vec<u8>,
            } = 18,
            PutAsked {
                scope: Option<Scope>,
                id: u64,
                ask: String,
                kind: String,
            } = 19,
            /// A confined run of steps in one work tree, answered with the command it started.
            Steps(Steps) = 20,
            /// A command run whole in an env, answered with its end.
            RunIn {
                env: Env,
                argv: Vec<String>,
            } = 21,
            /// A command started in an env, kept by a keeper under its name.
            KeptIn {
                env: Env,
                name: String,
                argv: Vec<String>,
                background: bool,
            } = 22,
            /// A command started in an env whose asks the placed program answers.
            AskingIn {
                env: Env,
                name: String,
                argv: Vec<String>,
            } = 23,
            /// An answer to an ask of a command started in the same env.
            AnswerIn {
                env: Env,
                id: u64,
                ask: String,
                answer: Vec<u8>,
            } = 24,
            /// A blob put from an ask of a command started in the same env.
            PutAskedIn {
                env: Env,
                id: u64,
                ask: String,
                kind: String,
            } = 25,
            /// The next of a command started in the same env, any other is not found; `every_ms` as in `Next`.
            NextIn {
                env: Env,
                id: u64,
                every_ms: Option<u64>,
            } = 26,
            /// A stop of a command started in the same env.
            StopIn {
                env: Env,
                id: u64,
            } = 27,
            /// `NextIn` for a caller that answers some of the command's asks already: its end, or an
            /// ask that is not among `held`.
            NextBeside {
                env: Env,
                id: u64,
                every_ms: Option<u64>,
                held: Vec<String>,
            } = 28,
            /// The command approved here for this program as `command`, started and kept under `name`,
            /// answered with an `ApprovedStart`. `Held`, `Stop` and the end of its approval take it as they
            /// take any kept command.
            StartApproved {
                name: String,
                command: String,
            } = 29,
            /// These bytes, whole, on the input of an approved command, after all written before them.
            WriteApproved {
                id: u64,
                bytes: Vec<u8>,
            } = 30,
            /// What an approved command wrote past the first `from` bytes of its output, waited for, or its
            /// end once all it wrote was read: an `ApprovedSaid`.
            ReadApproved {
                id: u64,
                from: u64,
            } = 31,
            /// The first ask of an approved command, made with the `ducktape` it is lent, that is not among
            /// `held`, waited for: an `Option<ApprovedAsk>`, none once the command ended.
            HearApproved {
                id: u64,
                held: Vec<String>,
            } = 32,
            /// An answer to an ask of an approved command, as `AnswerIn` gives one.
            AnswerApproved {
                id: u64,
                ask: String,
                answer: Vec<u8>,
            } = 33,
            /// What is in use of this computer: an `Open<InUse>`.
            Used = 34,
            /// `Steps`, each step held to what it says it `reads` of the network, `reads[i]` for
            /// `steps.steps[i]`: as many of them as there are steps, or it is refused.
            StepsThatRead {
                steps: Steps,
                reads: Vec<Reads>,
            } = 35,
        }

        /// What the address a step finds in DUCKTAPE_NODE answers it of a network whose members alone may
        /// read it. A network anybody reads answers any of them everything.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reads {
            /// It finds no address.
            Nothing = 0,
            /// Blobs, where the network stands, and what these programs answer and keep.
            These(Vec<ProgramId>) = 1,
            /// All that this computer may read.
            Everything = 2,
        }

        /// What everything this computer's halo started uses of it, and each run and named command of the
        /// program that asks, one that ended too until its end is let go. None is what this computer
        /// doesn't measure, never nothing.
        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct InUse {
            /// The CPU time taken so far, in microseconds. It starts again from nothing as the halo's
            /// service does.
            pub cpu_us: Option<u64>,
            /// The bytes of memory that can't be given back, so without `files_read`.
            pub memory: Option<u64>,
            /// The bytes of memory that hold files a command read, given back once something needs them.
            pub files_read: Option<u64>,
            /// The bytes build caches keep, as their files say, and never more than is taken on the disk.
            pub disk: Option<u64>,
            /// The bytes a run could still write: what is free and what the caches would give up, within
            /// what the computer's owner lends.
            pub disk_room: Option<u64>,
            /// The bytes free on the disk the caches of the program that asks lie on.
            pub disk_free: Option<u64>,
            pub runs: Vec<Open<RunInUse>>,
        }

        #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct RunInUse {
            pub name: String,
            pub cpu_us: Option<u64>,
            pub memory: Option<u64>,
            pub files_read: Option<u64>,
            /// The most memory it held at once, the files it read among it.
            pub memory_most: Option<u64>,
            /// Whether the system ended a part of it because memory ran out.
            pub ran_out_of_memory: bool,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum ApprovedStart {
            Started(Started) = 0,
            /// The computer's owner approved no command under this name for this program.
            Unapproved = 1,
            /// The approved file, its parts included, has this checksum here, not the one approved.
            Another {
                sha256: [u8; 32],
            } = 2,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum ApprovedSaid {
            Output(Vec<u8>) = 0,
            Ended {
                exit_code: Option<i32>,
                signal: Option<i32>,
                stderr: Vec<u8>,
            } = 1,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct ApprovedAsk {
            pub ask: String,
            pub body: Vec<u8>,
        }

        /// A confined run in the placement's folder: its files placed in its tree, its steps run
        /// in turn while each passes, then the folders it names kept beside its log.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Steps {
            pub name: String,
            pub read: Vec<String>,
            pub toolchains: Vec<(String, String)>,
            pub connect: Option<Vec<u16>>,
            pub lines: Vec<Line>,
            pub places: Vec<Place>,
            pub steps: Vec<Step>,
            pub keep: Vec<Keep>,
        }

        /// A cache line the run leases by its name, seen at `at` in the tree by the steps that
        /// name it. The run builds in its first line: the halo makes and keeps disk room to build that
        /// one alone, and where a machine lends lines in place, the tree sits at its seat.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Line {
            pub name: String,
            pub at: String,
        }

        /// A file placed at `path` in the tree before the first step.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Place {
            pub path: String,
            pub content: Content,
            pub exec: bool,
        }

        /// A placed file's bytes.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Content {
            /// One blob's bytes.
            Blob(BlobId) = 0,
            /// Chunk blobs' bytes joined in order.
            Chunks(Vec<BlobId>) = 1,
            /// These bytes.
            Bytes(Vec<u8>) = 2,
        }

        /// One command run in the tree: it sees only the lines it names, and the halo's own
        /// program under each name it lends, on its PATH. Its env holds TREE (the tree's path),
        /// DUCKTAPE_NODE (the node the run reaches), DUCKTAPE_NETWORK (the `<label>-<salt>` link id
        /// of the chain that node serves) and its own, where `${TREE}` and `${DUCKTAPE_NETWORK}` in
        /// a value read as those variables.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Step {
            pub argv: Vec<String>,
            pub env: Vec<(String, String)>,
            pub workdir: Option<String>,
            pub toolchain: Option<String>,
            pub lines: Vec<LineUse>,
            pub lend: Vec<String>,
        }

        /// A line of the run a step sees, by its place in `Steps::lines`: the step writes the run's
        /// own copy of it, and `writes` says whether the line keeps that copy once the run passes.
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct LineUse {
            pub line: u32,
            pub writes: bool,
        }

        /// A folder of the tree kept at the run's end, named by its path in the tree.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Keep {
            pub folder: String,
            pub kept: KeptAs,
        }

        /// How a kept folder's files come back.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum KeptAs {
            /// Each file as its chunks, in `KeptFiles::files` by its path in the tree.
            Files = 0,
            /// Each file as one blob of this kind, in `KeptFiles::outputs` by its path in the tree.
            Blobs { kind: String } = 1,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Scope {
            pub folder: String,
            pub opened: Vec<Opened>,
        }

        /// Where a persistent command lives (its scope's folder, which outlives each call) and how far it is confined.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Env {
            pub scope: Scope,
            pub isolation: Isolation,
        }

        /// How far an env's commands are confined; a computer that cannot confine as asked refuses.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Isolation {
            /// As a compute run: namespaces and /proc of its own, the runs' cgroup, a network reaching its node and these TCP ports alone.
            Full { connect: Vec<u16> } = 0,
            /// Writes its folder and the paths opened writable alone, reads the system folders, uses the computer's network.
            Folder = 1,
            /// Runs as the halo's own user, unconfined, in the placement's folder when the scope names none.
            Unconfined = 2,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Opened {
            pub path: String,
            pub writable: bool,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub enum RunOutcome {
            Passed,
            Failed,
            Errored,
            Cancelled,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub enum Phase {
            Placing,
            Running,
            Keeping,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Output {
            pub path: String,
            pub blob: BlobId,
            pub size: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct KeptFile {
            pub path: String,
            pub size: u64,
            pub chunks: Vec<BlobId>,
            pub exec: bool,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct KeptFiles {
            pub outcome: RunOutcome,
            pub exit_code: Option<i32>,
            pub line: String,
            pub tail: String,
            pub files: Vec<KeptFile>,
            pub outputs: Vec<Output>,
            pub unpacked: Vec<String>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Ended {
            pub exit_code: Option<i32>,
            pub signal: Option<i32>,
            pub stdout: Vec<u8>,
            pub stderr: Vec<u8>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Started {
            pub id: u64,
            pub pid: u32,
            pub log: Option<String>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct AskedPut {
            pub bundle: u64,
            pub blob: crate::BlobId,
            pub len: u64,
            pub size: u64,
        }

        /// Tags 3 (Kept) and 5 (Evicted) are retired and never reused.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Waited {
            Beat = 0,
            Ended(Ended) = 1,
            Phase(Phase) = 2,
            Logged { bytes: u64, line: String } = 4,
            KeptFiles(KeptFiles) = 6,
            Asked { ask: String, body: Vec<u8> } = 7,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Stopped {
            pub stopped: bool,
            pub exit_code: Option<i32>,
            pub signal: Option<i32>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum WorkdirAsk {
            Read {
                path: String,
            } = 0,
            Write {
                path: String,
                bytes: Vec<u8>,
            } = 1,
            Walk {
                path: Option<String>,
                glob: Option<String>,
                after: Option<u64>,
                limit: u64,
            } = 2,
            ReadWithin {
                scope: Scope,
                path: String,
            } = 3,
            WriteWithin {
                scope: Scope,
                path: String,
                bytes: Vec<u8>,
            } = 4,
            WalkWithin {
                scope: Scope,
                path: Option<String>,
                glob: Option<String>,
                after: Option<u64>,
                limit: u64,
            } = 5,
            /// Writes a file that outlives the computer losing power once it answers.
            Keep {
                path: String,
                bytes: Vec<u8>,
            } = 6,
            /// Deletes a file and answers whether there was one.
            Delete {
                path: String,
            } = 7,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Contents {
            pub path: String,
            pub bytes: Vec<u8>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Found {
            pub path: String,
            pub modified_ms: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Walked {
            pub files: Vec<Found>,
            pub next: Option<u64>,
        }

        pub mod http {
            use crate::{
                BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Refusal, reason,
            };

            pub const FRAMING: [&str; 4] =
                ["host", "content-length", "transfer-encoding", "connection"];

            pub const NODE_PREFIX: &str = "ducktape-";

            #[derive(
                Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
            )]
            pub enum Method {
                Get,
                Post,
                Put,
                Patch,
                Delete,
                /// Any other method, by the token HTTP sends.
                Named(String),
            }

            impl Method {
                pub fn as_str(&self) -> &str {
                    match self {
                        Method::Get => "GET",
                        Method::Post => "POST",
                        Method::Put => "PUT",
                        Method::Patch => "PATCH",
                        Method::Delete => "DELETE",
                        Method::Named(token) => token,
                    }
                }
            }

            #[derive(
                Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
            )]
            pub struct Head {
                pub method: Method,
                pub target: String,
                pub headers: Vec<(String, String)>,
            }

            /// The row an `HTTP_WHILE` request is sent for: `key` in `program`'s state, one the run has read.
            /// The halo follows `under`, a prefix of it, once for every request that names the same.
            #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
            pub struct While {
                pub program: ProgramId,
                pub under: Vec<u8>,
                pub key: Vec<u8>,
            }

            #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
            pub struct Response {
                pub status: u16,
                pub headers: Vec<(String, String)>,
                pub body: Vec<u8>,
            }

            #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
            pub struct Opened {
                pub status: u16,
                pub headers: Vec<(String, String)>,
                pub stream: u64,
            }

            /// How long after the run asked for a stream its head came, and the newest of its body.
            #[derive(
                Clone, Copy, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize,
            )]
            pub struct Pace {
                pub head_us: u64,
                pub newest_us: Option<u64>,
            }

            fn printable(text: &str) -> bool {
                text.bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
            }

            fn refused(sentence: impl Into<String>) -> Refusal {
                Refusal::new(reason::INVALID_INPUT, sentence)
            }

            impl Head {
                pub fn check(&self) -> Result<(), Refusal> {
                    let after_scheme = self
                        .target
                        .strip_prefix("https://")
                        .or_else(|| self.target.strip_prefix("http://"));
                    let host = after_scheme
                        .and_then(|rest| rest.split(['/', '?', '#']).next())
                        .unwrap_or_default();
                    let fits = !host.is_empty() && printable(&self.target);
                    if !fits {
                        return Err(refused(
                            "an http target is http:// or https://, then a host, all printable \
                             ASCII",
                        ));
                    }
                    check_headers(&self.headers)
                }

                pub fn check_path(&self) -> Result<(), Refusal> {
                    let path = self.target.split(['?', '#']).next().unwrap_or_default();
                    let climbs = path.split('/').any(|segment| {
                        let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
                        decoded == "." || decoded == ".."
                    });
                    let fits = self.target.starts_with('/') && printable(&self.target) && !climbs;
                    if !fits {
                        return Err(refused(
                            "a service's target is a path: it starts with /, has no . or .. \
                             segment, and is printable ASCII",
                        ));
                    }
                    check_headers(&self.headers)
                }
            }

            pub fn check_headers(headers: &[(String, String)]) -> Result<(), Refusal> {
                for (name, value) in headers {
                    let named = !name.is_empty()
                        && name.bytes().all(|byte| {
                            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                        });
                    if !named {
                        return Err(refused(format!(
                            "header name {name:?} is lowercase letters, digits and -"
                        )));
                    }
                    let reserved =
                        FRAMING.contains(&name.as_str()) || name.starts_with(NODE_PREFIX);
                    if reserved {
                        return Err(refused(format!(
                            "{name} is the node's to set, never a request's"
                        )));
                    }
                    let printable = value
                        .bytes()
                        .all(|byte| byte == b'\t' || (b' '..=b'~').contains(&byte));
                    if !printable {
                        return Err(refused(format!("header {name} is printable ASCII")));
                    }
                }
                Ok(())
            }
        }
    }

    pub mod reads {
        use crate::kernel::awaits::Ticket;
        use crate::{
            BlobId, BorshDeserialize, BorshSchema, BorshSerialize, HashKind, ProgramId, Refusal,
            reason,
        };

        pub const PROGRAM: &str = "$reads";
        pub const KIND: &str = "read";
        pub const WAIT: u64 = 64;

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Entry {
            pub id: BlobId,
            pub len: u64,
            pub kind: String,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Op {
            Read {
                target: ProgramId,
                query: Vec<u8>,
            } = 0,
            Answer {
                id: Ticket,
                at: u64,
                outcome: Result<Entry, Refusal>,
            } = 1,
            Ready {
                id: Ticket,
            } = 2,
            Prepare {
                body: Vec<u8>,
                hash: HashKind,
                kind: String,
                chunk_bytes: u64,
            } = 3,
            PreparedAnswer {
                id: Ticket,
                at: u64,
                outcome: Result<Product, Refusal>,
            } = 4,
            Reply {
                id: Ticket,
                at: u64,
                body: Vec<u8>,
            } = 5,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Preparation {
            pub body: Vec<u8>,
            pub hash: HashKind,
            pub kind: String,
            pub chunk_bytes: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Prepared {
            pub size: u64,
            pub chunks: Vec<Entry>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Product {
            pub reply: Entry,
            pub produced: Vec<Entry>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum PreparationState {
            Asked,
            Putting {
                bundle: u64,
                read: Read,
                produced: Vec<Entry>,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct PreparationRow {
            pub requester: ProgramId,
            pub preparation: Preparation,
            pub made: u64,
            pub state: PreparationState,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum State {
            Asked = 0,
            Putting { bundle: u64, read: Read } = 1,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Read {
            pub entry: Entry,
            pub at: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Row {
            pub requester: ProgramId,
            pub target: ProgramId,
            pub query: Vec<u8>,
            pub made: u64,
            pub state: State,
        }

        pub fn unserved() -> Refusal {
            Refusal::new(reason::NOT_FOUND, "no member node serves reads")
        }

        pub fn expired(id: Ticket) -> Refusal {
            Refusal::new(
                reason::EXHAUSTED,
                format!("read {id} found no answer within {WAIT} blocks"),
            )
        }

        pub fn assigned(id: Ticket, members: &[Vec<u8>]) -> Option<&[u8]> {
            let count = u64::try_from(members.len())
                .ok()
                .filter(|count| *count > 0)?;
            let index = usize::try_from(id % count).ok()?;
            members.get(index).map(Vec::as_slice)
        }
    }
}

/// Who may publish and subscribe to a room's live tracks through a node:
/// the program that owns the room decides in its own code and writes the
/// decision as state under this table; the node reads it and enforces it.
/// No row for an account and no `*` row means the account may do nothing in
/// the room.
pub mod live {
    use crate::{AccountNumber, BorshDeserialize, BorshSerialize};

    /// The reserved table a program writes live grants in: key
    /// `live/<room>/<who>`, `who` the account number in decimal or `*` for
    /// every account of this chain; value a borsh [`Grant`]. A linked
    /// network's user, acting as the account identity issued it (at or above
    /// [`crate::FOREIGN`]), is let in by its own row alone.
    pub const TABLE: &str = "live";

    /// The reserved table a program names the nodes of an account in: key
    /// `live-nodes/<room>/<account>`, value a borsh `Vec` of node keys. With a
    /// row the account's clients speak and hear in the room through the nodes
    /// it names alone; without one, through every node they proved themselves
    /// to. In a room with any such row, a node that shows no proof, as an older
    /// build does, is taken for the accounts whose rows name it alone.
    pub const NODES: &str = "live-nodes";

    /// A track name, in bytes: UTF-8, `/`-separated segments, none empty.
    /// Here beside the grant grammar so a program names the bound it
    /// publishes under instead of copying the number.
    pub const MAX_TRACK_NAME: usize = 128;
    /// A namespace, in bytes: `<chain>/<program>/<room>` as the host stamps it.
    pub const MAX_NAMESPACE: usize = 192;

    /// `live/<room>/<who>`: the key of one grant row.
    pub fn key(room: &str, who: Option<AccountNumber>) -> Vec<u8> {
        let who = match who {
            Some(account) => account.to_string(),
            None => "*".to_owned(),
        };
        format!("{TABLE}/{room}/{who}").into_bytes()
    }

    /// `live-nodes/<room>/<account>`: the key of an account's row of nodes.
    pub fn nodes_key(room: &str, account: AccountNumber) -> Vec<u8> {
        format!("{NODES}/{room}/{account}").into_bytes()
    }

    /// What one account, or every account, may do in one room. A pattern is
    /// a track name exactly, a prefix ending in `/*` (`presence/*`), or `*`;
    /// `{account}` in it is the asking account's number, so one `*` row binds
    /// each name to its own account (`echo/{account}`).
    #[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Grant {
        /// Track names this account may publish; empty = may not publish.
        pub publish: Vec<String>,
        /// Track names this account may subscribe to and watch; empty = may
        /// not subscribe.
        pub subscribe: Vec<String>,
    }

    impl Grant {
        /// Publish and subscribe to every track of the room.
        pub fn all() -> Grant {
            Grant {
                publish: vec!["*".into()],
                subscribe: vec!["*".into()],
            }
        }

        /// Whether `account` may publish the track `name`.
        pub fn publishes(&self, name: &str, account: AccountNumber) -> bool {
            covers(&self.publish, name, account)
        }

        /// Whether `account` may subscribe to the track `name`, and hears it when it watches
        /// the room.
        pub fn subscribes(&self, name: &str, account: AccountNumber) -> bool {
            covers(&self.subscribe, name, account)
        }

        /// Whether the holder may watch the room: any subscribe pattern is enough, so a watch
        /// turns on no track name and no account.
        pub fn watches(&self) -> bool {
            !self.subscribe.is_empty()
        }

        /// The subscribe patterns `account` hears the room's announces through, as they read
        /// for it; `None` when it may not watch.
        pub fn watch_patterns(&self, account: AccountNumber) -> Option<Vec<String>> {
            self.watches().then(|| {
                self.subscribe
                    .iter()
                    .map(|pattern| for_account(pattern, account))
                    .collect()
            })
        }
    }

    /// What a grant pattern says for the account that asks: [`ACCOUNT`] in it is the account's
    /// number in decimal, so one row binds each name to its own account (`echo/{account}`).
    pub const ACCOUNT: &str = "{account}";

    /// `pattern` as it reads for `account`: each [`ACCOUNT`] written as its number.
    pub fn for_account(pattern: &str, account: AccountNumber) -> String {
        pattern.replace(ACCOUNT, &account.to_string())
    }

    /// A grant pattern, as it reads for the account that asks ([`for_account`]), against a
    /// track name: `*` matches every name, `<prefix>/*` every name under the prefix, anything
    /// else exactly.
    pub fn pattern_covers(pattern: &str, name: &str) -> bool {
        if pattern == "*" {
            return true;
        }
        match pattern.strip_suffix("/*") {
            Some(prefix) => name
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/')),
            None => pattern == name,
        }
    }

    fn covers(patterns: &[String], name: &str, account: AccountNumber) -> bool {
        patterns
            .iter()
            .any(|pattern| pattern_covers(&for_account(pattern, account), name))
    }
}

pub fn encode<T: BorshSerialize>(value: &T) -> Vec<u8> {
    borsh::to_vec(value).expect("borsh serialization of an in-memory value cannot fail")
}

pub fn decode<T: BorshDeserialize>(bytes: &[u8]) -> Result<T, Refusal> {
    borsh::from_slice(bytes).map_err(|e| Refusal::new(reason::PROTOCOL, e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_retired_listen_byte_reads_as_no_capability_this_build_names() {
        use crate::role::halo::Capability;
        let bytes: Vec<u8> = Capability::ALL
            .iter()
            .map(|grant| borsh::to_vec(grant).unwrap()[0])
            .collect();
        assert_eq!(
            bytes,
            vec![0, 1, 2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15]
        );
        let retired = borsh::from_slice::<Capability>(&[7]).unwrap();
        assert_eq!(retired, Capability::Other(7));
    }

    #[test]
    fn next_files_is_answered_with_kept_files() {
        use crate::role::halo::{KeptFile, KeptFiles, ProcessAsk, RunOutcome, Waited};
        let next = ProcessAsk::NextFiles {
            id: 1,
            every_ms: None,
        };
        assert_eq!(borsh::to_vec(&next).unwrap()[0], 10);
        let script = KeptFile {
            path: "/shared/x/out/run.sh".into(),
            size: 3,
            chunks: Vec::new(),
            exec: true,
        };
        let kept = KeptFiles {
            outcome: RunOutcome::Passed,
            exit_code: Some(0),
            line: "exit code 0".into(),
            tail: String::new(),
            files: vec![script],
            outputs: Vec::new(),
            unpacked: Vec::new(),
        };
        let answered = borsh::to_vec(&Waited::KeptFiles(kept.clone())).unwrap();
        assert_eq!(answered[0], 6);
        assert_eq!(
            borsh::from_slice::<Waited>(&answered).unwrap(),
            Waited::KeptFiles(kept)
        );
    }

    #[test]
    fn the_retired_process_asks_and_answers_read_as_nothing() {
        use crate::role::halo::{ProcessAsk, Waited};
        let unknown = |refused: std::io::Error| refused.to_string().contains("variant tag");
        for retired in [4u8, 5, 6, 7, 8, 9] {
            let refused = borsh::from_slice::<ProcessAsk>(&[retired]).unwrap_err();
            assert!(unknown(refused), "ask {retired}");
        }
        for retired in [3u8, 5] {
            let refused = borsh::from_slice::<Waited>(&[retired]).unwrap_err();
            assert!(unknown(refused), "answer {retired}");
        }
        assert_eq!(borsh::to_vec(&Waited::Beat).unwrap(), [0]);
    }

    #[test]
    fn held_goes_after_the_tags_already_live() {
        use crate::role::halo::ProcessAsk;
        let ask = ProcessAsk::Held {
            name: "16389-4564060".into(),
        };
        let sent = borsh::to_vec(&ask).unwrap();
        assert_eq!(sent[0], 15);
        assert_eq!(borsh::from_slice::<ProcessAsk>(&sent).unwrap(), ask);
    }

    #[test]
    fn a_kept_start_goes_after_the_tags_already_live() {
        use crate::role::halo::ProcessAsk;
        let ask = ProcessAsk::StartKept {
            name: "16389-4564060".into(),
            scope: None,
            argv: vec!["ls".to_owned()],
            background: false,
        };
        let sent = borsh::to_vec(&ask).unwrap();
        assert_eq!(sent[0], 16);
        assert_eq!(borsh::from_slice::<ProcessAsk>(&sent).unwrap(), ask);
    }

    #[test]
    fn a_scoped_ask_goes_after_the_tags_already_live() {
        use crate::role::halo::{Opened, ProcessAsk, Scope, WorkdirAsk};
        let scope = Scope {
            folder: "21".into(),
            opened: vec![Opened {
                path: "/home/a/.ssh".into(),
                writable: false,
            }],
        };
        let argv = vec!["ls".to_owned()];
        let processes = [
            (
                ProcessAsk::RunWithin {
                    scope: scope.clone(),
                    argv: argv.clone(),
                },
                11u8,
            ),
            (
                ProcessAsk::StartWithin {
                    scope: scope.clone(),
                    argv,
                    background: true,
                },
                12,
            ),
            (
                ProcessAsk::NextWithin {
                    scope: scope.clone(),
                    id: 1,
                    every_ms: None,
                },
                13,
            ),
            (
                ProcessAsk::StopWithin {
                    scope: scope.clone(),
                    id: 1,
                },
                14,
            ),
        ];
        for (ask, tag) in processes {
            let sent = borsh::to_vec(&ask).unwrap();
            assert_eq!(sent[0], tag);
            assert_eq!(borsh::from_slice::<ProcessAsk>(&sent).unwrap(), ask);
        }
        let files = [
            (
                WorkdirAsk::ReadWithin {
                    scope: scope.clone(),
                    path: "a".into(),
                },
                3u8,
            ),
            (
                WorkdirAsk::WriteWithin {
                    scope: scope.clone(),
                    path: "a".into(),
                    bytes: b"x".to_vec(),
                },
                4,
            ),
            (
                WorkdirAsk::WalkWithin {
                    scope,
                    path: None,
                    glob: None,
                    after: None,
                    limit: 1,
                },
                5,
            ),
        ];
        for (ask, tag) in files {
            let sent = borsh::to_vec(&ask).unwrap();
            assert_eq!(sent[0], tag);
            assert_eq!(borsh::from_slice::<WorkdirAsk>(&sent).unwrap(), ask);
        }
    }

    #[test]
    fn a_registered_halo_address_names_a_host_other_members_dial() {
        use crate::carrier::valset::registered_halo;
        for dialed in [
            "a.example.org:9100",
            "203.0.113.7:9100",
            "[2001:db8::1]:9100",
            "localhost-like.example:1",
        ] {
            assert_eq!(registered_halo(dialed), Ok(()), "{dialed}");
        }
        for unregistrable in [
            "0.0.0.0:9100",
            "[::]:9100",
            ":::9100",
            "127.0.0.1:9100",
            "127.1.2.3:9100",
            "[::1]:9100",
            "[::ffff:127.0.0.1]:9100",
            "localhost:9100",
            "LOCALHOST.:9100",
            "node.localhost:9100",
            "a.example.org",
            "a.example.org:0",
            ":9100",
        ] {
            let refusal = registered_halo(unregistrable).unwrap_err();
            assert_eq!(refusal.reason, reason::INVALID_INPUT, "{unregistrable}");
            assert!(refusal.sentence.starts_with("halo: "), "{refusal:?}");
        }
    }

    #[test]
    fn prefix_end_is_the_first_key_past_every_extension() {
        assert_eq!(prefix_end(b"ab"), Some(b"ac".to_vec()));
        assert_eq!(prefix_end(&[0x61, 0xff]), Some(vec![0x62]));
        assert_eq!(prefix_end(&[0xff, 0xff]), None);
        assert_eq!(prefix_end(b""), None);
        let scan = Scan::prefix(b"ab");
        assert!(scan.admits(b"ab"));
        assert!(scan.admits(b"ab\xff\xff"));
        assert!(!scan.admits(b"ac"));
        assert!(!scan.admits(b"aa"));
    }

    #[test]
    fn after_resumes_past_the_cursor() {
        let scan = Scan::prefix(b"t/").after(b"t/7");
        assert!(!scan.admits(b"t/7"));
        assert!(scan.admits(b"t/7\x00"));
        assert!(scan.admits(b"t/8"));
    }

    #[test]
    fn a_blob_id_digest_is_the_hash_it_was_made_from() {
        let sha1 = [7u8; 20];
        let sha256 = [9u8; 32];
        assert_eq!(BlobId::Sha1(sha1).digest(), &sha1[..]);
        assert_eq!(BlobId::Sha256(sha256).digest(), &sha256[..]);
    }

    #[test]
    fn hex_writes_two_lowercase_digits_per_byte() {
        assert_eq!(hex(&[0x00, 0xab, 0xff]), "00abff");
    }

    #[test]
    fn roles_iterate_every_role_with_its_program() {
        let roles: Roles = [("access", "ownership"), ("egress", "egress")]
            .into_iter()
            .collect();
        let ownership = "ownership".to_owned();
        let egress = "egress".to_owned();
        assert_eq!(
            roles.iter().collect::<Vec<_>>(),
            vec![("access", &ownership), ("egress", &egress)]
        );
    }

    #[test]
    fn a_refusal_displays_as_its_reason_then_its_sentence() {
        assert_eq!(Refusal::new("a", "b").to_string(), "a: b");
    }

    #[test]
    fn a_grant_row_is_keyed_by_room_and_account_or_star() {
        assert_eq!(live::key("lobby", Some(42)), b"live/lobby/42".to_vec());
        assert_eq!(live::key("lobby", None), b"live/lobby/*".to_vec());
        assert_eq!(
            live::nodes_key("lobby", 42),
            b"live-nodes/lobby/42".to_vec()
        );
        let all = live::Grant::all();
        assert_eq!(decode::<live::Grant>(&encode(&all)).unwrap(), all);
        assert_eq!(
            live::Grant::default(),
            live::Grant {
                publish: vec![],
                subscribe: vec![]
            }
        );
    }

    #[test]
    fn a_pattern_is_everything_a_prefix_or_one_name() {
        use live::pattern_covers;
        assert!(pattern_covers("*", "anything/at/all"));
        assert!(pattern_covers("presence/*", "presence/42"));
        assert!(pattern_covers("presence/*", "presence/a/b"));
        assert!(!pattern_covers("presence/*", "presence"));
        assert!(!pattern_covers("presence/*", "presencex/42"));
        assert!(pattern_covers("doc", "doc"));
        assert!(!pattern_covers("doc", "doc/1"));
    }

    #[test]
    fn an_account_pattern_is_the_asking_accounts_own() {
        use live::{for_account, pattern_covers};
        let mine = for_account("echo/{account}", 42);
        assert_eq!(mine, "echo/42");
        assert!(pattern_covers(&mine, "echo/42"));
        assert!(!pattern_covers(&mine, "echo/43"));
        let under = for_account("ask/{account}/*", 42);
        assert!(pattern_covers(&under, "ask/42/7/0b"));
        assert!(!pattern_covers(&under, "ask/43/42/0b"));
        assert!(!pattern_covers(
            &for_account("ask/{account}/*", 4),
            "ask/42/7"
        ));
        assert_eq!(for_account("doc", 42), "doc");
    }

    #[test]
    fn a_grant_decides_each_side_by_its_own_patterns_as_they_read_for_the_account() {
        let room = live::Grant {
            publish: vec!["echo/{account}".into(), "board/{account}/*".into()],
            subscribe: vec!["lobby".into(), "inbox/{account}".into()],
        };
        assert!(room.publishes("echo/42", 42));
        assert!(room.publishes("board/42/0b", 42));
        assert!(!room.publishes("echo/42", 13));
        assert!(!room.publishes("lobby", 42));
        assert!(room.subscribes("lobby", 13));
        assert!(room.subscribes("inbox/13", 13));
        assert!(!room.subscribes("inbox/42", 13));
        assert!(!room.subscribes("echo/13", 13));
        assert!(!live::Grant::default().subscribes("lobby", 13));
        assert!(live::Grant::all().publishes("any/name", 13));
    }

    #[test]
    fn a_class_survives_its_byte() {
        use role::halo::Class;
        for class in Class::ALL {
            assert_eq!(Class::try_from(u8::from(class)), Ok(class));
        }
        assert_eq!(Class::try_from(3), Err(3));
    }

    #[test]
    fn an_egress_head_names_a_url_or_a_path_and_leaves_framing_to_the_node() {
        use role::halo::http::{Head, Method};
        let head = |headers: &[(&str, &str)], target: &str| Head {
            method: Method::Post,
            target: target.into(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect(),
        };
        let url = "https://api.example.org/v1/messages";
        for fits in [url, "http://127.0.0.1:8080/x?y=1"] {
            assert_eq!(head(&[], fits).check(), Ok(()), "{fits}");
        }
        for unfit in [
            "/v1/messages",
            "ftp://host/",
            "https:///path",
            "https://host/a b",
        ] {
            let refusal = head(&[], unfit).check().unwrap_err();
            assert_eq!(refusal.reason, reason::INVALID_INPUT, "{unfit}");
        }
        for fits in ["/", "/v1/messages", "/v1/models/m?beta=true", "/a..b/c."] {
            assert_eq!(head(&[], fits).check_path(), Ok(()), "{fits}");
        }
        for unfit in [
            "v1/messages",
            url,
            "/../admin",
            "/v1/./x",
            "/v1/%2E%2e/x",
            "/v1/..",
            "/v1\\..\\x",
            "/a b",
        ] {
            assert!(head(&[], unfit).check_path().is_err(), "{unfit}");
        }
        for name in ["authorization", "x-api-key", "cookie"] {
            assert_eq!(head(&[(name, "x")], "/").check_path(), Ok(()), "{name}");
        }
        for name in [
            "host",
            "content-length",
            "connection",
            "ducktape-program",
            "X-Up",
        ] {
            assert!(head(&[(name, "x")], "/").check_path().is_err(), "{name}");
        }
    }

    #[test]
    fn a_role_table_names_the_first_kernel_role_it_lacks() {
        let full: Roles = role::REQUIRED.iter().map(|role| (*role, *role)).collect();
        assert_eq!(full.unfilled(), None);
        assert_eq!(full.get(role::EGRESS), None);
        assert_eq!(
            full.bound(role::EGRESS).map_err(|refusal| refusal.reason),
            Err(reason::UNSUPPORTED.to_owned())
        );
        for lacking in role::REQUIRED {
            let short: Roles = role::REQUIRED
                .iter()
                .filter(|role| *role != lacking)
                .map(|role| (*role, *role))
                .collect();
            assert_eq!(short.unfilled(), Some(*lacking));
        }
    }

    #[test]
    fn a_role_table_carries_a_row_no_reader_names() {
        let roles: Roles = role::REQUIRED
            .iter()
            .map(|role| (*role, *role))
            .chain([("later", "later")])
            .collect();
        let read: Roles = decode(&encode(&roles)).unwrap();
        assert_eq!(read.get("later").map(String::as_str), Some("later"));
        assert_eq!(read, roles);
    }

    #[test]
    fn a_declared_role_names_one_program_and_a_full_table_every_kernel_role() {
        let declared = Roles::declared(role::REQUIRED.iter().map(|role| (*role, "p"))).unwrap();
        assert_eq!(declared.filled(), Ok(()));
        let twice = Roles::declared([(role::EGRESS, "a"), (role::EGRESS, "b")]).unwrap_err();
        assert_eq!(twice.reason, reason::INVALID_INPUT);
        let short = Roles::declared([(role::PROGRAMS, "p")]).unwrap();
        assert_eq!(short.filled().unwrap_err().reason, reason::INVALID_INPUT);
    }

    #[test]
    fn a_record_key_is_ownerships_records_key_byte_for_byte() {
        use kernel::ownership::{Ask as Op, Guard, Write, record_key};
        let expected = b"record/chat\0\0m\0\xff/7\0\0".to_vec();
        assert_eq!(record_key("chat", b"m\0/7"), expected);
        assert_eq!(record_key("", b""), b"record/\0\0\0\0".to_vec());
        let set = HostOp::Set {
            key: b"k".to_vec(),
            value: Vec::new(),
        };
        let claim = HostOp::SetOwned {
            key: b"k".to_vec(),
            value: Vec::new(),
            kind: "chat.message".into(),
        };
        assert_eq!((encode(&set)[0], encode(&claim)[0]), (1, 21));
        assert_eq!(decode::<HostOp>(&encode(&claim)).unwrap(), claim);
        let guard = Op::Guard(Guard {
            program: "chat".into(),
            origin: Origin::Program("harness".into()),
            sender: Some(Principal::Account(17)),
            writes: vec![Write {
                key: b"m/7".to_vec(),
                claimed: Some("chat.message".into()),
                existed: false,
                kept: true,
            }],
        });
        assert_eq!(encode(&guard)[0], 0);
        assert_eq!(decode::<Op>(&encode(&guard)).unwrap(), guard);
    }

    #[test]
    fn a_blob_held_on_a_line_takes_the_tag_after_blob_release() {
        let line = HostOp::put(
            HashKind::Sha256,
            "part".into(),
            vec![1],
            Some(b"a".to_vec()),
        );
        let alone = HostOp::put(HashKind::Sha256, "part".into(), vec![1], None);
        let release = HostOp::BlobRelease(BlobId::Sha256([0; 32]));
        assert_eq!(
            (encode(&alone)[0], encode(&release)[0], encode(&line)[0]),
            (6, 22, 23)
        );
        assert_eq!(decode::<HostOp>(&encode(&line)).unwrap(), line);
        let put = line.as_put().unwrap();
        assert_eq!(
            (put.kind, put.body, put.line),
            ("part", &[1][..], Some(&b"a"[..]))
        );
        assert_eq!(alone.as_put().unwrap().line, None);
        assert_eq!(release.as_put(), None);
        assert!(matches!(line, HostOp::BlobPut { .. }));
        assert!(matches!(alone, HostOp::BlobPutAlone { .. }));
    }

    #[test]
    fn a_release_by_line_prefix_takes_the_tag_after_the_put_on_a_line() {
        let lines = HostOp::BlobReleaseLines {
            prefix: b"scratch/".to_vec(),
        };
        assert_eq!(encode(&lines)[0], 24);
        assert_eq!(decode::<HostOp>(&encode(&lines)).unwrap(), lines);
        assert_eq!(lines.as_put(), None);
    }

    #[test]
    fn a_scheduled_run_and_its_entry_round_trip() {
        use kernel::scheduler::{Ask as Op, Entry, Read as Query, Reply};
        let receipt = Receipt {
            program: "t".into(),
            outcome: Outcome::Rejected(Refusal::new("x", "y")),
            events: vec![vec![1]],
            nested: vec![Receipt {
                program: "n".into(),
                outcome: Outcome::Applied { output: vec![2] },
                events: Vec::new(),
                nested: Vec::new(),
            }],
        };
        let entry = Entry {
            id: 3,
            scheduler: "s".into(),
            height: 9,
            target: "t".into(),
            payload: vec![4],
            receipt: Some(receipt.clone()),
        };
        let ran = Op::Ran { entry: 3, receipt };
        let due = Query::Due {
            height: 9,
            after: Some(2),
            limit: None,
        };
        let page = Reply::Due {
            entries: vec![entry],
            next: None,
        };
        let cause = Cause::Scheduled { entry: 3 };
        assert_eq!(decode::<Op>(&encode(&ran)).unwrap(), ran);
        assert_eq!(decode::<Query>(&encode(&due)).unwrap(), due);
        assert_eq!(decode::<Reply>(&encode(&page)).unwrap(), page);
        assert_eq!(decode::<Cause>(&encode(&cause)).unwrap(), cause);
    }

    #[test]
    fn every_envelope_round_trips() {
        let env = Env {
            network: b"n".to_vec(),
            height: 7,
            time: 9,
            me: "a".into(),
            origin: Origin::Program("b".into()),
            sender: Some(Principal::Account(4)),
            roles: Roles::from_iter([
                (role::PROGRAMS, "r"),
                (role::VALIDATORS, "v"),
                (role::IDENTITY, "i"),
                (role::BLOBS, "b"),
                (role::AWAITS, "a"),
                (role::EGRESS, "e"),
                (role::SCHEDULER, "s"),
                (role::HALO, "h"),
            ]),
            cause: Cause::Completion {
                item: ItemRef {
                    source: "a".into(),
                    item: 3,
                },
                outcome: Outcome::Rejected(Refusal::new("x", "y")),
            },
        };
        let op = HostOp::Query {
            program: "b".into(),
            request: vec![1, 2],
        };
        let reply = HostReply::Query(Err(Refusal::new("r", "s")));
        let record = hook::Record {
            height: 7,
            position: 2,
            signer: vec![1],
            account: Some(4),
            target: "chat".into(),
            applied: false,
        };
        let invocation = Invocation {
            env: env.clone(),
            call: ProgramCall::Hook(record.clone()),
        };
        let batch = Invocation {
            env: env.clone(),
            call: ProgramCall::Hooks(vec![record.clone(), record]),
        };
        assert_eq!(decode::<Invocation>(&encode(&batch)).unwrap(), batch);
        assert_eq!(encode(&ProgramCall::Resource(String::new()))[0], 6);
        assert_eq!(encode(&ProgramCall::Hooks(Vec::new()))[0], 7);
        let program_reply: ProgramReply = Ok(());
        assert_eq!(decode::<Env>(&encode(&env)).unwrap(), env);
        assert_eq!(decode::<HostOp>(&encode(&op)).unwrap(), op);
        assert_eq!(decode::<HostReply>(&encode(&reply)).unwrap(), reply);
        assert_eq!(
            decode::<Invocation>(&encode(&invocation)).unwrap(),
            invocation
        );
        assert_eq!(
            decode::<ProgramReply>(&encode(&program_reply)).unwrap(),
            program_reply
        );
        assert_eq!(decode::<Env>(&[9, 9]).unwrap_err().reason, reason::PROTOCOL);
    }
}
