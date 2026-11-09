//! What a node answers at `/v1/prove`: the rows a reader asks of one program, each proven or not
//! under the header of the newest close the node holds. light checks it; a relay carries it.
use crate::role::crosspond::{Header, StateProof};
use crate::{BorshDeserialize, BorshSerialize, ProgramId};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Prove {
    pub program: ProgramId,
    pub rows: Vec<Asked>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Asked {
    pub key: Vec<u8>,
    pub value: Option<Vec<u8>>,
    pub before: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Proved {
    pub header: Header,
    pub rows: Vec<Proven>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Proven {
    pub key: Vec<u8>,
    pub found: Found,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Found {
    /// The row's write, with its op proof under the close.
    Written { value: Vec<u8>, proof: StateProof },
    /// No write of the row is in the close's log.
    Absent,
    /// The write is further back: ask again with `before` this location.
    Before(u64),
    /// The node holds too little of the log to tell.
    Unheld,
}
