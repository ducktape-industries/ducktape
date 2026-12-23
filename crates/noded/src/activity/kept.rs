//! An activity row as the index keeps it, in types of its own: the replies are made from it, so
//! they grow without touching a row already on a disk.
use abi::{ProgramId, Refusal};
use borsh::{BorshDeserialize, BorshSerialize};
use stored::Stored;

use crate::wire::activity::Frame;

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct Acted {
    pub(super) height: u64,
    pub(super) position: u32,
    pub(super) time: u64,
    pub(super) signer: Vec<u8>,
    pub(super) target: ProgramId,
    pub(super) applied: bool,
}

#[derive(BorshSerialize, BorshDeserialize)]
pub(super) struct Refused {
    reason: String,
    sentence: String,
}

impl Stored for Acted {
    const RECORD: &'static str = "a kept activity row";
}

impl Stored for Refused {
    const RECORD: &'static str = "a kept refusal";
}

impl From<Acted> for Frame {
    fn from(acted: Acted) -> Frame {
        Frame {
            height: acted.height,
            position: acted.position,
            time: acted.time,
            signer: acted.signer,
            target: acted.target,
            applied: acted.applied,
        }
    }
}

impl From<&Refusal> for Refused {
    fn from(refusal: &Refusal) -> Refused {
        let Refusal { reason, sentence } = refusal.clone();
        Refused { reason, sentence }
    }
}

impl From<Refused> for Refusal {
    fn from(refused: Refused) -> Refusal {
        Refusal {
            reason: refused.reason,
            sentence: refused.sentence,
        }
    }
}
