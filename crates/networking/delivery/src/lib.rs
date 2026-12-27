//! Age delivery: a value sealed as an age v1 file to a one-time X25519 recipient its receiver
//! accepts once, or to a node's lasting one, its ed25519 key read as X25519, which the node opens
//! with its seed. Transports carry the file; nothing here draws randomness.
pub mod age;
#[cfg(test)]
mod age_tests;
#[cfg(test)]
mod tests;

use std::fmt;

use curve25519_dalek::edwards::CompressedEdwardsY;
use sha2::{Digest as _, Sha512};
use x25519_dalek::{PublicKey, StaticSecret};

pub use age::{FILE_KEY, PAYLOAD_NONCE};

pub const KEY: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// The recipient is a low-order point: no secret is shared with it.
    LowOrderKey,
    /// The file is not an age file this key opens, or it changed on the way.
    Unopenable,
    /// The value is past what one age file holds.
    TooLong,
    /// A file sealed to no recipient.
    NoRecipient,
}

impl fmt::Display for Refused {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Refused::LowOrderKey => "the recipient is not a key",
            Refused::Unopenable => "it was not sealed to this key, or it changed on the way",
            Refused::TooLong => "the value is too long for one file",
            Refused::NoRecipient => "it is sealed to no one",
        })
    }
}

impl std::error::Error for Refused {}

pub fn public(secret: &[u8; KEY]) -> [u8; KEY] {
    PublicKey::from(&StaticSecret::from(*secret)).to_bytes()
}

pub fn node_recipient(ed25519: &[u8; KEY]) -> Result<[u8; KEY], Refused> {
    let point = (CompressedEdwardsY(*ed25519).decompress()).ok_or(Refused::LowOrderKey)?;
    if point.is_small_order() {
        return Err(Refused::LowOrderKey);
    }
    Ok(point.to_montgomery().to_bytes())
}

pub fn open_as_node(ed25519_seed: &[u8; KEY], file: &[u8]) -> Result<Vec<u8>, Refused> {
    let hashed = Sha512::digest(ed25519_seed);
    let mut identity = [0; KEY];
    identity.copy_from_slice(&hashed[..KEY]);
    age::open(&identity, file)
}

/// A request's one-time key, which its receiver holds until it accepts the answer.
pub struct Pending([u8; KEY]);

impl Pending {
    pub fn from_seed(seed: [u8; KEY]) -> Pending {
        Pending(seed)
    }

    pub fn recipient(&self) -> [u8; KEY] {
        public(&self.0)
    }

    pub fn seed(&self) -> [u8; KEY] {
        self.0
    }

    pub fn accept(self, file: &[u8]) -> Result<Vec<u8>, Refused> {
        age::open(&self.0, file)
    }
}

/// The randomness one seal spends: its stanza's one-time secret, the file key and the payload nonce.
pub struct Seeds {
    pub ephemeral: [u8; KEY],
    pub file_key: [u8; FILE_KEY],
    pub nonce: [u8; PAYLOAD_NONCE],
}

impl Seeds {
    pub const DRAWN: usize = KEY + FILE_KEY + PAYLOAD_NONCE;

    /// `drawn` is fresh from the caller's own randomness and spent on this one seal.
    pub fn of(drawn: &[u8; Seeds::DRAWN]) -> Seeds {
        let mut seeds = Seeds {
            ephemeral: [0; KEY],
            file_key: [0; FILE_KEY],
            nonce: [0; PAYLOAD_NONCE],
        };
        let (ephemeral, rest) = drawn.split_at(KEY);
        let (file_key, nonce) = rest.split_at(FILE_KEY);
        seeds.ephemeral.copy_from_slice(ephemeral);
        seeds.file_key.copy_from_slice(file_key);
        seeds.nonce.copy_from_slice(nonce);
        seeds
    }
}

pub fn seal_to_node(ed25519: &[u8; KEY], seeds: &Seeds, value: &[u8]) -> Result<Vec<u8>, Refused> {
    seal(node_recipient(ed25519)?, seeds, value)
}

pub fn seal(recipient: [u8; KEY], seeds: &Seeds, value: &[u8]) -> Result<Vec<u8>, Refused> {
    let to = age::Recipient {
        key: recipient,
        ephemeral_secret: seeds.ephemeral,
    };
    age::seal(&[to], &seeds.file_key, &seeds.nonce, value)
}
