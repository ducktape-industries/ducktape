use std::collections::VecDeque;
use std::sync::Mutex;

use futures::channel::oneshot;
use host::Wanted;

use super::*;

const ME: &[u8] = b"me";

type Started = Arc<Mutex<VecDeque<(String, oneshot::Sender<Ended>)>>>;

/// The codes a change waits to bring, each with who signed for it, and those a program runs.
#[derive(Default)]
struct Told {
    signed: BTreeMap<BlobId, Vec<Vec<u8>>>,
    runs: BTreeSet<BlobId>,
    unread: bool,
}

impl Chain for Told {
    async fn signers(&self, code: &BlobId) -> Result<Option<Vec<Vec<u8>>>> {
        match self.unread {
            true => Err(crate::Error::Stopped),
            false => Ok(self.signed.get(code).cloned()),
        }
    }

    fn names(&self, code: &BlobId) -> bool {
        self.runs.contains(code)
    }

    fn wasm(&self, _code: &BlobId) -> Result<Option<Vec<u8>>> {
        Ok(Some(Vec::new()))
    }
}

struct Played {
    images: tempfile::TempDir,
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
        let images = tempfile::tempdir().unwrap();
        let desk = Desk::new(images.path().to_path_buf(), move |job: Job| {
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
            images,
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

    /// Leaves what an engine makes of a code, as each of two engines would.
    fn compiled(&self, n: u8) {
        for engine in ["one", "other"] {
            let folder = self.images.path().join(engine);
            std::fs::create_dir_all(&folder).unwrap();
            for kept in ["image", "image.sum", "rewritten"] {
                let name = blob::name_of(&code(n));
                std::fs::write(folder.join(format!("{name}.{kept}")), b"x").unwrap();
            }
        }
    }

    fn holds(&self) -> Vec<BlobId> {
        let held = Runtime::kept_codes(self.images.path()).into_iter();
        held.map(|name| blob::id_named(&name).unwrap()).collect()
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
async fn a_hopeless_code_is_not_signed_and_prepared_again_only_once_all_is_told_anew() {
    for past in [Past::Memory, Past::Stack, Past::Compiler] {
        let mut played = Played::new(&[1, 2]).await;
        let (_, ends) = played.starts().unwrap();
        assert!(played.ends(ends, Ended::Hopeless(past)).await.is_empty());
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

#[tokio::test]
async fn what_was_compiled_of_a_code_goes_once_no_program_runs_it_and_no_change_brings_it() {
    let mut played = Played::new(&[1]).await;
    played.chain.runs.extend([code(2), code(3)]);
    for n in 1..=4 {
        played.compiled(n);
    }
    played.block().await;
    assert_eq!(played.holds(), [1, 2, 3, 4].map(code), "nothing moved");
    played.preparing.moved = true;
    played.block().await;
    assert_eq!(played.holds(), [1, 2, 3].map(code));
    played.chain.signed.remove(&code(1));
    played.chain.runs = BTreeSet::from([code(1), code(3)]);
    played.preparing.moved = true;
    played.block().await;
    assert_eq!(played.holds(), [1, 3].map(code));
}

#[tokio::test]
async fn a_code_whose_modules_went_is_compiled_again_when_a_change_asks_for_it_again() {
    let mut played = Played::new(&[1]).await;
    played.preparing.validators.clear();
    let (_, ends) = played.starts().unwrap();
    played.compiled(1);
    assert!(played.ends(ends, Ended::Kept).await.is_empty());
    played.chain.signed.remove(&code(1));
    played.preparing.moved = true;
    played.block().await;
    assert!(played.holds().is_empty());
    played.asks(1, Some(1), false);
    played.block().await;
    assert_eq!(played.starts().unwrap().0, code(1));
}

#[tokio::test]
async fn a_code_the_chain_could_not_be_asked_about_keeps_its_modules() {
    let mut played = Played::new(&[]).await;
    played.compiled(1);
    played.chain.unread = true;
    played.preparing.moved = true;
    played.preparing.height += 1;
    assert!(played.passes().await.is_err());
    assert_eq!(played.holds(), [code(1)]);
}
