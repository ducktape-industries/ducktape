use abi::chain::Tip;
use abi::protocol::Beginning;
use bytes::Bytes;
use commonware_codec::varint::UInt;
use commonware_codec::{
    Copying, Decode as _, Encode as _, EncodeSize as _, RangeCfg, Read as _, ReadExt as _,
};
use commonware_cryptography::{Digestible as _, Hasher as _, Sha256};

use super::{BLOCK_BYTES, Block, Digest, Form, Settled};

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
        assert_eq!(block.heading(), block.encode());
    }
}

fn headed(frames: Vec<Vec<u8>>) -> Block {
    Block {
        form: Form::Headed,
        ..sealed(frames)
    }
}

fn read(bytes: &[u8]) -> Option<Block> {
    Block::decode_cfg(Copying(bytes), &()).ok()
}

#[test]
fn a_block_of_each_form_keeps_the_id_and_the_heading_it_was_given() {
    let frames = || vec![vec![1; 3], vec![2; 200], Vec::new()];
    assert_eq!(
        abi::hex(&sealed(frames()).digest().0),
        "9033e56f5f8d6da2a4a985b8c43d54641d8568176aa6df4c13846f75ce2366c3"
    );
    let heading = [
        "0803030303030303030303030303030303030303030303030303030303030303030b02",
        "39ff6475636b746170653a736574746c6564",
        "ffffffffffffffff",
        "7984b956a2567222f5ec147766178d7841f207ca8e808985f81a289cde5b97a6",
        "39ff6475636b746170653a736574746c6564",
        "0600000000000000",
        "0505050505050505050505050505050505050505050505050505050505050505",
    ];
    assert_eq!(abi::hex(&headed(frames()).heading()), heading.concat());
    assert_eq!(
        abi::hex(&headed(frames()).digest().0),
        "bda651f95e426fa5423c572b76e33673fc3215c2430c5592db573cc48fb2d8fc"
    );
}

#[test]
fn a_heading_is_as_long_for_a_full_block_as_for_an_empty_one() {
    let length = |frames| headed(frames).heading().len();
    let empty = length(Vec::new());
    assert_eq!(length(vec![vec![1; BLOCK_BYTES - 128]]), empty);
    assert_eq!(length(vec![Vec::new(); 5_000]), empty);
}

#[test]
fn a_headed_blocks_id_moves_with_every_frame_and_with_their_order() {
    let id = |frames| headed(frames).digest();
    let (one, two, three) = (vec![1; 40], vec![2; 40], vec![3; 40]);
    let given = id(vec![one.clone(), two.clone(), three.clone()]);
    let others = [
        vec![one.clone(), two.clone(), vec![4; 40]],
        vec![one.clone(), two.clone()],
        vec![two.clone(), one.clone(), three.clone()],
        vec![one.clone(), two.clone(), three.clone(), three.clone()],
        vec![one.clone(), [two.clone(), three.clone()].concat()],
        vec![one.clone(), two.clone(), three.clone(), Vec::new()],
    ];
    for other in others {
        assert_ne!(id(other), given);
    }
    let unsettled = Block {
        form: Form::Headed,
        ..Block::next(PARENT, 11, vec![one, two, three])
    };
    assert_ne!(unsettled.digest(), given);
}

#[test]
fn a_record_anywhere_but_last_is_of_the_body() {
    let record = Settled {
        height: 5,
        root: [6; 32],
    };
    let first = headed(vec![record.frame()]);
    assert_eq!(first.records().count(), 2);
    assert_ne!(first.digest(), headed(Vec::new()).digest());
    let mut last_is_no_record = headed(Vec::new());
    last_is_no_record.frames.push(Bytes::from(vec![1; 3]));
    assert_ne!(
        last_is_no_record.digest(),
        headed(vec![vec![1; 3]]).digest()
    );
}

#[test]
fn a_block_of_either_form_reads_back_as_it_was_whatever_its_height() {
    for height in [1, 127, 128, 129, 1 << 14, 1 << 35, u64::MAX] {
        for form in [Form::Whole, Form::Headed] {
            let block = Block {
                form,
                height,
                ..sealed(vec![vec![7; 300], Vec::new()])
            };
            let bytes = block.encode();
            assert_eq!(bytes.len(), block.encode_size());
            assert_eq!(read(&bytes), Some(block));
        }
    }
}

#[test]
fn a_heading_never_reads_as_a_block_though_it_has_the_blocks_id() {
    let block = headed(vec![vec![1; 3]]);
    assert_eq!(Sha256::hash(&[&block.heading()]), block.digest());
    assert_eq!(read(&block.heading()), None);
}

/// The block a build from before `Form::Headed` reads in these bytes, whose id there is its digest.
fn read_by_an_older_build(bytes: &[u8]) -> Block {
    let reader = &mut Copying(bytes);
    let unbounded = RangeCfg::from(0..=usize::MAX);
    Block {
        form: Form::Whole,
        height: UInt::read(reader).unwrap().into(),
        parent: Digest::read(reader).unwrap(),
        time: UInt::read(reader).unwrap().into(),
        frames: Vec::read_cfg(reader, &(unbounded, unbounded)).unwrap(),
    }
}

#[test]
fn an_older_build_reads_a_headed_block_as_one_of_its_own_nobody_asks_it_for() {
    let block = headed(vec![vec![1; 3], Vec::new()]);
    let read = read_by_an_older_build(&block.encode());
    assert_eq!(read.encode(), block.encode());
    let mark = [
        "ff6475636b746170653a736574746c6564",
        "ffffffffffffffff",
        "6475636b746170653a686561646564",
        "0000000000000000000000000000000000",
    ];
    assert_eq!(abi::hex(&read.frames[0]), mark.concat());
    assert_eq!((read.height, read.parent), (block.height, block.parent));
    assert_ne!(read.digest(), block.digest());
}

#[test]
fn a_headed_block_carries_as_much_as_a_whole_one() {
    let parent = sealed(Vec::new());
    let frame = vec![1; BLOCK_BYTES - sealed(vec![Vec::new()]).encode_size() - 3];
    for (length, carried) in [(frame.len(), true), (frame.len() + 1, false)] {
        for form in [Form::Whole, Form::Headed] {
            let mut block = Block::next(parent.tip(), 11, vec![vec![1; length]]);
            block.settle(Settled {
                height: 6,
                root: [5; 32],
            });
            block.form = form;
            assert_eq!(block.follows(&parent), carried, "{form:?} {length}");
        }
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
