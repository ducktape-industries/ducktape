use std::collections::BTreeMap;

use abi::Root;

use super::*;

const RELAY: &str = "crosspond";

fn seats(seeds: &[u8]) -> Vec<Vec<u8>> {
    seeds.iter().map(|seed| vec![*seed; 32]).collect()
}

fn newest(epoch: u64, seeds: &[u8], linked: Linked, before: Option<(u64, &[u8])>) -> Newest {
    Newest {
        epoch,
        validators: seats(seeds),
        linked,
        before: before.map(|(epoch, seeds)| (epoch, seats(seeds))),
    }
}

fn kept(epoch: u64, seeds: &[u8], linked: Linked) -> Kept {
    let programs = [host::NETWORK, RELAY];
    Kept {
        linked,
        closed: Closed {
            epoch,
            height: epoch * 4 - 1,
            roots: programs
                .iter()
                .map(|program| ((*program).to_owned(), Root([epoch as u8; 32])))
                .collect(),
            sizes: programs
                .iter()
                .map(|program| ((*program).to_owned(), epoch))
                .collect::<BTreeMap<_, _>>(),
            validators: seats(seeds),
        },
        validators_proof: StateProof {
            location: epoch,
            proof: vec![epoch as u8; 8],
        },
        block: vec![epoch as u8; 16],
        certificate: vec![epoch as u8; 8],
    }
}

fn put(history: &History, kept: &Kept) {
    let key = change_key(kept.closed.epoch);
    history.db.put(key, stored::encode(kept)).unwrap();
}

#[test]
fn the_first_close_a_node_opens_is_its_base() {
    assert_eq!(judged(None, &seats(&[1, 2])), Judged::Base);
}

#[test]
fn the_same_set_keeps_nothing_once_it_is_linked_or_the_base() {
    let base = newest(3, &[1, 2], Linked::Base, None);
    assert_eq!(judged(Some(&base), &seats(&[1, 2])), Judged::Held);
    let linked = newest(5, &[1, 2], Linked::Bridged, Some((3, &[1, 3])));
    assert_eq!(judged(Some(&linked), &seats(&[1, 2])), Judged::Held);
}

#[test]
fn another_set_is_a_change_judged_against_the_newest_kept_set() {
    let base = newest(3, &[1, 2], Linked::Base, None);
    assert_eq!(
        judged(Some(&base), &seats(&[2, 3])),
        Judged::Changed((3, seats(&[1, 2])))
    );
}

#[test]
fn an_unlinked_change_is_tried_again_against_the_set_before_it() {
    let unlinked = newest(5, &[2, 3], Linked::Unlinked, Some((3, &[1, 2])));
    assert_eq!(
        judged(Some(&unlinked), &seats(&[2, 3])),
        Judged::Unlinked {
            from: (3, seats(&[1, 2])),
            kept: 5,
        }
    );
}

#[test]
fn changes_read_in_epoch_order_a_bounded_page_at_a_time_and_survive_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let history = History::open(dir.path()).unwrap();
    put(&history, &kept(2, &[1, 2], Linked::Base));
    put(&history, &kept(5, &[2, 3], Linked::Bridged));
    put(&history, &kept(9, &[4, 5], Linked::Unlinked));
    let first = history.page(RELAY, None, 2).unwrap().unwrap();
    let epochs: Vec<u64> = first.changes.iter().map(|change| change.epoch).collect();
    assert_eq!(epochs, vec![2, 5]);
    assert_eq!(first.next, Some(5));
    let header = &first.changes[1].header;
    assert_eq!(header.validators, seats(&[2, 3]));
    assert_eq!(header.block, vec![5; 16]);
    let opened: Vec<&str> = header
        .roots
        .iter()
        .map(|(_, root)| root.program.as_str())
        .collect();
    assert_eq!(opened, vec![host::NETWORK, RELAY]);
    let rest = history.page(RELAY, first.next, 2).unwrap().unwrap();
    let epochs: Vec<u64> = rest.changes.iter().map(|change| change.epoch).collect();
    assert_eq!(epochs, vec![9]);
    assert_eq!(rest.next, None);
    let unknown = history.page("elsewhere", None, 2).unwrap();
    let unrooted = matches!(unknown, Err(Unbuilt::Unrooted(7, _)));
    assert!(unrooted, "{unknown:?}");
    history.close().unwrap();
    drop(history);
    let reopened = History::open(dir.path()).unwrap();
    assert_eq!(
        reopened.changed.load_full().as_deref(),
        Some(&newest(9, &[4, 5], Linked::Unlinked, Some((5, &[2, 3]))))
    );
}

#[test]
fn an_old_set_change_reads_whole_when_the_node_opens() {
    use crate::history::layout_1;
    let dir = tempfile::tempdir().unwrap();
    let history = layout_1::written_by_an_earlier_release(dir.path(), layout_1::HISTORY);
    let change = Kept {
        linked: Linked::Bridged,
        closed: layout_1::closed(),
        validators_proof: StateProof {
            location: 6,
            proof: vec![6; 4],
        },
        block: vec![7],
        certificate: vec![1, 2],
    };
    let row = history.db.get(&change_key(2)).unwrap().unwrap();
    assert_eq!(stored::decode(&row), Ok(change));
    let read = history.changed.load_full();
    assert_eq!(
        read.as_deref(),
        Some(&newest(2, &[8], Linked::Bridged, None))
    );
}
