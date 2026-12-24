//! What a finalized block is to whoever reads one, whichever engine finalized it: the certificate its
//! validators signed, the block or certificate a node goes on from, the seats of an epoch, and what the
//! finalized blocks a node keeps say of a state.
use std::io;
use std::pin::Pin;

use abi::Root;
use abi::chain::Tip;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, Decode, DecodeExt as _, Encode, Read};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::Finalization;
use commonware_cryptography::certificate::Verifier as _;
use commonware_cryptography::ed25519::PublicKey;
use commonware_utils::ordered::Set;

use crate::block::{Block, Digest};

pub type Certificate = Finalization<Scheme, Digest>;

#[derive(Clone, Debug, PartialEq)]
pub enum Anchor {
    Genesis(Block),
    Finalized(Certificate),
}

impl Anchor {
    pub fn names(&self, tip: Tip) -> bool {
        match self {
            Anchor::Genesis(block) => block.tip() == tip,
            Anchor::Finalized(certificate) => certificate.proposal.payload.0 == tip.id,
        }
    }
}

pub trait OwnBlocks: Send + Sync {
    fn holds(&self, from: u64, to: u64) -> bool;

    fn vouched(&self, tip: Tip, root: Root) -> Pin<Box<dyn Future<Output = Vouched> + Send + '_>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vouched {
    Held,
    Unheld,
    /// A later block of them carries another root for the state's block.
    Apart {
        expected: Root,
    },
}

/// The seat set of an epoch from the keys its validators program answers
/// `Validators` with; never from its `Members`, which hold residents too.
pub fn validators_of(keys: &[Vec<u8>]) -> Option<Set<PublicKey>> {
    let keys: Vec<PublicKey> = keys
        .iter()
        .map(|key| PublicKey::decode(Copying(key.as_slice())))
        .collect::<Result<_, _>>()
        .ok()?;
    Set::try_from(keys).ok()
}

impl stored::Stored for Anchor {
    const RECORD: &'static str = "the workspace's anchor";
}

impl BorshSerialize for Anchor {
    fn serialize<W: io::Write>(&self, writer: &mut W) -> io::Result<()> {
        match self {
            Anchor::Genesis(block) => {
                0u8.serialize(writer)?;
                codec(block).serialize(writer)
            }
            Anchor::Finalized(certificate) => {
                1u8.serialize(writer)?;
                codec(certificate).serialize(writer)
            }
        }
    }
}

impl BorshDeserialize for Anchor {
    fn deserialize_reader<R: io::Read>(reader: &mut R) -> io::Result<Anchor> {
        let tag = u8::deserialize_reader(reader)?;
        let bytes = Vec::<u8>::deserialize_reader(reader)?;
        match tag {
            0 => Ok(Anchor::Genesis(decoded(&bytes, &())?)),
            1 => Ok(Anchor::Finalized(decoded(
                &bytes,
                &Scheme::certificate_codec_config_unbounded(),
            )?)),
            _ => Err(invalid(format!("anchor tag {tag}"))),
        }
    }
}

fn codec<T: Encode>(value: &T) -> Vec<u8> {
    value.encode().to_vec()
}

fn decoded<T: Read>(bytes: &[u8], cfg: &T::Cfg) -> io::Result<T> {
    T::decode_cfg(Copying(bytes), cfg).map_err(invalid)
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}
