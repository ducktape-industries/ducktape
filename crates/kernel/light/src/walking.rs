//! A trust on its way to a network's newest provable block, over each change of validators a node
//! keeps between the two. Whoever walks asks the node; this says for what, and where it leads.
use abi::prove::{Changes, Header};

use crate::{Followed, Refused, Trust};

/// Where a trust is, told a node's newest provable block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Walk {
    There(Followed),
    /// The validators changed since by more than one step: it goes on by the changes between.
    Between(Walking),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Walking {
    trust: Trust,
    newest: Header,
    after: u64,
}

enum Step {
    Moved(Followed),
    Earlier,
}

impl Walk {
    pub fn begun(trust: Trust, newest: Header) -> Result<Walk, Refused> {
        match step(&trust, &newest) {
            Ok(step) => Ok(Walk::There(step.taken(trust))),
            Err(Refused::Unlinked { .. }) => Ok(Walk::Between(Walking {
                after: trust.epoch,
                trust,
                newest,
            })),
            Err(refused) => Err(refused),
        }
    }
}

impl Walking {
    /// The epoch whose changes since are asked for next.
    pub fn after(&self) -> u64 {
        self.after
    }

    pub fn heard(self, page: &Changes) -> Result<Walk, Refused> {
        let mut trust = self.trust;
        for change in &page.changes {
            trust = step(&trust, &change.header)?.taken(trust).trust;
        }
        match page.next.filter(|next| *next > self.after) {
            Some(after) => Ok(Walk::Between(Walking {
                trust,
                newest: self.newest,
                after,
            })),
            None => Ok(Walk::There(step(&trust, &self.newest)?.taken(trust))),
        }
    }
}

impl Step {
    fn taken(self, trust: Trust) -> Followed {
        match self {
            Step::Moved(followed) => followed,
            Step::Earlier => Followed { trust, close: None },
        }
    }
}

fn step(trust: &Trust, header: &Header) -> Result<Step, Refused> {
    match trust.accept(header) {
        Ok((trust, close)) => Ok(Step::Moved(Followed {
            trust,
            close: Some(close),
        })),
        Err(Refused::Earlier { .. }) => Ok(Step::Earlier),
        Err(refused) => Err(refused),
    }
}

#[cfg(test)]
mod tests;
