use axum::Router;
use axum::routing::get;
use commonware_cryptography::{Signer as _, ed25519};
use node_client::wire::{BLOCKS_FROM_HEADER, Status, route};

use super::*;
use crate::source::tests::{Links, status, way};

/// The block the node lacks.
const NEXT: u64 = 100;

fn key(seed: u64) -> PublicKey {
    ed25519::PrivateKey::from_seed(seed).public_key()
}

/// A member at `height` that says it holds every block from `from` on, or as an older core says nothing.
fn telling(height: u64, from: Option<u64>) -> Router {
    let answer = move || async move {
        let told = from.map(|from| [(BLOCKS_FROM_HEADER, from.to_string())]);
        let mut said: Status = abi::decode(&status()).unwrap();
        said.height = height;
        (told, abi::encode(&said))
    };
    Router::new().route(route::STATUS, get(answer))
}

/// Whether the node takes the block for gone, beside members of which each is linked with what it
/// tells, or cannot be reached.
async fn is_gone(members: &[Option<(u64, Option<u64>)>]) -> bool {
    let seeds: Vec<u64> = (2..).take(members.len()).collect();
    let links = Links::beside(&seeds);
    let linked =
        || std::iter::zip(&seeds, members).filter_map(|(seed, told)| Some((*seed, (*told)?)));
    let _serving: Vec<_> = linked()
        .map(|(seed, (height, from))| links.member(seed, telling(height, from)))
        .collect();
    links.stand(linked().map(|(seed, _)| way(seed, 0))).await;
    let out_of_reach = |member: PublicKey| {
        let is_linked = linked().any(|(seed, _)| key(seed) == member);
        async move {
            if is_linked {
                std::future::pending::<()>().await;
            }
        }
    };
    let members = seeds.iter().map(|seed| key(*seed)).collect();
    gone(&links.source, members, out_of_reach, NEXT).await
}

const LET_GO: Option<(u64, Option<u64>)> = Some((NEXT + 50, Some(NEXT + 1)));
const HOLDS: Option<(u64, Option<u64>)> = Some((NEXT + 50, Some(NEXT)));
const AN_OLDER_CORE: Option<(u64, Option<u64>)> = Some((NEXT + 50, None));
const NOT_THERE_YET: Option<(u64, Option<u64>)> = Some((NEXT - 1, Some(NEXT)));
const OUT_OF_REACH: Option<(u64, Option<u64>)> = None;

#[tokio::test]
async fn a_block_is_gone_once_every_member_that_can_be_asked_let_it_go() {
    assert!(is_gone(&[LET_GO]).await);
    assert!(is_gone(&[LET_GO, LET_GO]).await);
    assert!(is_gone(&[LET_GO, OUT_OF_REACH]).await);
    assert!(is_gone(&[LET_GO, AN_OLDER_CORE]).await);
    assert!(is_gone(&[LET_GO, NOT_THERE_YET]).await);
}

#[tokio::test]
async fn a_block_one_member_holds_is_not_gone() {
    assert!(!is_gone(&[LET_GO, HOLDS]).await);
    assert!(!is_gone(&[HOLDS, OUT_OF_REACH]).await);
}

#[tokio::test]
async fn a_block_no_member_says_it_let_go_of_is_waited_for() {
    assert!(!is_gone(&[]).await);
    assert!(!is_gone(&[OUT_OF_REACH]).await);
    assert!(!is_gone(&[AN_OLDER_CORE]).await);
    assert!(!is_gone(&[NOT_THERE_YET, AN_OLDER_CORE]).await);
}

#[tokio::test]
async fn a_member_whose_link_still_opens_is_waited_for_before_the_block_is_called_gone() {
    let links = Links::beside(&[2, 3]);
    let _first = links.member(2, telling(NEXT + 50, Some(NEXT + 1)));
    let _later = links.member(3, telling(NEXT + 50, Some(NEXT)));
    links.stand([way(2, 0)]).await;
    let members = vec![key(2), key(3)];
    let never = |_| std::future::pending();
    let mut asking = std::pin::pin!(gone(&links.source, members, never, NEXT));
    let first_alone = async {
        while links.source.client().blocks_held().await.is_err() {}
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        biased;
        is_gone = &mut asking => panic!("answered {is_gone} before the second was asked"),
        () = first_alone => {}
    }
    links.stand([way(2, 0), way(3, 0)]).await;
    assert!(!asking.await, "the one that linked later holds the block");
}
