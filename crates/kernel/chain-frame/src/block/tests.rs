use abi::chain::Tip;
use abi::protocol::Beginning;
use bytes::Bytes;
use commonware_codec::{Decode as _, Encode as _, EncodeSize as _};
use commonware_cryptography::{Digestible as _, Hasher as _, Sha256};

use super::{BLOCK_BYTES, Block, Filling, Load, Settled};

const PARENT: Tip = Tip {
    height: 7,
    id: [3; 32],
};

fn sealed(frames: Vec<Vec<u8>>) -> Block {
    let mut block = Block::next(PARENT, 11, frames);
    block.settle(Settled {
        height: 6,
        root: [5; 32],
    });
    block
}

#[test]
fn a_block_digest_is_the_hash_of_its_encoding() {
    let carried = [
        vec![],
        vec![vec![1; 3]],
        vec![vec![2; 200], vec![], vec![9; 70_000]],
    ];
    for frames in carried {
        let block = sealed(frames);
        assert_eq!(block.digest(), Sha256::hash(&[&block.encode()]));
    }
}

#[test]
fn a_block_with_a_frame_of_its_own_beside_the_records_carries_more_than_records() {
    assert!(Block::next(PARENT, 11, Vec::new()).carries_only_records());
    assert!(sealed(Vec::new()).carries_only_records());
    assert!(!sealed(vec![vec![1; 3]]).carries_only_records());
}

#[test]
fn shared_frames_encode_as_owned_frames_do() {
    let block = sealed(vec![vec![4; 130], vec![], vec![8; 5]]);
    let owned: Vec<Vec<u8>> = block.frames.iter().map(|frame| frame.to_vec()).collect();
    assert_eq!(block.frames.encode(), owned.encode());
}

#[test]
fn a_block_read_from_received_bytes_shares_them() {
    let block = sealed(vec![vec![6; 4096]]);
    let received = Bytes::from(block.encode().to_vec());
    let read = Block::decode_cfg(received.clone(), &()).unwrap();
    assert_eq!(read, block);
    let shared = received.as_ptr_range().contains(&read.frames[0].as_ptr());
    assert!(shared, "the frame is a slice of the received bytes");
}

#[test]
fn a_packed_block_holds_the_frames_it_was_given() {
    let frame = Bytes::from(vec![7; 1024]);
    let block = Block::packed(PARENT, 12, [frame.clone()]);
    assert_eq!(block.frames[0].as_ptr(), frame.as_ptr());
}

#[test]
fn a_block_follows_its_parent_only_dated_no_earlier_and_within_what_a_block_carries() {
    let parent = sealed(vec![]);
    let child = |time, frames| Block::next(parent.tip(), time, frames);
    assert!(child(11, vec![]).follows(&parent), "the parent's own time");
    assert!(child(12, vec![]).follows(&parent));
    assert!(
        !child(10, vec![]).follows(&parent),
        "dated before its parent"
    );
    let fits = child(12, vec![vec![1; super::BLOCK_BYTES - 64]]);
    assert!(fits.follows(&parent));
    let over = child(12, vec![vec![1; super::BLOCK_BYTES]]);
    assert!(!over.follows(&parent), "larger than a block carries");
}

#[test]
fn the_first_protocol_is_bound_to_the_genesis_id_without_changing_old_blocks() {
    let beginning = |version, epoch_length| Beginning {
        version,
        epoch_length,
        validators: Vec::new(),
    };
    let old = Block::genesis(b"ledger", 11);
    let new = Block::founded(b"ledger", 11, &beginning(2, 9));
    assert!(old.frames.is_empty());
    assert_eq!(new.frames.len(), 1);
    assert!(Settled::read(&new.frames[0]).is_none());
    for block in [&old, &new] {
        let encoded = block.encode();
        assert_eq!(Block::decode_cfg(encoded, &()).unwrap(), *block);
    }
    let mut altered = new.clone();
    let mut bytes = altered.frames[0].to_vec();
    *bytes.last_mut().unwrap() ^= 1;
    altered.frames[0] = Bytes::from(bytes);
    for other in [
        old,
        altered,
        Block::founded(b"ledger", 11, &beginning(3, 9)),
        Block::founded(b"ledger", 11, &beginning(2, 10)),
        Block::founded(b"other", 11, &beginning(2, 9)),
        Block::founded(b"ledger", 12, &beginning(2, 9)),
    ] {
        assert_ne!(new.digest(), other.digest());
    }
}

#[test]
fn a_block_of_one_frame_weighs_at_most_what_abi_counts_for_it() {
    let widest = Tip {
        height: u64::MAX - 1,
        id: [0; 32],
    };
    let frame = BLOCK_BYTES / 2;
    let mut block = Block::next(widest, u64::MAX, vec![vec![7; frame]]);
    block.settle(Settled {
        height: u64::MAX,
        root: [0; 32],
    });
    assert_eq!(block.encode_size(), abi::chain::BLOCK_ENVELOPE + frame);
}

#[test]
fn a_block_holds_what_its_maker_lets_it_with_its_record_and_one_larger_frame_by_itself() {
    let load = Load {
        together: 1_000,
        alone: 3_000,
    };
    let frame = |bytes: usize| Bytes::from(vec![7; bytes]);
    let mut block = Block::next(PARENT, 12, Vec::new());
    let mut filling = Filling::of(&block, load);
    while filling.takes(&frame(100)) {
        block.frames.push(frame(100));
    }
    block.settle(Settled {
        height: 11,
        root: [0; 32],
    });
    assert!((900..=1_000).contains(&block.encode_size()));

    let empty = Filling::of(&Block::next(PARENT, 12, Vec::new()), load);
    assert!(!empty.clone().takes(&frame(3_000)));
    let mut by_itself = empty;
    assert!(by_itself.takes(&frame(2_000)));
    assert!(!by_itself.takes(&frame(1)));
}
