use abi::Root;
use abi::role::halo::{Event, Seeding};
use node_client::wire::Pushed;

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::StreamExt as _;
use tokio::sync::watch;

use super::{Entries, Window, handed_height, opened, passed, told};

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

fn the_node_failed(status: u16) -> node_client::Error {
    node_client::Error::Failed {
        status,
        sentence: "the node stopped".to_owned(),
    }
}

#[tokio::test]
async fn a_follow_the_stopping_node_failed_or_refused_is_asked_at_each_head_until_it_opens() {
    let (newest, mut heads) = watch::channel(Some(1u64));
    let opens = AtomicUsize::new(0);
    let open = || {
        let open = opens.fetch_add(1, Ordering::SeqCst);
        async move {
            let seeded = Ok::<Pushed, node_client::Error>(Pushed::Seeded { height: 2 });
            match open {
                0 => Err(the_node_failed(500)),
                1 | 2 => Err(the_node_failed(404)),
                _ => Ok(futures::stream::iter(vec![seeded])),
            }
        }
    };
    let refusals = std::sync::Mutex::new(Vec::new());
    let refused = |why| {
        refusals.lock().unwrap().push(why);
        std::future::ready(())
    };
    let mut opening = Box::pin(opened(&mut heads, open, refused));
    assert!(futures::poll!(&mut opening).is_pending());
    assert_eq!(
        opens.load(Ordering::SeqCst),
        1,
        "nothing is opened again before a head"
    );
    assert!(
        refusals.lock().unwrap().is_empty(),
        "a node away is waited for"
    );
    for head in [2, 3] {
        newest.send_replace(Some(head));
        assert!(futures::poll!(&mut opening).is_pending());
    }
    assert_eq!(opens.load(Ordering::SeqCst), 3);
    newest.send_replace(Some(4));
    let mut stream = opening
        .await
        .expect("the follow opens once the node takes it");
    let refusals = refusals.into_inner().unwrap();
    assert_eq!(refusals.len(), 1, "a refusal is told once: {refusals:?}");
    assert!(refusals[0].contains("404"));
    let pushed = stream.next().await.unwrap().unwrap();
    let mut entries = Entries::new();
    let seeded = Event::Seeded {
        id: 0,
        since: 1,
        height: 2,
        entries: Vec::new(),
        after: Seeding::Load,
    };
    assert_eq!(
        told(pushed, 0, 1, Seeding::Load, &mut entries),
        Some(seeded)
    );
}

#[test]
fn a_handed_seed_or_change_is_where_a_successor_follows_on_and_a_cut_moves_nothing() {
    let on = Window {
        since: 12,
        after: Seeding::Cut,
    };
    let changed = Event::Changed {
        id: 2,
        since: 9,
        height: 12,
        writes: Vec::new(),
    };
    assert_eq!(passed(&changed), Some(on));
    let seeded = Event::Seeded {
        id: 2,
        since: 4,
        height: 12,
        entries: Vec::new(),
        after: Seeding::Load,
    };
    assert_eq!(passed(&seeded), Some(on));
    let cut = Event::Cut {
        id: 2,
        why: "the node stopped".to_owned(),
    };
    assert_eq!(passed(&cut), None);
}
