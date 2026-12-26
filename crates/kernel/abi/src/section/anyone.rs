//! What a program lets anyone ask, also on a network that answers its own alone, as its code carries
//! it: the borsh of an [`Anyone`] in the custom section [`SECTION`]. Code without one lets nobody but
//! the network's own ask anything of its program.
use std::collections::BTreeSet;

use borsh::{BorshDeserialize, BorshSchema, BorshSerialize};

pub const SECTION: &str = "ducktape.anyone";

/// The queries by their variants' tags, the first byte of what a node is asked, and the rows a node
/// proves by their whole keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Anyone {
    pub queries: BTreeSet<u8>,
    pub rows: BTreeSet<Vec<u8>>,
}
