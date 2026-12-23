use std::collections::VecDeque;
use std::sync::Mutex;

use futures::channel::oneshot;
use host::Wanted;

use super::*;

const ME: &[u8] = b"me";

type Started = Arc<Mutex<VecDeque<(String, oneshot::Sender<Ended>)>>>;

/// The codes a change waits to bring, each with who signed for it.
#[derive(Default)]
struct Told {
    signed: BTreeMap<BlobId, Vec<Vec<u8>>>,
    unread: bool,
}

impl Chain for Told {
    async fn signers(&self, code: &BlobId) -> Result<Option<Vec<Vec<u8>>>> {
        match self.unread {
            true => Err(crate::Error::Stopped),
            false => Ok(self.signed.get(code).cloned()),
        }
    }

    fn wasm(&self, _code: &BlobId) -> Result<Option<Vec<u8>>> {
        Ok(Some(Vec::new()))
    }
}

struct Played {
    desk: Desk,
    chain: Told,
    started: Started,
    preparing: Preparing,
}

fn code(n: u8) -> BlobId {
    BlobId::Sha256([n; 32])
}

impl Played {
    async fn new(codes: &[u8]) -> Played {
        let started = Started::default();
        let starting = started.clone();
        let desk = Desk::new(move |job: Job| {
            let (ends, ended) = oneshot::channel();
            starting.lock().unwrap().push_back((job.code, ends));
            async move { ended.await.unwrap_or(Ended::Cut) }.boxed()
        });
        let preparing = Preparing {
            height: 1,
            anew: true,
            moved: true,
            asked: Vec::new(),
            engines: Vec::new(),
            memory_bytes: 1,
            counts: true,
            validators: vec![b"other".to_vec(), ME.to_vec()],
        };
        let mut played = Played {
            desk,
            chain: Told::default(),
            started,
            preparing,
        };
        for n in codes {
            played.asks(*n, Some(1), false);
        }
        assert!(played.block().await.is_empty());
        played
    }

    fn asks(&mut self, n: u8, by: Option<u64>, first: bool) {
        let code = code(n);
        self.chain.signed.entry(code).or_default();
        self.preparing.asked.push(Wanted { code, by, first });
        self.preparing.moved = true;
    }

    async fn block(&mut self) -> Vec<Owed> {
        self.preparing.height += 1;
        self.passes().await.unwrap()
    }

    async fn passes(&mut self) -> Result<Vec<Owed>> {
        let holds = |key: &[u8]| key == ME;
        let owed = self.desk.work(&self.preparing, &self.chain, holds).await;
        self.preparing.asked.clear();
        self.preparing.anew = false;
        self.preparing.moved = false;
        owed
    }

    fn starts(&self) -> Option<(BlobId, oneshot::Sender<Ended>)> {
        let (name, ends) = self.started.lock().unwrap().pop_front()?;
        let codes = (0..=u8::MAX).map(code);
        let named = codes.into_iter().find(|code| blob::name_of(code) == name);
        Some((named.unwrap(), ends))
    }

    async fn ends(&mut self, ends: oneshot::Sender<Ended>, with: Ended) -> Vec<Owed> {
        ends.send(with).unwrap();
        let (of, ended) = self.desk.ended().await;
        match self.desk.settle(of, ended, self.preparing.height) {
            true => self.passes().await.unwrap(),
            false => Vec::new(),
        }
    }
}

fn mine(n: u8) -> Vec<Owed> {
    vec![Owed {
        code: code(n),
        key: ME.to_vec(),
    }]
}

#[tokio::test]
async fn what_the_vote_brings_and_what_fills_a_role_wait_for_no_account() {
    let mut played = Played::new(&[1, 2]).await;
    let (first, _never) = played.starts().unwrap();
    assert_eq!(first, code(1));
    played.asks(3, None, true);
    played.block().await;
    let (second, ends) = played.starts().unwrap();
    assert_eq!(second, code(3));
    assert!(played.starts().is_none());
    assert_eq!(played.ends(ends, Ended::Kept).await, mine(3));
}

#[tokio::test]
async fn a_seated_node_signs_what_it_prepared_once_and_again_only_when_no_block_can_carry_it() {
    let mut played = Played::new(&[1]).await;
    let (_, ends) = played.starts().unwrap();
    assert_eq!(played.ends(ends, Ended::Kept).await, mine(1));
    let sent = played.preparing.height;
    while played.preparing.height < sent + ANCHOR_WINDOW {
        assert!(played.block().await.is_empty());
    }
    assert_eq!(played.block().await, mine(1));
    played.chain.signed.insert(code(1), vec![ME.to_vec()]);
    played.preparing.height += ANCHOR_WINDOW;
    assert!(played.block().await.is_empty());
    assert!(played.desk.kept.is_empty());
    assert!(played.starts().is_none());
}

#[tokio::test]
async fn a_node_signs_nothing_where_it_is_not_seated_or_the_network_counts_no_signature() {
    let mut played = Played::new(&[1]).await;
    played.preparing.validators = vec![b"other".to_vec()];
    let (_, ends) = played.starts().unwrap();
    assert!(played.ends(ends, Ended::Kept).await.is_empty());
    played.preparing.validators.push(ME.to_vec());
    played.preparing.counts = false;
    assert!(played.block().await.is_empty());
    played.preparing.counts = true;
    assert_eq!(played.block().await, mine(1));
}

#[tokio::test]
async fn a_signature_the_chain_could_not_be_asked_about_is_made_at_a_later_block() {
    let mut played = Played::new(&[1]).await;
    let (_, ends) = played.starts().unwrap();
    played.chain.unread = true;
    ends.send(Ended::Kept).unwrap();
    let (of, ended) = played.desk.ended().await;
    assert!(played.desk.settle(of, ended, played.preparing.height));
    assert!(played.passes().await.is_err());
    played.chain.unread = false;
    assert_eq!(played.block().await, mine(1));
}

#[tokio::test]
async fn a_hopeless_code_is_prepared_again_only_once_all_is_told_anew() {
    let mut played = Played::new(&[1, 2]).await;
    let (_, ends) = played.starts().unwrap();
    assert!(played.ends(ends, Ended::Hopeless).await.is_empty());
    let (next, ends) = played.starts().unwrap();
    assert_eq!(next, code(2));
    assert_eq!(played.ends(ends, Ended::Kept).await, mine(2));
    played.block().await;
    assert!(played.starts().is_none());
    played.preparing.memory_bytes += 1;
    played.preparing.anew = true;
    played.asks(1, Some(1), false);
    played.block().await;
    assert_eq!(played.starts().unwrap().0, code(1));
}

#[tokio::test]
async fn a_cut_preparation_runs_again_at_a_later_block() {
    let mut played = Played::new(&[1]).await;
    let (_, ends) = played.starts().unwrap();
    assert!(played.ends(ends, Ended::Cut).await.is_empty());
    assert!(played.starts().is_none());
    played.block().await;
    let (again, ends) = played.starts().unwrap();
    assert_eq!(again, code(1));
    assert_eq!(played.ends(ends, Ended::Kept).await, mine(1));
}

#[tokio::test]
async fn a_code_the_chain_could_not_be_asked_about_is_prepared_at_a_later_block() {
    let mut played = Played::new(&[]).await;
    played.chain.unread = true;
    played.asks(1, Some(1), false);
    played.preparing.height += 1;
    assert!(played.passes().await.is_err());
    assert!(played.starts().is_none());
    let (of, ended) = played.desk.ended().await;
    assert!(!played.desk.settle(of, ended, played.preparing.height));
    played.chain.unread = false;
    played.block().await;
    assert_eq!(played.starts().unwrap().0, code(1));
}

#[tokio::test]
async fn a_code_that_waits_no_more_ends_its_process_and_no_other_of_them_starts() {
    let mut played = Played::new(&[1, 2, 3]).await;
    let (_, mut ends) = played.starts().unwrap();
    played.chain.signed.remove(&code(1));
    played.chain.signed.remove(&code(2));
    played.preparing.moved = true;
    played.block().await;
    ends.cancellation().await;
    assert_eq!(played.starts().unwrap().0, code(3));
}

#[tokio::test]
async fn a_code_asked_for_in_both_lanes_is_prepared_once() {
    let mut played = Played::new(&[1]).await;
    let (_, mut slower) = played.starts().unwrap();
    played.asks(1, None, true);
    played.block().await;
    let (again, ends) = played.starts().unwrap();
    assert_eq!(again, code(1));
    assert_eq!(played.ends(ends, Ended::Kept).await, mine(1));
    slower.cancellation().await;
    played.block().await;
    assert!(played.starts().is_none());
}
