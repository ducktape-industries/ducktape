// How a halo reads its own listing on each head (owned, it is held; asked of its owner, it waits
// for the owner's claim; otherwise it asks again) and keeps the newest head it heard to sign at.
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

fn head(height: u64) -> Head {
    Head {
        height,
        id: [u8::try_from(height % 256).unwrap(); 32],
        time: height,
    }
}

#[tokio::test]
async fn the_newest_head_is_the_last_heard_however_far_its_reader_lags() {
    let (newest, mut read) = watch::channel(None);
    let heard = futures::stream::iter((1..=300).map(|height| Ok(head(height))));
    let ended = follow(heard, &newest).await;
    assert!(matches!(ended, Err(Error::Client(node_client::Error::Closed))));
    assert!(read.has_changed().unwrap());
    assert_eq!(*read.borrow_and_update(), Some(head(300)));
}

#[tokio::test]
async fn a_broken_socket_ends_following_and_keeps_the_last_good_head() {
    let (newest, read) = watch::channel(None);
    let heard = futures::stream::iter([
        Ok(head(7)),
        Ok(head(8)),
        Err(node_client::Error::Closed),
        Ok(head(9)),
    ]);
    let ended = follow(heard, &newest).await;
    assert!(matches!(ended, Err(Error::Client(node_client::Error::Closed))));
    assert_eq!(*read.borrow(), Some(head(8)));
}
