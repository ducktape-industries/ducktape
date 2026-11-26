use abi::Root;
use abi::role::halo::{Event, Seeding};
use node_client::wire::Pushed;

use super::{Entries, handed_height, told};

fn block(height: u64, writes: Vec<(Vec<u8>, Option<Vec<u8>>)>) -> Pushed {
    Pushed::Block {
        height,
        root: Root([0; 32]),
        writes,
        answers: Vec::new(),
    }
}

#[test]
fn seed_pages_join_into_one_seeded_event_over_the_window_since_the_last_one_handed() {
    let mut entries: Entries = Vec::new();
    let first = Pushed::Seed {
        height: 9,
        entries: vec![(b"a".to_vec(), b"1".to_vec())],
    };
    let second = Pushed::Seed {
        height: 9,
        entries: vec![(b"b".to_vec(), b"2".to_vec())],
    };
    assert_eq!(told(first, 1, 4, Seeding::Load, &mut entries), None);
    assert_eq!(told(second, 1, 4, Seeding::Load, &mut entries), None);
    let seeded = told(
        Pushed::Seeded { height: 9 },
        1,
        4,
        Seeding::Load,
        &mut entries,
    );
    let whole = Event::Seeded {
        id: 1,
        since: 4,
        height: 9,
        entries: vec![
            (b"a".to_vec(), b"1".to_vec()),
            (b"b".to_vec(), b"2".to_vec()),
        ],
        after: Seeding::Load,
    };
    assert_eq!(seeded, Some(whole));
    assert!(entries.is_empty(), "a seed's pages are handed once");
}

#[test]
fn a_block_that_wrote_under_the_prefixes_is_one_changed_event_and_a_quiet_one_is_none() {
    let mut entries: Entries = Vec::new();
    let wrote = vec![
        (b"q/1".to_vec(), Some(b"row".to_vec())),
        (b"q/0".to_vec(), None),
    ];
    let changed = told(block(12, wrote.clone()), 2, 9, Seeding::Cut, &mut entries);
    let expected = Event::Changed {
        id: 2,
        since: 9,
        height: 12,
        writes: wrote,
    };
    assert_eq!(changed, Some(expected.clone()));
    assert_eq!(
        handed_height(&expected),
        Some(12),
        "the next window starts at this block"
    );
    assert_eq!(
        told(block(13, Vec::new()), 2, 12, Seeding::Cut, &mut entries),
        None
    );
}
