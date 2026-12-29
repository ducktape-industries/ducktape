use abi::chain::Tip;
use abi::prove::RESERVED;
use chain_frame::block::{Block, Settled};

use super::{Opening, Unopened};

const FIRST: u64 = 64;

fn held() -> Settled {
    Settled {
        height: FIRST - 1,
        root: [7; 32],
    }
}

fn opening() -> Opening {
    Opening {
        first: FIRST,
        settled: Some(held()),
    }
}

fn block(height: u64, frames: Vec<Vec<u8>>) -> Block {
    let parent = Tip {
        height: height - 1,
        id: [0; 32],
    };
    Block::next(parent, 0, frames)
}

fn sealed(height: u64, records: &[Settled]) -> Block {
    let mut block = block(height, vec![vec![1]]);
    for record in records {
        block.settle(*record);
    }
    block
}

fn at(height: u64) -> Settled {
    Settled {
        height,
        root: [9; 32],
    }
}

#[test]
fn an_opening_whose_last_frame_is_the_held_record_is_admitted() {
    assert_eq!(opening().admits(&sealed(FIRST, &[held()])), Ok(None));
}

#[test]
fn a_block_past_the_opening_is_admitted_with_no_record() {
    assert_eq!(opening().admits(&block(FIRST + 1, Vec::new())), Ok(None));
}

#[test]
fn a_block_past_the_opening_hands_its_record_to_the_applied_root_check() {
    for height in [FIRST - 1, FIRST, FIRST + 4] {
        assert_eq!(
            opening().admits(&sealed(FIRST + 5, &[at(height)])),
            Ok(Some(at(height)))
        );
    }
}

#[test]
fn a_block_past_the_opening_settling_below_the_floor_or_not_before_it_is_refused() {
    for height in [FIRST - 2, FIRST + 5, FIRST + 6] {
        assert_eq!(
            opening().admits(&sealed(FIRST + 5, &[at(height)])),
            Err(Unopened::Stray)
        );
    }
}

#[test]
fn a_block_past_the_opening_with_two_records_or_one_not_last_is_refused() {
    assert_eq!(
        opening().admits(&sealed(FIRST + 5, &[at(FIRST), at(FIRST + 1)])),
        Err(Unopened::Doubled)
    );
    let misplaced = block(FIRST + 5, vec![at(FIRST).frame(), vec![1]]);
    assert_eq!(opening().admits(&misplaced), Err(Unopened::Misplaced));
}

#[test]
fn the_proposer_stamps_an_applied_height_past_the_opening_from_the_floor_up_to_its_parent() {
    assert_eq!(opening().stamps(FIRST, at(FIRST - 1)), None);
    assert_eq!(
        opening().stamps(FIRST + 1, at(FIRST - 1)),
        Some(at(FIRST - 1))
    );
    assert_eq!(
        opening().stamps(FIRST + 5, at(FIRST + 4)),
        Some(at(FIRST + 4))
    );
    assert_eq!(opening().stamps(FIRST + 5, at(FIRST + 5)), None);
    assert_eq!(opening().stamps(FIRST + 5, at(FIRST - 2)), None);
    let unheld = Opening {
        settled: None,
        ..opening()
    };
    assert_eq!(unheld.stamps(FIRST + 5, at(FIRST + 4)), None);
}

#[test]
fn an_opening_with_no_record_is_refused_whatever_the_node_holds() {
    let unheld = Opening {
        settled: None,
        ..opening()
    };
    for opening in [opening(), unheld] {
        let bare = opening.admits(&block(FIRST, Vec::new()));
        assert_eq!(bare, Err(Unopened::Missing));
    }
}

#[test]
fn an_opening_carrying_two_records_is_refused() {
    assert_eq!(
        opening().admits(&sealed(FIRST, &[held(), held()])),
        Err(Unopened::Doubled)
    );
}

#[test]
fn an_opening_whose_record_is_not_its_last_frame_is_refused() {
    let block = block(FIRST, vec![held().frame(), vec![1]]);
    assert_eq!(opening().admits(&block), Err(Unopened::Misplaced));
}

#[test]
fn no_block_that_would_read_as_a_heading_or_a_headed_block_is_admitted() {
    let rests = [
        vec![],
        vec![vec![1]],
        vec![held().frame()],
        vec![vec![1], held().frame()],
    ];
    for root in [[0; 32], [9; 32]] {
        let line = Settled {
            height: RESERVED,
            root,
        }
        .frame();
        for rest in &rests {
            let frames = [vec![line.clone()], rest.clone()].concat();
            for height in [FIRST, FIRST + 1] {
                let admitted = opening().admits(&block(height, frames.clone()));
                assert!(admitted.is_err(), "{height} {frames:?}");
            }
        }
    }
}

#[test]
fn an_opening_is_refused_by_a_node_that_holds_no_root_for_it() {
    let unheld = Opening {
        settled: None,
        ..opening()
    };
    assert_eq!(
        unheld.admits(&sealed(FIRST, &[held()])),
        Err(Unopened::Unsettled)
    );
}

#[test]
fn an_opening_naming_another_root_or_height_is_refused() {
    let root = Settled {
        root: [8; 32],
        ..held()
    };
    let height = Settled {
        height: FIRST - 2,
        ..held()
    };
    assert_eq!(
        opening().admits(&sealed(FIRST, &[root])),
        Err(Unopened::Wrong)
    );
    assert_eq!(
        opening().admits(&sealed(FIRST, &[height])),
        Err(Unopened::Wrong)
    );
}
