use abi::protocol::LATEST;
use abi::role::HALO;
use abi::{Refusal, Roles, Root, reason};
use node_client::wire::{Head, Pushed};

use std::sync::atomic::{AtomicUsize, Ordering};

use tokio::sync::{mpsc, watch};

use super::{
    Claim, Entries, Failed, Moved, ROLES, Registration, asked, codes_moved, failed, held, lacking,
    opened, placements_moved, posted, roles_told, version_moved,
};

fn roles(halo: &str) -> Roles {
    Roles::declared([(HALO, halo)]).unwrap()
}

fn block(height: u64, writes: Vec<(Vec<u8>, Option<Vec<u8>>)>) -> Pushed {
    Pushed::Block {
        height,
        root: Root([0; 32]),
        writes,
        answers: Vec::new(),
    }
}

#[test]
fn the_roles_are_told_by_the_seed_and_then_by_each_block_that_writes_them() {
    let mut seed: Entries = Vec::new();
    let page = Pushed::Seed {
        height: 3,
        entries: vec![(ROLES.to_vec(), abi::encode(&roles("halo")))],
    };
    assert_eq!(roles_told(page, &mut seed), Ok(None));
    let seeded = roles_told(Pushed::Seeded { height: 3 }, &mut seed);
    assert_eq!(seeded, Ok(Some(roles("halo"))));
    let moved = block(
        4,
        vec![(ROLES.to_vec(), Some(abi::encode(&roles("halo2"))))],
    );
    assert_eq!(roles_told(moved, &mut seed), Ok(Some(roles("halo2"))));
    let other = block(5, vec![(b"rolesX".to_vec(), Some(b"x".to_vec()))]);
    assert_eq!(
        roles_told(other, &mut seed),
        Ok(None),
        "only the roles key is the roles"
    );
}

#[test]
fn roles_that_do_not_read_end_the_follow_with_why() {
    let mut seed: Entries = Vec::new();
    let unreadable = block(6, vec![(ROLES.to_vec(), Some(vec![0xff]))]);
    let told = roles_told(unreadable, &mut seed);
    assert!(told.is_err_and(|why| why.starts_with("the network's roles do not read")));
}

#[test]
fn told_roles_are_held_unverified_or_once_a_close_proves_them_as_told() {
    let told = roles("halo2");
    assert!(held(&told, None));
    assert!(held(&told, Some(&Ok(roles("halo2")))));
    assert!(!held(&told, Some(&Ok(roles("halo")))));
    assert!(!held(&told, Some(&Err("no close".to_owned()))));
}

#[test]
fn placements_move_at_their_seed_and_at_each_block_that_writes_under_them_only() {
    let seeded = placements_moved(&Pushed::Seeded { height: 7 });
    assert_eq!(seeded, Some(Moved::Placements(7)));
    let written = placements_moved(&block(8, vec![(b"p/k".to_vec(), None)]));
    assert_eq!(written, Some(Moved::Placements(8)));
    assert_eq!(placements_moved(&block(9, Vec::new())), None);
}

#[test]
fn a_live_code_moves_by_its_programs_name_and_every_code_when_the_follow_begins_anew() {
    let seeded = codes_moved(&Pushed::Seeded { height: 7 });
    assert_eq!(seeded, Some(Moved::EveryCode));
    let written = codes_moved(&block(8, vec![(b"compute".to_vec(), Some(vec![1]))]));
    assert_eq!(written, Some(Moved::Codes(vec!["compute".to_owned()])));
    assert_eq!(codes_moved(&block(9, Vec::new())), None);
}

#[test]
fn the_voted_version_moves_to_the_height_its_seed_or_a_block_writes() {
    let latest = |begins: u64| (LATEST.as_bytes().to_vec(), abi::encode(&begins));
    let seed = Pushed::Seed {
        height: 7,
        entries: vec![latest(64)],
    };
    assert_eq!(version_moved(&seed), Some(Moved::Version { begins: 64 }));
    let (key, value) = latest(640);
    let voted = version_moved(&block(500, vec![(key, Some(value))]));
    assert_eq!(voted, Some(Moved::Version { begins: 640 }));
    assert_eq!(version_moved(&Pushed::Seeded { height: 7 }), None);
    let other = block(8, vec![(b"protocol/latestX".to_vec(), Some(vec![1; 8]))]);
    assert_eq!(version_moved(&other), None);
}

fn the_node_failed(status: u16) -> node_client::Error {
    node_client::Error::Failed {
        status,
        sentence: "the node stopped".to_owned(),
    }
}

fn cut() -> node_client::Error {
    node_client::Error::Io(std::io::ErrorKind::ConnectionRefused.into())
}

#[tokio::test]
async fn a_node_away_is_asked_again_only_at_its_next_head_and_followed_once_back() {
    let (newest, mut heads) = watch::channel(Some(1u64));
    let times = AtomicUsize::new(0);
    let ask = || {
        let time = times.fetch_add(1, Ordering::SeqCst);
        async move {
            match time {
                0 => Err(the_node_failed(500)),
                1 => Err(cut()),
                _ => Ok("following"),
            }
        }
    };
    let mut asking = Box::pin(asked(ask, &mut heads, "roles"));
    assert!(futures::poll!(&mut asking).is_pending());
    assert_eq!(times.load(Ordering::SeqCst), 1);
    newest.send_replace(Some(2));
    assert!(futures::poll!(&mut asking).is_pending());
    assert_eq!(times.load(Ordering::SeqCst), 2);
    newest.send_replace(Some(3));
    assert!(matches!(asking.await, Ok("following")));
    assert_eq!(times.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_halo_starting_while_its_node_is_away_waits_for_the_first_head() {
    let (newest, mut heads) = watch::channel(None::<u64>);
    let times = AtomicUsize::new(0);
    let ask = || {
        let time = times.fetch_add(1, Ordering::SeqCst);
        async move {
            match time {
                0 => Err(cut()),
                _ => Ok(vec!["follow".to_owned()]),
            }
        }
    };
    let mut asking = Box::pin(asked(ask, &mut heads, "capabilities"));
    assert!(futures::poll!(&mut asking).is_pending());
    newest.send_replace(Some(1));
    assert!(
        asking
            .await
            .is_ok_and(|named| named == vec!["follow".to_owned()])
    );
    assert_eq!(times.load(Ordering::SeqCst), 2);
}

fn refused(why: &str) -> node_client::Error {
    node_client::Error::Refused(Refusal::new(why, "no"))
}

#[tokio::test]
async fn a_node_that_does_not_know_the_block_a_follow_was_signed_at_is_away_until_its_next_head() {
    let (newest, mut heads) = watch::channel(Some(1u64));
    let times = AtomicUsize::new(0);
    let ask = || {
        let time = times.fetch_add(1, Ordering::SeqCst);
        async move {
            match time {
                0 => Err(refused(reason::ANCHOR)),
                _ => Ok("following"),
            }
        }
    };
    let mut asking = Box::pin(asked(ask, &mut heads, "roles"));
    assert!(futures::poll!(&mut asking).is_pending());
    assert_eq!(times.load(Ordering::SeqCst), 1);
    newest.send_replace(Some(2));
    assert!(matches!(asking.await, Ok("following")));
}

#[tokio::test]
async fn a_follow_refused_to_a_computer_is_asked_again_only_once_its_row_is_read_and_claimed() {
    let (newest, mut heads) = watch::channel(Some(1u64));
    let (standing, registration) = watch::channel(Registration::Held);
    let (moved, mut told) = mpsc::unbounded_channel();
    let mut claim = Claim {
        registration,
        moved,
    };
    let times = AtomicUsize::new(0);
    let follow = || {
        let time = times.fetch_add(1, Ordering::SeqCst);
        async move {
            match time {
                0 => Err(refused(reason::UNAUTHORIZED)),
                _ => Ok("following"),
            }
        }
    };
    let mut opening = Box::pin(opened(follow, &mut heads, &mut claim, "roles"));
    assert!(futures::poll!(&mut opening).is_pending());
    assert_eq!(told.recv().await, Some(Moved::Untold));
    newest.send_replace(Some(2));
    for unclaimed in [Registration::Asked, Registration::TakenOff] {
        standing.send_replace(unclaimed);
        assert!(futures::poll!(&mut opening).is_pending());
    }
    assert_eq!(times.load(Ordering::SeqCst), 1);
    standing.send_replace(Registration::Held);
    assert!(matches!(opening.await, Ok("following")));
    assert_eq!(times.load(Ordering::SeqCst), 2);
}

fn head(height: u64) -> Option<Head> {
    Some(Head {
        height,
        id: [0; 32],
        time: height * 10,
    })
}

#[tokio::test]
async fn a_post_refused_for_any_reason_its_own_aged_anchor_included_is_answered_at_once() {
    let until = 9;
    for (why, height) in [(reason::ANCHOR, until), (reason::UNAUTHORIZED, 1)] {
        let (_newest, mut heads) = watch::channel(head(height));
        let post = || async move { Err::<(), _>(refused(why)) };
        let answered = posted(until, post, &mut heads).await;
        assert!(
            matches!(answered, Err(node_client::Error::Refused(refusal)) if refusal.reason == why)
        );
    }
}

#[tokio::test]
async fn a_node_that_refuses_what_the_halo_asks_ends_it_at_once() {
    let (_newest, mut heads) = watch::channel(Some(1u64));
    let ask = || async { Err::<(), _>(the_node_failed(404)) };
    let ended = asked(ask, &mut heads, "roles").await;
    assert!(ended.is_err_and(|why| why.to_string().contains("404")));
}

#[tokio::test]
async fn a_halo_that_stops_hearing_heads_while_its_node_is_away_ends_with_the_nodes_last_failure() {
    let (newest, mut heads) = watch::channel(Some(1u64));
    drop(newest);
    let ended = asked(|| async { Err::<(), _>(cut()) }, &mut heads, "roles").await;
    assert!(matches!(ended, Err(node_client::Error::Io(_))));
}

#[test]
fn a_node_that_fails_is_busy_or_does_not_answer_is_away_and_one_that_refuses_is_not() {
    assert!(matches!(failed(&the_node_failed(500)), Failed::NodeAway));
    assert!(matches!(failed(&the_node_failed(503)), Failed::NodeAway));
    assert!(matches!(failed(&the_node_failed(429)), Failed::NodeAway));
    assert!(matches!(failed(&cut()), Failed::NodeAway));
    assert!(matches!(
        failed(&node_client::Error::Closed),
        Failed::NodeAway
    ));
    assert!(matches!(failed(&the_node_failed(404)), Failed::Refused));
    let unread = node_client::Error::Setup("unread".to_owned());
    assert!(matches!(failed(&unread), Failed::Refused));
    assert!(matches!(
        failed(&refused(reason::UNAUTHORIZED)),
        Failed::Refused
    ));
}

#[test]
fn the_halo_follows_every_row_its_placements_and_what_it_lends_are_read_from() {
    let me = [7u8; 32];
    let followed = super::halo_prefixes(&me);
    let [approved, places] = super::super::approved::rows_of(&me);
    let rows = [
        super::keyed(abi::role::halo::NODES.as_bytes(), &me),
        super::keyed(abi::role::halo::OWNER_GRANTS.as_bytes(), &me),
        super::super::given::sought(&me, &["model".to_owned()])[1]
            .key
            .clone(),
        abi::role::halo::GIVEN_BY_NAME.as_bytes().to_vec(),
        super::keyed(abi::role::halo::SHARES.as_bytes(), &me),
        super::super::slot_key(&me, 3),
        super::keyed(abi::role::halo::LOG_KEPT.as_bytes(), &me),
        approved,
        places,
        super::super::grants_key("workspace"),
        super::super::optional_key("workspace"),
        abi::role::halo::COUNTS_BY_NAME.as_bytes().to_vec(),
    ];
    for row in rows {
        assert!(followed.iter().any(|prefix| row.starts_with(prefix)));
    }
}

#[test]
fn the_halo_runs_nothing_against_a_node_that_serves_no_follow_or_no_session() {
    let named =
        |names: &[&str]| -> Vec<String> { names.iter().map(|name| (*name).to_owned()).collect() };
    assert_eq!(lacking(&named(&["follow", "session", "other"])), None);
    assert!(lacking(&named(&["follow"])).is_some_and(|why| why.contains("no session")));
    assert!(lacking(&named(&["session"])).is_some_and(|why| why.contains("no follow")));
}
