//! What a run on the bounded engine pays, in fuel, for what it makes the host do. One fuel stands
//! for about a nanosecond of a node's work, which is about what one instruction takes.
use abi::{CryptoOp, HostOp, Scheme};

const CALL: u64 = 2_000;
const BYTE_GIVEN: u64 = 10;
const BYTE_ANSWERED: u64 = 1;
const BYTES_MOVED: u64 = 16;
pub const INSTANCE: u64 = 100_000;
pub const ROW_READ: u64 = 10_000;
const ROW_SCANNED: u64 = 2_000;
pub const ROW_WRITTEN: u64 = 100_000;
pub const RELEASED: u64 = ROW_SCANNED + 3 * ROW_WRITTEN;
pub const BLOB_FRAME_READ: u64 = 2_000_000;
const BLOB_PIECE_OPENED: u64 = 50_000;
const CODE_BYTE_COMPILED: u64 = 1_000;
const MESSAGE: u64 = 20_000;

pub(crate) fn asked(bytes: u32) -> u64 {
    CALL + BYTE_GIVEN * u64::from(bytes)
}

pub(crate) fn answered(bytes: usize) -> u64 {
    BYTE_ANSWERED * bytes as u64
}

pub fn scanned(key: &[u8], value: &[u8]) -> u64 {
    ROW_SCANNED + BYTE_ANSWERED * (key.len() + value.len()) as u64
}

pub fn frames_read(frames: u64) -> u64 {
    BLOB_FRAME_READ.saturating_mul(frames)
}

pub fn decoded(pieces: u64, bytes: u64, frame_bytes: u64) -> u64 {
    let of_a_whole_frame = BLOB_FRAME_READ - BLOB_PIECE_OPENED;
    let by_bytes = of_a_whole_frame.saturating_mul(bytes) / frame_bytes;
    BLOB_PIECE_OPENED
        .saturating_mul(pieces)
        .saturating_add(by_bytes)
}

pub fn compiled(code_bytes: u64) -> u64 {
    CODE_BYTE_COMPILED.saturating_mul(code_bytes)
}

pub fn moved(bytes: u64) -> u64 {
    bytes / BYTES_MOVED
}

pub fn kept(bytes: u64) -> u64 {
    BYTE_GIVEN.saturating_mul(bytes)
}

pub(crate) fn of(op: &HostOp) -> u64 {
    match op {
        HostOp::Get(_)
        | HostOp::CommittedGet(_)
        | HostOp::Scan(_)
        | HostOp::CommittedScan(_)
        | HostOp::Root(_)
        | HostOp::BlobGet(_)
        | HostOp::BlobStat(_)
        | HostOp::BlobRead { .. }
        | HostOp::Resume { .. }
        | HostOp::Replay(_)
        | HostOp::BlobStowed(_)
        | HostOp::BlobStowage
        | HostOp::BlobReaders => ROW_READ,
        HostOp::Set { .. }
        | HostOp::SetOwned { .. }
        | HostOp::Delete(_)
        | HostOp::BlobUnread { .. } => ROW_WRITTEN,
        HostOp::BlobStow { blobs } => (ROW_READ + ROW_WRITTEN).saturating_mul(blobs.len() as u64),
        HostOp::BlobPutAlone { .. }
        | HostOp::BlobPut { .. }
        | HostOp::BlobHold { .. }
        | HostOp::BlobRelease(_)
        | HostOp::BlobReleaseLines { .. } => 3 * ROW_WRITTEN,
        HostOp::Emit(_) => MESSAGE,
        HostOp::Await { .. } | HostOp::Carry { .. } => MESSAGE + ROW_WRITTEN,
        HostOp::Crypto(CryptoOp::Verify { scheme, .. }) => verified(*scheme),
        HostOp::Crypto(CryptoOp::Sha256(_))
        | HostOp::Query { .. }
        | HostOp::Resource { .. }
        | HostOp::Event(_)
        | HostOp::Output(_)
        | HostOp::Respond(_)
        | HostOp::Defer
        | HostOp::Client => 0,
    }
}

fn verified(scheme: Scheme) -> u64 {
    match scheme {
        Scheme::Ed25519 => 100_000,
        Scheme::Secp256k1 => 200_000,
        Scheme::Secp256r1 => 400_000,
        Scheme::Bls12381 => 3_000_000,
        Scheme::MlDsa65 => 400_000,
        Scheme::SlhDsaSha2_192s => 3_000_000,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: u64 = 1 << 20;

    #[test]
    fn a_full_piece_costs_what_a_frame_did_and_a_small_one_little_more_than_its_opening() {
        assert_eq!(decoded(3, 3 * FRAME, FRAME), frames_read(3));
        assert_eq!(decoded(0, 0, FRAME), 0);
        let commit = decoded(1, 300, FRAME);
        assert!((BLOB_PIECE_OPENED..BLOB_PIECE_OPENED + ROW_READ).contains(&commit));
    }
}
