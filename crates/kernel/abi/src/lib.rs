use std::collections::BTreeMap;

use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

pub mod carrier;
pub mod chain;
pub mod kernel;
pub mod prove;
pub mod session;
pub mod view_sign;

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

pub const KERNEL_OWNER: &str = "kernel";

pub fn owned_by_the_kernel(id: &str) -> bool {
    id.split_once('/')
        .is_some_and(|(owner, _)| owner == KERNEL_OWNER)
}

pub const KERNEL_NAMES: [(&str, &str); 8] = [
    ("$programs", "kernel/programs"),
    ("$network", "kernel/config"),
    ("$blobs", "kernel/blobs"),
    ("$recent", "kernel/anchors"),
    ("$spent", "kernel/replay"),
    ("$parked", "kernel/async"),
    (role::reads::PROGRAM, "kernel/reads"),
    (carrier::PROGRAM, "kernel/carrier"),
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

pub fn hex(bytes: &[u8]) -> String {
    use core::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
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
    Account(role::identity::AccountNumber),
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
    Call { ticket: role::awaits::Ticket },
    Scheduled { entry: role::scheduler::EntryId },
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
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Message {
    pub target: ProgramId,
    pub payload: Vec<u8>,
    pub reply: bool,
    pub acting: Option<role::identity::AccountNumber>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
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
pub enum Scheme {
    Ed25519,
    Secp256k1,
    Secp256r1,
    Bls12381,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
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
        acting: Option<role::identity::AccountNumber>,
    } = 17,
    Defer = 18,
    Resume {
        frame: role::awaits::FrameId,
        ticket: role::awaits::Ticket,
        answer: role::awaits::Answer,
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
        account: role::identity::AccountNumber,
    } = 29,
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
            | HostOp::Carry { .. } => None,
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
    Ticket(role::awaits::Ticket),
    Client(Option<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Invocation {
    pub env: Env,
    pub call: ProgramCall,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ProgramCall {
    Init(Vec<u8>),
    Execute(Vec<u8>),
    Query(Vec<u8>),
    Hook(hook::Record),
    Resume {
        ticket: role::awaits::Ticket,
        answer: role::awaits::Answer,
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
}

pub mod hook {
    use crate::{BorshDeserialize, BorshSerialize, ProgramId, role::identity::AccountNumber};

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

pub type ProgramReply = Result<(), Refusal>;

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
    pub const REQUIRED: &[&str] = &[PROGRAMS, VALIDATORS, IDENTITY, BLOBS, AWAITS, HALO];

    /// Which code runs at a height.
    pub mod programs {
        use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Roles};

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Entry {
            pub program: ProgramId,
            pub code: BlobId,
            pub params: Vec<u8>,
        }

        /// A view with no program behind it: its name on the rail and the blob
        /// that is the view itself.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct View {
            pub name: ProgramId,
            pub view: BlobId,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Namespace {
            pub name: String,
            pub holder: Option<Vec<u8>>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Query {
            At(u64) = 0,
            Roles = 4,
            Hooks(u64) = 5,
            Renames(u64) = 12,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reply {
            Programs(Vec<Entry>) = 0,
            Roles(Roles) = 4,
            Hooks(Vec<ProgramId>) = 5,
            Renames(Vec<(ProgramId, ProgramId)>) = 9,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Genesis {
            pub programs: Vec<Entry>,
            pub views: Vec<View>,
            pub hooks: Vec<ProgramId>,
            pub roles: Roles,
            pub namespaces: Vec<Namespace>,
        }
    }

    /// The consensus set.
    pub mod validators {
        use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

        /// The most members a network's cap can name.
        pub const MAX_MEMBERS: u32 = 128;

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Member {
            pub key: Vec<u8>,
            pub address: Option<String>,
            pub halo: String,
        }

        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub enum QueryPolicy {
            Signed,
            Open,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Query {
            Validators = 0,
            Members = 1,
            QueryPolicy = 6,
            /// The keys of the members that have no direct halo address.
            HaloCleared = 7,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reply {
            Validators(Vec<Vec<u8>>) = 0,
            Members(Vec<Member>) = 1,
            QueryPolicy(QueryPolicy) = 6,
            HaloCleared(Vec<Vec<u8>>) = 7,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Genesis {
            pub validators: Vec<Member>,
            /// How many members (validators and residents) the network ever holds
            /// at once: 1..=MAX_MEMBERS, fixed at founding.
            pub member_cap: u32,
            pub queries: QueryPolicy,
        }

        pub const INVITE_NAMESPACE: &[u8] = b"ducktape:invite";

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Op {
            Enroll {
                address: Option<String>,
                halo: String,
                invite: Option<Invite>,
            },
            Leave,
            Vote(Motion),
            SetHalo {
                halo: String,
            },
            /// The member has no direct halo address: members reach it relayed or punched through.
            ClearHalo,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Motion {
            Promote {
                key: Vec<u8>,
            },
            Demote {
                key: Vec<u8>,
            },
            Remove {
                key: Vec<u8>,
            },
            Door {
                open: bool,
            },
            /// The validators' vote on an op of the program bound to `role`:
            /// on enactment the op runs on that program as the vote.
            Role {
                role: String,
                op: Vec<u8>,
            },
            Queries {
                policy: QueryPolicy,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub enum Voted {
            Counted { votes: u64, needed: u64 },
            Enacted,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Grant {
            pub network: Vec<u8>,
            pub nonce: [u8; 16],
            pub expires: u64,
        }

        impl Grant {
            pub fn preimage(&self) -> Vec<u8> {
                crate::encode(self)
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Invite {
            pub issuer: Vec<u8>,
            pub grant: Grant,
            pub signature: Vec<u8>,
        }

        pub fn registered_halo(halo: &str) -> Result<(), crate::Refusal> {
            let refused = |why: &str| {
                crate::Refusal::new(
                    crate::reason::INVALID_INPUT,
                    format!("halo: `{halo}` {why}"),
                )
            };
            let Some((host, port)) = halo.rsplit_once(':') else {
                return Err(refused("is not host:port"));
            };
            let ported = port.parse::<u16>().is_ok_and(|port| port != 0);
            if host.is_empty() || !ported {
                return Err(refused("is not host:port"));
            }
            let bare = host
                .strip_prefix('[')
                .and_then(|inner| inner.strip_suffix(']'))
                .unwrap_or(host);
            let name = bare.trim_end_matches('.').to_ascii_lowercase();
            let named_localhost = name == "localhost" || name.ends_with(".localhost");
            let bind_only = bare
                .parse::<core::net::IpAddr>()
                .map(|ip| ip.to_canonical())
                .is_ok_and(|ip| ip.is_unspecified() || ip.is_loopback());
            if named_localhost || bind_only {
                return Err(refused(
                    "is an unspecified or loopback host: register the host:port other members dial",
                ));
            }
            Ok(())
        }
    }

    /// Who holds a key or runs as a program (the account a frame acts as),
    /// and how each account reads to the programs and views that name it.
    pub mod identity {
        use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

        pub type AccountNumber = u64;

        pub const FOREIGN: AccountNumber = 1 << 63;

        /// What an account is, in one field, so no account is two things
        /// at once. A `User` is a person who holds their own keys. A
        /// `Program` account is managed by the user its `manager` names:
        /// it holds the keys that user gives it, acts only while its
        /// `standing` is `Active`, and its `script` runs its actions: the
        /// script `calls` one program and hands it `config`, text that
        /// program alone gives a meaning. A `System` account is a
        /// program's own account and holds no keys.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Kind {
            User,
            Program {
                manager: AccountNumber,
                category: Category,
                standing: Standing,
                script: Option<Script>,
            },
            System(ProgramId),
            Foreign {
                link: crate::role::crosspond::LinkId,
                account: AccountNumber,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Script {
            pub calls: ProgramId,
            pub config: String,
        }

        /// What a manager declares a program account to be. The enum only
        /// grows at its end.
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub enum Category {
            Agent,
        }

        /// Whether a program account acts.
        /// `Revoked` is final.
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub enum Standing {
            Active,
            Suspended,
            Revoked,
        }

        /// An account as others show it: its name and what it is.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Profile {
            pub number: AccountNumber,
            pub name: String,
            pub kind: Kind,
        }

        /// The writes the kernel makes, with the `System` origin: as it admits
        /// a program it gives the program its account (one that has one keeps
        /// it), and as it renames a program the account moves to the new id.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Op {
            RegisterProgram {
                program: ProgramId,
            } = 0,
            RenameProgram {
                from: ProgramId,
                to: ProgramId,
            } = 12,
            Foreign {
                link: crate::role::crosspond::LinkId,
                account: AccountNumber,
                name: String,
            } = 19,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Query {
            /// The kernel's: the account a frame signed by this key acts
            /// as, `None` for a key that holds none. Refused while that
            /// account does not act (a program account whose [`Standing`] is
            /// not `Active`). The host rejects a frame whose key is
            /// refused.
            Account(Vec<u8>) = 0,
            /// The kernel's: the account of a program, answered as
            /// `Account`.
            OfProgram(ProgramId) = 1,
            /// One account's profile, `None` for a number no account has.
            Profile(AccountNumber) = 2,
            /// Every account's profile, ascending by number from past
            /// `after`, at most `limit` of them (the program may cap it).
            Profiles {
                after: Option<AccountNumber>,
                limit: u32,
            } = 3,
            Runs {
                program: ProgramId,
                account: AccountNumber,
            } = 4,
            OfForeign {
                link: crate::role::crosspond::LinkId,
                account: AccountNumber,
            } = 17,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reply {
            Account(Option<AccountNumber>) = 0,
            Profile(Option<Profile>) = 1,
            /// `next` is the `after` of the following page; `None` at the end.
            Profiles {
                profiles: Vec<Profile>,
                next: Option<AccountNumber>,
            } = 2,
        }
    }

    pub mod awaits {
        use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Refusal, reason};

        pub type Ticket = u64;
        pub type FrameId = u64;
        pub type Answer = Result<Vec<u8>, Refusal>;

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Call {
            pub ticket: Ticket,
            pub target: ProgramId,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Op {
            Park {
                frame: FrameId,
                program: ProgramId,
                calls: Vec<Call>,
            },
            Resolve {
                ticket: Ticket,
                answer: Answer,
            },
            Close {
                frame: FrameId,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct TicketRow {
            pub ticket: Ticket,
            pub frame: FrameId,
            pub caller: ProgramId,
            pub target: ProgramId,
            pub opened: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Query {
            Ticket {
                ticket: Ticket,
            },
            Owed {
                target: ProgramId,
                after: Option<Ticket>,
                limit: u32,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Reply {
            Ticket(Option<TicketRow>),
            Tickets(Vec<TicketRow>),
        }

        pub fn cancelled(program: &str) -> Refusal {
            Refusal::new(
                reason::WRONG_STATE,
                format!("{program} changed code while its frame awaited"),
            )
        }
    }

    /// The lanes halo carries between members: each named lane's wire id, the
    /// class its streams are served at most, whether it is served and whether
    /// it is pinned. Only the validators' vote changes the table, and no vote
    /// pauses or closes a pinned lane.
    pub mod halo {
        use crate::role::identity::AccountNumber;
        use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize};

        /// The lane byte on the wire: a stream hello's first byte, a
        /// datagram's first byte.
        pub type LaneId = u8;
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

        /// What a placement lets its code do beyond verified chain reads.
        #[derive(
            Clone,
            Copy,
            Debug,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            BorshSerialize,
            BorshDeserialize,
            BorshSchema,
        )]
        pub enum Capability {
            Http,
            Secrets,
            /// Runs sandboxed in the placement's folder (`ProcessAsk::Confined`).
            Process,
            /// Reads and writes files inside the placement's folder, its secrets left out.
            Workdir,
            Submit,
            Lane,
            /// Runs commands unconfined on the computer (`ProcessAsk::Run`, `Start`), and lets
            /// Workdir reach paths outside the placement's folder.
            Shell,
        }

        impl Capability {
            pub const ALL: [Capability; 7] = [
                Capability::Http,
                Capability::Secrets,
                Capability::Process,
                Capability::Workdir,
                Capability::Submit,
                Capability::Lane,
                Capability::Shell,
            ];

            pub fn as_str(self) -> &'static str {
                match self {
                    Capability::Http => "http",
                    Capability::Secrets => "secrets",
                    Capability::Process => "process",
                    Capability::Workdir => "workdir",
                    Capability::Submit => "submit",
                    Capability::Lane => "lane",
                    Capability::Shell => "shell",
                }
            }
        }

        /// A halo listed by its own key: a peer hint, never a seat.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Node {
            pub key: Vec<u8>,
            /// The account that claimed the node; placements on it are this owner's.
            pub owner: Option<AccountNumber>,
            /// The account the node's own Register asks to claim it.
            pub asks: Option<AccountNumber>,
            pub since: u64,
        }

        pub type PlacementId = u64;

        /// A program's halo code placed on a node, with what it may do there.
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

        pub const HTTP: &str = "http";
        pub const HTTP_OPEN: &str = "http.open";
        pub const HTTP_NEXT: &str = "http.next";
        pub const SECRETS: &str = "secrets";
        pub const PROCESS: &str = "process";
        pub const WORKDIR: &str = "workdir";
        pub const SUBMIT: &str = "submit";
        pub const LANE: &str = "lane";
        /// Answers the caller's own `Placement`, granted to every placement.
        pub const PLACEMENT: &str = "placement";
        /// Answers a borsh `prove::Prove` with `(u64, prove::Proved)`, the accepted height and
        /// the proof, from a close the halo's light node accepted; granted to every placement.
        pub const PROVE: &str = "prove";

        /// The state prefix of a node's placements, proven row by row by the halo they run on.
        pub const PLACED: &[u8] = b"p/";

        /// What one run of a placed program is handed.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Event {
            /// The node loaded this placement.
            Placed { id: PlacementId },
            /// The node verified a new head; what landed after `since` is new to this placement.
            Head { height: u64, since: u64 },
            /// Something arrived on one of the lanes named under the program.
            Lane { lane: String, arrived: Arrived },
        }

        /// A placed program's stream on one of its lanes, numbered by the halo it runs on.
        pub type StreamId = u64;

        /// What arrived on a placed program's lane.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Arrived {
            /// A peer opened a stream to the program, with its hello's meta; `LaneAsk::Read` reads it.
            Opened {
                stream: StreamId,
                from: Vec<u8>,
                meta: Vec<u8>,
            },
            /// Datagrams arrived; `from[i]` sent the batch's datagram `i`.
            Datagrams { from: Vec<Vec<u8>>, batch: Batch },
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

        /// What a placed program granted Lane asks of its lanes.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum LaneAsk {
            /// Opens a stream to a peer's node key, reached at the halo address `at` when given;
            /// answered with its `StreamId`.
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
            Open {
                sealed: Vec<u8>,
            } = 2,
            /// Seals `plain` as an age file to the X25519 recipient `to` with the halo's own
            /// randomness; answered with the file.
            Seal {
                to: Vec<u8>,
                plain: Vec<u8>,
            } = 3,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum ProcessAsk {
            Run { argv: Vec<String> } = 0,
            Start { argv: Vec<String>, background: bool } = 1,
            Next { id: u64, every_ms: Option<u64> } = 2,
            Stop { id: u64 } = 3,
            Confined(Confined) = 4,
            /// Which of `queued` this computer takes now beside `unstarted`; answered with their ids.
            Admit(Admit) = 5,
            /// A confined run this computer may evict once under memory stall, answering
            /// `Waited::Evicted`; a plain `Confined` run is never evicted.
            Evictable(Confined) = 6,
        }

        /// The runs an `Admit` weighs.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Admit {
            pub unstarted: Vec<Candidate>,
            pub queued: Vec<Candidate>,
        }

        /// A run by its id, with the peak resident bytes it reached when it was evicted.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Candidate {
            pub id: u64,
            pub peak: Option<u64>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Confined {
            pub name: String,
            pub requester: u64,
            pub workload: Vec<u8>,
            pub read: Vec<String>,
            pub toolchains: Vec<(String, String)>,
            pub connect: Option<Vec<u16>>,
            pub cache_bound: Option<u64>,
            pub packs: String,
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
        pub struct Chunks {
            pub path: String,
            pub size: u64,
            pub chunks: Vec<BlobId>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Output {
            pub path: String,
            pub blob: BlobId,
            pub size: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Kept {
            pub outcome: RunOutcome,
            pub exit_code: Option<i32>,
            pub line: String,
            pub tail: String,
            pub changes: Vec<Chunks>,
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
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Waited {
            Beat = 0,
            Ended(Ended) = 1,
            Phase(Phase) = 2,
            Kept(Kept) = 3,
            Logged { bytes: u64, line: String } = 4,
            /// The computer stopped the run under memory stall; it was not kept.
            Evicted(Evicted) = 5,
        }

        /// An evicted run's peak resident bytes and its log's last lines.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Evicted {
            pub peak: u64,
            pub tail: String,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Stopped {
            pub stopped: bool,
            pub exit_code: Option<i32>,
            pub signal: Option<i32>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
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

        /// Lanes from the vote or their namespace's program; nodes by own key; placements by owner.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Op {
            /// Lists `name` at the next free id, enabled and not pinned.
            Open {
                name: String,
                cap: Class,
            },
            /// Changes the cap and whether the lane is served; the id stays.
            /// A pinned lane refuses `enabled: false` (`invalid_input`).
            Set {
                name: String,
                cap: Class,
                enabled: bool,
            },
            /// Unlists `name`; its id is never handed out again. A pinned lane
            /// refuses it (`invalid_input`).
            Close {
                name: String,
            },
            /// Lists the signing key as a node and asks `owner` to claim it; the owner stays
            /// whoever claimed it until a Claim of the account asked.
            Register {
                owner: AccountNumber,
            },
            /// Unlists the signing key and every placement on it.
            Leave,
            /// Places program code on a listed node with its grants: the node's owner or the vote.
            Place {
                node: Vec<u8>,
                program: String,
                code: BlobId,
                grants: Vec<Capability>,
                folder: Option<String>,
            },
            /// Removes a placement: its node's owner, the node itself or the vote.
            Unplace {
                id: PlacementId,
            },
            Code {
                program: String,
                code: Option<Code>,
            },
            /// Signed by the account a node's Register asks: binds it as the node's owner.
            Claim {
                node: Vec<u8>,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Code {
            pub code: BlobId,
            pub len: u64,
            pub grants: Vec<Capability>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Query {
            /// Every listed lane, in id order (at most 256).
            Lanes,
            Lane {
                name: String,
            },
            /// Nodes in key order after `after`, at most `limit` (MAX_PAGE).
            Nodes {
                after: Option<Vec<u8>>,
                limit: Option<u32>,
            },
            Node {
                key: Vec<u8>,
            },
            /// The placements on `node` in id order after `after`.
            Placements {
                node: Vec<u8>,
                after: Option<PlacementId>,
                limit: Option<u32>,
            },
            Placement {
                id: PlacementId,
            },
            NodesOf {
                owner: AccountNumber,
                after: Option<Vec<u8>>,
                limit: Option<u32>,
            },
            Code {
                program: String,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Reply {
            Lanes(Vec<Lane>),
            Lane(Option<Lane>),
            Nodes {
                height: u64,
                nodes: Vec<Node>,
                next: Option<Vec<u8>>,
            },
            Node(Option<Node>),
            Placements {
                height: u64,
                placements: Vec<Placement>,
                next: Option<PlacementId>,
            },
            Placement(Option<Placement>),
            Code(Option<Code>),
        }

        /// A lane the network is founded with.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Founded {
            pub name: String,
            pub cap: Class,
            pub pinned: bool,
        }

        /// The founding lanes, listed in order from id 0.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        pub struct Genesis {
            pub lanes: Vec<Founded>,
            pub codes: Vec<(String, Code)>,
        }
    }

    pub mod egress {
        use crate::role::halo::Capability;
        use crate::role::identity::AccountNumber;
        use crate::role::scheduler::EntryId;
        use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, NetworkId, ProgramId};

        pub const DEFAULT_WAIT: u64 = 64;

        pub const HTTP: &str = "http";
        pub const RELAY: &str = "relay";
        pub const CROSSPOND: &str = "crosspond";
        pub const RESERVED: [&str; 3] = [HTTP, RELAY, CROSSPOND];

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Op {
            Register {
                service: String,
            } = 0,
            Assign {
                service: String,
                nodes: Vec<Vec<u8>>,
            } = 1,
            Serve {
                services: Vec<String>,
            } = 2,
            Request {
                request: Request,
                delivery: Delivery,
                wait: Option<u64>,
            } = 3,
            Answer {
                id: u64,
                answer: Answer,
            } = 4,
            Events(Vec<Event>) = 5,
            EndStream {
                id: u64,
                events: u64,
                end: StreamEnd,
            } = 6,
            Expire {
                id: u64,
            } = 7,
            Unregister {
                service: String,
            } = 8,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Request {
            Relay {
                note: Vec<u8>,
            },
            Http {
                service: String,
                head: http::Head,
                body: Vec<BlobId>,
            },
            Crosspond {
                link: NetworkId,
            },
        }

        impl Request {
            pub fn service(&self) -> &str {
                match self {
                    Request::Relay { .. } => RELAY,
                    Request::Http { service, .. } => service,
                    Request::Crosspond { .. } => CROSSPOND,
                }
            }

            pub fn parts(&self) -> &[BlobId] {
                match self {
                    Request::Relay { .. } | Request::Crosspond { .. } => &[],
                    Request::Http { body, .. } => body,
                }
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Answer {
            Output(Vec<u8>),
            Failed(String),
            Declined(String),
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Delivery {
            Whole,
            Events { deliver: Vec<u8> },
            Batches { deliver: Vec<u8> },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Event {
            pub id: u64,
            pub seq: u64,
            pub data: Vec<u8>,
        }

        impl Event {
            pub fn payload(&self, deliver: &[u8]) -> Vec<u8> {
                let mut payload = deliver.to_vec();
                payload.extend(crate::encode(self));
                payload
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum StreamEnd {
            Complete {
                status: u16,
                headers: Vec<(String, String)>,
            },
            Cut {
                reason: String,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct ServiceRow {
            pub name: String,
            pub owner: AccountNumber,
            pub nodes: Vec<Vec<u8>>,
            pub registered: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct RequestRow {
            pub id: u64,
            pub requester: ProgramId,
            pub request: Request,
            pub delivery: Delivery,
            pub node: Vec<u8>,
            pub made: u64,
            pub expiry: EntryId,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct NodeRow {
            pub key: Vec<u8>,
            pub services: Vec<String>,
            pub since: u64,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Endpoint {
            pub code: BlobId,
            pub needs: Vec<Capability>,
            pub base: Option<String>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Query {
            Assigned {
                key: Vec<u8>,
                after: Option<Vec<u8>>,
                limit: Option<u64>,
            } = 0,
            Node {
                key: Vec<u8>,
            } = 1,
            Request {
                id: u64,
            } = 2,
            Sender {
                id: u64,
            } = 6,
            Endpoint {
                service: String,
            } = 7,
            ServingPage {
                service: String,
                after: Option<Vec<u8>>,
                limit: Option<u64>,
            } = 9,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reply {
            Assigned {
                height: u64,
                rows: Vec<RequestRow>,
                next: Option<Vec<u8>>,
            } = 0,
            Node(Option<NodeRow>) = 1,
            Request(Option<RequestRow>) = 2,
            Sender(Option<u64>) = 6,
            Endpoint(Option<Endpoint>) = 7,
            ServingPage {
                height: u64,
                keys: Vec<Vec<u8>>,
                next: Option<Vec<u8>>,
            } = 9,
        }

        pub mod http {
            use crate::{BorshDeserialize, BorshSchema, BorshSerialize, Refusal, reason};

            pub const FRAMING: [&str; 4] =
                ["host", "content-length", "transfer-encoding", "connection"];

            pub const NODE_PREFIX: &str = "ducktape-";

            #[derive(
                Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
            )]
            pub enum Method {
                Get,
                Post,
                Put,
                Patch,
                Delete,
            }

            impl Method {
                pub fn as_str(self) -> &'static str {
                    match self {
                        Method::Get => "GET",
                        Method::Post => "POST",
                        Method::Put => "PUT",
                        Method::Patch => "PATCH",
                        Method::Delete => "DELETE",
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

            fn printable(text: &str) -> bool {
                text.bytes()
                    .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
            }

            fn refused(sentence: impl Into<String>) -> Refusal {
                Refusal::new(reason::INVALID_INPUT, sentence)
            }

            impl Head {
                pub fn check_url(&self) -> Result<(), Refusal> {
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

    pub mod scheduler {
        use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Receipt};

        pub type EntryId = u64;

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Op {
            Schedule {
                height: u64,
                target: ProgramId,
                payload: Vec<u8>,
            },
            Cancel {
                entry: EntryId,
            },
            Ran {
                entry: EntryId,
                receipt: Receipt,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Entry {
            pub id: EntryId,
            pub scheduler: ProgramId,
            pub height: u64,
            pub target: ProgramId,
            pub payload: Vec<u8>,
            pub receipt: Option<Receipt>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Query {
            Due {
                height: u64,
                after: Option<EntryId>,
                limit: Option<u32>,
            },
            Entry {
                id: EntryId,
            },
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Reply {
            Due {
                entries: Vec<Entry>,
                next: Option<EntryId>,
            },
            Entry(Option<Entry>),
        }
    }

    pub mod ownership {
        use crate::{BorshDeserialize, BorshSchema, BorshSerialize, Origin, Principal, ProgramId};

        pub fn record_key(program: &str, key: &[u8]) -> Vec<u8> {
            let mut bytes = b"record/".to_vec();
            escaped(&mut bytes, program.as_bytes());
            escaped(&mut bytes, key);
            bytes
        }

        pub fn follows_key(program: &str) -> Vec<u8> {
            let mut bytes = b"follows/".to_vec();
            escaped(&mut bytes, program.as_bytes());
            bytes
        }

        fn escaped(out: &mut Vec<u8>, bytes: &[u8]) {
            for &byte in bytes {
                out.push(byte);
                if byte == 0 {
                    out.push(0xFF);
                }
            }
            out.extend_from_slice(&[0, 0]);
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Write {
            pub key: Vec<u8>,
            pub claimed: Option<String>,
            pub existed: bool,
            pub kept: bool,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Guard {
            pub program: ProgramId,
            pub origin: Origin,
            pub sender: Option<Principal>,
            pub writes: Vec<Write>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Op {
            Guard(Guard) = 0,
        }
    }

    pub mod access {
        use crate::role::identity::AccountNumber;
        use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

        #[derive(
            Clone,
            Debug,
            PartialEq,
            Eq,
            PartialOrd,
            Ord,
            Hash,
            BorshSerialize,
            BorshDeserialize,
            BorshSchema,
        )]
        pub enum Party {
            Account(AccountNumber),
            Program(ProgramId),
        }

        impl Party {
            pub fn account(&self) -> Option<AccountNumber> {
                match self {
                    Party::Account(number) => Some(*number),
                    Party::Program(_) => None,
                }
            }

            pub fn program(&self) -> Option<&ProgramId> {
                match self {
                    Party::Account(_) => None,
                    Party::Program(program) => Some(program),
                }
            }
        }

        #[derive(
            Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub enum Ownership {
            #[default]
            Owner,
            Listed(Vec<Party>),
            Anyone,
        }

        impl Ownership {
            pub fn allows(&self, owner: Option<&Party>, actor: &[Party]) -> bool {
                let owns = owner.is_some_and(|owner| actor.contains(owner));
                match self {
                    Ownership::Owner => owns,
                    Ownership::Listed(listed) => {
                        owns || listed.iter().any(|party| actor.contains(party))
                    }
                    Ownership::Anyone => true,
                }
            }

            pub fn settled(self, owner: Option<&Party>) -> Ownership {
                let Ownership::Listed(mut listed) = self else {
                    return self;
                };
                listed.sort_unstable();
                listed.dedup();
                listed.retain(|party| Some(party) != owner);
                match listed.is_empty() {
                    true => Ownership::Owner,
                    false => Ownership::Listed(listed),
                }
            }

            pub fn listed(&self) -> &[Party] {
                match self {
                    Ownership::Listed(listed) => listed,
                    Ownership::Owner | Ownership::Anyone => &[],
                }
            }

            pub fn accounts(&self) -> impl Iterator<Item = AccountNumber> + '_ {
                self.listed().iter().filter_map(Party::account)
            }

            pub fn programs(&self) -> impl Iterator<Item = &ProgramId> {
                self.listed().iter().filter_map(Party::program)
            }
        }

        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub enum Action {
            Write,
            Delete,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Need {
            pub key: String,
            pub action: Action,
        }

        impl Need {
            pub fn write(key: impl Into<String>) -> Need {
                Need {
                    key: key.into(),
                    action: Action::Write,
                }
            }

            pub fn delete(key: impl Into<String>) -> Need {
                Need {
                    key: key.into(),
                    action: Action::Delete,
                }
            }
        }

        #[derive(
            Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        pub struct Resource {
            pub owner: Option<Party>,
            pub default: Option<Ownership>,
        }

        impl Resource {
            pub fn owned(owner: Party) -> Resource {
                Resource {
                    owner: Some(owner),
                    default: None,
                }
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Writers {
            Anyone,
            Listed {
                at: String,
                owner: Option<Party>,
                list: Ownership,
            },
        }

        impl Writers {
            pub fn allows(&self, actor: &[Party]) -> bool {
                match self {
                    Writers::Anyone => true,
                    Writers::Listed { owner, list, .. } => list.allows(owner.as_ref(), actor),
                }
            }
        }

        pub fn writers<E>(
            key: &str,
            mut list: impl FnMut(&str) -> Result<Option<Ownership>, E>,
            mut resource: impl FnMut(&str) -> Result<Resource, E>,
        ) -> Result<Writers, E> {
            for at in ancestors(key) {
                let set = list(at)?;
                let Resource { owner, default } = resource(at)?;
                let Some(list) = set.or(default) else {
                    continue;
                };
                return Ok(Writers::Listed {
                    at: at.to_owned(),
                    owner,
                    list,
                });
            }
            Ok(Writers::Anyone)
        }

        pub fn ancestors(key: &str) -> impl Iterator<Item = &str> {
            let cuts = key.match_indices('/').map(|(at, _)| at).collect::<Vec<_>>();
            std::iter::once(key)
                .chain(cuts.into_iter().rev().map(|at| &key[..at]))
                .filter(|at| !at.is_empty() && !at.ends_with('/'))
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Op {
            Check {
                program: ProgramId,
                actor: Vec<Party>,
                needs: Vec<Need>,
            } = 0,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Query {
            List { program: ProgramId, key: String } = 0,
            Resource { program: ProgramId, key: String } = 1,
            Writers { program: ProgramId, key: String } = 2,
            Readable { reader: Reader } = 4,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reply {
            List(Option<Ownership>) = 0,
            Resource(Resource) = 1,
            Writers(Writers) = 2,
            Readable(Readable) = 4,
        }

        /// Who reads: a signing key (empty for an unsigned read), or an account a program reads for.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub enum Reader {
            Key(Vec<u8>),
            Account(AccountNumber),
        }

        /// What one reader may read: its account, and the listed names it does not read.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Readable {
            pub account: Option<AccountNumber>,
            pub unread: Vec<ProgramId>,
        }

        #[test]
        fn a_node_asks_readable_in_these_bytes() {
            let asked = Query::Readable {
                reader: Reader::Key(vec![9]),
            };
            assert_eq!(crate::encode(&asked), [4, 0, 1, 0, 0, 0, 9]);
            let answered = Reply::Readable(Readable {
                account: Some(5),
                unread: vec!["x".to_owned()],
            });
            let bytes = [4, 1, 5, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, b'x'];
            assert_eq!(crate::encode(&answered), bytes);
        }
    }

    pub mod reads {
        use crate::role::awaits::Ticket;
        use crate::{
            BlobId, BorshDeserialize, BorshSchema, BorshSerialize, HashKind, ProgramId, Refusal,
            reason,
        };

        pub const PROGRAM: &str = "$reads";
        pub const KIND: &str = "read";
        pub const WAIT: u64 = crate::role::egress::DEFAULT_WAIT;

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

    pub mod crosspond {
        use std::collections::BTreeMap;

        use crate::role::identity::AccountNumber;
        use crate::{
            BLOCK_BYTES, BorshDeserialize, BorshSchema, BorshSerialize, NetworkId, ProgramRoot,
            Refusal,
        };

        pub type LinkId = u64;

        pub const BORSH_U64: usize = 8;
        pub const BORSH_LENGTH: usize = 4;
        pub const BORSH_TAG: usize = 1;
        pub const DIGEST: usize = 32;
        pub const WIDEST_VARINT: usize = varint_len(u64::MAX);
        pub const NODE_KEY: usize = 32;
        pub const NODE_SIGNATURE: usize = 64;
        pub const PROGRAM_ID: usize = 64;

        pub const SETTLED_TAG: usize = b"\xffducktape:settled".len();
        pub const SETTLED_FRAME: usize = SETTLED_TAG + BORSH_U64 + DIGEST;
        pub const BLOCK_FRAMES: u64 = 2;
        pub const BLOCK_ENVELOPE: usize = WIDEST_VARINT
            + DIGEST
            + WIDEST_VARINT
            + varint_len(BLOCK_FRAMES)
            + varint_len(SETTLED_FRAME as u64)
            + SETTLED_FRAME
            + varint_len(BLOCK_BYTES as u64);

        pub const FRAME_SCHEME: usize = BORSH_TAG;
        pub const FRAME_SIGNER: usize = BORSH_LENGTH + NODE_KEY;
        pub const FRAME_NETWORK: usize = BORSH_LENGTH;
        pub const FRAME_ANCHOR: usize = BORSH_U64 + DIGEST;
        pub const FRAME_SALT: usize = BORSH_TAG;
        pub const FRAME_TARGET: usize = BORSH_LENGTH;
        pub const FRAME_PAYLOAD: usize = BORSH_LENGTH;
        pub const FRAME_CLIENT: usize = BORSH_TAG;
        pub const FRAME_PROOF: usize = BORSH_LENGTH + NODE_SIGNATURE;
        pub const FRAME_ENVELOPE: usize = FRAME_SCHEME
            + FRAME_SIGNER
            + FRAME_NETWORK
            + FRAME_ANCHOR
            + FRAME_SALT
            + FRAME_TARGET
            + FRAME_PAYLOAD
            + FRAME_CLIENT
            + FRAME_PROOF;

        pub const DELIVER_HEAD: usize =
            BORSH_TAG + BORSH_U64 + BORSH_U64 + BORSH_TAG + BORSH_TAG + BORSH_LENGTH;
        pub const PROVEN_FIELDS: usize = BORSH_U64 + BORSH_LENGTH;
        pub const DELIVER_FIELDS: usize = DELIVER_HEAD + PROVEN_FIELDS;

        pub const OP_PROOF_DIGESTS: usize = 122;
        pub const OP_PROOF_LEAVES: u64 = 1 << 62;
        pub const LONGEST_OP_PROOF: usize = varint_len(OP_PROOF_LEAVES)
            + WIDEST_VARINT
            + varint_len(OP_PROOF_DIGESTS as u64)
            + OP_PROOF_DIGESTS * DIGEST;

        pub const RELAY_FRAME_ROOM: usize =
            BLOCK_ENVELOPE + FRAME_ENVELOPE + PROGRAM_ID + DELIVER_FIELDS + LONGEST_OP_PROOF;

        pub fn max_packet(network: &str) -> usize {
            BLOCK_BYTES.saturating_sub(RELAY_FRAME_ROOM.saturating_add(network.len()))
        }

        pub const fn varint_len(value: u64) -> usize {
            let bits = (u64::BITS - value.leading_zeros()) as usize;
            match bits {
                0 => 1,
                bits => bits.div_ceil(7),
            }
        }

        pub fn commitment_key(link: LinkId, seq: u64) -> Vec<u8> {
            [b"out/".as_slice(), &link.to_be_bytes(), &seq.to_be_bytes()].concat()
        }

        pub fn settled_key(link: LinkId, seq: u64) -> Vec<u8> {
            [
                b"settled/".as_slice(),
                &link.to_be_bytes(),
                &seq.to_be_bytes(),
            ]
            .concat()
        }

        pub fn low_key(link: LinkId, n: u64) -> Vec<u8> {
            [b"low/".as_slice(), &link.to_be_bytes(), &n.to_be_bytes()].concat()
        }

        pub fn opened_key(link: LinkId) -> Vec<u8> {
            [b"opened/".as_slice(), &link.to_be_bytes()].concat()
        }

        pub fn relays_key(link: LinkId) -> Vec<u8> {
            [b"relays/".as_slice(), &link.to_be_bytes()].concat()
        }

        pub fn halos_key() -> Vec<u8> {
            b"halos".to_vec()
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Packet {
            pub source: LinkId,
            pub destination: LinkId,
            pub seq: u64,
            pub from: AccountNumber,
            pub name: String,
            pub via: Option<String>,
            pub port: String,
            pub op: Vec<u8>,
            pub sent: u64,
            pub deadline: Option<u64>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct StateProof {
            pub location: u64,
            pub proof: Vec<u8>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Proven {
            pub packet: Packet,
            pub proof: StateProof,
        }

        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
        )]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum CertificateKind {
            /// Ed25519 signatures over `<network>_FINALIZE`, as a simplex finalization certificate.
            Ed25519SimplexFinalize = 0,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Header {
            pub kind: CertificateKind,
            pub block: Vec<u8>,
            pub certificate: Vec<u8>,
            pub roots: Vec<(u32, ProgramRoot)>,
            pub roots_proof: Vec<u8>,
            pub validators: Vec<Vec<u8>>,
            pub validators_proof: StateProof,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Ack {
            pub seq: u64,
            pub result: Result<Vec<u8>, Refusal>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Receipt {
            pub seq: u64,
            pub result: Option<Result<Vec<u8>, Refusal>>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Settled {
            pub source: LinkId,
            pub destination: LinkId,
            pub seq: u64,
            pub packet: [u8; 32],
            pub result: Result<Vec<u8>, Refusal>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct ProvenAck {
            pub settled: Settled,
            pub proof: StateProof,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Acked {
            pub height: u64,
            pub header: Option<Header>,
            pub acks: Vec<ProvenAck>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct ProvenLow {
            pub n: u64,
            pub proof: StateProof,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Status {
            Pending = 0,
            Refused { reason: String } = 1,
            Done(Result<Vec<u8>, Refusal>) = 2,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Delivery {
            pub to: LinkId,
            pub seq: u64,
            pub result: Result<Vec<u8>, Refusal>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Door {
            pub roles: Vec<String>,
            pub welcome: Option<Welcome>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Welcome {
            pub role: String,
            pub op: Vec<u8>,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Link {
            pub network: NetworkId,
            pub peer: Option<LinkId>,
            pub name: String,
            pub epoch_length: u64,
            pub trusted: u64,
            pub header: Option<u64>,
            pub next_in: u64,
            pub next_out: u64,
            pub refused: Option<String>,
            pub closed: bool,
            pub validators: Vec<Vec<u8>>,
        }

        /// A halo running a network's crosspond placement, reached at `at`: under `Relays` the
        /// other network's for a link, under `Halos` this network's own.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Relay {
            pub key: Vec<u8>,
            pub at: String,
        }

        pub const MAX_PAGE: u32 = 64;

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        pub struct Opened {
            pub network: NetworkId,
            pub peer: Option<LinkId>,
            pub validators: [u8; 32],
        }

        /// Who, beside the validators' vote, opens, repins and closes links and sets ports.
        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Holder {
            /// The validators' vote alone.
            Vote = 0,
            /// One account, beside the vote.
            Account(AccountNumber) = 1,
            /// Any of several accounts, beside the vote.
            Accounts(Vec<AccountNumber>) = 2,
        }

        impl Holder {
            pub fn lists(&self, account: AccountNumber) -> bool {
                match self {
                    Holder::Vote => false,
                    Holder::Account(held) => *held == account,
                    Holder::Accounts(held) => held.contains(&account),
                }
            }
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Op {
            Open {
                network: NetworkId,
                name: String,
                epoch_length: u64,
                epoch: u64,
                kind: CertificateKind,
                validators: Vec<Vec<u8>>,
                peer: Option<LinkId>,
            } = 0,
            Repin {
                link: LinkId,
                epoch: u64,
                kind: CertificateKind,
                validators: Vec<Vec<u8>>,
            } = 1,
            Close {
                link: LinkId,
            } = 2,
            Port {
                role: String,
                from: Vec<LinkId>,
            } = 3,
            Send {
                to: LinkId,
                port: String,
                op: Vec<u8>,
                deadline: Option<u64>,
            } = 4,
            SendFor {
                to: LinkId,
                port: String,
                op: Vec<u8>,
                deadline: Option<u64>,
                account: AccountNumber,
                told: Option<Vec<u8>>,
            } = 5,
            Header {
                link: LinkId,
                header: Header,
            } = 7,
            DeliverProven {
                link: LinkId,
                height: u64,
                header: Option<Header>,
                low: Option<ProvenLow>,
                packets: Vec<Proven>,
            } = 9,
            Hold {
                holder: Holder,
            } = 10,
            Acked {
                link: LinkId,
                acked: Acked,
            } = 11,
            Relays {
                link: LinkId,
                relays: Vec<Relay>,
            } = 12,
            Join {
                network: NetworkId,
                name: String,
                genesis: u64,
                epoch_length: u64,
                header: Header,
                peer: LinkId,
                opened: StateProof,
                halos: Vec<Relay>,
                halos_proof: StateProof,
            } = 13,
            Door {
                door: Option<Door>,
            } = 14,
            Confirm {
                link: LinkId,
                peer: LinkId,
                header: Header,
                opened: StateProof,
            } = 15,
            Halos {
                halos: Vec<Relay>,
            } = 16,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Query {
            Link {
                link: LinkId,
            } = 0,
            Outbound {
                to: LinkId,
                after: u64,
            } = 1,
            Receipts {
                from: LinkId,
                after: u64,
            } = 2,
            Status {
                to: LinkId,
                seq: u64,
            } = 3,
            Ports = 4,
            Home = 7,
            Linked {
                name: String,
                after: Option<LinkId>,
                limit: Option<u32>,
            } = 8,
            Holder = 9,
            Relays {
                after: Option<LinkId>,
                limit: Option<u32>,
            } = 11,
            Low {
                to: LinkId,
            } = 12,
            Door = 13,
            To {
                network: NetworkId,
                after: Option<LinkId>,
                limit: Option<u32>,
            } = 14,
            Halos = 15,
        }

        #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
        #[borsh(use_discriminant = true)]
        #[repr(u8)]
        pub enum Reply {
            Link(Option<Link>) = 0,
            Outbound(Vec<Packet>) = 1,
            Receipts(Vec<Receipt>) = 2,
            Status(Option<Status>) = 3,
            Ports(BTreeMap<String, Vec<LinkId>>) = 4,
            Home(NetworkId) = 7,
            Linked {
                links: Vec<LinkId>,
                next: Option<LinkId>,
            } = 8,
            Holder(Holder) = 9,
            Relays {
                relays: Vec<(LinkId, Vec<Relay>)>,
                next: Option<LinkId>,
            } = 11,
            Low(Option<u64>) = 12,
            Door(Option<Door>) = 13,
            Halos(Vec<Relay>) = 15,
        }
    }
}

/// Who may publish and subscribe to a room's live tracks through a node:
/// the program that owns the room decides in its own code and writes the
/// decision as state under this table; the node reads it and enforces it.
/// No row for an account and no `*` row means the account may do nothing in
/// the room.
pub mod live {
    use crate::{BorshDeserialize, BorshSerialize, role::identity::AccountNumber};

    /// The reserved table a program writes live grants in: key
    /// `live/<room>/<who>`, `who` the account number in decimal or `*` for
    /// every account of this chain; value a borsh [`Grant`]. A linked
    /// network's user, acting as the account identity issued it (at or above
    /// [`crate::role::identity::FOREIGN`]), is let in by its own row alone.
    pub const TABLE: &str = "live";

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
    fn a_registered_halo_address_names_a_host_other_members_dial() {
        use role::validators::registered_halo;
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
    fn the_programs_role_keeps_at_on_tag_zero_and_asks_hooks_on_tag_five() {
        use role::programs::{Query, Reply};
        let at = Query::At(7);
        let hooks = Query::Hooks(7);
        assert_eq!(encode(&at), [&[0u8][..], &7u64.to_le_bytes()].concat());
        assert_eq!(encode(&hooks), [&[5u8][..], &7u64.to_le_bytes()].concat());
        assert_eq!(decode::<Query>(&encode(&hooks)).unwrap(), hooks);
        let listed = Reply::Hooks(vec!["activity".into()]);
        assert_eq!(encode(&listed)[0], 5);
        assert_eq!(decode::<Reply>(&encode(&listed)).unwrap(), listed);
        assert_eq!(encode(&Reply::Programs(Vec::new())), [0u8, 0, 0, 0, 0]);
        assert_eq!(
            decode::<Query>(&[1, 0, 0, 0, 0, 0, 0, 0, 0])
                .unwrap_err()
                .reason,
            reason::PROTOCOL
        );
    }

    #[test]
    fn a_grant_row_is_keyed_by_room_and_account_or_star() {
        assert_eq!(live::key("lobby", Some(42)), b"live/lobby/42".to_vec());
        assert_eq!(live::key("lobby", None), b"live/lobby/*".to_vec());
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
    fn the_egress_role_asks_on_fixed_tags_a_program_extends_after() {
        use role::egress::{Query, Reply};
        let assigned = Query::Assigned {
            key: vec![7],
            after: None,
            limit: None,
        };
        assert_eq!(encode(&assigned)[0], 0);
        assert_eq!(encode(&Query::Node { key: vec![7] })[0], 1);
        let none = Reply::Assigned {
            height: 0,
            rows: Vec::new(),
            next: None,
        };
        assert_eq!(encode(&none)[0], 0);
        assert_eq!(encode(&Reply::Node(None)), [1, 0]);
        let paged = Query::ServingPage {
            service: "s".into(),
            after: None,
            limit: None,
        };
        assert_eq!(encode(&paged)[0], 9);
        let none = Reply::ServingPage {
            height: 0,
            keys: Vec::new(),
            next: None,
        };
        assert_eq!(encode(&none)[0], 9);
    }

    #[test]
    fn stream_deliveries_keep_event_and_batch_callbacks_distinct() {
        use role::egress::Delivery;
        let modes = [
            Delivery::Whole,
            Delivery::Events { deliver: vec![7] },
            Delivery::Batches { deliver: vec![7] },
        ];
        for (tag, mode) in modes.into_iter().enumerate() {
            let bytes = encode(&mode);
            assert_eq!(bytes[0], tag as u8);
            assert_eq!(borsh::from_slice::<Delivery>(&bytes).unwrap(), mode);
        }
    }

    #[test]
    fn a_streamed_event_reaches_its_requester_as_the_requesters_own_op() {
        use role::egress::Event;
        #[derive(Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
        enum Requester {
            Other,
            Streamed(Event),
        }
        let event = Event {
            id: 7,
            seq: 3,
            data: b"event: delta\ndata: {}\n".to_vec(),
        };
        let streamed_tag = encode(&Requester::Other)[0] + 1;
        let delivered = event.payload(&[streamed_tag]);
        assert_eq!(
            decode::<Requester>(&delivered).unwrap(),
            Requester::Streamed(event)
        );
    }

    #[test]
    fn an_egress_head_names_a_url_or_a_path_and_leaves_framing_to_the_node() {
        use role::egress::http::{Head, Method};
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
            assert_eq!(head(&[], fits).check_url(), Ok(()), "{fits}");
        }
        for unfit in [
            "/v1/messages",
            "ftp://host/",
            "https:///path",
            "https://host/a b",
        ] {
            let refusal = head(&[], unfit).check_url().unwrap_err();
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
    fn a_key_answers_to_the_nearest_list_on_it_or_above_it() {
        use role::access::{Ownership, Party, Resource, Writers, ancestors, writers};
        assert_eq!(
            ancestors("a/b/c").collect::<Vec<_>>(),
            ["a/b/c", "a/b", "a"]
        );
        assert_eq!(
            ancestors("/home/x").collect::<Vec<_>>(),
            ["/home/x", "/home"]
        );
        let owner = Party::Account(1);
        let resource = |at: &str| -> Result<Resource, ()> {
            Ok(match at {
                "a" => Resource::owned(owner.clone()),
                "a/b/c" => Resource {
                    owner: Some(Party::Account(2)),
                    default: Some(Ownership::Owner),
                },
                _ => Resource::default(),
            })
        };
        let set = |at: &str| -> Result<Option<Ownership>, ()> {
            Ok((at == "a").then_some(Ownership::Owner))
        };
        let above = writers("a/b", set, resource).unwrap();
        assert_eq!(
            above,
            Writers::Listed {
                at: "a".into(),
                owner: Some(owner.clone()),
                list: Ownership::Owner
            }
        );
        assert!(above.allows(std::slice::from_ref(&owner)));
        assert!(!above.allows(&[Party::Program("x".into())]));
        let defaulted = writers("a/b/c", set, resource).unwrap();
        assert!(defaulted.allows(&[Party::Account(2)]));
        assert!(!defaulted.allows(std::slice::from_ref(&owner)));
        assert_eq!(
            writers("z", set, resource).unwrap(),
            Writers::Anyone,
            "no list anywhere is anyone"
        );
    }

    #[test]
    fn a_record_key_is_ownerships_records_key_byte_for_byte() {
        use role::ownership::{Guard, Op, Write, record_key};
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
        use role::scheduler::{Entry, Op, Query, Reply};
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
