//! A chain's frames and blocks without the kernel: how a frame is signed and checked, how a block
//! is laid out and whether one carries a frame, so a client refuses what no node would take, and what
//! a finalized one is to whoever reads it.
pub mod block;
pub mod finalized;
pub mod frame;

use abi::{BLOCK_BYTES, Refusal, reason};
use bytes::Bytes;

use block::Block;
use frame::{Body, Checked};

pub fn admissible(frame: impl Into<Bytes>, network: &[u8]) -> Result<Checked, Refusal> {
    let frame = frame.into();
    carried_whole(&frame)?;
    frame::check(frame, network)
}

pub fn played(body: Body, network: &[u8]) -> Result<Checked, Refusal> {
    let checked = frame::unproven(body, network)?;
    carried_whole(checked.frame())?;
    Ok(checked)
}

fn carried_whole(frame: &[u8]) -> Result<(), Refusal> {
    if Block::carries(frame) {
        return Ok(());
    }
    let sentence = format!(
        "the frame is {} bytes and a block carries at most {BLOCK_BYTES}",
        frame.len()
    );
    Err(Refusal::new(reason::CAPACITY, sentence))
}
