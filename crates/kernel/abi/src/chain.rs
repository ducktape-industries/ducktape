//! What a chain's frames and blocks are made of, as a client reads and writes them: the tip a frame
//! anchors at, the submission it carries, and the layers and modes a node answers reads in.
use borsh::{BorshDeserialize, BorshSerialize};
use sha2::{Digest as _, Sha256};

use crate::ProgramId;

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
        Sha256::digest(crate::encode(self)).into()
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
