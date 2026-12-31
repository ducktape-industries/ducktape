//! The carrier's own acts and reads of role programs: what a node signs or asks through `$carrier`.
//! Each names its role by its variant, and that role's program answers it as
//! `ProgramCall::Carrier` or `ProgramCall::Read`.

use crate::open::{Later, Open};
use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize, role};

pub const PROGRAM: &str = "$carrier";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[non_exhaustive]
pub enum Act {
    Halo(halo::Act),
    Valset(valset::Act),
    Sessions(sessions::Act),
    Programs(programs::Act),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[non_exhaustive]
pub enum Read {
    Halo(halo::Read),
    Valset(valset::Read),
    Access(access::Read),
    Identity(identity::Read),
    Crosspond(crosspond::Read),
    Sessions(sessions::Read),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Answer {
    Halo(halo::Answer),
    Valset(valset::Answer),
    Access(access::Answer),
    Identity(identity::Answer),
    Crosspond(crosspond::Answer),
    Sessions(sessions::Answer),
}

impl Act {
    pub fn role(&self) -> &'static str {
        match self {
            Act::Halo(_) => role::HALO,
            Act::Valset(_) => role::VALIDATORS,
            Act::Sessions(_) => role::SESSIONS,
            Act::Programs(_) => role::PROGRAMS,
        }
    }
}

impl Read {
    pub fn role(&self) -> &'static str {
        match self {
            Read::Halo(_) => role::HALO,
            Read::Valset(_) => role::VALIDATORS,
            Read::Access(_) => role::ACCESS,
            Read::Identity(_) => role::IDENTITY,
            Read::Crosspond(_) => role::CROSSPOND,
            Read::Sessions(_) => role::SESSIONS,
        }
    }

    pub fn for_anyone(&self) -> bool {
        matches!(
            self,
            Read::Valset(
                valset::Read::Members
                    | valset::Read::Validators
                    | valset::Read::QueryPolicy
                    | valset::Read::HaloCleared
            ) | Read::Halo(halo::Read::Lanes | halo::Read::Coordinators | halo::Read::Node { .. })
        )
    }
}

/// What a node's or a halo's own process runs, as it tells its role program each time that changes.
/// The program keeps the bytes it was told, so a field a later build adds is told once too.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Runs {
    /// The commit it was built from, or none where the build names none.
    pub commit: Option<BlobId>,
    /// The voted core it became, or none for a binary a person put there.
    pub core: Option<BlobId>,
    /// The highest protocol version it executes.
    pub protocol: u64,
    pub leaves: Later<Option<u64>>,
    pub went_back: Later<Option<WentBack>>,
    /// Whether this halo's computer starts again when the halo role's program asks it to
    /// ([`role::halo::STARTS_AGAIN`]). A node leaves that to its halo.
    pub starts_again: Later<bool>,
    /// The block a node had applied as it heard a quorum of the validators sign it. It says so once,
    /// and again each time its network waits for it (`protocol::Awaited`).
    pub caught_up: Later<Option<u64>>,
    /// Whether this halo keeps what programs log on its computer ([`role::halo::LOG`]) and answers what
    /// the halo role's program lets others ask of it ([`role::halo::LOG_ASKS`]).
    pub keeps_logs: Later<bool>,
    /// Whether this halo runs inside the app of the person at that computer, not by itself or in a node.
    pub in_app: Later<bool>,
    /// Whether this halo holds each program to what its computer's owner gave that one
    /// ([`role::halo::GIVEN`]). Another tells them apart by nothing.
    pub reads_given: Later<bool>,
}

/// A core a node or a halo became and did not stay.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct WentBack {
    pub core: BlobId,
    pub decision: Option<u64>,
    pub why: String,
}

impl Runs {
    /// The most bytes a role program keeps of it: as many as a node may declare it speaks.
    pub const BYTES: usize = role::halo::MAX_PAGE as usize * role::halo::MAX_NAME;

    /// Whether a role program keeps what it was `told`, a later build's fields with it.
    pub fn told(told: &Open<Runs>) -> Result<(), crate::Refusal> {
        let refused = |why: String| Err(crate::Refusal::new(crate::reason::INVALID_INPUT, why));
        let length = told.bytes().len();
        if length > Runs::BYTES {
            return refused(format!(
                "what a node runs is told in at most {} bytes, not {length}",
                Runs::BYTES
            ));
        }
        if told.read().is_none() {
            return refused("what a node runs reads as no Runs".to_owned());
        }
        Ok(())
    }
}

pub mod halo {
    use super::Runs;
    use crate::AccountNumber;
    use crate::open::Open;
    use crate::role::halo::{Capability, Coordinators, Grants, Lane, Placement, PlacementId, Slot};
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Act {
        Register {
            owner: AccountNumber,
        },
        Unplace {
            id: PlacementId,
        },
        /// The grants this node's computer accepts, as its own config names them.
        Describe {
            accepts: Vec<Capability>,
        },
        /// This node cannot run the code of a slot it holds, and why, until that code changes or
        /// the node describes itself again.
        Unrunnable {
            id: PlacementId,
            code: crate::BlobId,
            why: String,
        },
        Runs(Open<Runs>),
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    #[non_exhaustive]
    pub enum Read {
        Lanes = 0,
        Node {
            key: Vec<u8>,
        } = 1,
        Placements {
            node: Vec<u8>,
            after: Option<PlacementId>,
            limit: Option<u32>,
        } = 2,
        Slots {
            node: Vec<u8>,
            after: Option<PlacementId>,
            limit: Option<u32>,
        } = 4,
        Coordinators = 5,
        /// The slots of `node`, each with the rows it is made of as the chain holds them.
        Held {
            node: Vec<u8>,
            after: Option<PlacementId>,
            limit: Option<u32>,
        } = 6,
        /// What one node's halo last told it runs.
        Runs {
            key: Vec<u8>,
        } = 7,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[borsh(use_discriminant = true)]
    #[repr(u8)]
    pub enum Answer {
        Lanes(Vec<Lane>) = 0,
        Node(Option<Listed>) = 1,
        Placements {
            placements: Vec<Placement>,
            next: Option<PlacementId>,
        } = 2,
        Slots {
            slots: Vec<Granted>,
            next: Option<PlacementId>,
        } = 4,
        Coordinators(Coordinators) = 5,
        Held {
            slots: Vec<Held>,
            next: Option<PlacementId>,
        } = 6,
        Runs(Option<Open<Runs>>) = 7,
    }

    /// A slot's row and its program's grants row. A reader proves each by its bytes as told and
    /// reads it afterwards, so a row a later build grew still proves.
    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Held {
        pub id: PlacementId,
        pub slot: Open<Slot>,
        pub grants: Open<Grants>,
    }

    impl From<Granted> for Held {
        fn from(granted: Granted) -> Held {
            Held {
                id: granted.slot.id,
                slot: Open::of(&granted.slot),
                grants: Open::of(&granted.grants),
            }
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Granted {
        pub slot: Slot,
        pub grants: Grants,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Listed {
        pub owner: Option<AccountNumber>,
        pub asks: Option<AccountNumber>,
    }
}

pub mod valset {
    use super::Runs;
    use crate::kernel::validators::{Member, QueryPolicy};
    use crate::open::Open;
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    /// What a node declares for as long as a coordinator the network lists takes its card: whoever holds
    /// the network's link finds it.
    pub const FOUND_BY_LINK: &str = "found-by-link";

    /// What a node declares while a member of its network is registered at a web address: a page in a
    /// browser reads the network there, and this node tells none where it is. It keeps to that for as
    /// long as its record says so. A build that knows no such rule declares nothing of it.
    pub const BROWSERS_BY_ADDRESS: &str = "browsers-by-address";

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Act {
        Enroll {
            address: Option<String>,
            halo: String,
            invite: Option<Invite>,
        },
        Declare {
            speaks: Vec<String>,
        },
        Runs(Open<Runs>),
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Read {
        Members,
        Validators,
        QueryPolicy,
        HaloCleared,
        Speaking,
        /// What one member's node last told it runs.
        Runs {
            key: Vec<u8>,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Members(Vec<Member>),
        Validators(Vec<Vec<u8>>),
        QueryPolicy(QueryPolicy),
        HaloCleared(Vec<Vec<u8>>),
        Speaking(Vec<(Vec<u8>, Vec<String>)>),
        Runs(Option<Open<Runs>>),
    }

    pub const INVITE_NAMESPACE: &[u8] = b"ducktape:invite";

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

pub mod access {
    use crate::{AccountNumber, BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Read {
        Readable { reader: Reader },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Readable(Readable),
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
}

pub mod identity {
    use super::crosspond::LinkId;
    use crate::AccountNumber;
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Read {
        Account(Vec<u8>),
        OfProgram(ProgramId),
        OfForeign {
            link: LinkId,
            account: AccountNumber,
        },
        Invite(Vec<u8>),
        /// The account this key reads as: the one it acts as, or the one it is a reader key of.
        ReadsAs(Vec<u8>),
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Account(Option<AccountNumber>),
        Invited(Option<AccountNumber>),
    }
}

pub mod crosspond {
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, NetworkId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Read {
        Link {
            link: LinkId,
        },
        To {
            network: NetworkId,
            after: Option<LinkId>,
            limit: Option<u32>,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Link(Option<Link>),
        Linked {
            links: Vec<LinkId>,
            next: Option<LinkId>,
        },
    }

    pub type LinkId = u64;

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
}

pub mod sessions {
    use crate::session::{Committed, Log, Row, Session};
    use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Act {
        Claim(Session),
        Commit(Log),
        Release(Session),
        Settle {
            session: Session,
            commit: u64,
            position: u64,
            state: Vec<(Vec<u8>, Vec<u8>)>,
        },
        Unsigned {
            session: Session,
            commit: u64,
            position: u64,
            input: u64,
        },
        Fail {
            session: Session,
            code: BlobId,
            reason: String,
            detail: String,
        },
        /// A validator disputes no commit of the session below `commits`: each it checked, passed
        /// over as one nobody can check any more, or settled.
        Checked {
            session: Session,
            commits: u64,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Read {
        Commits {
            session: Session,
            after: Option<u64>,
            limit: u32,
        },
        /// Up to `limit` sessions with their rows, from the one after `after`, in a [`Session`]'s order.
        Sessions { after: Option<Session>, limit: u32 },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Commits(Vec<(u64, Committed)>),
        Sessions(Vec<(Session, Row)>),
    }
}

pub mod programs {
    use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    #[non_exhaustive]
    pub enum Act {
        /// The node finished preparing `code` on every engine it may run it on.
        Prepared { code: BlobId },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlobId;
    use crate::carrier::access::Reader;
    use crate::session::Session;

    #[test]
    fn each_entry_names_the_role_whose_program_answers_it() {
        let session = Session {
            program: "tour".into(),
            room: "plaza".into(),
        };
        let enroll = valset::Act::Enroll {
            address: None,
            halo: String::new(),
            invite: None,
        };
        assert_eq!(Act::Valset(enroll).role(), role::VALIDATORS);
        let release = sessions::Act::Release(session);
        assert_eq!(Act::Sessions(release).role(), role::SESSIONS);
        let prepared = programs::Act::Prepared {
            code: BlobId::Sha256([7; 32]),
        };
        assert_eq!(
            crate::encode(&Act::Programs(prepared.clone()))[..3],
            [3, 0, 0]
        );
        assert_eq!(Act::Programs(prepared).role(), role::PROGRAMS);
        let reads = [
            (Read::Valset(valset::Read::Members), role::VALIDATORS),
            (
                Read::Access(access::Read::Readable {
                    reader: Reader::Key(Vec::new()),
                }),
                role::ACCESS,
            ),
            (
                Read::Identity(identity::Read::Account(Vec::new())),
                role::IDENTITY,
            ),
            (
                Read::Crosspond(crosspond::Read::Link { link: 1 }),
                role::CROSSPOND,
            ),
            (
                Read::Sessions(sessions::Read::Sessions {
                    after: None,
                    limit: 1,
                }),
                role::SESSIONS,
            ),
        ];
        for (read, named) in reads {
            assert_eq!(read.role(), named, "{read:?}");
        }
    }

    #[test]
    fn an_identity_invite_read_and_its_answer_keep_their_tags() {
        let read = crate::encode(&identity::Read::Invite(vec![7]));
        assert_eq!(read, [3, 1, 0, 0, 0, 7]);
        let answer = crate::encode(&identity::Answer::Invited(Some(21)));
        assert_eq!(answer[..2], [1, 1]);
    }

    #[test]
    fn what_a_node_runs_is_kept_with_a_later_builds_fields_up_to_its_limit() {
        let runs = Runs {
            commit: Some(BlobId::Sha256([1; 32])),
            core: Some(BlobId::Sha256([2; 32])),
            protocol: 9,
            leaves: Later(None),
            went_back: Later(None),
            starts_again: Later(true),
            caught_up: Later(None),
            keeps_logs: Later(true),
            in_app: Later(false),
            reads_given: Later(false),
        };
        let told = |length: usize| {
            let mut bytes = crate::encode(&runs);
            bytes.resize(length.max(bytes.len()), 7);
            Open::carried(bytes)
        };
        assert_eq!(Runs::told(&Open::of(&runs)), Ok(()));
        assert_eq!(Runs::told(&told(Runs::BYTES)), Ok(()));
        assert_eq!(told(Runs::BYTES).read(), Some(runs.clone()));
        for refused in [told(Runs::BYTES + 1), Open::carried(vec![7])] {
            let refusal = Runs::told(&refused).unwrap_err();
            assert_eq!(refusal.reason, crate::reason::INVALID_INPUT);
        }
    }

    #[test]
    fn a_declaration_appends_to_the_valset_acts_reads_and_answers() {
        let declare = Act::Valset(valset::Act::Declare { speaks: Vec::new() });
        assert_eq!(crate::encode(&declare), [1, 1, 0, 0, 0, 0]);
        assert_eq!(declare.role(), role::VALIDATORS);
        let speaking = Read::Valset(valset::Read::Speaking);
        assert_eq!(crate::encode(&speaking), [1, 4]);
        assert_eq!(speaking.role(), role::VALIDATORS);
        let answer = Answer::Valset(valset::Answer::Speaking(Vec::new()));
        assert_eq!(crate::encode(&answer), [1, 4, 0, 0, 0, 0]);
    }
}
