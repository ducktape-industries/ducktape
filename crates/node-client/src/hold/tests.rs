use std::collections::VecDeque;
use std::sync::Mutex as Locked;

use abi::Refusal;
use chain_frame::frame::Frame;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use tokio::sync::{mpsc, watch};

use super::{HoldSource, Holder, Holding, Kept};
use crate::wire::Status;
use crate::{Error, Heights, Result};

const EPOCH: u64 = 64;
const AT: u64 = 10;

struct Fake {
    answers: Locked<VecDeque<Result<Heights>>>,
}

impl HoldSource for Fake {
    async fn status(&self) -> Result<Status> {
        Ok(Status {
            network: "n".to_owned(),
            time: 0,
            block_time_ms: 1000,
            epoch_length: EPOCH,
            height: AT,
            tip: [AT as u8; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0; 32],
            roles: abi::Roles::default(),
        })
    }

    async fn hold_blobs(&self, _hold: &Frame) -> Result<Heights> {
        let next = self.answers.lock().unwrap().pop_front();
        next.expect("the test scripted an answer for every hold asked")
    }
}

fn answer() -> (Result<Heights>, mpsc::UnboundedSender<Result<u64>>) {
    let (heights, read) = mpsc::unbounded_channel();
    let answer = futures::stream::unfold(read, |mut read| async move {
        read.recv().await.map(|height| (height, read))
    })
    .boxed();
    (Ok(answer), heights)
}

fn refused() -> Result<Heights> {
    Err(Error::Refused(Refusal::new(
        abi::reason::UNAUTHORIZED,
        "only a member of the network holds released blobs at its source",
    )))
}

enum Told {
    Held { from: u64, kept: Kept },
    Unheld { refused: bool },
}

async fn driven(
    answers: Vec<Result<Heights>>,
    froms: watch::Receiver<Option<u64>>,
    script: impl std::future::Future<Output = ()>,
    told: mpsc::UnboundedSender<Told>,
) {
    let fake = Fake {
        answers: Locked::new(answers.into()),
    };
    let key = PrivateKey::from_seed(7);
    let holder = Holder {
        source: &fake,
        key: &key,
        network: b"n",
    };
    let tell = |holding: Holding<'_>| {
        let told_now = match holding {
            Holding::Held { from, kept } => Told::Held { from, kept },
            Holding::Unheld { refused, .. } => Told::Unheld { refused },
        };
        told.send(told_now).unwrap();
    };
    tokio::select! {
        biased;
        () = holder.hold(froms, |from| *from, tell) => panic!("the holder ended while its heights went on"),
        () = script => {}
    }
}

fn held_from(told: Option<Told>) -> (u64, Kept) {
    match told {
        Some(Told::Held { from, kept }) => (from, kept),
        _ => panic!("a hold was taken"),
    }
}

#[tokio::test]
async fn a_hold_the_node_ends_is_taken_again_at_once() {
    let (first, first_heights) = answer();
    let (second, second_heights) = answer();
    let (_froms, from) = watch::channel(Some(AT));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        let (from, _) = held_from(told.recv().await);
        assert_eq!(from, AT);
        drop(first_heights);
        let (from, _) = held_from(told.recv().await);
        assert_eq!(from, AT, "taken again with no new head");
        assert!(!second_heights.is_closed());
    };
    driven(vec![first, second], from, script, tell).await;
}

#[tokio::test]
async fn a_renewal_keeps_the_answer_a_read_began_under_until_the_read_ends() {
    let (first, first_heights) = answer();
    let (second, second_heights) = answer();
    let (_froms, from) = watch::channel(Some(AT));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        let (_, reading) = held_from(told.recv().await);
        let renews_at = AT + abi::chain::ANCHOR_WINDOW / 2;
        first_heights.send(Ok(renews_at - 1)).unwrap();
        first_heights.send(Ok(renews_at)).unwrap();
        let (_, _renewed) = held_from(told.recv().await);
        assert!(
            !first_heights.is_closed(),
            "a read that began under the first hold keeps its answer open"
        );
        drop(reading);
        assert!(
            first_heights.is_closed(),
            "once no read keeps it, the first answer closes"
        );
        assert!(!second_heights.is_closed(), "the renewed hold stays");
    };
    driven(vec![first, second], from, script, tell).await;
}

#[tokio::test]
async fn a_refused_hold_is_asked_again_only_in_the_next_epoch() {
    let (later, _later_heights) = answer();
    let (froms, from) = watch::channel(Some(AT));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        assert!(matches!(
            told.recv().await,
            Some(Told::Unheld { refused: true })
        ));
        froms.send(Some(EPOCH - 1)).unwrap();
        tokio::task::yield_now().await;
        froms.send(Some(EPOCH)).unwrap();
        let (from, _) = held_from(told.recv().await);
        assert_eq!(
            from, EPOCH,
            "the refused holder asked nothing more in the epoch it was refused"
        );
    };
    driven(vec![refused(), later], from, script, tell).await;
}
