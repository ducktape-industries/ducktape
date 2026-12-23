use std::collections::VecDeque;
use std::sync::Mutex as Locked;

use abi::Refusal;
use chain_frame::frame::Frame;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use tokio::sync::{mpsc, watch};

use super::{HoldSource, Holder, Holding, Wanted};
use crate::wire::Status;
use crate::{BlobsHeld, Error, Result};

const EPOCH: u64 = 64;
const AT: u64 = 10;

struct Fake {
    answers: Locked<VecDeque<Result<BlobsHeld>>>,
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

    async fn hold_blobs(&self, _hold: &Frame) -> Result<BlobsHeld> {
        let next = self.answers.lock().unwrap().pop_front();
        next.expect("the test scripted an answer for every hold asked")
    }
}

fn answer() -> (Result<BlobsHeld>, mpsc::UnboundedSender<Result<u64>>) {
    reaching(None)
}

fn reaching(reaches: Option<u64>) -> (Result<BlobsHeld>, mpsc::UnboundedSender<Result<u64>>) {
    let (sent, read) = mpsc::unbounded_channel();
    let heights = futures::stream::unfold(read, |mut read| async move {
        read.recv().await.map(|height| (height, read))
    })
    .boxed();
    (Ok(BlobsHeld { reaches, heights }), sent)
}

fn refused() -> Result<BlobsHeld> {
    Err(Error::Refused(Refusal::new(
        abi::reason::UNAUTHORIZED,
        "only a member of the network holds released blobs at its source",
    )))
}

fn wanted(at: u64, from: u64) -> Option<Wanted> {
    Some(Wanted { at, from })
}

enum Told {
    Held { from: u64, later: Option<u64> },
    Unheld { refused: bool },
}

async fn driven(
    answers: Vec<Result<BlobsHeld>>,
    wants: watch::Receiver<Option<Wanted>>,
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
            Holding::Held { from, later } => Told::Held { from, later },
            Holding::Unheld { refused, .. } => Told::Unheld { refused },
        };
        told.send(told_now).unwrap();
    };
    tokio::select! {
        biased;
        () = holder.hold(wants, |wanted| *wanted, tell) => panic!("the holder ended while its heights went on"),
        () = script => {}
    }
}

fn held_from(told: Option<Told>) -> u64 {
    held_later(told).0
}

fn held_later(told: Option<Told>) -> (u64, Option<u64>) {
    match told {
        Some(Told::Held { from, later }) => (from, later),
        _ => panic!("a hold was taken"),
    }
}

#[tokio::test]
async fn a_hold_the_node_cuts_short_is_taken_again_and_says_how_far_back_it_goes() {
    let (first, first_heights) = reaching(Some(AT - 4));
    let (second, second_heights) = reaching(Some(AT - 1));
    let (_wants, wants) = watch::channel(wanted(AT, AT - 4));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        let whole = held_later(told.recv().await);
        assert_eq!(whole, (AT - 4, None));
        drop(first_heights);
        let short = held_later(told.recv().await);
        assert_eq!(short, (AT - 4, Some(AT - 1)));
        assert!(!second_heights.is_closed(), "the short hold is kept");
    };
    driven(vec![first, second], wants, script, tell).await;
}

#[tokio::test]
async fn a_reader_that_asks_how_far_back_a_node_holds_hears_what_the_node_says() {
    let (told, _told_heights) = reaching(Some(AT));
    let (untold, _untold_heights) = answer();
    let fake = Fake {
        answers: Locked::new(vec![told, untold, refused()].into()),
    };
    let key = PrivateKey::from_seed(7);
    let holder = Holder {
        source: &fake,
        key: &key,
        network: b"n",
    };
    assert_eq!(holder.reaches(AT - 4).await.unwrap(), Some(AT));
    assert_eq!(holder.reaches(AT - 4).await.unwrap(), None);
    let refused = holder.reaches(AT - 4).await.unwrap_err();
    assert!(refused.transient().is_none());
}

#[tokio::test]
async fn a_hold_the_node_ends_is_taken_again_at_once() {
    let (first, first_heights) = answer();
    let (second, second_heights) = answer();
    let (_wants, wants) = watch::channel(wanted(AT, AT));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        assert_eq!(held_from(told.recv().await), AT);
        drop(first_heights);
        assert_eq!(
            held_from(told.recv().await),
            AT,
            "taken again with no new head"
        );
        assert!(!second_heights.is_closed());
    };
    driven(vec![first, second], wants, script, tell).await;
}

#[tokio::test]
async fn a_renewal_holds_from_the_height_wanted_then_and_lets_the_old_answer_go() {
    let (first, first_heights) = answer();
    let (second, second_heights) = answer();
    let (want, wants) = watch::channel(wanted(AT, AT - 4));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        assert_eq!(held_from(told.recv().await), AT - 4);
        let renews_at = AT + abi::chain::ANCHOR_WINDOW / 2;
        first_heights.send(Ok(renews_at - 1)).unwrap();
        want.send(wanted(renews_at, AT - 2)).unwrap();
        first_heights.send(Ok(renews_at)).unwrap();
        assert_eq!(
            held_from(told.recv().await),
            AT - 2,
            "renewed from the lowest height wanted at the renewal, not from the newest head"
        );
        assert!(
            first_heights.is_closed(),
            "the renewal lets the first answer go"
        );
        assert!(!second_heights.is_closed(), "the renewed hold stays");
    };
    driven(vec![first, second], wants, script, tell).await;
}

#[tokio::test]
async fn a_refused_hold_is_asked_again_only_in_the_next_epoch_of_its_holder() {
    let (later, _later_heights) = answer();
    let (want, wants) = watch::channel(wanted(AT, AT));
    let (tell, mut told) = mpsc::unbounded_channel();
    let script = async move {
        assert!(matches!(
            told.recv().await,
            Some(Told::Unheld { refused: true })
        ));
        want.send(wanted(EPOCH - 1, AT + 1)).unwrap();
        tokio::task::yield_now().await;
        want.send(wanted(EPOCH, AT + 2)).unwrap();
        assert_eq!(
            held_from(told.recv().await),
            AT + 2,
            "asked again once its holder stood in the next epoch, though it holds from below it"
        );
    };
    driven(vec![refused(), later], wants, script, tell).await;
}
