//! A block as history keeps it, in types of its own: the replies of the block routes are made from
//! it, so they grow without touching a row already on a disk.
use borsh::{BorshDeserialize, BorshSerialize};
use host::Tip;
use stored::Stored;

use crate::wire::{Finalized, Tx};

#[derive(BorshSerialize, BorshDeserialize)]
pub(crate) struct Summary {
    height: u64,
    id: [u8; 32],
    parent: [u8; 32],
    time: u64,
    epoch: u64,
    proposer: Option<Vec<u8>>,
    txs: Vec<Ran>,
    frames: Vec<u32>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Ran {
    hash: [u8; 32],
    signer: Vec<u8>,
    anchor: (u64, [u8; 32]),
    target: String,
    size: u32,
    payload: Option<Vec<u8>>,
    receipt: Option<Receipt>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Receipt {
    program: String,
    outcome: Outcome,
    events: Vec<Vec<u8>>,
    nested: Vec<Receipt>,
}

#[derive(BorshSerialize, BorshDeserialize)]
enum Outcome {
    Applied { output: Vec<u8> },
    Rejected { reason: String, sentence: String },
}

impl Stored for Summary {
    const RECORD: &'static str = "a kept block summary";
}

impl Summary {
    pub(crate) fn of(block: &Finalized, frames: &[u32]) -> Summary {
        let Finalized {
            height,
            id,
            parent,
            time,
            epoch,
            proposer,
            txs,
        } = block.clone();
        Summary {
            height,
            id,
            parent,
            time,
            epoch,
            proposer,
            txs: txs.into_iter().map(Ran::from).collect(),
            frames: frames.to_vec(),
        }
    }

    pub(super) fn height(&self) -> u64 {
        self.height
    }

    pub(crate) fn id(&self) -> [u8; 32] {
        self.id
    }

    pub(super) fn landed(&self) -> impl Iterator<Item = ([u8; 32], u32)> + '_ {
        (0..)
            .zip(&self.txs)
            .map(|(position, tx)| (tx.hash, position))
    }

    pub(crate) fn into_block(self) -> (Finalized, Vec<u32>) {
        let block = Finalized {
            height: self.height,
            id: self.id,
            parent: self.parent,
            time: self.time,
            epoch: self.epoch,
            proposer: self.proposer,
            txs: self.txs.into_iter().map(Tx::from).collect(),
        };
        (block, self.frames)
    }
}

impl From<Tx> for Ran {
    fn from(tx: Tx) -> Ran {
        let Tx {
            hash,
            signer,
            anchor: Tip { height, id },
            target,
            size,
            payload,
            receipt,
        } = tx;
        Ran {
            hash,
            signer,
            anchor: (height, id),
            target,
            size,
            payload,
            receipt: receipt.map(Receipt::from),
        }
    }
}

impl From<Ran> for Tx {
    fn from(ran: Ran) -> Tx {
        let (height, id) = ran.anchor;
        Tx {
            hash: ran.hash,
            signer: ran.signer,
            anchor: Tip { height, id },
            target: ran.target,
            size: ran.size,
            payload: ran.payload,
            receipt: ran.receipt.map(abi::Receipt::from),
        }
    }
}

impl From<abi::Receipt> for Receipt {
    fn from(receipt: abi::Receipt) -> Receipt {
        let abi::Receipt {
            program,
            outcome,
            events,
            nested,
        } = receipt;
        let outcome = match outcome {
            abi::Outcome::Applied { output } => Outcome::Applied { output },
            abi::Outcome::Rejected(abi::Refusal { reason, sentence }) => {
                Outcome::Rejected { reason, sentence }
            }
        };
        Receipt {
            program,
            outcome,
            events,
            nested: nested.into_iter().map(Receipt::from).collect(),
        }
    }
}

impl From<Receipt> for abi::Receipt {
    fn from(receipt: Receipt) -> abi::Receipt {
        let outcome = match receipt.outcome {
            Outcome::Applied { output } => abi::Outcome::Applied { output },
            Outcome::Rejected { reason, sentence } => {
                abi::Outcome::Rejected(abi::Refusal { reason, sentence })
            }
        };
        abi::Receipt {
            program: receipt.program,
            outcome,
            events: receipt.events,
            nested: receipt.nested.into_iter().map(abi::Receipt::from).collect(),
        }
    }
}
