//! The kernel's own asks of role programs, sent by the host alone: writes as `ProgramCall::Kernel`,
//! reads as `ProgramCall::KernelRead`. Each inner ask and reply keeps the tags it had inside the role
//! program's interface, so below the kernel activation the same bytes go as `Execute`/`Query`.

use crate::{BorshDeserialize, BorshSerialize, role};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[non_exhaustive]
pub enum Ask {
    Identity(identity::Ask),
    Awaits(awaits::Ask),
    Scheduler(scheduler::Ask),
    Ownership(ownership::Ask),
    Access(access::Ask),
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
        }
    }

    pub fn inner(&self) -> Vec<u8> {
        match self {
            Ask::Identity(ask) => crate::encode(ask),
            Ask::Awaits(ask) => crate::encode(ask),
            Ask::Scheduler(ask) => crate::encode(ask),
            Ask::Ownership(ask) => crate::encode(ask),
            Ask::Access(ask) => crate::encode(ask),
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
    use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, Roles};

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
    }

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
    pub struct Genesis {
        pub programs: Vec<Entry>,
        pub views: Vec<View>,
        pub hooks: Vec<ProgramId>,
        pub roles: Roles,
        pub namespaces: Vec<Namespace>,
    }
}

pub mod identity {
    use crate::AccountNumber;
    use crate::{BorshDeserialize, BorshSerialize, ProgramId};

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
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        Validators = 0,
        Members = 1,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Reply {
        Validators(Vec<Vec<u8>>) = 0,
        Members(Vec<Member>) = 1,
    }

    /// The most members a network's cap can name.
    pub const MAX_MEMBERS: u32 = 128;

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Member {
        pub key: Vec<u8>,
        pub address: Option<String>,
        pub halo: String,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum QueryPolicy {
        Signed,
        Open,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
    pub struct Genesis {
        pub validators: Vec<Member>,
        pub member_cap: u32,
        pub queries: QueryPolicy,
    }
}
