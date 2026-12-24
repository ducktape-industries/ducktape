use std::collections::BTreeMap;
use std::convert::Infallible;

use abi::{Refusal, reason};
use commonware_cryptography::Signer as _;
use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded as heights};
use node::Block;
use node_client::wire::Status;
use node_client::{BlobsHeld, Error};
use statesync::{Anchor, Head};
use tokio::sync::mpsc;

use super::*;

const NETWORK: &[u8] = b"n";
const HEAD: u64 = 5_801_335;

/// What a join asked its source for; a hold waits for what the test answers.
enum Asked {
    Hold {
        from: u64,
        answer: oneshot::Sender<node_client::Result<BlobsHeld>>,
    },
    Head,
}

#[derive(Clone)]
struct Source(mpsc::UnboundedSender<Asked>);

impl HoldSource for Source {
    async fn status(&self) -> node_client::Result<Status> {
        Ok(Status {
            network: "n".to_owned(),
            time: 0,
            block_time_ms: 1000,
            epoch_length: 64,
            height: HEAD,
            tip: [7; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: abi::Roles::default(),
        })
    }

    async fn hold_blobs(&self, hold: &node::Frame) -> node_client::Result<BlobsHeld> {
        let held = node::verify_hold(&hold.encode(), NETWORK).unwrap();
        let from = abi::decode(&held.payload).unwrap();
        let (answer, answered) = oneshot::channel();
        self.0.send(Asked::Hold { from, answer }).ok().unwrap();
        answered.await.unwrap()
    }
}

impl Exchange for Source {
    type Error = Infallible;

    async fn exchange(&self, _: Request) -> Result<Response, Infallible> {
        unreachable!("the join of these tests reads heads alone")
    }

    async fn hold(&self, past: Option<u64>) -> Result<Held, Infallible> {
        self.0.send(Asked::Head).ok().unwrap();
        let block = Block {
            height: past.map_or(HEAD, |past| past + 1),
            ..Block::genesis(NETWORK, 0)
        };
        Ok(Held::unheld(Response::Head(Head {
            tip: block.tip(),
            anchor: Anchor::Genesis(block),
            targets: BTreeMap::new(),
        })))
    }

    fn stream_blobs(
        &self,
        _: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        futures::stream::empty()
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        unreachable!("the join of these tests reads heads alone")
    }
}

/// A hold that lasts until what it answers through is dropped.
fn held() -> (BlobsHeld, UnboundedSender<node_client::Result<u64>>) {
    let (lasts, applied) = heights();
    let held = BlobsHeld {
        reaches: Some(HEAD - 250),
        heights: applied.boxed(),
    };
    (held, lasts)
}

async fn hold_asked(
    asked: &mut mpsc::UnboundedReceiver<Asked>,
) -> oneshot::Sender<node_client::Result<BlobsHeld>> {
    match asked.recv().await {
        Some(Asked::Hold { from: 0, answer }) => answer,
        Some(Asked::Hold { from, .. }) => panic!("the hold leaves out what went before {from}"),
        _ => panic!("the join read a head its source holds nothing for"),
    }
}

async fn head_asked(asked: &mut mpsc::UnboundedReceiver<Asked>) {
    assert!(matches!(asked.recv().await, Some(Asked::Head)));
}

#[tokio::test]
async fn a_join_reads_its_first_head_once_its_source_answered_the_hold() {
    let (asks, mut asked) = mpsc::unbounded_channel();
    let key = PrivateKey::from_seed(7);
    let joined = joining(Source(asks), &key, NETWORK, |source| async move {
        source.hold(None).await.unwrap();
        "joined"
    });
    let script = async {
        let answer = hold_asked(&mut asked).await;
        tokio::task::yield_now().await;
        assert!(
            asked.try_recv().is_err(),
            "no head is read before the answer"
        );
        let (held, lasts) = held();
        answer.send(Ok(held)).ok().unwrap();
        head_asked(&mut asked).await;
        lasts
    };
    let (joined, _lasts) = tokio::join!(joined, script);
    assert_eq!(joined, "joined");
}

#[tokio::test]
async fn a_join_whose_source_refuses_the_hold_goes_on() {
    let (asks, mut asked) = mpsc::unbounded_channel();
    let key = PrivateKey::from_seed(7);
    let joined = joining(Source(asks), &key, NETWORK, |source| async move {
        source.hold(None).await.unwrap();
        "joined"
    });
    let script = async {
        let refusal = Refusal::new(reason::UNAUTHORIZED, "not a member");
        let answer = hold_asked(&mut asked).await;
        answer.send(Err(Error::Refused(refusal))).ok().unwrap();
        head_asked(&mut asked).await;
    };
    let (joined, ()) = tokio::join!(joined, script);
    assert_eq!(joined, "joined");
}

#[tokio::test]
async fn a_hold_its_source_lost_is_asked_again_with_the_next_head_the_join_reads() {
    let (asks, mut asked) = mpsc::unbounded_channel();
    let (goes_on, went_on) = oneshot::channel::<()>();
    let (ends, ended) = oneshot::channel::<()>();
    let key = PrivateKey::from_seed(7);
    let joined = joining(Source(asks), &key, NETWORK, |source| async move {
        source.hold(None).await.unwrap();
        went_on.await.unwrap();
        source.hold(Some(HEAD)).await.unwrap();
        ended.await.unwrap();
    });
    let script = async {
        let (first, lasts) = held();
        hold_asked(&mut asked).await.send(Ok(first)).ok().unwrap();
        head_asked(&mut asked).await;
        drop(lasts);
        let unanswered = hold_asked(&mut asked).await;
        unanswered.send(Err(Error::Short)).ok().unwrap();
        goes_on.send(()).unwrap();
        head_asked(&mut asked).await;
        let (again, _lasts) = held();
        hold_asked(&mut asked).await.send(Ok(again)).ok().unwrap();
        ends.send(()).unwrap();
    };
    tokio::join!(joined, script);
}
