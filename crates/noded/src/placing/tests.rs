use std::collections::BTreeSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use abi::reason;

use super::*;

struct Given {
    answer: std::result::Result<Option<Vec<u8>>, Refusal>,
    asked: Mutex<Vec<BlobId>>,
}

impl Given {
    fn of(answer: std::result::Result<Option<Vec<u8>>, Refusal>) -> Given {
        Given {
            answer,
            asked: Mutex::default(),
        }
    }

    fn asked(self) -> Vec<BlobId> {
        self.asked.into_inner().unwrap()
    }
}

impl Gives for Given {
    async fn stored(&self, id: BlobId) -> std::result::Result<Option<Vec<u8>>, Refusal> {
        self.asked.lock().unwrap().push(id);
        self.answer.clone()
    }
}

/// Gives every body but `without`, each only once every one asked for beside it is on its way.
#[derive(Default)]
struct Together {
    without: Option<BlobId>,
    asked: Mutex<Vec<BlobId>>,
    on_their_way: AtomicUsize,
    most: AtomicUsize,
}

impl Gives for Together {
    async fn stored(&self, id: BlobId) -> std::result::Result<Option<Vec<u8>>, Refusal> {
        self.asked.lock().unwrap().push(id);
        let on_their_way = self.on_their_way.fetch_add(1, Ordering::Relaxed) + 1;
        self.most.fetch_max(on_their_way, Ordering::Relaxed);
        tokio::task::yield_now().await;
        self.on_their_way.fetch_sub(1, Ordering::Relaxed);
        let away = self.without == Some(id);
        match away {
            true => Err(Refusal::new(reason::WRONG_STATE, "r2 does not answer")),
            false => Ok(Some(b"framed".to_vec())),
        }
    }
}

fn chunk() -> (BlobId, Vec<u8>) {
    let framed = blob::frame("chunk", b"a").unwrap();
    (blob::contract::Entry::of(&framed).unwrap().id, framed)
}

fn chunks(many: u8) -> Vec<BlobId> {
    (0..many).map(|n| BlobId::Sha256([n; 32])).collect()
}

fn unlent(first: BlobId) -> host::Error {
    let also = BTreeSet::new();
    host::Error::Unlent { first, also }
}

/// Runs a query that reads each of these bodies over what `blobs` gives it, and counts its runs.
async fn read_all(
    blobs: &Together,
    ids: &[BlobId],
) -> (Result<std::result::Result<(), Refusal>>, usize) {
    let runs = std::sync::Arc::new(AtomicUsize::new(0));
    let read = with_bodies(blobs, crate::offload, |lent| {
        let (runs, ids) = (runs.clone(), ids.to_vec());
        move || {
            runs.fetch_add(1, Ordering::Relaxed);
            let mut lacked = ids.into_iter().filter(|id| lent.get(id).is_none());
            match lacked.next() {
                None => Ok(()),
                Some(first) => Err(host::Error::Unlent {
                    first,
                    also: lacked.collect(),
                }),
            }
        }
    });
    let read = read.await;
    (read, runs.load(Ordering::Relaxed))
}

/// Runs a query that reads one body over what `blobs` gives it.
async fn read(blobs: &Given) -> Result<std::result::Result<&'static str, Refusal>> {
    let (id, _) = chunk();
    with_bodies(blobs, crate::offload, |lent| {
        move || match lent.get(&id) {
            Some(_) => Ok("read"),
            None => Err(unlent(id)),
        }
    })
    .await
}

#[tokio::test]
async fn a_query_runs_again_over_the_body_it_was_given() {
    let (id, framed) = chunk();
    let gives = Given::of(Ok(Some(framed)));
    assert_eq!(read(&gives).await.unwrap(), Ok("read"));
    assert_eq!(gives.asked(), [id], "once");
}

#[tokio::test]
async fn a_read_that_waits_at_its_blobs_runs_again_over_the_body_it_was_given() {
    let (id, framed) = chunk();
    let gives = Given::of(Ok(Some(framed)));
    let read = with_bodies(&gives, crate::offload_waiting, |lent| async move {
        tokio::task::yield_now().await;
        let kept = lent.get(&id).map(|framed| framed.len());
        kept.ok_or(unlent(id))
    });
    assert_eq!(read.await.unwrap(), Ok(chunk().1.len()));
    assert_eq!(gives.asked(), [id], "once");
}

#[tokio::test]
async fn a_body_nothing_has_stays_unavailable_and_one_not_given_says_why() {
    let unavailable = |read| {
        matches!(
            read,
            Err(crate::Error::Host(host::Error::BlobUnavailable(_)))
        )
    };
    assert!(unavailable(read(&Given::of(Ok(None))).await));
    let full = Refusal::new(reason::WRONG_STATE, "r2 does not answer");
    let refused = read(&Given::of(Err(full.clone()))).await;
    assert_eq!(refused.unwrap(), Err(full));
}

#[tokio::test]
async fn a_query_that_misses_a_body_it_was_lent_ends() {
    let (id, framed) = chunk();
    let gives = Given::of(Ok(Some(framed)));
    let missed = with_bodies(&gives, crate::offload, |_| {
        move || -> host::Result<()> { Err(unlent(id)) }
    });
    assert!(missed.await.is_err());
    assert_eq!(gives.asked(), [id], "it is not asked for twice");
}

#[tokio::test]
async fn the_bodies_a_query_lacked_come_together_and_it_runs_once_more() {
    let (gives, ids) = (Together::default(), chunks(40));
    let (read, runs) = read_all(&gives, &ids).await;
    assert_eq!(read.unwrap(), Ok(()));
    assert_eq!(runs, 2);
    assert_eq!(*gives.asked.lock().unwrap(), ids, "each once");
    assert_eq!(gives.most.into_inner(), FETCHED_AT_ONCE);
}

#[tokio::test]
async fn one_not_given_refuses_the_query_only_once_nothing_it_reads_before_is_lacked() {
    let ids = chunks(3);
    let gives = Together {
        without: Some(ids[1]),
        ..Together::default()
    };
    let (read, runs) = read_all(&gives, &ids).await;
    assert_eq!(read.unwrap().unwrap_err().sentence, "r2 does not answer");
    assert_eq!(runs, 2);
    let asked = [ids[0], ids[1], ids[2], ids[1]];
    assert_eq!(*gives.asked.lock().unwrap(), asked);
}
