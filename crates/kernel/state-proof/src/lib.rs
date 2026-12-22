//! What a network's state is committed in and proven by: an op's bytes, a commitment's root, and
//! the settled root over every program. Nodes, linked networks and clients compute these alike.
use abi::Entry;
use commonware_codec::{Copying, Decode as _, Encode as _};
use commonware_cryptography::sha256::Digest;
use commonware_cryptography::{Hasher as _, Sha256};
use commonware_storage::merkle::{self, MAX_PROOF_DIGESTS_PER_ELEMENT, Proof, mmr};

mod op;
pub mod roots;
pub mod tree;

pub use op::Op;
use tree::Tree;

pub type Location = merkle::Location<mmr::Family>;

pub fn update(key: &[u8], value: &[u8]) -> Vec<u8> {
    let row = abi::encode(&Entry {
        key: key.to_vec(),
        value: value.to_vec(),
    });
    Op::Update(Sha256::hash(&[key]), row).encode().to_vec()
}

pub fn holds(root: &[u8; 32], location: u64, proof: &[u8], key: &[u8], value: &[u8]) -> bool {
    let Ok(proof) =
        Proof::<mmr::Family, Digest>::decode_cfg(Copying(proof), &MAX_PROOF_DIGESTS_PER_ELEMENT)
    else {
        return false;
    };
    proof.verify_range_inclusion(
        &Tree::new(),
        Location::new(location),
        [update(key, value)],
        &Digest(*root),
    )
}

#[cfg(test)]
mod tests;
