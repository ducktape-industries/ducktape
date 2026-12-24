//! The protocol that executes a block. A founding or an import supplies the first version;
//! a later vote names the successor without changing the interpretation of older blocks.
use abi::protocol::{Adoption, START, Start, after_opening};
use abi::version::Version;

use crate::{Error, Result, corrupt};

pub use abi::protocol::{Activation, Assignment, Founding, History};

mod evidence;
mod fork;
mod ledger;
mod recovery;
pub use evidence::{Checkpoint, Origin, RulesBundle, Settlement, Verified};
pub use fork::Fork;
pub use ledger::Voted;
pub(crate) use ledger::{Protocol, adopted_web, adopts_core, adopts_web};
pub use recovery::{Authority, Recovery};

pub const OLDEST: u64 = Version::First as u64;

pub const CURRENT: u64 = Version::NEWEST as u64;

pub fn governing(height: u64, epoch_length: u64) -> Option<u64> {
    height
        .checked_sub(1)?
        .checked_div(epoch_length)?
        .checked_mul(epoch_length)?
        .checked_sub(1)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Execution {
    Historical,
    Version(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    frozen: Option<u64>,
    active: Option<Activation>,
    next: Activation,
}

impl Schedule {
    pub fn initial(first: Activation) -> Self {
        Self {
            frozen: None,
            active: None,
            next: first,
        }
    }

    fn following(first: Activation, adoption: Adoption, epoch_length: u64) -> Result<Self> {
        let previous = adoption.upgrade.previous;
        let next = adoption.upgrade.next;
        let earliest = after_opening(adoption.at, epoch_length).ok_or(Error::ProtocolHistory)?;
        let follows =
            previous == first || (previous.from > first.from && previous.version > first.version);
        let advances = next.version > previous.version && next.from >= earliest;
        let enacted = adoption.at >= previous.from;
        let valid = follows && advances && enacted;
        if !valid {
            return Err(Error::ProtocolHistory);
        }
        Ok(Self {
            frozen: None,
            active: Some(previous),
            next,
        })
    }

    pub fn execution(self, height: u64) -> Result<Execution> {
        if self.frozen.is_some() {
            return Ok(Execution::Historical);
        }
        let activation = if height >= self.next.from {
            Some(self.next)
        } else {
            self.active
        };
        let Some(activation) = activation else {
            return Ok(Execution::Historical);
        };
        if height < activation.from {
            return Err(Error::ProtocolHistory);
        }
        match activation.version {
            version @ OLDEST..=CURRENT => Ok(Execution::Version(version)),
            version => Err(Error::UnsupportedProtocol {
                version,
                from: activation.from,
            }),
        }
    }

    pub fn first(self, version: Version) -> u64 {
        if self.frozen.is_some() {
            return u64::MAX;
        }
        [self.active, Some(self.next)]
            .into_iter()
            .flatten()
            .find(|activation| activation.version >= version as u64)
            .map_or(u64::MAX, |activation| activation.from)
    }

    pub fn version(self, height: u64) -> u64 {
        match self.execution(height) {
            Ok(Execution::Version(version)) => version,
            Ok(Execution::Historical) => OLDEST,
            Err(_) => CURRENT,
        }
    }

    pub fn runs(self, height: u64, version: Version) -> bool {
        matches!(self.execution(height), Ok(Execution::Version(running)) if running >= version as u64)
    }

    pub fn opens(self, height: u64, version: Version) -> bool {
        self.runs(height, version) && !self.runs(height.saturating_sub(1), version)
    }
}

#[cfg(test)]
mod tests;
