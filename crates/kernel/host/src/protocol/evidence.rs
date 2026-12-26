//! A network's independent trust input and the evidence a peer can supply. Only the first
//! resolution and its exact settlement cross the boundary into execution. The genesis block says
//! whether the ledger was founded with its version recorded or by a release from before that.
use abi::protocol::Beginning;
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::block::Block;
use commonware_codec::{Copying, Decode as _};
use commonware_cryptography::{Digestible as _, Hasher as _, Sha256};
use light::{Found, Header, Proved, Proven, Trust};

use super::{Activation, Error, Founding, OLDEST, Result, START, Schedule, Start, after_opening};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Origin {
    pub trust: Trust,
    pub time: u64,
    pub genesis: [u8; 32],
    pub place: String,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum RulesBundle {
    Created(Founding),
    Imported {
        links: Vec<Header>,
        proved: Box<Proved>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Checkpoint {
    pub hash: [u8; 32],
    pub latest: Activation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize)]
pub struct Settlement {
    pub close: u64,
    pub parent: [u8; 32],
    pub root: [u8; 32],
    pub opening: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verified {
    pub(super) fork: Option<super::Fork>,
    origin: Origin,
    start: Start,
    unrecorded: bool,
    point: Option<Settlement>,
    latest: Activation,
}

impl Verified {
    pub(crate) fn copied_rows(mut self) -> Self {
        self.point = None;
        self
    }

    pub(super) fn latest(&self) -> Activation {
        self.fork
            .as_ref()
            .map_or(self.latest, |branch| branch.latest)
    }

    pub(super) fn origin(&self) -> &Origin {
        &self.origin
    }

    pub fn start(&self) -> &Start {
        &self.start
    }

    pub fn unrecorded(&self) -> bool {
        self.unrecorded
    }

    pub fn settlement(&self) -> Option<Settlement> {
        if self.fork.is_some() {
            None
        } else {
            self.point
        }
    }

    pub fn checkpoint(&self, trust: Trust, checkpoint: &[u8]) -> Result<Checkpoint> {
        let earlier = trust.epoch < self.origin.trust.epoch;
        let other = trust.network != self.origin.trust.network
            || trust.epoch_length != self.origin.trust.epoch_length;
        if earlier || other || self.fork.is_some() {
            return Err(Error::ProtocolHistory);
        }
        let mut next = self.clone();
        next.origin.trust = trust;
        Ok(next.pin(checkpoint))
    }

    fn pin(&self, checkpoint: &[u8]) -> Checkpoint {
        let facts = abi::encode(&(&self.origin, &self.start, self.point, self.latest));
        let digest = Sha256::hash(&[checkpoint]);
        Checkpoint {
            hash: Sha256::hash(&[&digest.0, &facts]).0,
            latest: self.latest,
        }
    }
}

impl Origin {
    pub fn verify(&self, bundle: &RulesBundle) -> Result<Verified> {
        let verified = self.identify(bundle)?;
        if let RulesBundle::Imported { links, proved } = bundle {
            let mut trust = self.trust.clone();
            for header in links {
                let (next, _) = trust.accept(header).map_err(invalid)?;
                if next.epoch <= trust.epoch {
                    return Err(Error::ProtocolHistory);
                }
                trust = next;
            }
            let (_, accepted) = trust.read(&self.place, proved).map_err(invalid)?;
            let point = verified.point.ok_or(Error::ProtocolHistory)?;
            if accepted.height != point.close || accepted.block != point.close + 1 {
                return Err(Error::ProtocolHistory);
            }
        }
        Ok(verified)
    }

    pub fn resume(
        &self,
        bundle: &RulesBundle,
        checkpoint: &[u8],
        pin: &Checkpoint,
    ) -> Result<Verified> {
        let mut verified = self.identify(bundle)?;
        verified.latest = pin.latest;
        if verified.pin(checkpoint) != *pin {
            return Err(Error::ProtocolHistory);
        }
        Ok(verified)
    }

    fn beginning(&self, founding: &Founding) -> Beginning {
        Beginning {
            version: founding.version,
            epoch_length: self.trust.epoch_length,
            validators: self.trust.validators.clone(),
        }
    }

    fn identify(&self, bundle: &RulesBundle) -> Result<Verified> {
        let network = self.trust.network.as_bytes();
        let length = self.trust.epoch_length;
        if length == 0 || self.place.is_empty() {
            return Err(Error::ProtocolHistory);
        }
        let older = Block::genesis(network, self.time);
        let mut unrecorded = false;
        let (start, point, genesis) = match bundle {
            RulesBundle::Created(founding) => {
                unrecorded = founding.version == OLDEST && founding.genesis == older.digest().0;
                let block = match unrecorded {
                    true => older,
                    false => Block::founded(network, self.time, &self.beginning(founding)),
                };
                (Start::Created(founding.clone()), None, block)
            }
            RulesBundle::Imported { proved, .. } => {
                let start = decision(&proved.rows)?;
                let Start::Imported { at, proposal } = &start else {
                    return Err(Error::ProtocolHistory);
                };
                if *at == 0 || proposal.network != network {
                    return Err(Error::ProtocolHistory);
                }
                let earliest = after_opening(*at, length).ok_or(Error::ProtocolHistory)?;
                let point = settlement(&proved.header, earliest - 1)?;
                (start, Some(point), older)
            }
        };
        let founding = start.founding();
        let matches = founding.epoch_length == length
            && founding.genesis == self.genesis
            && genesis.digest().0 == self.genesis;
        if !matches {
            return Err(Error::ProtocolHistory);
        }
        let latest = start.first().ok_or(Error::ProtocolHistory)?;
        Schedule::initial(latest).execution(0)?;
        Ok(Verified {
            fork: None,
            origin: self.clone(),
            start,
            unrecorded,
            point,
            latest,
        })
    }
}

fn invalid(error: light::Refused) -> Error {
    Error::Corrupt(format!("invalid protocol evidence: {error}"))
}

fn decision(rows: &[Proven]) -> Result<Start> {
    let [
        Proven {
            key,
            found: Found::Written { value, .. },
        },
    ] = rows
    else {
        return Err(Error::ProtocolHistory);
    };
    if key.as_slice() != START.as_bytes() {
        return Err(Error::ProtocolHistory);
    }
    abi::decode(value).map_err(super::corrupt)
}

fn settlement(header: &Header, opening: u64) -> Result<Settlement> {
    let block = Block::decode_cfg(Copying(header.block.as_slice()), &())
        .map_err(|_| Error::ProtocolHistory)?;
    let (index, stamp) = block.records().next().ok_or(Error::ProtocolHistory)?;
    let exact =
        block.height == opening && stamp.height == opening - 1 && index + 1 == block.frames.len();
    if !exact {
        return Err(Error::ProtocolHistory);
    }
    Ok(Settlement {
        close: stamp.height,
        parent: block.parent.0,
        root: stamp.root,
        opening: block.digest().0,
    })
}
