//! The carrier's own acts and reads of role programs: what a node signs or asks through `$carrier`.
//! Each names its role by its variant, and that role's program answers it as
//! `ProgramCall::Carrier` or `ProgramCall::Read`.

use crate::{BorshDeserialize, BorshSchema, BorshSerialize, role};

pub const PROGRAM: &str = "$carrier";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Act {
    Halo(halo::Act),
    Valset(valset::Act),
    Sessions(sessions::Act),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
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
}

pub mod halo {
    use crate::role::halo::{Lane, Placement, PlacementId};
    use crate::role::identity::AccountNumber;
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Act {
        Register { owner: AccountNumber },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Read {
        Lanes,
        Node {
            key: Vec<u8>,
        },
        Placements {
            node: Vec<u8>,
            after: Option<PlacementId>,
            limit: Option<u32>,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Lanes(Vec<Lane>),
        Node(Option<Listed>),
        Placements {
            placements: Vec<Placement>,
            next: Option<PlacementId>,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub struct Listed {
        pub owner: Option<AccountNumber>,
        pub asks: Option<AccountNumber>,
    }
}

pub mod valset {
    use crate::role::validators::{Invite, Member, QueryPolicy};
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Act {
        Enroll {
            address: Option<String>,
            halo: String,
            invite: Option<Invite>,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Read {
        Members,
        Validators,
        QueryPolicy,
        HaloCleared,
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Members(Vec<Member>),
        Validators(Vec<Vec<u8>>),
        QueryPolicy(QueryPolicy),
        HaloCleared(Vec<Vec<u8>>),
    }
}

pub mod access {
    use crate::role::access::{Readable, Reader};
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Read {
        Readable { reader: Reader },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Readable(Readable),
    }
}

pub mod identity {
    use crate::role::crosspond::LinkId;
    use crate::role::identity::AccountNumber;
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Read {
        Account(Vec<u8>),
        OfProgram(ProgramId),
        OfForeign {
            link: LinkId,
            account: AccountNumber,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Account(Option<AccountNumber>),
    }
}

pub mod crosspond {
    use crate::role::crosspond::{Link, LinkId};
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize, NetworkId};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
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
}

pub mod sessions {
    use crate::session::{Committed, Log, Row, Session};
    use crate::{BorshDeserialize, BorshSchema, BorshSerialize};

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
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
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Read {
        Commits {
            session: Session,
            after: Option<u64>,
            limit: u32,
        },
        Sessions {
            after: Option<Session>,
            limit: u32,
        },
    }

    #[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
    pub enum Answer {
        Commits(Vec<(u64, Committed)>),
        Sessions(Vec<(Session, Row)>),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::role::access::Reader;
    use crate::session::Session;

    #[test]
    fn each_entry_names_the_role_whose_program_answers_it() {
        let session = Session {
            program: "town".into(),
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
}
