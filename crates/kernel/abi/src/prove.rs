//! What a node answers at `/v1/prove`: the rows a reader asks of one program, each proven or not
//! under the header of the newest close the node holds, and at `/v1/prove/changes` the header of
//! each validator-set change it kept. light checks them; a relay carries them.
use crate::chain::{DIGEST, WIDEST_VARINT, varint_len};
use crate::{BorshDeserialize, BorshSchema, BorshSerialize, ProgramId, ProgramRoot, Scan};

pub const NETWORK: &str = "$network";

pub const SETTLED: &[u8] = b"\xffducktape:settled";

/// The height of the settled records that are no block's own: a heading's first line, whose root is
/// the one of the block's frames, and the mark a headed block is written with. It is reserved
/// because no validator of any version votes for a block that holds a record of a height above the
/// block's.
pub const RESERVED: u64 = u64::MAX;

const VALIDATORS: &str = "validators/";

pub fn validators_key(epoch: u64) -> Vec<u8> {
    format!("{VALIDATORS}{epoch}").into_bytes()
}

pub fn scans_validators_alone(scan: &Scan) -> bool {
    let rows = Scan::prefix(VALIDATORS);
    let ends_within = scan.hi.is_some() && scan.hi <= rows.hi;
    scan.lo >= rows.lo && ends_within
}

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

pub const OP_PROOF_DIGESTS: usize = 122;
pub const OP_PROOF_LEAVES: u64 = 1 << 62;
pub const LONGEST_OP_PROOF: usize = varint_len(OP_PROOF_LEAVES)
    + WIDEST_VARINT
    + varint_len(OP_PROOF_DIGESTS as u64)
    + OP_PROOF_DIGESTS * DIGEST;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct StateProof {
    pub location: u64,
    pub proof: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub enum CertificateKind {
    /// Ed25519 signatures over `<network>_FINALIZE`, as a simplex finalization certificate.
    Ed25519SimplexFinalize = 0,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Header {
    pub kind: CertificateKind,
    /// The bytes the certificate's payload is the digest of: a block whole, or its heading.
    pub block: Vec<u8>,
    pub certificate: Vec<u8>,
    pub roots: Vec<(u32, ProgramRoot)>,
    pub roots_proof: Vec<u8>,
    pub validators: Vec<Vec<u8>>,
    pub validators_proof: StateProof,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ProveChanges {
    pub program: ProgramId,
    pub after: Option<u64>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Change {
    pub epoch: u64,
    pub header: Header,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Changes {
    pub changes: Vec<Change>,
    pub next: Option<u64>,
}
