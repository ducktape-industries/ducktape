//! Bytes larger than one blob, kept as parts: each a blob of kind [`KIND`] and [`SIZE`] bytes but
//! the last, listed in order by an [`Object`] with their size and what its owner says of them.
use std::collections::BTreeMap;

use abi::BlobId;
use borsh::{BorshDeserialize, BorshSerialize};

pub const KIND: &str = "chunk";
pub const SIZE: u64 = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Object {
    pub size: u64,
    pub chunks: Vec<BlobId>,
    pub meta: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Piece {
    pub chunk: BlobId,
    pub within: u64,
    pub take: u64,
}

impl Object {
    pub fn pieces(&self, offset: u64, len: u64) -> Result<Vec<Piece>, u64> {
        let end = offset.saturating_add(len).min(self.size);
        let mut pieces = Vec::new();
        let mut at = offset.min(end);
        while at < end {
            let index = at / SIZE;
            let within = at % SIZE;
            let take = (end - at).min(SIZE - within);
            let chunk = *self.chunks.get(index as usize).ok_or(index)?;
            pieces.push(Piece {
                chunk,
                within,
                take,
            });
            at += take;
        }
        Ok(pieces)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_range_is_the_pieces_of_the_chunks_it_crosses() {
        let chunk = |n: u8| BlobId::Sha256([n; 32]);
        let object = Object {
            size: 2 * SIZE + 10,
            chunks: vec![chunk(1), chunk(2), chunk(3)],
            meta: BTreeMap::new(),
        };
        let piece = |n: u8, within: u64, take: u64| Piece {
            chunk: chunk(n),
            within,
            take,
        };
        assert_eq!(
            object.pieces(SIZE - 4, SIZE + 8),
            Ok(vec![
                piece(1, SIZE - 4, 4),
                piece(2, 0, SIZE),
                piece(3, 0, 4)
            ])
        );
        assert_eq!(
            object.pieces(2 * SIZE + 5, 100),
            Ok(vec![piece(3, 5, 5)]),
            "a range past the end stops at it"
        );
        assert_eq!(object.pieces(object.size, 8), Ok(Vec::new()));
        let short = Object {
            chunks: vec![chunk(1)],
            ..object
        };
        assert_eq!(
            short.pieces(SIZE, 1),
            Err(1),
            "an object lacking the part a range needs"
        );
    }
}
