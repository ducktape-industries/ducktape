//! The kernel's own asks of role programs, sent by the host alone: writes as `ProgramCall::Kernel`,
//! reads as `ProgramCall::KernelRead`. Each inner ask and reply keeps the tags it had inside the role
//! program's interface, so below the kernel activation the same bytes go as `Execute`/`Query`; what
//! programs is told came after it and is sent only from its own protocol version.

use crate::{BorshDeserialize, BorshSerialize, role};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[non_exhaustive]
pub enum Ask {
    Identity(identity::Ask),
    Awaits(awaits::Ask),
    Scheduler(scheduler::Ask),
    Ownership(ownership::Ask),
    Access(access::Ask),
    Programs(programs::Ask),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[non_exhaustive]
pub enum Read {
    Programs(programs::Read),
    Identity(identity::Read),
    Awaits(awaits::Read),
    Scheduler(scheduler::Read),
    Validators(validators::Read),
}

impl Ask {
    pub fn role(&self) -> &'static str {
        match self {
            Ask::Identity(_) => role::IDENTITY,
            Ask::Awaits(_) => role::AWAITS,
            Ask::Scheduler(_) => role::SCHEDULER,
            Ask::Ownership(_) => role::OWNERSHIP,
            Ask::Access(_) => role::ACCESS,
            Ask::Programs(_) => role::PROGRAMS,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Ask::Identity(identity::Ask::RegisterProgram { .. }) => "register_program",
            Ask::Identity(identity::Ask::RenameProgram { .. }) => "rename_program",
            Ask::Awaits(awaits::Ask::Park { .. }) => "park",
            Ask::Awaits(awaits::Ask::Resolve { .. }) => "resolve",
            Ask::Awaits(awaits::Ask::Close { .. }) => "close",
            Ask::Scheduler(scheduler::Ask::Ran { .. }) => "ran",
            Ask::Ownership(ownership::Ask::Guard(_)) => "guard",
            Ask::Access(access::Ask::Check { .. }) => "check",
            Ask::Programs(programs::Ask::Landed { .. }) => "landed",
            Ask::Programs(programs::Ask::Refused(_)) => "refused",
        }
    }

    pub fn inner(&self) -> Vec<u8> {
        match self {
            Ask::Identity(ask) => crate::encode(ask),
            Ask::Awaits(ask) => crate::encode(ask),
            Ask::Scheduler(ask) => crate::encode(ask),
            Ask::Ownership(ask) => crate::encode(ask),
            Ask::Access(ask) => crate::encode(ask),
            Ask::Programs(ask) => crate::encode(ask),
        }
    }
}

impl Read {
    pub fn role(&self) -> &'static str {
        match self {
            Read::Programs(_) => role::PROGRAMS,
            Read::Identity(_) => role::IDENTITY,
            Read::Awaits(_) => role::AWAITS,
            Read::Scheduler(_) => role::SCHEDULER,
            Read::Validators(_) => role::VALIDATORS,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Read::Programs(programs::Read::At(_)) => "at",
            Read::Programs(programs::Read::Roles) => "roles",
            Read::Programs(programs::Read::Hooks(_)) => "hooks",
            Read::Programs(programs::Read::Renames(_)) => "renames",
            Read::Programs(programs::Read::Lands(_)) => "lands",
            Read::Programs(programs::Read::Prepared(_)) => "prepared",
            Read::Programs(programs::Read::Waiting(_)) => "waiting",
            Read::Programs(programs::Read::AsOne(_)) => "as_one",
            Read::Identity(identity::Read::Account(_)) => "account",
            Read::Identity(identity::Read::OfProgram(_)) => "of_program",
            Read::Identity(identity::Read::Runs { .. }) => "runs",
            Read::Awaits(awaits::Read::Ticket { .. }) => "ticket",
            Read::Scheduler(scheduler::Read::Due { .. }) => "due",
            Read::Scheduler(scheduler::Read::Entry { .. }) => "entry",
            Read::Validators(validators::Read::Validators) => "validators",
            Read::Validators(validators::Read::Members) => "members",
            Read::Validators(validators::Read::Settings) => "settings",
        }
    }

    pub fn inner(&self) -> Vec<u8> {
        match self {
            Read::Programs(read) => crate::encode(read),
            Read::Identity(read) => crate::encode(read),
            Read::Awaits(read) => crate::encode(read),
            Read::Scheduler(read) => crate::encode(read),
            Read::Validators(read) => crate::encode(read),
        }
    }
}

/// Which code runs at a height.
pub mod programs {
    use crate::{
        AccountNumber, BlobId, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Refusal,
        Roles,
    };

    /// What the kernel did with the roster it read at this height: the programs `At` names, the
    /// roles, and each rename still to make, a pair of `Renames` not made before whose old id
    /// runs while `At` names the new one and no longer the old. Hooks are read after this is told.
    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[non_exhaustive]
    pub enum Ask {
        /// It runs as it was read, save three kinds. A name in `refused` keeps what it had, a
        /// renamed one its old name. A role in `roles` stays with the program that filled it. A
        /// program in `waits`, a renamed one by its old name, has a change the kernel takes up in a
        /// later block, which tells how it ended: a role given to it waits too, and so does the
        /// removal of the program that fills that role, in `waits` itself. The programs of a set
        /// `AsOne` named are all in `refused`, all in `waits`, or in neither.
        Landed {
            refused: Vec<(ProgramId, Refusal)>,
            roles: Vec<(String, Refusal)>,
            waits: Vec<ProgramId>,
        },
        /// The roster could not be read, so nothing took effect at this height. What waited waits on.
        Refused(Refusal),
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        At(u64) = 0,
        Roles = 4,
        Hooks(u64) = 5,
        Renames(u64) = 12,
        Lands(u64) = 16,
        /// Who signed that they prepared each of these codes. Asked of none, it costs nothing a
        /// chain's state decides, so a programs build refuses that only for not knowing it.
        Prepared(Vec<BlobId>) = 19,
        /// The changes that wait to bring code and were asked for after this one: a page of them,
        /// empty once there is no more.
        Waiting(Option<Place>) = 20,
        /// The programs whose changes at this block land as one, all of a set or none of it, since
        /// each needs the new code of the others. Of block 0 the answer is none whatever a chain
        /// holds, so a programs build refuses that only for not knowing the question.
        AsOne(u64) = 21,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Programs(Vec<Entry>) = 0,
        Roles(Roles) = 4,
        Hooks(Vec<ProgramId>) = 5,
        Renames(Vec<(ProgramId, ProgramId)>) = 9,
        Lands(Option<u64>) = 13,
        /// Of each code, in the order asked, or `None` for one that no waiting change brings.
        Prepared(Vec<Option<Vec<Vec<u8>>>>) = 16,
        Waiting(Vec<Waiting>) = 17,
        /// Each program in one set at most, and each one that `At` names for the same block. An
        /// answer that breaks this leaves the roster unread, as a refusal does (`Ask::Refused`).
        AsOne(Vec<Vec<ProgramId>>) = 18,
    }

    /// Where a change stands among those that wait: the block it was asked for in, the one it is
    /// due at, and the program it changes.
    pub type Place = (u64, u64, ProgramId);

    /// A change that waits to bring code, and the account that asked for it, none for the
    /// validators' vote. The code runs once a quorum of the validators signed that they prepared
    /// it, however long after its block that is.
    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Waiting {
        pub place: Place,
        pub code: BlobId,
        pub by: Option<AccountNumber>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Entry {
        pub program: ProgramId,
        pub code: BlobId,
        pub params: Vec<u8>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Stored {
        pub name: String,
        pub blob: BlobId,
    }

    /// The founding params of the program that fills the programs role. The
    /// kernel reads `programs`, `hooks` and `roles` and stores each of
    /// `blobs`; what a blob is for, and what `params` (the founding file's own
    /// for this program) says, is that program's alone.
    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Genesis {
        pub programs: Vec<Entry>,
        pub blobs: Vec<Stored>,
        pub hooks: Vec<ProgramId>,
        pub roles: Roles,
        pub founder: Option<super::identity::Founder>,
        pub params: Vec<u8>,
    }
}

pub mod identity {
    use crate::AccountNumber;
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Scheme};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Ask {
        RegisterProgram { program: ProgramId } = 0,
        RenameProgram { from: ProgramId, to: ProgramId } = 12,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        Account(Vec<u8>) = 0,
        OfProgram(ProgramId) = 1,
        Runs {
            program: ProgramId,
            account: AccountNumber,
        } = 4,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Account(Option<AccountNumber>) = 0,
    }

    pub const CONSENT_NAMESPACE: &[u8] = b"ducktape:identity:consent";

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Consent {
        pub key: Vec<u8>,
        pub account: AccountNumber,
        pub expires_at: u64,
        pub proof: Vec<u8>,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Admission {
        pub network: Vec<u8>,
        pub scheme: Scheme,
        pub key: Vec<u8>,
        pub generation: u64,
        pub account: AccountNumber,
        pub expires_at: u64,
    }

    impl Admission {
        pub fn preimage(&self) -> Vec<u8> {
            crate::encode(self)
        }
    }

    pub const INVITE_NAMESPACE: &[u8] = b"ducktape:identity:invite";

    /// What an account invite's secret signs for the key that comes in by it.
    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct InviteUse {
        pub network: Vec<u8>,
        pub scheme: Scheme,
        pub key: Vec<u8>,
    }

    impl InviteUse {
        pub fn preimage(&self) -> Vec<u8> {
            crate::encode(self)
        }
    }

    #[derive(
        Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
    )]
    pub struct Genesis {
        pub founder: Founding,
    }

    #[derive(
        Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema,
    )]
    pub enum Founding {
        #[default]
        Nobody,
        Key(Founder),
        Named {
            founder: Founder,
            name: String,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Founder {
        pub scheme: Scheme,
        pub key: Vec<u8>,
    }
}

pub mod awaits {
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Refusal, reason};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Ask {
        Park {
            frame: FrameId,
            program: ProgramId,
            calls: Vec<Call>,
        } = 0,
        Resolve {
            ticket: Ticket,
            answer: Answer,
        } = 1,
        Close {
            frame: FrameId,
        } = 2,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        Ticket { ticket: Ticket } = 0,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Ticket(Option<TicketRow>) = 0,
    }

    pub type Ticket = u64;
    pub type FrameId = u64;
    pub type Answer = Result<Vec<u8>, Refusal>;

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Call {
        pub ticket: Ticket,
        pub target: ProgramId,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct TicketRow {
        pub ticket: Ticket,
        pub frame: FrameId,
        pub caller: ProgramId,
        pub target: ProgramId,
        pub opened: u64,
    }

    pub fn cancelled(program: &str) -> Refusal {
        Refusal::new(
            reason::WRONG_STATE,
            format!("{program} changed code while its frame awaited"),
        )
    }
}

pub mod scheduler {
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Receipt};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Ask {
        Ran { entry: EntryId, receipt: Receipt } = 2,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        Due {
            height: u64,
            after: Option<EntryId>,
            limit: Option<u32>,
        } = 0,
        Entry {
            id: EntryId,
        } = 1,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Due {
            entries: Vec<Entry>,
            next: Option<EntryId>,
        } = 0,
        Entry(Option<Entry>) = 1,
    }

    pub type EntryId = u64;

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Entry {
        pub id: EntryId,
        pub scheduler: ProgramId,
        pub height: u64,
        pub target: ProgramId,
        pub payload: Vec<u8>,
        pub receipt: Option<Receipt>,
    }
}

pub mod ownership {
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, Origin, Principal, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Ask {
        Guard(Guard) = 0,
    }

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
}

pub mod access {
    use crate::{AccountNumber, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Ask {
        Check {
            program: ProgramId,
            actor: Vec<Party>,
            needs: Vec<Need>,
        } = 0,
    }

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

    #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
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
}

/// The consensus set.
pub mod validators {
    use std::collections::BTreeMap;

    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        Validators = 0,
        Members = 1,
        Settings = 13,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Validators(Vec<Vec<u8>>) = 0,
        Members(Vec<Member>) = 1,
        /// What the network runs on from the next epoch, as it was founded or as the vote moved it,
        /// each by its name with its value's bytes: a reader skips a name it does not know, so a
        /// setting is a new name and never a new shape.
        Settings(BTreeMap<String, Vec<u8>>) = 12,
    }

    pub const LIMITS: &str = "limits";

    /// The bytes one preparation of a code may hold, as a `u64`: a compile that needs more ends on
    /// every node alike, whatever each has.
    pub const PREPARATION_MEMORY: &str = "preparation_memory";

    /// What it is until a vote moves it: several times what a large program takes, and little
    /// enough that a small machine may validate.
    pub const PREPARATION_BYTES: u64 = 1 << 30;

    /// What one frame may burn, the memory one run may hold and what one block may burn in all.
    /// The default is what a founding file that names no limits founds with: a block of it holds a
    /// whole frame in each of its five steps.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Limits {
        pub fuel: u64,
        pub memory_bytes: u64,
        pub block_fuel: u64,
    }

    impl Default for Limits {
        fn default() -> Limits {
            Limits {
                fuel: 2_000_000_000,
                memory_bytes: 256 << 20,
                block_fuel: 10_000_000_000,
            }
        }
    }

    impl Limits {
        pub const LEAST: Limits = Limits {
            fuel: 500_000_000,
            memory_bytes: 64 << 20,
            block_fuel: 500_000_000,
        };

        pub fn short(&self) -> Option<(&'static str, u64)> {
            let least = Limits::LEAST;
            [
                ("fuel", self.fuel, least.fuel),
                ("memory_bytes", self.memory_bytes, least.memory_bytes),
                ("block_fuel", self.block_fuel, least.block_fuel),
            ]
            .into_iter()
            .find(|(_, named, least)| named < least)
            .map(|(name, _, least)| (name, least))
        }
    }

    /// The milliseconds between blocks from the next epoch on, a `u64` above zero.
    pub const BLOCK_TIME_MS: &str = "block_time_ms";

    /// The most members a network's cap can name: every one of them signs a finalized block, and
    /// the block travels with their signatures in one message.
    pub const MAX_MEMBERS: u32 = 1024;

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Member {
        pub key: Vec<u8>,
        pub address: Option<String>,
        pub halo: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum QueryPolicy {
        /// Any key's signed query.
        Signed,
        /// Unsigned ones too.
        Open,
        /// A member's, or one signed by a key identity reads as an account's; whoever else asks
        /// hears only what a program lets [`crate::section::anyone`] ask. It takes
        /// [`crate::version::Version::Closed`].
        Closed,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Genesis {
        pub validators: Vec<Member>,
        pub member_cap: u32,
        pub queries: QueryPolicy,
    }
}
