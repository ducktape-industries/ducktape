// Bodies this node let go of: the network's state says which storages there are, and one that has a
// body gives it on its lane, checked here against the id it was asked for.

use std::future::Future;
use std::sync::Arc;

use abi::stowed::Stowed;
use abi::{BlobId, Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use halo::{Class, Medium};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::{Inner, Missed, reached};
use crate::contract::storage::{Answer, Ask, Kept, Label, PAGE, REASON, Storage, Storages};
use crate::id_of;

/// What a storage's answer is longer than the framed body or the reasons it carries.
const AROUND: u64 = 64;

/// The stowed blobs of a page of rosters, the last blob looked at or none past the end, and the
/// block that said so.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Walked {
    pub height: u64,
    pub stowed: Vec<(BlobId, Stowed)>,
    pub last: Option<BlobId>,
}

pub type Kinded = (Vec<(BlobId, Vec<String>)>, Option<BlobId>);

/// What the network's state says of the bodies no block reads. It reads rows, so it is asked off
/// the runtime.
pub trait Places: Send + Sync {
    fn storages(&self) -> Result<Storages, String>;

    /// What the network keeps of a stowed blob, and the block that said so.
    fn stowed(&self, id: &BlobId) -> Result<(u64, Option<Stowed>), String>;

    /// The next page of rosters past `after`.
    fn walked(&self, after: Option<BlobId>) -> Result<Walked, String>;

    /// The blobs of a page of rosters past `after` that are not stowed for each holder that said a
    /// kind no block reads, with the kinds those holders said, and the last blob looked at, or none
    /// past the end.
    fn unstowed(&self, after: Option<BlobId>) -> Result<Kinded, String>;

    /// How many kinds programs say no block of theirs reads.
    fn kinds_unread(&self) -> Result<u64, String>;
}

/// Why one storage gave no body.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ungiven {
    /// It or its place did not answer, and may have the body.
    Unanswered(String),
    /// It answered without it.
    Without(String),
}

impl Ungiven {
    fn why(&self) -> &str {
        match self {
            Ungiven::Unanswered(why) | Ungiven::Without(why) => why,
        }
    }
}

/// Why the storages gave no body: what a reader is told, and whether one that may have it did not
/// answer.
#[derive(Debug)]
pub(super) struct Unopened {
    refusal: Refusal,
    unanswered: bool,
}

impl Unopened {
    fn because(why: String) -> Unopened {
        Unopened {
            refusal: Refusal::new(reason::WRONG_STATE, why),
            unanswered: false,
        }
    }

    /// Why a round ended without the blob, where the members gave none either.
    pub(super) fn missed(&self, by_members: Missed) -> Missed {
        match by_members {
            Missed::Unheld if self.unanswered => Missed::Unanswered(Default::default()),
            Missed::Unreached(seen) if self.unanswered => Missed::Unanswered(seen),
            missed => missed,
        }
    }
}

fn stopped(why: &str) -> String {
    format!("stopped: {why}")
}

const UNREADABLE: &str = "answered what this node does not read";
const SOMETHING_ELSE: &str = "answered something else";

/// What a person who opens the body reads: where it is, and when it opens again.
fn told(ungiven: &[(String, Ungiven)]) -> String {
    match ungiven {
        [] => "This is in no storage the network lists now. It opens again once the one that has it is listed.".to_owned(),
        [(name, ungiven)] => format!(
            "This is kept in the storage {name}, which did not give it: {}. It opens again once {name} gives it.",
            ungiven.why()
        ),
        several => {
            let several = several.iter();
            let several = several.map(|(name, ungiven)| format!("{name}: {}", ungiven.why()));
            format!(
                "This is kept in storage and none gave it ({}). It opens again once one of them gives it.",
                several.collect::<Vec<_>>().join("; ")
            )
        }
    }
}

fn given(id: &BlobId, answer: &[u8]) -> Result<Vec<u8>, Ungiven> {
    let without = |why: &str| Err(Ungiven::Without(why.to_owned()));
    let framed = match abi::open::read(answer) {
        Some(Answer::Body(framed)) => framed,
        Some(Answer::Lacks) => return without("does not have it"),
        Some(Answer::Stopped(why)) => return Err(Ungiven::Unanswered(stopped(&why))),
        Some(Answer::Each(_)) => return without(SOMETHING_ELSE),
        None => return without(UNREADABLE),
    };
    let named = id_of(id.kind(), &framed).is_ok_and(|named| named == *id);
    match named {
        true => Ok(framed),
        false => without("gave other bytes"),
    }
}

fn said(asked: usize, answer: &[u8]) -> Result<Vec<Option<String>>, String> {
    match abi::open::read(answer) {
        Some(Answer::Each(said)) if said.len() == asked => Ok(said),
        Some(Answer::Stopped(why)) => Err(stopped(&why)),
        Some(_) => Err(SOMETHING_ELSE.to_owned()),
        None => Err(UNREADABLE.to_owned()),
    }
}

/// The first body a storage gives, and that storage. They are asked in turn, the next one also once
/// two blocks went by with no answer: whoever was asked before may still be the one that gives it.
async fn first_given<F>(
    storages: Vec<Storage>,
    applied: &watch::Sender<u64>,
    ask: impl Fn(Storage) -> F,
) -> Result<(Label, Vec<u8>), Vec<(String, Ungiven)>>
where
    F: Future<Output = Result<Vec<u8>, Ungiven>> + Send + 'static,
{
    let mut asked = JoinSet::new();
    let mut ungiven = Vec::new();
    let mut unasked = storages.into_iter();
    loop {
        if let Some(storage) = unasked.next() {
            let (name, label) = (storage.name.clone(), storage.label);
            let body = ask(storage);
            asked.spawn(async move { (name, label, body.await) });
        }
        let two_blocks_on = *applied.borrow() + 2;
        let is_another_left = unasked.len() > 0;
        tokio::select! {
            Some(answered) = asked.join_next() => match answered {
                Ok((_, label, Ok(body))) => return Ok((label, body)),
                Ok((name, _, Err(why))) => ungiven.push((name, why)),
                Err(_) => {}
            },
            () = reached(applied, two_blocks_on), if is_another_left => {}
            else => return Err(ungiven),
        }
    }
}

impl<M: Medium> Inner<M> {
    /// Reads the network's state off the runtime.
    pub(super) async fn looked<T: Send + 'static>(
        &self,
        look: impl FnOnce(&dyn Places) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let places = self.places.get().cloned().ok_or("the node only starts")?;
        tokio::task::spawn_blocking(move || look(&*places))
            .await
            .map_err(|error| error.to_string())?
    }

    /// Whether no block reads the body, so a node holds the blob as the network does without it.
    pub(super) fn unread(&self, id: &BlobId) -> bool {
        let stowed = self.places.get().map(|places| places.stowed(id));
        matches!(stowed, Some(Ok((_, Some(stowed)))) if stowed.unread())
    }

    pub(super) async fn from_elsewhere(
        self: &Arc<Self>,
        id: BlobId,
        class: Class,
    ) -> Result<Option<Vec<u8>>, Refusal> {
        let refusal = match self.given_by_storages(id, class).await {
            Ok(given) => return Ok(given),
            Err(unopened) => unopened.refusal,
        };
        tracing::warn!(target: "ducktape::blob", event = "blob_unstored", ?id, why = %refusal.sentence, "no storage gave a body no block reads");
        let row = self.store.stows().row(&id);
        let let_go = row.is_ok_and(|row| row.is_some_and(|row| row.gone));
        if let_go || self.round_of_members(&id, None, class).await.is_err() {
            return Err(refusal);
        }
        match self.store.framed(&id) {
            Ok(Some(framed)) => Ok(Some(framed)),
            Ok(None) | Err(_) => Err(refusal),
        }
    }

    /// The framed body of a blob no block reads, or none for one that members keep.
    pub(super) async fn given_by_storages(
        self: &Arc<Self>,
        id: BlobId,
        class: Class,
    ) -> Result<Option<Vec<u8>>, Unopened> {
        if self.places.get().is_none() {
            return Ok(None);
        }
        let found = self.looked(move |places| Ok((places.stowed(&id)?.1, places.storages()?)));
        let (stowed, network) = found
            .await
            .map_err(|why| Unopened::because(format!("Where this is kept was not read: {why}")))?;
        let Some(stowed) = stowed.filter(Stowed::unread) else {
            return Ok(None);
        };
        let ask = Ask::Get(Kept {
            id,
            since: stowed.since,
        });
        let framed_len = crate::header(&stowed.kind, stowed.len).len() as u64 + stowed.len;
        let most = framed_len.max(REASON as u64) + AROUND;
        let listed = network.listed().into_iter().map(|(storage, _)| storage);
        let storages = self.stowing.last_giver_first(listed.collect());
        let first = first_given(storages, &self.applied, |storage| {
            let (inner, ask) = (self.clone(), ask.clone());
            async move {
                let answer = inner.asked_of(&storage, &ask, most, class).await;
                given(&id, &answer.map_err(Ungiven::Unanswered)?)
            }
        });
        match first.await {
            Ok((label, framed)) => {
                self.stowing.gave(label);
                Ok(Some(framed))
            }
            Err(ungiven) => {
                let unanswered =
                    |(_, why): &(String, Ungiven)| matches!(why, Ungiven::Unanswered(_));
                Err(Unopened {
                    unanswered: ungiven.iter().any(unanswered),
                    ..Unopened::because(told(&ungiven))
                })
            }
        }
    }

    /// What a storage says of each blob of an `Ask::Have` or an `Ask::Drop`.
    pub(super) async fn each_of(
        &self,
        storage: &Storage,
        ask: &Ask,
        blobs: usize,
    ) -> Result<Vec<Option<String>>, String> {
        let most = PAGE as u64 * (REASON as u64 + AROUND);
        let answer = self.asked_of(storage, ask, most, Class::Client).await?;
        said(blobs, &answer)
    }

    /// The framed body of a blob a member asked this node for and it has not: that member's state
    /// may be older than the block since which storages have it, and no member's own need be.
    pub(super) async fn passed_on(self: &Arc<Self>, id: BlobId) -> Option<Vec<u8>> {
        let given = self.given_by_storages(id, Class::Client).await;
        given.ok().flatten()
    }

    async fn asked_of(
        &self,
        storage: &Storage,
        ask: &Ask,
        most: u64,
        class: Class,
    ) -> Result<Vec<u8>, String> {
        let node = PublicKey::decode(Copying(storage.node.as_slice()))
            .map_err(|error| format!("its node's key does not read: {error}"))?;
        (self.halo.plane())
            .asked_relayed(&storage.lane, &node, class, &[], &abi::encode(ask), most)
            .await
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame;

    #[test]
    fn a_storage_s_answer_is_the_body_only_where_it_is_the_blob_asked_for() {
        let framed = frame("chunk", b"body").unwrap();
        let id = id_of(abi::HashKind::Sha256, &framed).unwrap();
        let body = |framed: &[u8]| abi::encode(&Answer::Body(framed.to_vec()));
        assert_eq!(given(&id, &body(&framed)), Ok(framed.clone()));
        let other = frame("chunk", b"other").unwrap();
        assert!(given(&id, &body(&other)).is_err());
        assert!(given(&id, &abi::encode(&Answer::Lacks)).is_err());
        assert!(given(&id, &abi::encode(&Answer::Each(Vec::new()))).is_err());
        let stopped = given(&id, &abi::encode(&Answer::Stopped("no key".into())));
        let unanswered = Ungiven::Unanswered("stopped: no key".to_owned());
        assert_eq!(stopped, Err(unanswered));
        assert!(given(&id, b"").is_err());
    }

    fn storage(name: &str, label: u8) -> Storage {
        Storage {
            name: name.into(),
            label: [label; 32],
            program: "folder".into(),
            node: Vec::new(),
            lane: "folder/bodies".into(),
        }
    }

    #[tokio::test]
    async fn a_reader_goes_on_to_the_next_storage_while_the_first_hangs() {
        let applied = watch::Sender::new(7);
        let storages = vec![storage("nas", 1), storage("bucket", 2)];
        let hangs = |storage: Storage| async move {
            if storage.label == [1; 32] {
                std::future::pending::<()>().await;
            }
            Ok(b"body".to_vec())
        };
        let given = first_given(storages, &applied, hangs);
        let blocks = async {
            loop {
                applied.send_modify(|height| *height += 1);
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            given = given => assert_eq!(given, Ok(([2; 32], b"body".to_vec()))),
            () = blocks => {}
        }
    }

    #[tokio::test]
    async fn a_storage_without_the_body_has_the_next_one_asked_with_no_block() {
        let applied = watch::Sender::new(7);
        let storages = || vec![storage("nas", 1), storage("bucket", 2)];
        let one_has_it = |storage: Storage| async move {
            match storage.label == [2; 32] {
                true => Ok(b"body".to_vec()),
                false => Err(Ungiven::Without("does not have it".into())),
            }
        };
        let given = first_given(storages(), &applied, one_has_it).await;
        assert_eq!(given, Ok(([2; 32], b"body".to_vec())));
        let none = |storage: Storage| async move { Err(Ungiven::Unanswered(storage.name)) };
        let ungiven = first_given(storages(), &applied, none).await.unwrap_err();
        let each = ["nas", "bucket"].map(|name| (name.into(), Ungiven::Unanswered(name.into())));
        assert_eq!(ungiven, each);
    }

    #[test]
    fn a_blob_no_member_has_is_asked_for_again_only_where_a_storage_did_not_answer() {
        let missed = |unanswered| {
            let unopened = Unopened {
                unanswered,
                ..Unopened::because("not given".into())
            };
            unopened.missed(Missed::Unheld)
        };
        assert_eq!(missed(false), Missed::Unheld);
        assert_eq!(missed(true), Missed::Unanswered(Default::default()));
    }

    #[test]
    fn a_storage_answers_a_page_only_with_a_word_for_each_blob() {
        let each = abi::encode(&Answer::Each(vec![None, Some("too long".into())]));
        assert_eq!(said(2, &each), Ok(vec![None, Some("too long".to_owned())]));
        assert!(said(3, &each).is_err());
        assert!(said(2, &abi::encode(&Answer::Lacks)).is_err());
    }
}
