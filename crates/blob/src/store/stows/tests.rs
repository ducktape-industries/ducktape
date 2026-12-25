use abi::HashKind;
use abi::stowed::HeldAs;

use super::*;
use crate::id_of;

const NAS: Label = [1; 32];
const CLOUD: Label = [2; 32];

fn id(body: &str) -> BlobId {
    let framed = crate::frame("chunk", body.as_bytes()).unwrap();
    id_of(HashKind::Sha256, &framed).unwrap()
}

fn stowed(since: u64, holding: HeldAs) -> Option<Stowed> {
    Some(Stowed {
        kind: "chunk".into(),
        len: 10,
        since,
        holding,
    })
}

fn rule(listed: &[Label], copies: u32) -> Rule {
    Rule {
        listed: listed.to_vec(),
        copies,
    }
}

/// Weighs everything there is to weigh, on a node that has the bodies in `here`.
fn weighed(stows: &Stows, rule: &Rule, here: &[BlobId]) -> Vec<BlobId> {
    let mut let_go = Vec::new();
    loop {
        let mut page = stows.unweighed(1).unwrap();
        if page.rows.is_empty() {
            return let_go;
        }
        let has = |id: &BlobId| Ok(here.contains(id));
        let_go.extend(stows.weigh(&mut page, rule, has).unwrap());
        stows.weighed(&page).unwrap();
    }
}

fn kept(id: BlobId, since: u64) -> Kept {
    Kept { id, since }
}

fn amount(blobs: u64) -> Amount {
    Amount {
        blobs,
        bytes: blobs * 10,
    }
}

fn here_and_gone(stows: &Stows) -> (u64, u64) {
    let Stowage { here, gone, .. } = stows.stowage().unwrap();
    assert_eq!((here, gone), (amount(here.blobs), amount(gone.blobs)));
    (here.blobs, gone.blobs)
}

#[test]
fn a_body_is_let_go_of_once_as_many_listed_storages_as_asked_said_they_have_it() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let a = id("a");
    let blob = kept(a, 1);
    let told = [(a, stowed(1, HeldAs::Unread)), (id("b"), None)];
    stows.wrote(1, &told).unwrap();
    assert!(stows.stirred());
    assert!(!stows.stirred());
    let both = rule(&[NAS, CLOUD], 2);
    assert_eq!(weighed(&stows, &both, &[a]), Vec::new());
    for label in [NAS, CLOUD] {
        assert_eq!(stows.lacked(&label, None, 64).unwrap(), vec![blob]);
    }
    stows.said(&NAS, &[blob]).unwrap();
    assert_eq!(weighed(&stows, &both, &[a]), Vec::new(), "one of two");
    assert_eq!(stows.stowage().unwrap().here, amount(1));
    stows.said(&CLOUD, &[blob]).unwrap();
    assert_eq!(weighed(&stows, &both, &[a]), vec![a]);
    assert!(stows.let_go(&a, 1).unwrap());
    assert!(!stows.let_go(&a, 2).unwrap(), "another custody");
    stows.answered(&CLOUD, Some("no key")).unwrap();
    let stowage = stows.stowage().unwrap();
    assert_eq!((stowage.here, stowage.gone), (amount(0), amount(1)));
    let has = |label, unanswered: Option<&str>| {
        Open::of(&AtStorage {
            label,
            has: amount(1),
            unanswered: unanswered.map(str::to_owned),
        })
    };
    let told = vec![has(NAS, None), has(CLOUD, Some("no key"))];
    assert_eq!(stowage.storages, told);
    stows.answered(&CLOUD, None).unwrap();
    assert_eq!(stows.stowage().unwrap().storages[1], has(CLOUD, None));
}

#[test]
fn a_body_comes_back_where_the_network_keeps_every_body_or_a_block_reads_it() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let (a, b) = (id("a"), id("b"));
    let unread = [a, b].map(|id| (id, stowed(1, HeldAs::Unread)));
    stows.wrote(1, &unread).unwrap();
    let one = rule(&[NAS], 1);
    weighed(&stows, &one, &[a, b]);
    stows.said(&NAS, &[kept(a, 1), kept(b, 1)]).unwrap();
    assert_eq!(weighed(&stows, &one, &[a, b]).len(), 2);
    assert_eq!(stows.missing(None, 64).unwrap(), Vec::new());
    assert_eq!(here_and_gone(&stows), (0, 2));

    stows.wrote(2, &[(a, stowed(1, HeldAs::Read))]).unwrap();
    assert!(!stows.let_go(&a, 1).unwrap(), "before anything weighs it");
    assert_eq!(here_and_gone(&stows), (0, 2));
    weighed(&stows, &one, &[]);
    assert_eq!(stows.missing(None, 64).unwrap(), vec![a]);
    assert_eq!(here_and_gone(&stows), (0, 2), "it is on its way back");
    for _ in 0..2 {
        stows.found(&[a]).unwrap();
        assert_eq!(here_and_gone(&stows), (1, 1));
    }
    assert_eq!(stows.missing(None, 64).unwrap(), Vec::new());

    stows.review().unwrap();
    weighed(&stows, &rule(&[NAS], 0), &[a]);
    assert_eq!(stows.missing(None, 64).unwrap(), vec![b]);
    assert_eq!(here_and_gone(&stows), (1, 1), "it is on its way back");
    stows.found(&[b]).unwrap();
    assert_eq!(here_and_gone(&stows), (2, 0));
}

#[test]
fn a_body_on_its_way_back_counts_nowhere_once_its_custody_ends() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let a = id("a");
    stows.wrote(1, &[(a, stowed(1, HeldAs::Unread))]).unwrap();
    weighed(&stows, &rule(&[NAS], 0), &[]);
    assert_eq!(here_and_gone(&stows), (0, 1));
    stows.wrote(2, &[(a, None)]).unwrap();
    assert_eq!(here_and_gone(&stows), (0, 0));
    assert_eq!(stows.missing(None, 64).unwrap(), Vec::new());
}

#[test]
fn a_custody_that_is_over_is_told_to_each_storage_asked_and_the_same_bytes_start_another() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let a = id("a");
    let one = rule(&[NAS], 1);
    stows.wrote(1, &[(a, stowed(1, HeldAs::Unread))]).unwrap();
    weighed(&stows, &one, &[a]);
    stows.wrote(2, &[(a, stowed(2, HeldAs::Unread))]).unwrap();
    assert_eq!(stows.over(&NAS, None, 64).unwrap(), vec![kept(a, 1)]);
    weighed(&stows, &one, &[a]);
    assert_eq!(stows.lacked(&NAS, None, 64).unwrap(), vec![kept(a, 2)]);
    stows.said(&NAS, &[kept(a, 1)]).unwrap();
    assert_eq!(weighed(&stows, &one, &[a]), Vec::new(), "said of the first");
    stows.wrote(3, &[(a, None)]).unwrap();
    let over = [kept(a, 1), kept(a, 2)];
    assert_eq!(stows.over(&NAS, None, 64).unwrap(), over);
    stows.dropped(&NAS, &over[..1]).unwrap();
    assert_eq!(stows.over(&NAS, None, 64).unwrap(), over[1..]);
    assert_eq!(stows.lacked(&NAS, None, 64).unwrap(), Vec::new());
    assert_eq!(stows.stowage().unwrap().here, amount(0));
}

#[test]
fn a_blob_blocks_read_from_its_start_is_no_row_until_none_does() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let a = id("a");
    stows.wrote(1, &[(a, stowed(1, HeldAs::Read))]).unwrap();
    assert_eq!(stows.row(&a).unwrap(), None);
    stows.wrote(2, &[(a, stowed(1, HeldAs::Unread))]).unwrap();
    assert!(stows.row(&a).unwrap().is_some());
}

#[test]
fn a_block_this_node_was_not_told_of_has_the_state_walked_and_every_row_weighed_again() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let (a, b) = (id("a"), id("b"));
    stows.wrote(1, &[(a, stowed(1, HeldAs::Unread))]).unwrap();
    let walk = |after, height, page: &[(BlobId, Stowed)], next| {
        stows.walked(after, height, page, next).unwrap()
    };
    assert_eq!(stows.walk().unwrap(), Some(None), "the first follows none");
    assert!(walk(None, 1, &[], None));
    assert_eq!(stows.walk().unwrap(), None);
    weighed(&stows, &rule(&[NAS], 1), &[a]);
    assert!(stows.stirred());

    stows.wrote(3, &[]).unwrap();
    assert!(stows.stirred());
    assert_eq!(stows.walk().unwrap(), Some(None));
    let rows = stows.unweighed(64).unwrap().rows;
    assert_eq!(rows.len(), 1, "a row that did not change");
    let found = [(b, stowed(2, HeldAs::Unread).unwrap())];
    assert!(!walk(None, 2, &found, Some(b)), "a page of an older block");
    assert!(walk(None, 3, &found, Some(b)));
    assert_eq!(stows.walk().unwrap(), Some(Some(b)));
    assert!(!walk(None, 3, &found, Some(b)), "a page it took already");
    assert!(walk(Some(b), 3, &[], None));
    assert!(stows.row(&b).unwrap().is_some());
    assert_eq!(here_and_gone(&stows), (1, 1), "no one looked for it yet");
    weighed(&stows, &rule(&[NAS], 1), &[a, b]);
    assert_eq!(here_and_gone(&stows), (2, 0));
}

#[test]
fn a_body_missing_as_the_same_bytes_start_another_custody_in_a_walk_is_counted_once() {
    let dir = tempfile::tempdir().unwrap();
    let stows = Stows::open(dir.path()).unwrap();
    let a = id("a");
    stows.wrote(1, &[(a, stowed(1, HeldAs::Unread))]).unwrap();
    weighed(&stows, &rule(&[NAS], 0), &[]);
    stows.wrote(3, &[]).unwrap();
    let again = [(a, stowed(2, HeldAs::Unread).unwrap())];
    assert!(stows.walked(None, 3, &again, None).unwrap());
    assert_eq!(here_and_gone(&stows), (0, 1));
    stows.found(&[a]).unwrap();
    assert_eq!(here_and_gone(&stows), (1, 0));
}

#[test]
fn what_a_node_knows_of_its_bodies_is_there_after_it_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let a = id("a");
    let before = {
        let stows = Stows::open(dir.path()).unwrap();
        stows.wrote(1, &[(a, stowed(1, HeldAs::Unread))]).unwrap();
        weighed(&stows, &rule(&[NAS], 1), &[a]);
        stows.said(&NAS, &[kept(a, 1)]).unwrap();
        (stows.row(&a).unwrap(), stows.stowage().unwrap())
    };
    let stows = Stows::open(dir.path()).unwrap();
    assert_eq!((stows.row(&a).unwrap(), stows.stowage().unwrap()), before);
    assert_eq!(weighed(&stows, &rule(&[NAS], 1), &[a]), vec![a]);
}
