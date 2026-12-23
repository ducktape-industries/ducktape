//! What a chain's frames and blocks are made of, as a client reads and writes them: the signed frame,
//! the tip it anchors at, the submission it carries, and the layers and modes a node answers reads in.
use borsh::{BorshDeserialize, BorshSerialize};
use sha2::{Digest as _, Sha256};

use crate::{BLOCK_BYTES, ProgramId, Refusal, Scheme, reason};

pub const ANCHOR_WINDOW: u64 = 256;
pub const RECENT: &str = "$recent";

pub type BlockId = [u8; 32];
pub type SubmissionId = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Tip {
    pub height: u64,
    pub id: BlockId,
}

impl Tip {
    pub fn anchors(&self, height: u64) -> bool {
        self.height < height && height - self.height <= ANCHOR_WINDOW
    }

    pub fn until(&self) -> u64 {
        self.height.saturating_add(ANCHOR_WINDOW)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Submission {
    pub signer: Vec<u8>,
    pub anchor: Tip,
    pub salt: Option<u64>,
    pub target: ProgramId,
    pub payload: Vec<u8>,
    pub client: Option<String>,
}

impl Submission {
    pub fn id(&self) -> SubmissionId {
        let mut hasher = Sha256::new();
        borsh::to_writer(&mut hasher, self).expect("hashing an in-memory value cannot fail");
        hasher.finalize().into()
    }
}

pub const FRAME_NAMESPACE: &[u8] = b"ducktape:frame";
pub const QUERY_NAMESPACE: &[u8] = b"ducktape:query";
pub const FORWARD_NAMESPACE: &[u8] = b"ducktape:forward";
pub const HOLD_NAMESPACE: &[u8] = b"ducktape:blobs-hold";
pub const EGRESS_READ_NAMESPACE: &[u8] = b"ducktape:egress-read";
pub const READ_NAMESPACE: &[u8] = b"ducktape:read";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Body {
    pub scheme: Scheme,
    pub signer: Vec<u8>,
    pub network: Vec<u8>,
    pub anchor: Tip,
    pub salt: Option<u64>,
    pub target: ProgramId,
    pub payload: Vec<u8>,
    pub client: Option<String>,
}

impl Body {
    pub fn preimage(&self) -> Vec<u8> {
        crate::encode(self)
    }

    pub fn submission(&self) -> Submission {
        self.clone().into_submission()
    }

    pub fn into_submission(self) -> Submission {
        Submission {
            signer: self.signer,
            anchor: self.anchor,
            salt: self.salt,
            target: self.target,
            payload: self.payload,
            client: self.client,
        }
    }

    pub fn id(&self) -> SubmissionId {
        self.submission().id()
    }

    pub fn until(&self) -> u64 {
        self.anchor.until()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Frame {
    pub body: Body,
    pub proof: Vec<u8>,
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        crate::encode(self)
    }

    pub fn decode(bytes: &[u8]) -> Result<Frame, Refusal> {
        crate::decode(bytes)
    }

    /// The key an encoded frame says signed it and that key's scheme, which only its proof bears out.
    pub fn signer(mut bytes: &[u8]) -> Result<(Scheme, Vec<u8>), Refusal> {
        let read = <(Scheme, Vec<u8>)>::deserialize(&mut bytes);
        read.map_err(|error| Refusal::new(reason::PROTOCOL, error.to_string()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Layer {
    Confirmed,
    Preconfirmed,
    Flushed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Preconfirm {
    Off,
    On,
}

pub const BORSH_U64: usize = 8;
pub const BORSH_LENGTH: usize = 4;
pub const BORSH_TAG: usize = 1;
pub const DIGEST: usize = 32;
pub const WIDEST_VARINT: usize = varint_len(u64::MAX);
pub const NODE_KEY: usize = 32;
pub const NODE_SIGNATURE: usize = 64;
pub const PROGRAM_ID: usize = 64;

pub const SETTLED_TAG: usize = crate::prove::SETTLED.len();
pub const SETTLED_FRAME: usize = SETTLED_TAG + BORSH_U64 + DIGEST;
pub const BLOCK_FRAMES: u64 = 2;
pub const BLOCK_ENVELOPE: usize = WIDEST_VARINT
    + DIGEST
    + WIDEST_VARINT
    + varint_len(BLOCK_FRAMES)
    + varint_len(SETTLED_FRAME as u64)
    + SETTLED_FRAME
    + varint_len(BLOCK_BYTES as u64);

pub const FRAME_SCHEME: usize = BORSH_TAG;
pub const FRAME_SIGNER: usize = BORSH_LENGTH + NODE_KEY;
pub const FRAME_NETWORK: usize = BORSH_LENGTH;
pub const FRAME_ANCHOR: usize = BORSH_U64 + DIGEST;
pub const FRAME_SALT: usize = BORSH_TAG;
pub const FRAME_TARGET: usize = BORSH_LENGTH;
pub const FRAME_PAYLOAD: usize = BORSH_LENGTH;
pub const FRAME_CLIENT: usize = BORSH_TAG;
pub const FRAME_PROOF: usize = BORSH_LENGTH + NODE_SIGNATURE;
pub const FRAME_ENVELOPE: usize = FRAME_SCHEME
    + FRAME_SIGNER
    + FRAME_NETWORK
    + FRAME_ANCHOR
    + FRAME_SALT
    + FRAME_TARGET
    + FRAME_PAYLOAD
    + FRAME_CLIENT
    + FRAME_PROOF;

pub const fn varint_len(value: u64) -> usize {
    let bits = (u64::BITS - value.leading_zeros()) as usize;
    match bits {
        0 => 1,
        bits => bits.div_ceil(7),
    }
}
