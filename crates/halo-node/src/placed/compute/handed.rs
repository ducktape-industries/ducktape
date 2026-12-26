//! What a run handed its node to hold: each put's frame, noted before the node takes it. Once the
//! run's end is told, a put holding something that end does not name is looked up where the chain
//! carried it, however its wait was cut, and its bundle is ended by its own number and kind.
use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use abi::chain::SubmissionId;
use abi::role::halo::KeptFiles;
use abi::{BlobId, Outcome, Receipt, Refusal};
use blob::contract::{Entry, Op};
use chain_frame::frame::Frame;
use node_client::wire::{Located, TxFind};

use super::super::run::{Placing, located_by, placed_by, unanswered};
use super::decide::{self, Unsaid};
use super::run::kept_through;
use super::{TARGET, Talk, out};

#[derive(Default)]
pub struct Handed {
    puts: Mutex<Vec<Put>>,
}

struct Put {
    id: SubmissionId,
    anchored: u64,
    entries: Vec<Entry>,
}

pub fn named(end: Option<&KeptFiles>) -> BTreeSet<BlobId> {
    let Some(end) = end else {
        return BTreeSet::new();
    };
    let chunks = end
        .files
        .iter()
        .flat_map(|file| file.chunks.iter().copied());
    let outputs = end.outputs.iter().map(|output| output.blob);
    chunks.chain(outputs).collect()
}

impl Handed {
    pub fn note(&self, frame: &Frame, entries: Vec<Entry>) {
        let submission = frame.body.submission();
        let put = Put {
            id: submission.id(),
            anchored: submission.anchor.height,
            entries,
        };
        let puts = self.puts.lock();
        puts.unwrap_or_else(PoisonError::into_inner).push(put);
    }

    pub async fn released(self, talk: &Talk, named: &BTreeSet<BlobId>) {
        let puts = self.puts.into_inner();
        for put in puts.unwrap_or_else(PoisonError::into_inner) {
            if let Err(why) = put.released(talk, named).await {
                tracing::warn!(
                    target: TARGET,
                    event = "run_blobs_unreleased",
                    error = why,
                    "what a run put and its end does not name may stay held"
                );
            }
        }
    }
}

impl Put {
    fn unnamed(&self, named: &BTreeSet<BlobId>) -> Vec<String> {
        let entries = self.entries.iter();
        let kinds: BTreeSet<&str> = entries.map(|entry| entry.kind.as_str()).collect();
        let kept = self
            .entries
            .iter()
            .filter(|entry| named.contains(&entry.id));
        let kept: BTreeSet<&str> = kept.map(|entry| entry.kind.as_str()).collect();
        let unnamed = kinds.difference(&kept);
        unnamed.map(|kind| (*kind).to_owned()).collect()
    }

    async fn released(&self, talk: &Talk, named: &BTreeSet<BlobId>) -> Result<(), String> {
        let unnamed = self.unnamed(named);
        if unnamed.is_empty() {
            return Ok(());
        }
        let located = self.located(talk).await;
        let Some(located) = located.map_err(|refusal| refusal.sentence)? else {
            return Ok(());
        };
        let Some(bundle) = bundle_of(located.tx.receipt)? else {
            return Ok(());
        };
        for kind in unnamed {
            let op = Op::Release {
                from: bundle,
                to: bundle + 1,
                kind,
            };
            let sending = kept_through(&talk.heads, || out::sent(talk, &op));
            sending.await.map_err(Unsaid::why)?;
        }
        Ok(())
    }

    async fn located(&self, talk: &Talk) -> Result<Option<Located>, Refusal> {
        let mut heads = talk.heads.clone();
        let placed = |at| async move {
            let ask = TxFind {
                hash: self.id,
                most: 0,
            };
            match talk.client.tx_find(ask).await {
                Ok(found) => Ok(placed_by(at, self.anchored, found)),
                Err(error) if decide::unreached(&error) => Ok(Placing::Landable),
                Err(error) => Err(unanswered(error)),
            }
        };
        located_by(&mut heads, placed).await
    }
}

fn bundle_of(receipt: Option<Receipt>) -> Result<Option<u64>, String> {
    match receipt.map(|receipt| receipt.outcome) {
        Some(Outcome::Applied { output }) => {
            let bundle = abi::decode(&output).map_err(|refusal| refusal.sentence)?;
            Ok(Some(bundle))
        }
        Some(Outcome::Rejected(_)) => Ok(None),
        None => Err("a block holds the put and the node keeps no receipt of it".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use abi::role::halo::{Output, RunOutcome};

    use super::*;

    fn entry(kind: &str, byte: u8) -> Entry {
        let framed = blob::frame(kind, &[byte]).unwrap();
        Entry::of(&framed).unwrap()
    }

    #[test]
    fn a_put_leaves_the_kinds_of_which_the_runs_end_names_nothing() {
        let (built, page) = (entry("program", 1), entry("web", 2));
        let put = Put {
            id: [7; 32],
            anchored: 1,
            entries: vec![built.clone(), page],
        };
        assert_eq!(put.unnamed(&named(None)), ["program", "web"]);
        let end = KeptFiles {
            outcome: RunOutcome::Errored,
            exit_code: None,
            line: String::new(),
            tail: String::new(),
            files: Vec::new(),
            outputs: vec![Output {
                path: "out/built".into(),
                blob: built.id,
                size: 1,
            }],
            unpacked: Vec::new(),
        };
        assert_eq!(put.unnamed(&named(Some(&end))), ["web"]);
    }

    #[test]
    fn a_put_has_a_bundle_to_end_only_where_a_block_applied_it() {
        let receipt = |outcome| Receipt {
            program: "blobs".into(),
            outcome,
            events: Vec::new(),
            nested: Vec::new(),
        };
        let output = abi::encode(&9u64);
        let applied = receipt(Outcome::Applied { output });
        assert_eq!(bundle_of(Some(applied)), Ok(Some(9)));
        let refusal = Refusal::new(abi::reason::WRONG_STATE, "refused");
        let rejected = receipt(Outcome::Rejected(refusal));
        assert_eq!(bundle_of(Some(rejected)), Ok(None));
        assert!(bundle_of(None).is_err());
    }
}
