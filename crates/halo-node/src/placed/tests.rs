// How a halo reads its own listing on each head (owned, it is held; asked of its owner, it waits
// for the owner's claim; otherwise it asks again), keeps the newest head it heard to sign at, and
// what a swapped placement takes over.
use super::*;

fn node(owner: Option<AccountNumber>, asks: Option<AccountNumber>) -> Node {
    Node {
        key: vec![1],
        owner,
        asks,
        since: 0,
    }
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
fn a_swap_takes_over_from_the_old_codes_last_head_and_only_a_fresh_load_is_placed() {
    let old = placed(3, "model", b"old");
    let new = placed(4, "model", b"new");
    let handing = Arc::new(Handing::new(40));
    assert!(taking_over(Some((&old, &handing)), None, &old, 45).is_none());
    let (swapped, first) = taking_over(Some((&old, &handing)), None, &new, 45).unwrap();
    assert!(Arc::ptr_eq(&swapped, &handing) && first.is_none());
    let (retried, first) = taking_over(None, Some(&handing), &new, 46).unwrap();
    assert!(Arc::ptr_eq(&retried, &handing) && first.is_none());
    let (fresh, first) = taking_over(None, None, &new, 45).unwrap();
    assert_eq!(first, Some(Event::Placed { id: 4 }));
    assert_eq!(fresh.hand(46), heads(46, 45));
}

#[tokio::test]
async fn a_swapped_placement_keeps_the_hold_a_run_of_the_old_code_took() {
    let old = placed(3, "files", b"old");
    let new = placed(4, "files", b"new");
    let handing = Arc::new(Handing::new(40));
    let holding = run::Holding::default();
    handing.held(&holding).await;
    let (swapped, _) = taking_over(Some((&old, &handing)), None, &new, 45).unwrap();
    assert_eq!(swapped.hand(46), None);
    let (retried, _) = taking_over(None, Some(&swapped), &new, 47).unwrap();
    assert_eq!(retried.hand(47), None);
    drop(holding);
    assert_eq!(retried.hand(48), heads(48, 40));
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
    tokio::select! {
        _ = follow(subscribe, &newest) => unreachable!("following never ends"),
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
    tokio::select! {
        _ = follow(subscribe, &newest) => unreachable!("following never ends"),
        held = read.wait_for(|held| *held == Some(head(8))) => { held.unwrap(); }
    }
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 2);
    assert!(asked[1] - asked[0] < halo::quic::IDLE);
    drop((first, second));
}

#[tokio::test(start_paused = true)]
async fn a_subscription_that_hears_nothing_is_asked_again_only_after_a_links_idle_timeout() {
    let (newest, mut read) = watch::channel(None);
    let (feed, heads) = futures::channel::mpsc::unbounded();
    feed.unbounded_send(Ok(head(1))).unwrap();
    let (subscribe, asked) = subscriptions(vec![
        Err(node_client::Error::Closed),
        Err(node_client::Error::Closed),
        Ok(heads),
    ]);
    tokio::select! {
        _ = follow(subscribe, &newest) => unreachable!("following never ends"),
        held = read.wait_for(|held| *held == Some(head(1))) => { held.unwrap(); }
    }
    let asked = asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 3);
    assert!(asked[1] - asked[0] >= halo::quic::IDLE);
    assert!(asked[2] - asked[1] >= halo::quic::IDLE);
    drop(feed);
}
