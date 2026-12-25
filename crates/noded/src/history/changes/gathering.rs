//! The validator-set changes this node did not see, taken from the members it links to until what it
//! keeps leads on from the network's first validators. One is taken only where it follows from the one
//! before it, as a light client judges it, and in place of a kept one that does not lead to it.
#[cfg(test)]
mod tests;

use fluent31::WriteBatch;
use futures::stream::{FuturesUnordered, StreamExt as _};
use halo_node::Ask;
use light::{Refused, Trust};

use super::{CHANGE, Kept, Linked, change_key};
use crate::history::History;
use crate::source::Source;
use crate::wire::{KeptAfter, KeptChange, KeptChanges, MOST_LISTED};
use crate::{Client, Result, offload};

enum Step {
    Moved(Trust),
    Earlier,
    Parted,
}

fn step(trust: &Trust, kept: &Kept) -> Step {
    let Ok(header) = kept.clone().header(host::NETWORK) else {
        return Step::Parted;
    };
    let named = (kept.closed.epoch, kept.closed.height);
    match trust.accept(&header) {
        Ok((next, close)) if (close.epoch, close.height) == named => Step::Moved(next),
        Err(Refused::Earlier { .. }) => Step::Earlier,
        Ok(_) | Err(Refused::Unlinked { .. } | Refused::Forged(_)) => Step::Parted,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Reached {
    trust: Trust,
    parted: bool,
}

impl History {
    fn parts_at(&self, first: &Trust) -> Result<Option<Trust>> {
        let mut trust = first.clone();
        let end = abi::prefix_end(CHANGE);
        for entry in self.db.iter(Some(CHANGE), end.as_deref(), false)? {
            let (_, record) = entry?;
            match step(&trust, &stored::decode::<Kept>(&record)?) {
                Step::Moved(next) => trust = next,
                Step::Earlier => {}
                Step::Parted => return Ok(Some(trust)),
            }
        }
        Ok(None)
    }

    fn take(&self, from: Trust, changes: Vec<KeptChange>) -> Result<Reached> {
        let mut reached = Reached {
            trust: from,
            parted: false,
        };
        let mut batch = WriteBatch::new();
        for change in changes {
            let kept = Kept::of(change, Linked::Bridged);
            match step(&reached.trust, &kept) {
                Step::Moved(next) => {
                    self.cleared(&reached.trust, &kept, &mut batch)?;
                    batch.put(change_key(next.epoch), stored::encode(&kept));
                    reached.trust = next;
                }
                Step::Earlier => {}
                Step::Parted => {
                    reached.parted = true;
                    break;
                }
            }
        }
        self.db.write(batch)?;
        self.settle()?;
        Ok(reached)
    }

    fn cleared(&self, from: &Trust, to: &Kept, batch: &mut WriteBatch) -> Result<()> {
        let mut way = from.clone();
        let start = change_key(from.epoch.saturating_add(1));
        let end = change_key(to.closed.epoch);
        for entry in self.db.iter(Some(&start), Some(&end), false)? {
            let (key, record) = entry?;
            let led = match step(&way, &stored::decode::<Kept>(&record)?) {
                Step::Moved(next) => matches!(step(&next, to), Step::Moved(_)).then_some(next),
                Step::Earlier | Step::Parted => None,
            };
            match led {
                Some(next) => way = next,
                None => {
                    batch.delete(key);
                }
            }
        }
        Ok(())
    }

    async fn lacking(&self, first: &Trust) -> Result<Option<Trust>> {
        let (history, first) = (self.clone(), first.clone());
        offload(move || history.parts_at(&first)).await?
    }

    async fn taken_from(
        &self,
        asking: Asking,
        told: node_client::Result<KeptChanges>,
    ) -> Result<Option<Asking>> {
        let KeptChanges { changes, next } = match told {
            Ok(told) => told,
            Err(error) => {
                tracing::debug!(%error, "a member gave no kept validator-set changes");
                return Ok(None);
            }
        };
        let (history, from) = (self.clone(), asking.from.clone());
        let reached = offload(move || history.take(from, changes)).await??;
        let after = next.filter(|next| !reached.parted && *next > asking.after);
        Ok(after.map(|after| Asking {
            from: reached.trust,
            after,
            ..asking
        }))
    }
}

struct Asking {
    _way: Option<Ask>,
    client: Client,
    from: Trust,
    after: u64,
}

async fn asked(asking: Asking) -> (Asking, node_client::Result<KeptChanges>) {
    let page = KeptAfter {
        after: Some(asking.after),
        limit: MOST_LISTED,
    };
    let told = asking.client.kept_changes(&page).await;
    (asking, told)
}

pub(crate) async fn gathering(history: History, first: Trust, source: Source) {
    let parted = history.parted.clone();
    loop {
        tokio::select! {
            gathered = gathered(&history, &first, &source) => {
                if let Err(error) = gathered {
                    tracing::warn!(%error, "the validator-set changes this node lacks are not gathered");
                }
                parted.notified().await;
            }
            () = parted.notified() => {}
        }
    }
}

async fn gathered(history: &History, first: &Trust, source: &Source) -> Result<()> {
    let mut members = source.each();
    let mut asks = FuturesUnordered::new();
    let mut lacking = history.lacking(first).await?;
    while let Some(from) = &lacking {
        tokio::select! {
            member = members.next() => {
                let (_way, client) = member?;
                let (from, after) = (from.clone(), from.epoch);
                asks.push(asked(Asking { _way, client, from, after }));
            }
            Some((asking, told)) = asks.next() => {
                asks.extend(history.taken_from(asking, told).await?.map(asked));
                lacking = history.lacking(first).await?;
            }
        }
    }
    Ok(())
}
