// Bodies this node let go of: the network's state says which storages there are, and one that has a
// body gives it on its lane, checked here against the id it was asked for.

use std::sync::Arc;

use abi::stowed::Stowed;
use abi::{BlobId, Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use halo::Class;

use super::Inner;
use crate::contract::storage::{Answer, Ask, Kept, PAGE, REASON, Storage, Storages};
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

fn unopened(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

/// What a person who opens the body reads: where it is, and when it opens again.
fn ungiven(unanswered: &[(&str, String)]) -> String {
    match unanswered {
        [] => "This is in no storage the network lists now. It opens again once the one that has it is listed.".to_owned(),
        [(name, why)] => format!(
            "This is kept in the storage {name}, which did not give it: {why}. It opens again once {name} gives it."
        ),
        several => {
            let several = several.iter().map(|(name, why)| format!("{name}: {why}"));
            format!(
                "This is kept in storage and none gave it ({}). It opens again once one of them gives it.",
                several.collect::<Vec<_>>().join("; ")
            )
        }
    }
}

fn read(answer: &[u8]) -> Result<Answer, String> {
    match abi::open::read(answer) {
        Some(Answer::Stopped(why)) => Err(format!("stopped: {why}")),
        Some(answer) => Ok(answer),
        None => Err("answered what this node does not read".to_owned()),
    }
}

fn given(id: &BlobId, answer: &[u8]) -> Result<Vec<u8>, String> {
    let framed = match read(answer)? {
        Answer::Body(framed) => framed,
        Answer::Lacks => return Err("does not have it".to_owned()),
        Answer::Stopped(_) | Answer::Each(_) => return Err("answered something else".to_owned()),
    };
    let named = id_of(id.kind(), &framed).is_ok_and(|named| named == *id);
    match named {
        true => Ok(framed),
        false => Err("gave other bytes".to_owned()),
    }
}

fn said(asked: usize, answer: &[u8]) -> Result<Vec<Option<String>>, String> {
    match read(answer)? {
        Answer::Each(said) if said.len() == asked => Ok(said),
        _ => Err("answered something else".to_owned()),
    }
}

impl Inner {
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
        let given = self.given_by_storages(id, class).await;
        let Err(refusal) = given else {
            return given;
        };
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
        &self,
        id: BlobId,
        class: Class,
    ) -> Result<Option<Vec<u8>>, Refusal> {
        if self.places.get().is_none() {
            return Ok(None);
        }
        let found = self.looked(move |places| Ok((places.stowed(&id)?.1, places.storages()?)));
        let (stowed, network) = found
            .await
            .map_err(|why| unopened(format!("Where this is kept was not read: {why}")))?;
        let Some(stowed) = stowed.filter(Stowed::unread) else {
            return Ok(None);
        };
        let ask = Ask::Get(Kept {
            id,
            since: stowed.since,
        });
        let framed_len = crate::header(&stowed.kind, stowed.len).len() as u64 + stowed.len;
        let storages = network.listed();
        let mut unanswered = Vec::new();
        for (storage, _) in &storages {
            let most = framed_len.max(REASON as u64) + AROUND;
            let answer = self.asked_of(storage, &ask, most, class).await;
            match answer.and_then(|answer| given(&id, &answer)) {
                Ok(framed) => return Ok(Some(framed)),
                Err(why) => unanswered.push((storage.name.as_str(), why)),
            }
        }
        let why = ungiven(&unanswered);
        tracing::warn!(target: "ducktape::blob", event = "blob_unstored", ?id, %why, "no storage gave a body no block reads");
        Err(unopened(why))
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
    pub(super) async fn passed_on(&self, id: BlobId) -> Option<Vec<u8>> {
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
        assert_eq!(stopped, Err("stopped: no key".to_owned()));
        assert!(given(&id, b"").is_err());
    }

    #[test]
    fn a_storage_answers_a_page_only_with_a_word_for_each_blob() {
        let each = abi::encode(&Answer::Each(vec![None, Some("too long".into())]));
        assert_eq!(said(2, &each), Ok(vec![None, Some("too long".to_owned())]));
        assert!(said(3, &each).is_err());
        assert!(said(2, &abi::encode(&Answer::Lacks)).is_err());
    }
}
