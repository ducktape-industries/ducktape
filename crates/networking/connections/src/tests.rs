use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

const SIZES: Sizes = Sizes {
    idle: 1,
    largest: 10,
};

/// A computer nothing else runs on, which has in use what its connections held as it last settled.
struct Computer {
    connections: Arc<Connections>,
    used: Arc<AtomicU64>,
    open: Arc<AtomicU64>,
}

impl Computer {
    fn with(bytes: u64, files: Option<u64>) -> Computer {
        let (used, open) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (reads, lists) = (used.clone(), open.clone());
        let left = move || Left {
            bytes: Some(bytes - reads.load(Ordering::Relaxed)),
            files: files.map(|files| files - lists.load(Ordering::Relaxed)),
        };
        Computer {
            connections: Connections::measured(SIZES, left),
            used,
            open,
        }
    }

    fn opens(&self, kept: u64) -> (Held, Kept) {
        let held = self.connections.open(1);
        let kept = held.keeps(kept);
        let (bytes, files) = self.connections.held();
        self.used.store(bytes, Ordering::Relaxed);
        self.open.store(files, Ordering::Relaxed);
        (held, kept)
    }
}

fn over(open: &[(Held, Kept)]) -> usize {
    open.iter().filter(|(held, _)| held.is_over()).count()
}

#[test]
fn connections_that_stop_halfway_hold_no_more_than_the_computer_then_has_left() {
    let computer = Computer::with(10_000, None);
    let mut open = Vec::new();
    for _ in 0..1_000 {
        open.push(computer.opens(90));
        let (bytes, _) = computer.connections.held();
        assert!(bytes <= 10_000 / 2 + 90, "{bytes} held");
    }
    assert!(over(&open) >= 940, "{} let go", over(&open));
    let (newest, _) = open.last().unwrap();
    assert!(!newest.is_over(), "the newest comer is served");
}

#[test]
fn an_account_keeps_its_connections_while_strangers_hold_more_than_it_does() {
    let computer = Computer::with(2_000, None);
    let (theirs, _asked) = computer.opens(90);
    theirs.belongs(Owner::Account(7));
    let strangers: Vec<_> = (0..100).map(|_| computer.opens(90)).collect();
    assert!(!theirs.is_over());
    assert!(over(&strangers) > 0);
}

#[test]
fn an_account_that_floods_loses_connections_of_its_own() {
    let computer = Computer::with(2_000, None);
    let (other, _asked) = computer.opens(90);
    let flood: Vec<_> = (0..100)
        .map(|_| {
            let (held, kept) = computer.opens(90);
            held.belongs(Owner::Account(7));
            (held, kept)
        })
        .collect();
    assert!(!other.is_over());
    assert!(over(&flood) > 0);
}

#[test]
fn the_connection_that_moved_longest_ago_goes_first() {
    let computer = Computer::with(1_000, None);
    let open: Vec<_> = (0..5).map(|_| computer.opens(90)).collect();
    let (first, _) = &open[0];
    first.moved();
    let _last = computer.opens(90);
    let gone: Vec<bool> = open.iter().map(|(held, _)| held.is_over()).collect();
    assert_eq!(gone, [false, true, false, false, false]);
}

#[test]
fn files_are_shared_with_the_rest_of_the_process() {
    let computer = Computer::with(1_000_000, Some(20));
    let open: Vec<_> = (0..30).map(|_| computer.opens(0)).collect();
    assert_eq!(over(&open), 20);
    assert_eq!(computer.connections.held().1, 10);
    let (newest, _) = open.last().unwrap();
    let _more = newest.keeps_files(2);
    assert_eq!(over(&open), 22);
    assert_eq!(computer.connections.held().1, 10);
}

#[test]
fn what_is_only_promised_makes_no_room_for_more() {
    let computer = Computer::with(1_000, None);
    let open: Vec<_> = (0..10)
        .map(|_| {
            let held = computer.connections.open(0);
            held.promises(200);
            held
        })
        .collect();
    let (bytes, _) = computer.connections.held();
    assert!(bytes <= 500, "{bytes} held");
    let standing = open.iter().find(|held| !held.is_over()).unwrap();
    standing.promises(0);
    assert_eq!(computer.connections.held().0, bytes - 200);
}

#[test]
fn what_a_stream_is_promised_makes_no_room_either_and_counts_until_the_stream_ends() {
    let computer = Computer::with(1_000, None);
    let mut open: Vec<_> = (0..10)
        .map(|_| {
            let held = computer.connections.open(0);
            let streams = [100, 100].map(|bytes| held.promises_a_stream(bytes));
            (held, streams)
        })
        .collect();
    let (bytes, _) = computer.connections.held();
    assert!(bytes <= 500, "{bytes} held");
    open.retain(|(held, _)| !held.is_over());
    let (standing, [ended, _goes_on]) = open.pop().unwrap();
    standing.promises(0);
    assert_eq!(computer.connections.held().0, bytes);
    drop(ended);
    assert_eq!(computer.connections.held().0, bytes - 100);
}

#[test]
fn a_computer_that_does_not_say_what_it_has_left_bounds_nothing() {
    let connections = Arc::new(Connections::default());
    let open: Vec<_> = (0..100).map(|_| connections.open(1 << 20)).collect();
    let _kept: Vec<_> = open.iter().map(|held| held.keeps(1 << 40)).collect();
    assert!(!open.iter().any(Held::is_over));
}

#[test]
fn bytes_are_counted_until_their_last_reader_lets_go() {
    let computer = Computer::with(1_000, None);
    let held = computer.connections.open(0);
    let bytes = held.keeps(5).with(Bytes::from_static(b"hello"));
    let half = bytes.slice(..2);
    drop(held);
    drop(bytes);
    assert_eq!(computer.connections.held(), (6, 0));
    assert_eq!(&half[..], b"he");
    drop(half);
    assert_eq!(computer.connections.held(), (0, 0));
}

#[test]
fn a_connection_let_go_counts_nothing_more() {
    let computer = Computer::with(400, None);
    let (first, mut kept) = computer.opens(90);
    let _second = computer.opens(250);
    assert!(first.is_over());
    kept.more(50);
    first.belongs(Owner::Account(7));
    assert_eq!(computer.connections.held(), (251, 1));
    drop((first, kept));
    assert_eq!(computer.connections.held(), (251, 1));
}

#[tokio::test]
async fn whoever_waits_hears_whose_it_is_and_that_it_is_over() {
    let computer = Computer::with(400, None);
    let (held, _) = computer.opens(0);
    let known = held.known();
    held.belongs(Owner::Account(7));
    held.belongs(Owner::Account(8));
    assert_eq!(known.await, Owner::Account(7));
    let over = held.over();
    let _kept = held.keeps(500);
    over.await;
}

#[test]
fn what_else_this_computer_does_takes_files_from_connections_though_none_of_them_tells() {
    let computer = Computer::with(1 << 20, Some(100));
    let open: Vec<_> = (0..60).map(|_| computer.opens(0)).collect();
    let (_, held) = computer.connections.held();
    let own = 40;
    computer.open.store(held + own, Ordering::Relaxed);
    computer.connections.measure();
    assert_eq!(computer.connections.held().1, (100 - own) / 2);
    assert_eq!(over(&open), 30);
}

#[test]
fn what_became_this_computers_own_work_is_no_connection_any_more() {
    let computer = Computer::with(1 << 20, Some(20));
    let (link, kept) = computer.opens(90);
    link.ours();
    assert_eq!(computer.connections.held(), (0, 0));
    let strangers: Vec<_> = (0..100).map(|_| computer.opens(0)).collect();
    assert!(over(&strangers) > 0);
    assert!(!link.is_over());
    let before = computer.connections.held();
    drop((link, kept));
    assert_eq!(computer.connections.held(), before);
}

#[test]
fn a_file_counts_for_as_long_as_it_is_kept() {
    let computer = Computer::with(1 << 20, Some(100));
    let (upload, _asked) = computer.opens(0);
    let staging = upload.keeps_files(1);
    assert_eq!(computer.connections.held().1, 2);
    drop(staging);
    assert_eq!(computer.connections.held().1, 1);
}
