// How a halo reads its own listing on each head (owned, it is held; asked of its owner, it waits
// for the owner's claim; otherwise it asks again), keeps the newest head it heard to sign at, and
// that a replaced placement starts as a fresh one does and one that did not load is read again.
use abi::role::halo::Heads;

use super::*;

fn node(owner: Option<AccountNumber>, asks: Option<AccountNumber>) -> Listed {
    Listed { owner, asks }
}

#[test]
fn a_node_its_owner_claimed_is_held() {
    assert_eq!(listing(Some(&node(Some(7), None)), 7), Listing::Owned);
    assert_eq!(listing(Some(&node(Some(7), Some(7))), 7), Listing::Owned);
}

#[test]
fn a_node_that_asks_its_owner_waits_for_the_claim() {
    assert_eq!(listing(Some(&node(None, Some(7))), 7), Listing::Asked);
    assert_eq!(listing(Some(&node(Some(8), Some(7))), 7), Listing::Asked);
}

#[test]
fn an_unlisted_node_or_one_asking_another_asks_again() {
    assert_eq!(listing(None, 7), Listing::Unasked);
    assert_eq!(listing(Some(&node(None, Some(8))), 7), Listing::Unasked);
    assert_eq!(listing(Some(&node(Some(8), None)), 7), Listing::Unasked);
}

fn placed(id: PlacementId, program: &str, code: &[u8]) -> Placement {
    let framed = blob::frame("program", code).unwrap();
    Placement {
        id,
        node: vec![1],
        program: program.to_owned(),
        code: blob::id_of(abi::HashKind::Sha256, &framed).unwrap(),
        grants: Vec::new(),
        folder: None,
        by: 7,
        since: id,
    }
}

fn heads(height: u64, since: u64) -> Option<Event> {
    Some(Event::Head { height, since })
}

#[test]
fn a_replacement_is_placed_afresh_from_its_load_and_the_running_one_is_left_alone() {
    let old = placed(3, "model", b"old");
    let new = placed(4, "model", b"new");
    assert!(taking_over(Some(&old), &old, 45).is_none());
    let (swapped, first) = taking_over(Some(&old), &new, 45).unwrap();
    assert_eq!(first, Event::Placed { id: 4 });
    assert_eq!(swapped.hand(46, Heads::Each), heads(46, 45));
    let (fresh, first) = taking_over(None, &new, 47).unwrap();
    assert_eq!(first, Event::Placed { id: 4 });
    assert_eq!(fresh.hand(48, Heads::Each), heads(48, 47));
}

#[test]
fn a_placement_that_did_not_load_is_read_again_on_the_next_head() {
    assert!(settled(Reconciled::Current, false) == Reconciled::Current);
    assert!(settled(Reconciled::Current, true) == Reconciled::Owed);
    assert!(settled(Reconciled::Owed, false) == Reconciled::Owed);
    assert!(settled(Reconciled::Owed, true) == Reconciled::Owed);
}

fn head(height: u64) -> Head {
    Head {
        height,
        id: [u8::try_from(height % 256).unwrap(); 32],
        time: height,
    }
}

type Feed = futures::channel::mpsc::UnboundedReceiver<node_client::Result<Head>>;
type Subscribed = futures::future::Ready<node_client::Result<Feed>>;
type Asked = std::sync::Arc<std::sync::Mutex<Vec<tokio::time::Instant>>>;

fn subscriptions(feeds: Vec<node_client::Result<Feed>>) -> (impl Fn() -> Subscribed, Asked) {
    let feeds = std::sync::Mutex::new(std::collections::VecDeque::from(feeds));
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let at = asked.clone();
    let subscribe = move || {
        at.lock().unwrap().push(tokio::time::Instant::now());
        let next = feeds.lock().unwrap().pop_front();
        futures::future::ready(next.unwrap_or_else(|| Ok(futures::channel::mpsc::unbounded().1)))
    };
    (subscribe, asked)
}

#[tokio::test(start_paused = true)]
async fn the_newest_head_is_the_last_heard_however_far_its_reader_lags() {
    let (newest, mut read) = watch::channel(None);
    let (feed, heads) = futures::channel::mpsc::unbounded();
    for height in 1..=300 {
        feed.unbounded_send(Ok(head(height))).unwrap();
    }
    let (subscribe, _) = subscriptions(vec![Ok(heads)]);
    let (rejoined, _) = watch::channel(0);
    let (_moving, mut way_moves) = watch::channel(0);
    tokio::select! {
        _ = follow(subscribe, &newest, &rejoined, &mut way_moves) => unreachable!("following never ends"),
        held = read.wait_for(|held| *held == Some(head(300))) => { held.unwrap(); }
    }
    drop(feed);
}

#[tokio::test(start_paused = true)]
async fn a_broken_head_stream_is_subscribed_again_at_once_and_its_heads_keep_coming() {
    let (newest, mut read) = watch::channel(None);
    let (first, first_heads) = futures::channel::mpsc::unbounded();
    let (second, second_heads) = futures::channel::mpsc::unbounded();
    first.unbounded_send(Ok(head(7))).unwrap();
    first
        .unbounded_send(Err(node_client::Error::Closed))
        .unwrap();
    second.unbounded_send(Ok(head(8))).unwrap();
    let (subscribe, asked) = subscriptions(vec![Ok(first_heads), Ok(second_heads)]);
    let (rejoined, _) = watch::channel(0);
    let (_moving, mut way_moves) = watch::channel(0);
    tokio::select! {
        _ = follow(subscribe, &newest, &rejoined, &mut way_moves) => unreachable!("following never ends"),
        held = read.wait_for(|held| *held == Some(head(8))) => { held.unwrap(); }
    }
    assert_eq!(
        *rejoined.borrow(),
        2,
        "each stream that hears a head counts once"
    );
    assert_eq!(asked.lock().unwrap().len(), 2);
    drop((first, second));
}

#[tokio::test]
async fn a_subscription_that_hears_nothing_is_asked_again_only_once_the_way_moves() {
    let (newest, read) = watch::channel(None);
    let (feed, heads) = futures::channel::mpsc::unbounded();
    feed.unbounded_send(Ok(head(1))).unwrap();
    let (subscribe, asked) = subscriptions(vec![
        Err(node_client::Error::Closed),
        Err(node_client::Error::Closed),
        Ok(heads),
    ]);
    let asks = || asked.lock().unwrap().len();
    let (rejoined, _) = watch::channel(0);
    let (moving, mut way_moves) = watch::channel(0);
    let following = follow(subscribe, &newest, &rejoined, &mut way_moves);
    futures::pin_mut!(following);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asks(), 1);
    moving.send_modify(|moves| *moves += 1);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asks(), 2);
    moving.send_modify(|moves| *moves += 1);
    assert!(futures::poll!(following.as_mut()).is_pending());
    assert_eq!(asks(), 3);
    assert_eq!(*read.borrow(), Some(head(1)));
    drop(feed);
}

#[tokio::test(start_paused = true)]
async fn a_wake_carries_the_head_and_holding_it_lets_the_next_head_land() {
    let (newest, mut read) = watch::channel(None);
    let mut watching = newest.subscribe();
    let (_moved, mut placements) = mpsc::unbounded_channel();
    let (feed, heads) = futures::channel::mpsc::unbounded();
    feed.unbounded_send(Ok(head(1))).unwrap();
    let (subscribe, _) = subscriptions(vec![Ok(heads)]);
    let handled = async {
        let first = woke(&mut read, &mut placements).await;
        feed.unbounded_send(Ok(head(2))).unwrap();
        let second = watching.wait_for(|held| *held == Some(head(2))).await;
        (first, second.map(|held| *held))
    };
    let (rejoined, _) = watch::channel(0);
    let (_moving, mut way_moves) = watch::channel(0);
    tokio::select! {
        _ = follow(subscribe, &newest, &rejoined, &mut way_moves) => unreachable!("following never ends"),
        (first, second) = handled => {
            assert!(matches!(first, Woke::Head(Some(held)) if held == head(1)));
            assert_eq!(second.unwrap(), Some(head(2)));
        }
    }
    drop(feed);
}

#[tokio::test]
async fn a_head_is_handed_to_what_runs_while_a_read_of_the_placements_is_unanswered() {
    let (newest, mut heads) = watch::channel(None);
    let (asked, mut asks) = mpsc::unbounded_channel();
    let (handed, mut hands) = mpsc::unbounded_channel();
    let unanswered = async {
        asked.send(()).unwrap();
        std::future::pending::<Result<()>>().await
    };
    let tracking = tracked(unanswered, &mut heads, |head: Head| {
        handed.send(head.height).unwrap();
    });
    let told = async {
        asks.recv().await.unwrap();
        newest.send_replace(Some(head(1)));
        assert_eq!(hands.recv().await, Some(1));
        newest.send_replace(Some(head(2)));
        assert_eq!(hands.recv().await, Some(2));
    };
    tokio::select! {
        _ = tracking => unreachable!("tracking ends only once its heads do"),
        () = told => {}
    }
}
