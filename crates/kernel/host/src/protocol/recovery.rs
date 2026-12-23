//! The operator's trust record is local. Only the bundle may come from a peer.
use std::io::Write as _;
use std::path::Path;

use borsh::{BorshDeserialize, BorshSerialize};
use light::Trust;

use super::{CURRENT, Checkpoint, Error, Founding, Origin, Result, RulesBundle, Verified};
use crate::Genesis;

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
        let trust = Trust {
            network: String::from_utf8(genesis.network.clone())
                .map_err(|_| Error::ProtocolHistory)?,
            epoch: 0,
            epoch_length: genesis.epoch_length,
            validators: genesis
                .validators
                .iter()
                .map(|member| member.key.clone())
                .collect(),
        };
        let origin = Origin {
            trust,
            time: genesis.time,
            genesis: id,
            place: entry.program.clone(),
        };
        let founding = Founding {
            genesis: id,
            version: CURRENT,
            epoch_length: genesis.epoch_length,
        };
        Ok(Self {
            authority: Authority::First(origin),
            bundle: RulesBundle::Created(founding),
            fork: None,
        })
    }

    pub const FILE: &str = "protocol";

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
        file.sync_all().map_err(Error::ProtocolFile)?;
        std::fs::rename(pending, dir.join(Self::FILE)).map_err(Error::ProtocolFile)?;
        std::fs::File::open(dir)
            .and_then(|folder| folder.sync_all())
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
