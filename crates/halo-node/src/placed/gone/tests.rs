use std::future::pending;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Poll;

use abi::Root;
use futures::stream;
use tokio::sync::oneshot;

use super::*;

const ROW: &[u8] = b"assigned/me/7";
const ANOTHER: &[u8] = b"assigned/me/8";

fn seed(height: u64, keys: &[&[u8]]) -> [Pushed; 2] {
    let entries = keys.iter().map(|key| (key.to_vec(), Vec::new()));
    let entries = entries.collect();
    [Pushed::Seed { height, entries }, Pushed::Seeded { height }]
}

fn block(height: u64, writes: &[(&[u8], Option<&[u8]>)]) -> Pushed {
    let writes = writes.iter();
    let writes = writes.map(|(key, value)| (key.to_vec(), value.map(<[u8]>::to_vec)));
    Pushed::Block {
        height,
        root: Root([0; 32]),
        writes: writes.collect(),
        answers: Vec::new(),
    }
}

async fn gone_at(read_at: u64, pushed: impl IntoIterator<Item = Pushed>) -> Option<u64> {
    let (tell, told) = watch::channel(None);
    let task = tokio::spawn(pending::<()>()).abort_handle();
    let following = Following { told, task };
    heard(stream::iter(pushed.into_iter().map(Ok)), &tell).await;
    let lacked = pin!(lacked(&following, ROW, read_at));
    match futures::poll!(lacked) {
        Poll::Ready(gone_at) => Some(gone_at),
        Poll::Pending => None,
    }
}

#[tokio::test]
async fn a_row_is_gone_once_a_block_deletes_it() {
    let [page, seeded] = seed(5, &[ROW, ANOTHER]);
    let stands = [page.clone(), seeded.clone()];
    assert_eq!(gone_at(5, stands).await, None);
    let other = block(6, &[(ANOTHER, None)]);
    let stands = [page.clone(), seeded.clone(), other.clone()];
    assert_eq!(gone_at(5, stands).await, None);
    let deleted = block(7, &[(ROW, None)]);
    let gone = [page, seeded, other, deleted];
    assert_eq!(gone_at(5, gone).await, Some(7));
}

#[tokio::test]
async fn a_row_deleted_before_the_follow_opened_is_gone_by_its_seed() {
    assert_eq!(gone_at(5, seed(5, &[ANOTHER])).await, Some(5));
    assert_eq!(gone_at(5, seed(9, &[])).await, Some(9));
}

#[tokio::test]
async fn a_node_behind_what_the_asker_read_takes_no_row_away() {
    let [page, seeded] = seed(3, &[]);
    let behind = [page.clone(), seeded.clone(), block(4, &[])];
    assert_eq!(gone_at(5, behind).await, None);
    let put = block(5, &[(ROW, Some(b""))]);
    let stands = [page, seeded, put, block(6, &[])];
    assert_eq!(gone_at(5, stands).await, None);
}

#[tokio::test]
async fn a_follow_opened_again_says_what_stands_now() {
    let opened_twice = |now: [Pushed; 2]| seed(5, &[ROW]).into_iter().chain(now);
    assert_eq!(gone_at(5, opened_twice(seed(9, &[ROW]))).await, None);
    let without = opened_twice(seed(9, &[ANOTHER]));
    assert_eq!(gone_at(5, without).await, Some(9));
}

#[tokio::test]
async fn a_prefix_is_followed_once_for_all_that_wait_under_it_and_let_go_with_the_last() {
    let followed = Followed::default();
    let opens = AtomicUsize::new(0);
    let waits = || {
        let (held, let_go) = oneshot::channel::<()>();
        let prefix = ("egress".to_owned(), b"assigned/me/".to_vec());
        let following = followed.following(prefix, |_, tell| {
            opens.fetch_add(1, Ordering::Relaxed);
            async move {
                let _open = (held, tell);
                pending().await
            }
        });
        (following, let_go)
    };
    let (first, let_go) = waits();
    let (second, _) = waits();
    assert_eq!(opens.load(Ordering::Relaxed), 1);
    drop(first);
    let (third, _) = waits();
    assert_eq!(opens.load(Ordering::Relaxed), 1);
    drop((second, third));
    assert!(let_go.await.is_err());
    let _again = waits();
    assert_eq!(opens.load(Ordering::Relaxed), 2);
}
