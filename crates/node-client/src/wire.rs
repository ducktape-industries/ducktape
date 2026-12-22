//! The node's wire as this client speaks it: node-wire's messages, and the ones that carry a light
//! client's proof.
pub use node_wire::*;

use borsh::{BorshDeserialize, BorshSerialize};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PinnedProve {
    pub pin: u64,
    pub prove: light::Prove,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ProtocolProof {
    pub place: String,
    pub proved: light::Proved,
}
