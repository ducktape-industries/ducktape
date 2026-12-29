//! Each validator-set change this node saw or took from a member, kept past every pruning as a header
//! a light client accepts: the first opened close of a new set, or a later one of it whose signers link
//! the set before. The writer keeps one after an opening; `/v1/prove/changes` reads them in epoch order.
pub(crate) mod gathering;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use abi::prove::{CertificateKind, Change, Changes, Header, StateProof};
use borsh::{BorshDeserialize, BorshSerialize};
use disk::Table;
use fluent31::WriteBatch;
use node::Node;

use super::History;
use crate::crosspond::{self, Closed, Opened, Unbuilt};
use crate::wire::{KeptChange, KeptChanges};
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

impl stored::Stored for Kept {
    const RECORD: &'static str = "a kept validator-set change";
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

    fn told(self) -> std::result::Result<KeptChange, Unbuilt> {
        Ok(KeptChange {
            epoch: self.closed.epoch,
            height: self.closed.height,
            programs: self.closed.programs()?,
            validators: self.closed.validators,
            validators_proof: self.validators_proof,
            block: self.block,
            certificate: self.certificate,
        })
    }

    fn of(change: KeptChange, linked: Linked) -> Kept {
        let programs = &change.programs;
        let roots = programs.iter().map(|at| (at.program.clone(), at.root));
        let sizes = programs.iter().map(|at| (at.program.clone(), at.size));
        Kept {
            linked,
            closed: Closed {
                epoch: change.epoch,
                height: change.height,
                roots: roots.collect(),
                sizes: sizes.collect(),
                validators: change.validators,
            },
            validators_proof: change.validators_proof,
            block: change.block,
            certificate: change.certificate,
        }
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
        let follows = matches!(taken.linked, Linked::Bridged);
        self.keep_change(node, signing, taken, &closed, &opened)
            .await?;
        if !follows {
            self.parted.notify_one();
        }
        Ok(())
    }

    async fn keep_change<E: Context>(
        &self,
        node: &Node<E>,
        signing: &Signing<'_>,
        taken: Taken,
        closed: &Closed,
        opened: &Opened,
    ) -> Result<()> {
        let log = |program: &str| {
            let network = program == host::NETWORK;
            network
                .then(|| node.host().store().commitment(program))
                .flatten()
                .map(|commitment| commitment.log())
        };
        let validators_proof = crosspond::seated(&log, closed).await.map_err(|unbuilt| {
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
            batch.put(change_key(epoch), stored::encode(&kept));
            history.db.write(batch)?;
            history.settle()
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

    /// Each change as the network's own record proves it, the newest first, read off the disk as it is asked for.
    pub(crate) fn newest_first(&self) -> Result<impl Iterator<Item = Result<Change>> + use<>> {
        let end = abi::prefix_end(CHANGE);
        let kept = self.db.iter(Some(CHANGE), end.as_deref(), true)?;
        Ok(kept.map(|entry| {
            let (_, record) = entry?;
            let kept = stored::decode::<Kept>(&record)?;
            let epoch = kept.closed.epoch;
            let header = kept.header(host::NETWORK);
            let header = header.map_err(|unbuilt| Error::Corrupt(unbuilt.to_string()))?;
            Ok(Change { epoch, header })
        }))
    }

    pub(crate) async fn kept_changes(&self, after: Option<u64>, limit: u32) -> Result<KeptChanges> {
        let history = self.clone();
        offload(move || history.told(after, limit)).await?
    }

    fn told(&self, after: Option<u64>, limit: u32) -> Result<KeptChanges> {
        let Page { kept, next } = self.kept_after(after, limit)?;
        let told = kept.into_iter().map(Kept::told);
        let changes = told.collect::<std::result::Result<_, _>>();
        let changes = changes.map_err(|unbuilt| {
            Error::Corrupt(format!(
                "a kept validator-set change is not whole: {unbuilt}"
            ))
        })?;
        Ok(KeptChanges { changes, next })
    }

    fn page(
        &self,
        program: &str,
        after: Option<u64>,
        limit: u32,
    ) -> Result<std::result::Result<Changes, Unbuilt>> {
        let Page { kept, next } = self.kept_after(after, limit)?;
        let mut changes = Vec::with_capacity(kept.len());
        for kept in kept {
            let epoch = kept.closed.epoch;
            match kept.header(program) {
                Ok(header) => changes.push(Change { epoch, header }),
                Err(unbuilt) => return Ok(Err(unbuilt)),
            }
        }
        Ok(Ok(Changes { changes, next }))
    }

    fn kept_after(&self, after: Option<u64>, limit: u32) -> Result<Page> {
        let most = usize::try_from(limit.min(crate::wire::MOST_LISTED)).unwrap_or(usize::MAX);
        let start = match after {
            Some(after) => change_key(after.saturating_add(1)),
            None => CHANGE.to_vec(),
        };
        let end = abi::prefix_end(CHANGE);
        let mut kept: Vec<Kept> = Vec::new();
        let mut bytes = 0;
        for entry in self.db.iter(Some(&start), end.as_deref(), false)? {
            let (_, record) = entry?;
            let counted = kept.len() == most;
            let overweight = !kept.is_empty() && bytes + record.len() > abi::BLOCK_BYTES;
            if counted || overweight {
                let next = kept.last().map(|last| last.closed.epoch);
                return Ok(Page { kept, next });
            }
            bytes += record.len();
            kept.push(stored::decode::<Kept>(&record)?);
        }
        Ok(Page { kept, next: None })
    }
}

struct Page {
    kept: Vec<Kept>,
    next: Option<u64>,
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

pub(super) fn newest(db: &Table) -> Result<Option<Newest>> {
    let end = abi::prefix_end(CHANGE);
    let mut kept = Vec::with_capacity(2);
    for entry in db.iter(Some(CHANGE), end.as_deref(), true)?.take(2) {
        let (_, record) = entry?;
        kept.push(stored::decode::<Kept>(&record)?);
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

fn change_key(epoch: u64) -> Vec<u8> {
    [CHANGE, &epoch.to_be_bytes()].concat()
}
