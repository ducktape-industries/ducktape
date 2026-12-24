use std::sync::Mutex;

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

fn chunk() -> (BlobId, Vec<u8>) {
    let framed = blob::frame("chunk", b"a").unwrap();
    (blob::contract::Entry::of(&framed).unwrap().id, framed)
}

/// Runs a query that reads one body over what `blobs` gives it.
async fn read(blobs: &Given) -> Result<std::result::Result<&'static str, Refusal>> {
    let (id, _) = chunk();
    with_bodies(blobs, crate::offload, |lent| {
        move || match lent.get(&id) {
            Some(_) => Ok("read"),
            None => Err(host::Error::BlobUnavailable(id)),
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
        kept.ok_or(host::Error::BlobUnavailable(id))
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
        move || -> host::Result<()> { Err(host::Error::BlobUnavailable(id)) }
    });
    assert!(missed.await.is_err());
    assert_eq!(gives.asked(), [id], "it is not asked for twice");
}
