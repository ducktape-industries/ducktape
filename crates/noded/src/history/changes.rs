//! Each validator-set change this node saw, kept past every pruning as a header a light client
//! accepts: the first opened close of a new set, or a later one of it whose signers link the set before.
//! The writer keeps one after an opening; `/v1/prove/changes` reads them in epoch order.
#[cfg(test)]
mod tests;

use std::sync::Arc;

use abi::prove::{CertificateKind, Change, Changes, Header, StateProof};
use borsh::{BorshDeserialize, BorshSerialize};
use fluent31::{Db, WriteBatch};
use node::Node;

use super::History;
use crate::crosspond::{self, Closed, Opened, Unbuilt};
use crate::{Context, Error, Result, offload};

const CHANGE: &[u8] = b"x/";

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[borsh(use_discriminant = true)]
#[repr(u8)]
pub(crate) enum Linked {
    Base = 0,
    Bridged = 1,
    Unlinked = 2,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(crate) struct Kept {
    pub(crate) linked: Linked,
    pub(crate) closed: Closed,
    pub(crate) validators_proof: StateProof,
    pub(crate) block: Vec<u8>,
    pub(crate) certificate: Vec<u8>,
}

type Seated = (u64, Vec<Vec<u8>>);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Newest {
    epoch: u64,
    validators: Vec<Vec<u8>>,
    linked: Linked,
    before: Option<Seated>,
}

#[derive(Debug, PartialEq, Eq)]
enum Judged {
    Base,
    Changed(Seated),
    Unlinked { from: Seated, kept: u64 },
    Held,
}

fn judged(newest: Option<&Newest>, validators: &[Vec<u8>]) -> Judged {
    let Some(newest) = newest else {
        return Judged::Base;
    };
    let changed = newest.validators != validators;
    if changed {
        return Judged::Changed((newest.epoch, newest.validators.clone()));
    }
    match (newest.linked, &newest.before) {
        (Linked::Unlinked, Some(before)) => Judged::Unlinked {
            from: before.clone(),
            kept: newest.epoch,
        },
        (Linked::Unlinked, None) | (Linked::Base | Linked::Bridged, _) => Judged::Held,
    }
}

impl Kept {
    fn header(self, program: &str) -> std::result::Result<Header, Unbuilt> {
        let (roots, roots_proof) = crosspond::opened_for(&self.closed, program)?;
        Ok(Header {
            kind: CertificateKind::Ed25519SimplexFinalize,
            block: self.block,
            certificate: self.certificate,
            roots,
            roots_proof,
            validators: self.closed.validators,
            validators_proof: self.validators_proof,
        })
    }
}

pub(crate) struct Signing<'a> {
    pub(crate) network: &'a str,
    pub(crate) epoch_length: u64,
}

impl Signing<'_> {
    fn trust(&self, (epoch, validators): &Seated) -> light::Trust {
        light::Trust {
            network: self.network.to_owned(),
            epoch_length: self.epoch_length,
            epoch: *epoch,
            validators: validators.clone(),
        }
    }

    fn linked(&self, from: &Seated, closed: &Closed, opened: &Opened) -> Result<Linked> {
        let links = self
            .trust(from)
            .links(
                CertificateKind::Ed25519SimplexFinalize,
                &opened.certificate,
                &closed.validators,
            )
            .map_err(|refused| {
                Error::Corrupt(format!(
                    "the opening of the close at height {} does not read: {refused}",
                    closed.height
                ))
            })?;
        Ok(match links {
            true => Linked::Bridged,
            false => Linked::Unlinked,
        })
    }

    fn checked(&self, kept: &Kept) -> Result<()> {
        let epoch = kept.closed.epoch;
        let unbuilt = |why: String| {
            Error::Corrupt(format!("the change at epoch {epoch} is no header: {why}"))
        };
        let header = kept
            .clone()
            .header(host::NETWORK)
            .map_err(|why| unbuilt(why.to_string()))?;
        let own = self.trust(&(epoch, kept.closed.validators.clone()));
        own.accept(&header)
            .map(drop)
            .map_err(|why| unbuilt(why.to_string()))
    }
}

impl History {
    pub(crate) async fn change_point<E: Context>(
        &self,
        node: &Node<E>,
        signing: &Signing<'_>,
        closed: Arc<Closed>,
        opened: Arc<Opened>,
    ) -> Result<()> {
        let newest = self.changed.load_full();
        let taken = match judged(newest.as_deref(), &closed.validators) {
            Judged::Held => None,
            Judged::Base => Some(Taken::new(Linked::Base, None, None)),
            Judged::Changed(from) => {
                let linked = signing.linked(&from, &closed, &opened)?;
                Some(Taken::new(linked, Some(from), None))
            }
            Judged::Unlinked { from, kept } => {
                let linked = signing.linked(&from, &closed, &opened)?;
                bridged(linked, from, kept)
            }
        };
        let Some(taken) = taken else {
            return Ok(());
        };
        self.keep_change(node, signing, taken, &closed, &opened)
            .await
    }

    async fn keep_change<E: Context>(
        &self,
        node: &Node<E>,
        signing: &Signing<'_>,
        taken: Taken,
        closed: &Closed,
        opened: &Opened,
    ) -> Result<()> {
        let serving = |program: &str| {
            let network = program == host::NETWORK;
            network
                .then(|| node.host().store().commitment(program))
                .flatten()
                .map(|log| log.serving())
        };
        let validators_proof = crosspond::seated(&serving, closed)
            .await
            .map_err(|unbuilt| {
                Error::Corrupt(format!(
                    "the validators of epoch {} prove no longer: {unbuilt}",
                    closed.epoch
                ))
            })?;
        let kept = Kept {
            linked: taken.linked,
            closed: closed.clone(),
            validators_proof,
            block: opened.block.clone(),
            certificate: opened.certificate.clone(),
        };
        signing.checked(&kept)?;
        let epoch = closed.epoch;
        let history = self.clone();
        let replaced = taken.replaced;
        offload(move || {
            let mut batch = WriteBatch::new();
            if let Some(replaced) = replaced {
                batch.delete(change_key(replaced));
            }
            batch.put(change_key(epoch), abi::encode(&kept));
            history.db.write(batch)
        })
        .await??;
        self.changed.store(Some(Arc::new(Newest {
            epoch,
            validators: closed.validators.clone(),
            linked: taken.linked,
            before: taken.before,
        })));
        Ok(())
    }

    pub(crate) async fn changes(
        &self,
        program: String,
        after: Option<u64>,
        limit: u32,
    ) -> Result<std::result::Result<Changes, Unbuilt>> {
        let history = self.clone();
        offload(move || history.page(&program, after, limit)).await?
    }

    fn page(
        &self,
        program: &str,
        after: Option<u64>,
        limit: u32,
    ) -> Result<std::result::Result<Changes, Unbuilt>> {
        let most = usize::try_from(limit.min(crate::wire::MOST_LISTED)).unwrap_or(usize::MAX);
        let start = match after {
            Some(after) => change_key(after.saturating_add(1)),
            None => CHANGE.to_vec(),
        };
        let end = abi::prefix_end(CHANGE);
        let mut changes: Vec<Change> = Vec::new();
        let mut bytes = 0;
        for entry in self.db.iter(Some(&start), end.as_deref(), false)? {
            let (_, record) = entry?;
            let kept = decoded(&record)?;
            let epoch = kept.closed.epoch;
            let header = match kept.header(program) {
                Ok(header) => header,
                Err(unbuilt) => return Ok(Err(unbuilt)),
            };
            let change = Change { epoch, header };
            let size = abi::encode(&change).len();
            let counted = changes.len() == most;
            let overweight = !changes.is_empty() && bytes + size > abi::BLOCK_BYTES;
            if counted || overweight {
                let next = changes.last().map(|last| last.epoch);
                return Ok(Ok(Changes { changes, next }));
            }
            bytes += size;
            changes.push(change);
        }
        Ok(Ok(Changes {
            changes,
            next: None,
        }))
    }
}

fn bridged(linked: Linked, from: Seated, kept: u64) -> Option<Taken> {
    match linked {
        Linked::Bridged => Some(Taken::new(Linked::Bridged, Some(from), Some(kept))),
        Linked::Base | Linked::Unlinked => None,
    }
}

struct Taken {
    linked: Linked,
    before: Option<Seated>,
    replaced: Option<u64>,
}

impl Taken {
    fn new(linked: Linked, before: Option<Seated>, replaced: Option<u64>) -> Taken {
        Taken {
            linked,
            before,
            replaced,
        }
    }
}

pub(super) fn newest(db: &Db) -> Result<Option<Newest>> {
    let end = abi::prefix_end(CHANGE);
    let mut kept = Vec::with_capacity(2);
    for entry in db.iter(Some(CHANGE), end.as_deref(), true)?.take(2) {
        let (_, record) = entry?;
        kept.push(decoded(&record)?);
    }
    let mut kept = kept.into_iter();
    let Some(newest) = kept.next() else {
        return Ok(None);
    };
    let before = kept
        .next()
        .map(|before| (before.closed.epoch, before.closed.validators));
    Ok(Some(Newest {
        epoch: newest.closed.epoch,
        validators: newest.closed.validators,
        linked: newest.linked,
        before,
    }))
}

fn decoded(record: &[u8]) -> Result<Kept> {
    abi::decode(record).map_err(|refusal| {
        Error::Corrupt(format!(
            "a kept validator-set change does not decode: {}",
            refusal.sentence
        ))
    })
}

fn change_key(epoch: u64) -> Vec<u8> {
    [CHANGE, &epoch.to_be_bytes()].concat()
}
