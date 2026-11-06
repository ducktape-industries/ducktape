use abi::BlobHeader;

use super::{Counted, HoldingKey, Holdings};
use crate::namespace::{self, Change, Roster};

fn roster(changes: Vec<(&str, Change)>) -> Vec<u8> {
    let mut row = None;
    for (program, change) in changes {
        row = match namespace::changed(row.as_deref(), program, change).unwrap() {
            Roster::Unchanged => row,
            Roster::Written(value) => Some(value),
            Roster::Dropped => None,
        };
    }
    row.expect("someone holds it")
}

fn header(kind: &str, len: u64) -> Option<BlobHeader> {
    Some(BlobHeader {
        kind: kind.into(),
        len,
    })
}

fn key(holder: Option<&str>, kind: &str, alone: bool, on_lines: bool) -> HoldingKey {
    HoldingKey {
        holder: holder.map(str::to_owned),
        kind: kind.into(),
        alone,
        on_lines,
    }
}

#[test]
fn each_holder_counts_what_it_holds_and_alone_what_no_one_else_does() {
    let mut holdings = Holdings::default();
    let only_harness = roster(vec![("harness", Change::Alone)]);
    holdings.count(header("chunk", 10), &only_harness).unwrap();
    let shared = roster(vec![
        ("harness", Change::Alone),
        ("files", Change::List),
        ("files", Change::List),
    ]);
    holdings.count(header("chunk", 7), &shared).unwrap();
    holdings.count(header("part", 5), &[]).unwrap();
    holdings.count(None, &only_harness).unwrap();
    assert_eq!(
        (
            holdings.named_blobs,
            holdings.named_bytes,
            holdings.absent_blobs
        ),
        (3, 22, 1)
    );
    let groups: Vec<(HoldingKey, Counted)> = holdings.groups.into_iter().collect();
    let counted = |blobs, bytes, sole_blobs, sole_bytes| Counted {
        blobs,
        bytes,
        sole_blobs,
        sole_bytes,
    };
    assert_eq!(
        groups,
        vec![
            (key(None, "part", false, false), counted(1, 5, 1, 5)),
            (
                key(Some("files"), "chunk", false, true),
                counted(1, 7, 0, 0)
            ),
            (
                key(Some("harness"), "chunk", true, false),
                counted(2, 17, 1, 10)
            ),
        ]
    );
}
