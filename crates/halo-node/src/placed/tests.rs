// How a halo reads its own listing on each head: owned, it is held; asked of its owner, it waits
// for the owner's claim; otherwise it asks again.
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
