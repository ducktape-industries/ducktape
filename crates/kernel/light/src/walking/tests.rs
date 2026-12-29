use abi::prove::Change;
use header_fixture::{EPOCH_LENGTH, NAME, Signed, proved, seat_keys};

use super::*;

type Set = &'static [u64];

const FIRST: Set = &[1, 2, 3, 4];
const SECOND: Set = &[3, 4, 5, 6];
const THIRD: Set = &[5, 6, 7, 8];
const LAST: Set = &[7, 8, 9, 10];

fn trusting(epoch: u64, set: Set) -> Trust {
    Trust {
        network: NAME.into(),
        epoch_length: EPOCH_LENGTH,
        epoch,
        validators: crate::seated(&seat_keys(set)).unwrap(),
    }
}

fn header(epoch: u64, set: Set) -> Header {
    proved(Signed::by(epoch, set)).header
}

fn change(epoch: u64, set: Set) -> Change {
    Change {
        epoch,
        header: header(epoch, set),
    }
}

/// Walks from `trust` over what a node that keeps `kept` answers, `page` changes at a time.
fn walked(trust: Trust, newest: Header, kept: &[Change], page: usize) -> Result<Followed, Refused> {
    let mut walk = Walk::begun(trust, newest)?;
    loop {
        let walking = match walk {
            Walk::There(followed) => return Ok(followed),
            Walk::Between(walking) => walking,
        };
        let left: Vec<Change> = kept
            .iter()
            .filter(|change| change.epoch > walking.after())
            .cloned()
            .collect();
        let more = left.len() > page;
        let changes: Vec<Change> = left.into_iter().take(page).collect();
        let last = changes.last().map(|change| change.epoch);
        let page = Changes {
            next: last.filter(|_| more),
            changes,
        };
        walk = walking.heard(&page)?;
    }
}

#[test]
fn a_trust_the_newest_block_links_to_is_there_at_once() {
    let followed = walked(trusting(3, FIRST), header(9, FIRST), &[], 8).unwrap();
    assert_eq!(followed.trust, trusting(9, FIRST));
    assert_eq!(followed.close.unwrap().epoch, 9);
}

#[test]
fn a_trust_whose_every_validator_was_replaced_follows_each_change_page_by_page() {
    let kept = [
        change(1, FIRST),
        change(5, SECOND),
        change(6, THIRD),
        change(8, LAST),
    ];
    let followed = walked(trusting(3, FIRST), header(9, LAST), &kept, 1).unwrap();
    assert_eq!(followed.trust, trusting(9, LAST));
}

#[test]
fn a_node_whose_changes_do_not_reach_back_to_the_trust_leads_it_nowhere() {
    let kept = [change(6, THIRD), change(8, LAST)];
    let refused = walked(trusting(3, FIRST), header(9, LAST), &kept, 8);
    assert!(matches!(refused, Err(Refused::Unlinked { .. })));
}

#[test]
fn a_node_behind_the_trust_leaves_it_where_it_is() {
    let followed = walked(trusting(9, LAST), header(3, FIRST), &[], 8).unwrap();
    assert_eq!(followed.trust, trusting(9, LAST));
    assert_eq!(followed.close, None);
}
