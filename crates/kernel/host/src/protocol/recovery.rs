//! The operator's trust record is local. Only the bundle may come from a peer. A ledger founded
//! before a founding kept one is given its own here, from its rows.
use std::io::Write as _;
use std::path::Path;

use borsh::{BorshDeserialize, BorshSerialize};
use light::Trust;

use abi::protocol::{Beginning, History, Start};
use chain_frame::block::Block;
use commonware_cryptography::Digestible as _;
use state::{Storage, View};

use super::ledger;
use super::{Checkpoint, Error, Fork, Founding, OLDEST, Origin, Result, RulesBundle, Verified};
use crate::{Genesis, NETWORK, namespace};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Authority {
    First(Origin),
    Later {
        origin: Origin,
        checkpoint: Vec<u8>,
        pin: Checkpoint,
    },
}

impl Authority {
    pub fn verify(&self, bundle: &RulesBundle) -> Result<Verified> {
        match self {
            Self::First(origin) => origin.verify(bundle),
            Self::Later {
                origin,
                checkpoint,
                pin,
            } => origin.resume(bundle, checkpoint, pin),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Recovery {
    pub authority: Authority,
    pub bundle: RulesBundle,
    pub fork: Option<super::Fork>,
}

impl stored::Stored for Recovery {
    const RECORD: &'static str = "the workspace's protocol record";
}

impl Recovery {
    pub fn founding(genesis: &Genesis, id: [u8; 32]) -> Result<Self> {
        let entry = genesis
            .programs
            .iter()
            .find(|entry| entry.roles.iter().any(|role| role == abi::role::VALIDATORS))
            .ok_or(Error::ProtocolHistory)?;
        let Beginning {
            version,
            epoch_length,
            validators,
        } = genesis.beginning();
        let trust = Trust {
            network: String::from_utf8(genesis.network.clone())
                .map_err(|_| Error::ProtocolHistory)?,
            epoch: 0,
            epoch_length,
            validators,
        };
        let origin = Origin {
            trust,
            time: genesis.time,
            genesis: id,
            place: entry.program.clone(),
        };
        let founding = Founding {
            genesis: id,
            version,
            epoch_length,
        };
        Ok(Self {
            authority: Authority::First(origin),
            bundle: RulesBundle::Created(founding),
            fork: None,
        })
    }

    pub fn from_rows(view: &View<'_>, height: u64, time: u64) -> Result<Self> {
        let network = crate::network_of(view)?;
        let place = ledger::place(view)?;
        let epoch_length = ledger::epoch_length(view)?;
        let founding = Founding {
            genesis: Block::genesis(&network, time).digest().0,
            epoch_length,
            version: OLDEST,
        };
        if !ran_from_the_first_block(view, &founding, None)? {
            return Err(Error::ProtocolHistory);
        }
        let epoch = height / epoch_length;
        let validators = view
            .get(NETWORK, &namespace::epoch_validators(epoch))?
            .map(|keys| abi::decode(&keys).map_err(crate::corrupt))
            .transpose()?;
        let origin = Origin {
            trust: Trust {
                network: String::from_utf8(network).map_err(|_| Error::ProtocolHistory)?,
                epoch,
                epoch_length,
                validators: validators.unwrap_or_default(),
            },
            time,
            genesis: founding.genesis,
            place,
        };
        Ok(Self {
            authority: Authority::First(origin),
            bundle: RulesBundle::Created(founding),
            fork: None,
        })
    }

    pub fn of(storage: &Storage, dir: &Path, time: u64) -> Result<Self> {
        if Self::installed(dir) {
            return Self::read(dir);
        }
        let height = storage.height()?.ok_or(Error::Unfounded)?;
        Self::from_rows(&View::new(storage, Vec::new()), height, time)
    }

    pub fn borne_out(&self, view: &View<'_>) -> Result<bool> {
        let proof = self.verify()?;
        if !proof.unrecorded() {
            return Ok(true);
        }
        ran_from_the_first_block(view, proof.start().founding(), self.fork.as_ref())
    }

    pub fn unrecorded(&self) -> Result<bool> {
        Ok(self.verify()?.unrecorded())
    }

    pub const FILE: &str = "protocol";

    pub fn began(&self) -> Option<&Trust> {
        let (Authority::First(origin) | Authority::Later { origin, .. }) = &self.authority;
        self.fork.is_none().then_some(&origin.trust)
    }

    pub fn installed(dir: &Path) -> bool {
        dir.join(Self::FILE).exists()
    }

    pub fn read(dir: &Path) -> Result<Self> {
        let bytes = std::fs::read(dir.join(Self::FILE)).map_err(Error::ProtocolFile)?;
        stored::decode(&bytes).map_err(|unread| Error::Corrupt(unread.to_string()))
    }

    pub fn install(&self, dir: &Path) -> Result<()> {
        self.verify()?;
        let pending = dir.join("protocol.new");
        let mut file = std::fs::File::create(&pending).map_err(Error::ProtocolFile)?;
        file.write_all(&stored::encode(self))
            .map_err(Error::ProtocolFile)?;
        disk::sync_all(&file).map_err(Error::ProtocolFile)?;
        std::fs::rename(pending, dir.join(Self::FILE)).map_err(Error::ProtocolFile)?;
        std::fs::File::open(dir)
            .and_then(|folder| disk::sync_all(&folder))
            .map_err(Error::ProtocolFile)
    }

    pub fn verify(&self) -> Result<Verified> {
        let mut proof = self.authority.verify(&self.bundle)?;
        if let Some(branch) = &self.fork {
            branch.check(&proof)?;
            proof.fork = Some(branch.clone());
        }
        Ok(proof)
    }
}

fn ran_from_the_first_block(
    view: &View<'_>,
    founding: &Founding,
    fork: Option<&Fork>,
) -> Result<bool> {
    let says_so = match ledger::start(view, &ledger::place(view)?)? {
        None => true,
        Some(Start::Created(_)) => false,
        Some(Start::Imported { proposal, .. }) => {
            let of = proposal.founding.genesis;
            let its_own = of == founding.genesis || fork.is_some_and(|fork| fork.hash == of);
            its_own
                && proposal.founding.epoch_length == founding.epoch_length
                && proposal.history == History::FROM_THE_FIRST_BLOCK
        }
    };
    let copied = view.get(NETWORK, namespace::PARENT)?.is_some();
    Ok(says_so && copied == fork.is_some())
}
