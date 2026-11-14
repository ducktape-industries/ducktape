//! The carrier's own acts and reads of role programs: what a node signs or asks through `$carrier`.
//! Each names its role by its variant, and that role's program answers it as
//! `ProgramCall::Carrier` or `ProgramCall::Read`.

use crate::{BorshDeserialize, BorshSchema, BorshSerialize, role};

pub const PROGRAM: &str = "$carrier";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Act {
    Halo(halo::Act),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Read {
    Halo(halo::Read),
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Answer {
    Halo(halo::Answer),
}

impl Act {
    pub fn role(&self) -> &'static str {
        match self {
            Act::Halo(_) => role::HALO,
        }
    }
}

impl Read {
    pub fn role(&self) -> &'static str {
        match self {
            Read::Halo(_) => role::HALO,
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
