//! A network's protocol record, as the program filling the validators role keeps it and the kernel
//! reads it: how the network started, each upgrade its vote adopted, the binaries of each version,
//! whose turn it is to move to them, and the members it waits for to seat them as validators. And what
//! its genesis block says it began with, which its id is the digest of beside its name and its time.
use crate::open::Open;
use crate::version::Version;
use crate::{BlobId, BorshDeserialize, BorshSchema, BorshSerialize};

pub const START: &str = "protocol/start";
pub const CHANGES: &str = "protocol/change/";
pub const LATEST: &str = "protocol/latest";
pub const CORES: &str = "protocol/core/";
pub const TURNS: &str = "protocol/turns";
pub const AWAITED: &str = "protocol/awaited/";
const BEGINNING: &[u8] = b"\xffducktape:founding";

pub fn change_key(from: u64) -> Vec<u8> {
    [CHANGES.as_bytes(), &from.to_be_bytes()].concat()
}

pub fn core_key(version: u64) -> Vec<u8> {
    [CORES.as_bytes(), &version.to_be_bytes()].concat()
}

pub fn awaited_key(member: &[u8]) -> Vec<u8> {
    [AWAITED.as_bytes(), member].concat()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Assignment {
    pub from: u64,
    pub key: [u8; 32],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct History {
    pub layout: Option<u64>,
    pub reads: Option<u64>,
    pub measured_depth: Option<u64>,
    pub counted_depth: Option<u64>,
    pub renamed: Option<u64>,
    pub carrier: Option<u64>,
    pub kernel: Option<u64>,
    pub follows: Option<u64>,
    pub calls_follow: Option<u64>,
    pub preparation_responder: Option<Assignment>,
    pub read_responder: Option<Assignment>,
}

impl History {
    pub const FROM_THE_FIRST_BLOCK: History = History {
        layout: Some(0),
        reads: Some(0),
        measured_depth: Some(0),
        counted_depth: Some(0),
        renamed: Some(0),
        carrier: Some(0),
        kernel: Some(0),
        follows: Some(0),
        calls_follow: Some(0),
        preparation_responder: None,
        read_responder: None,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Founding {
    pub genesis: [u8; 32],
    pub epoch_length: u64,
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Beginning {
    pub version: u64,
    pub epoch_length: u64,
    pub validators: Vec<Vec<u8>>,
}

impl Beginning {
    pub fn names_validators(&self) -> bool {
        self.version >= Version::Rooted as u64
    }

    pub fn frame(&self, sha256: impl Fn(&[u8]) -> [u8; 32]) -> Vec<u8> {
        let mut facts = crate::encode(&(self.version, self.epoch_length));
        if self.names_validators() {
            let mut validators = self.validators.clone();
            validators.sort();
            facts.extend(crate::encode(&validators));
        }
        [BEGINNING, &self.version.to_le_bytes(), &sha256(&facts)].concat()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Import {
    pub network: Vec<u8>,
    pub founding: Founding,
    pub history: History,
    pub requested: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub enum Start {
    Created(Founding),
    Imported { at: u64, proposal: Box<Import> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Activation {
    pub version: u64,
    pub from: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Upgrade {
    pub previous: Activation,
    pub next: Activation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Adoption {
    pub at: u64,
    pub upgrade: Upgrade,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Binary {
    pub blob: BlobId,
    pub len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Platform {
    pub name: String,
    pub node: Binary,
    pub halo: Binary,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Core {
    pub version: u64,
    pub platforms: Vec<Platform>,
}

/// Where the binaries a vote names come from, so that whoever votes can build them again.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Source {
    pub repository: String,
    pub commit: BlobId,
    pub inputs: Vec<Input>,
    pub executes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Input {
    pub name: String,
    pub value: String,
}

/// How far a network is with the core it adopted last. A reader takes the value from the row's
/// bytes with `open::read`.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Turns {
    pub decision: u64,
    pub version: u64,
    pub signed: bool,
    pub failed: Option<Failed>,
    pub away: Vec<Away>,
    pub source: Option<Open<Source>>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Away {
    pub key: Vec<u8>,
    pub decision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Failed {
    pub key: Vec<u8>,
    pub why: String,
}

/// The block from which on a member's word that it caught up (`carrier::Runs::caught_up`) seats it
/// as a validator. A reader takes the value from the row's bytes with `open::read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize, BorshSchema)]
pub struct Awaited {
    pub since: u64,
}

pub fn opening(at: u64, epoch_length: u64) -> Option<u64> {
    at.checked_div(epoch_length)?
        .checked_add(1)?
        .checked_mul(epoch_length)
}

pub fn after_opening(at: u64, epoch_length: u64) -> Option<u64> {
    opening(at, epoch_length)?.checked_add(1)
}

impl Start {
    pub fn founding(&self) -> &Founding {
        match self {
            Self::Created(founding) => founding,
            Self::Imported { proposal, .. } => &proposal.founding,
        }
    }

    pub fn first(&self) -> Option<Activation> {
        let founding = self.founding();
        let from = match self {
            Self::Created(_) => 0,
            Self::Imported { at, proposal } => {
                after_opening(*at, founding.epoch_length)?.max(proposal.requested)
            }
        };
        Some(Activation {
            version: founding.version,
            from,
        })
    }
}

impl Import {
    pub fn terms(&self) -> String {
        fn hex(bytes: &[u8]) -> String {
            bytes
                .chunks(4)
                .map(|chunk| {
                    chunk
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join(" ")
        }
        let height = |from: Option<u64>| {
            from.map_or_else(|| "not activated".to_owned(), |value| value.to_string())
        };
        let assigned = |pin: Option<Assignment>| {
            pin.map_or_else(
                || "none".to_owned(),
                |pin| format!("from {}: {}", pin.from, hex(&pin.key)),
            )
        };
        let history = &self.history;
        format!(
            "Network (hex): {}\nGenesis: {}\nEpoch length: {} blocks\nStorage: {} · Reads: {}\nMeasure depth: {} · Count depth: {}\nRename notice: {} · Carrier: {} · Kernel calls: {}\nFollow old names for lookups: {} · for calls: {}\nPreparation responder: {}\nRead responder: {}",
            hex(&self.network),
            hex(&self.founding.genesis),
            self.founding.epoch_length,
            height(history.layout),
            height(history.reads),
            height(history.measured_depth),
            height(history.counted_depth),
            height(history.renamed),
            height(history.carrier),
            height(history.kernel),
            height(history.follows),
            height(history.calls_follow),
            assigned(history.preparation_responder),
            assigned(history.read_responder)
        )
    }
}
