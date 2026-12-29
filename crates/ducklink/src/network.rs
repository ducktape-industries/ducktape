//! The link a network opens by: `duck://<label>-<salt>` for whoever is on it, and after a `#` the
//! letters of what brings in a device that never was. README.md, "A network's own link".
use abi::open::{self, Later, Open};
use abi::reason::{INVALID_INPUT, UNSUPPORTED};
use abi::role::halo::Coordinator;
use borsh::{BorshDeserialize, BorshSerialize};

use crate::{ChainId, Refused, SCHEME, letters};

const DIGEST: usize = 32;
const SALT: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkLink {
    pub network: ChainId,
    pub brings: Option<Brings>,
}

/// What a link brings to a device that has never been on its network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brings {
    pub lets: Lets,
    /// The whole digest of the network's first block, which begins with the link's salt.
    pub genesis: [u8; DIGEST],
    /// What the validators its maker knew go by (`light::SetDigest`).
    pub set: [u8; 16],
    /// Who finds the network by this link. Where a link names none and no computer either, it was made
    /// for the ones its reader asks anyway.
    pub introducers: Vec<Coordinator>,
    /// Computers of the network and where each is on its own networks, for a device on one of them,
    /// where nobody finds the network by this link.
    pub computers: Vec<Computer>,
}

/// A computer of a network, and the `host:port` of its halo at each address it is reached at.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Computer {
    pub key: Vec<u8>,
    pub at: Vec<String>,
}

/// Whom a link lets in.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Lets {
    /// Whoever holds this secret, an Ed25519 private key, until one use spends it.
    Invited([u8; 32]),
    /// Another device of whoever shows the link, once the two compared a code. The link alone lets
    /// nobody in.
    OwnDevice,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Written {
    lets: Open<Lets>,
    genesis_past_the_salt: [u8; DIGEST - SALT],
    set: [u8; 16],
    introducers: Vec<Open<Coordinator>>,
    computers: Later<Vec<Open<Computer>>>,
}

impl NetworkLink {
    /// The link `text` is meant as, or none where it names no network after the scheme: an access
    /// text (`node_seal::reach`) begins with the same scheme and does not.
    pub fn meant(text: &str) -> Option<Result<NetworkLink, Refused>> {
        let (scheme, named) = text.trim().split_at_checked(SCHEME.len())?;
        let names_a_network = scheme.eq_ignore_ascii_case(SCHEME) && !named.starts_with('#');
        names_a_network.then(|| NetworkLink::read(text))
    }

    /// Reads the link in any case, as a person types it or a QR code writes it.
    pub fn read(text: &str) -> Result<NetworkLink, Refused> {
        let text = text.trim();
        let (named, brought) = match text.split_once('#') {
            Some((named, letters)) => (named, Some(letters)),
            None => (text, None),
        };
        let named = named.to_ascii_lowercase();
        let authority = named.strip_prefix(SCHEME).ok_or_else(|| {
            Refused::new(
                INVALID_INPUT,
                format!("A network's link starts with `{SCHEME}`, and `{named}` does not."),
            )
        })?;
        let network: ChainId = authority.strip_suffix('/').unwrap_or(authority).parse()?;
        let brings = brought.map(|letters| Brings::read(&network, letters));
        Ok(NetworkLink {
            brings: brings.transpose()?,
            network,
        })
    }
}

impl std::fmt::Display for NetworkLink {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{SCHEME}{}", self.network.authority())?;
        match &self.brings {
            None => Ok(()),
            Some(brings) => write!(formatter, "#{}", brings.letters()),
        }
    }
}

impl Brings {
    fn letters(&self) -> String {
        let (_, past_the_salt) = self.genesis.split_at(SALT);
        letters::write(&abi::encode(&Written {
            lets: Open::of(&self.lets),
            genesis_past_the_salt: past_the_salt.try_into().expect("a digest less its salt"),
            set: self.set,
            introducers: self.introducers.iter().map(Open::of).collect(),
            computers: Later(self.computers.iter().map(Open::of).collect()),
        }))
    }

    fn read(network: &ChainId, letters: &str) -> Result<Brings, Refused> {
        let cut = || {
            Refused::new(
                INVALID_INPUT,
                "What follows the `#` of this link was cut short or changed on its way: copy the whole link.",
            )
        };
        let salt = <[u8; SALT]>::try_from(network.salt.as_slice()).map_err(|_| cut())?;
        let bytes = letters::read(letters).ok_or_else(cut)?;
        let written: Written = open::read(&bytes).ok_or_else(cut)?;
        let lets = written.lets.read().ok_or_else(|| {
            Refused::new(
                UNSUPPORTED,
                "This link was made by a later version of ducktape: update this one, then open it.",
            )
        })?;
        let mut genesis = [0; DIGEST];
        genesis[..SALT].copy_from_slice(&salt);
        genesis[SALT..].copy_from_slice(&written.genesis_past_the_salt);
        Ok(Brings {
            lets,
            genesis,
            set: written.set,
            introducers: written.introducers.iter().filter_map(Open::read).collect(),
            computers: written.computers.0.iter().filter_map(Open::read).collect(),
        })
    }
}

#[cfg(test)]
mod tests;
