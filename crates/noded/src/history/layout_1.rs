//! A store and a workspace whose records are in their first layout, as an earlier release wrote
//! them: the files beside this one hold those bytes and are never written again.
use std::collections::BTreeMap;
use std::path::Path;

use abi::{Outcome, Refusal, Root};
use consensus::Anchor;
use node::Block;

use super::*;
use crate::crosspond::{Closed, Closes, Opened};
use crate::wire::{Finalized, Tx};
use crate::{Descriptor, Stamp, Workspace};

pub(super) const HISTORY: &str = include_str!("layout_1/history.rows");
const WORKSPACE: &str = include_str!("layout_1/workspace.rows");

pub(super) fn written_by_an_earlier_release(dir: &Path, rows: &str) -> History {
    let history = History::open(dir).unwrap();
    for row in rows.lines() {
        let (key, value) = row.split_once(' ').unwrap();
        let [key, value] = [key, value].map(|text| hex::decode(text).unwrap());
        history.db.put(key, value).unwrap();
    }
    drop(history);
    History::open(dir).unwrap()
}

fn tx(hash: u8, receipt: Option<abi::Receipt>) -> Tx {
    Tx {
        hash: [hash; 32],
        signer: vec![2; 32],
        anchor: host::Tip {
            height: 5,
            id: [3; 32],
        },
        target: "chat".into(),
        size: 3,
        payload: None,
        receipt,
    }
}

fn block() -> Finalized {
    let refused = abi::Receipt {
        program: "files".into(),
        outcome: Outcome::Rejected(Refusal::new("not_found", "no such file")),
        events: Vec::new(),
        nested: Vec::new(),
    };
    let applied = abi::Receipt {
        program: "chat".into(),
        outcome: Outcome::Applied { output: vec![4] },
        events: vec![vec![5, 6]],
        nested: vec![refused],
    };
    Finalized {
        height: 7,
        id: [7; 32],
        parent: [6; 32],
        time: 1007,
        epoch: 1,
        proposer: Some(vec![9; 32]),
        txs: vec![tx(1, Some(applied)), tx(2, None)],
    }
}

pub(super) fn closed() -> Closed {
    Closed {
        epoch: 2,
        height: 7,
        roots: vec![("crosspond".into(), Root([7; 32]))],
        sizes: BTreeMap::from([("crosspond".to_owned(), 21)]),
        validators: vec![vec![8; 32]],
    }
}

#[test]
fn an_old_block_summary_reads_whole_and_is_let_go_by_a_new_block() {
    let dir = tempfile::tempdir().unwrap();
    let history = written_by_an_earlier_release(dir.path(), HISTORY);
    assert_eq!(history.span(), Some((7, 8)));
    let (read, frames) = history.summary(7).unwrap().unwrap().into_block();
    assert_eq!((read, frames), (block(), vec![0, 2]));
    assert_eq!(history.place([2; 32]).unwrap(), Some((7, 1)));
    let height = 7 + WINDOW + 1;
    let next = Finalized {
        height,
        id: [10; 32],
        txs: Vec::new(),
        ..block()
    };
    let row = Row {
        summary: Summary::of(&next, &[]),
        payloads: Vec::new(),
    };
    history.keep(row).unwrap();
    assert!(history.summary(7).unwrap().is_none());
    assert_eq!(history.place([2; 32]).unwrap(), None);
    assert_eq!(history.payload(7, 1).unwrap(), None);
    assert_eq!(history.span(), Some((height, height)));
}

#[test]
fn old_closes_and_openings_read_when_the_node_opens() {
    let dir = tempfile::tempdir().unwrap();
    let history = written_by_an_earlier_release(dir.path(), HISTORY);
    let closes = Closes::<()>::load(history.clone(), std::num::NonZeroUsize::MIN).unwrap();
    assert_eq!(closes.at(7).as_deref(), Some(&closed()));
    let opened = Opened {
        height: 7,
        block: vec![7],
        certificate: vec![1, 2],
    };
    assert_eq!(closes.opening(7).as_deref(), Some(&opened));
}

#[test]
fn an_old_workspace_s_records_read() {
    let dir = tempfile::tempdir().unwrap();
    for (name, record) in WORKSPACE.lines().map(|line| line.split_once(' ').unwrap()) {
        std::fs::write(dir.path().join(name), hex::decode(record).unwrap()).unwrap();
    }
    let workspace = Workspace::at(dir.path());
    let descriptor = Descriptor {
        network: "sample".into(),
        time: 5,
        block_time_ms: 1000,
    };
    assert_eq!(workspace.descriptor().unwrap(), descriptor);
    let stamp = Stamp {
        contract: 3,
        from: 4,
    };
    assert_eq!(workspace.stamped().unwrap(), stamp);
    let genesis = Anchor::Genesis(Block::genesis(b"sample", 5));
    assert_eq!(workspace.anchor::<Anchor>().unwrap(), genesis);
}
