//! The settled network root: a binary Merkle tree over each program's root and log size in program
//! order, so a header opens only the programs its reader asks for and shows the rest as hashes.
use abi::{ProgramRoot, Root};
use commonware_codec::{Copying, Decode as _, Encode as _};
use commonware_cryptography::sha256::Digest;
use commonware_cryptography::{Hasher as _, Sha256};
use commonware_storage::bmt::{Builder, Proof, Tree};

pub type Opened = Vec<(u32, ProgramRoot)>;

fn leaf(program: &ProgramRoot) -> Digest {
    Sha256::hash(&[abi::encode(program).as_slice()])
}

fn tree(programs: &[ProgramRoot]) -> Tree<Digest> {
    let mut builder = Builder::<Sha256>::new(programs.len());
    for program in programs {
        builder.add(&leaf(program));
    }
    builder.build()
}

pub fn root(programs: &[ProgramRoot]) -> Root {
    Root(tree(programs).root().0)
}

pub fn open(programs: &[ProgramRoot], names: &[&str]) -> Option<(Opened, Vec<u8>)> {
    let mut wanted = names.to_vec();
    wanted.sort_unstable();
    wanted.dedup();
    let opened: Opened = programs
        .iter()
        .enumerate()
        .filter(|(_, program)| wanted.contains(&program.program.as_str()))
        .map(|(position, program)| Some((u32::try_from(position).ok()?, program.clone())))
        .collect::<Option<_>>()?;
    if opened.len() != wanted.len() {
        return None;
    }
    let proof = tree(programs)
        .multi_proof(opened.iter().map(|(position, _)| *position))
        .ok()?;
    Some((opened, proof.encode().to_vec()))
}

pub fn holds(root: &[u8; 32], opened: &[(u32, ProgramRoot)], proof: &[u8]) -> bool {
    let Ok(proof) = Proof::<Digest>::decode_cfg(Copying(proof), &opened.len()) else {
        return false;
    };
    let elements: Vec<(u32, Digest)> = opened
        .iter()
        .map(|(position, program)| (*position, leaf(program)))
        .collect();
    proof
        .verify_multi_inclusion::<Sha256>(&elements, &Digest(*root))
        .is_ok()
}
