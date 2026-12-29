//! What a computer of a network says of it to whoever looks the network up: how it began, which
//! computers run it now and that they do, and whether anyone may join. It names no address.
use abi::open::Open;
use abi::protocol::Beginning;
use abi::role::halo::Coordinators;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey, Signature};
use commonware_cryptography::{Signer as _, Verifier as _};
use ducklink::{Brings, ChainId, Computer, Lets, NetworkLink};
use light::{CertificateKind, Local, Refused, Stood, Trust};

const CARD: &[u8] = b"ducktape network card";

/// What a network's first block is the digest of.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Founding {
    pub network: String,
    pub time: u64,
    pub beginning: Option<Beginning>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Card {
    pub founding: Founding,
    /// The computers that run the network now.
    pub seated: Trust,
    pub kind: CertificateKind,
    /// The newest block they finalized, by their certificate alone.
    pub certificate: Vec<u8>,
    pub anyone_joins: bool,
    pub coordinators: Coordinators,
    pub computer: Vec<u8>,
}

/// A card and the signature of the computer it names.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Signed {
    card: Open<Card>,
    signature: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unfit {
    #[error("the card does not read")]
    Shape,
    #[error("the computer the card names did not sign it")]
    Signature,
    #[error("the card names a computer that does not run the network")]
    Unseated,
    #[error("the card's network names it otherwise than its first block does")]
    Renamed,
    #[error("the network's computers did not sign its newest block: {0}")]
    Unfinalized(#[from] Refused),
}

impl Founding {
    pub fn genesis(&self) -> [u8; 32] {
        light::genesis(
            &Local,
            self.network.as_bytes(),
            self.time,
            self.beginning.as_ref(),
        )
    }

    pub fn id(&self) -> Option<ChainId> {
        ChainId::of(&self.network, &self.genesis())
    }

    /// The computers its first block names, which nobody can put others in the place of. A network
    /// founded before a first block named them has none.
    pub fn first_seated(&self) -> Option<Trust> {
        let beginning = self.beginning.as_ref()?;
        let named = beginning.names_validators().then_some(beginning)?;
        Some(Trust {
            network: self.network.clone(),
            epoch_length: named.epoch_length,
            epoch: 0,
            validators: named.validators.clone(),
        })
    }
}

impl Card {
    pub fn sign(&self, computer: &PrivateKey) -> Signed {
        let card = Open::of(self);
        let signature = computer.sign(CARD, card.bytes()).as_ref().to_vec();
        Signed { card, signature }
    }

    /// The link that brings a device nobody knows yet to this network, by the introducers that find it,
    /// else straight to the `computers` that are to be reached where none does. None where a link cannot
    /// name it.
    pub fn link(&self, lets: Lets, computers: Vec<Computer>) -> Option<NetworkLink> {
        let introducers = match computers.is_empty() {
            true => self.coordinators.list.clone(),
            false => Vec::new(),
        };
        let brings = Brings {
            lets,
            genesis: self.founding.genesis(),
            set: self.seated.set(),
            introducers,
            computers,
        };
        Some(NetworkLink {
            network: self.founding.id()?,
            brings: Some(brings),
        })
    }

    /// Until which round `seated` stood, by this card's certificate.
    pub fn stood(&self, seated: &Trust) -> Result<Stood, Refused> {
        seated.stood(&Local, self.kind, &self.certificate)
    }
}

impl Signed {
    /// The card, once it holds together: whether its computers are the network's is for whoever goes
    /// by something to say.
    pub fn read(&self) -> Result<Card, Unfit> {
        let card = self.card.read().ok_or(Unfit::Shape)?;
        let computer = PublicKey::decode(Copying(card.computer.as_slice()));
        let signature = Signature::decode(Copying(self.signature.as_slice()));
        let (Ok(computer), Ok(signature)) = (computer, signature) else {
            return Err(Unfit::Signature);
        };
        if !computer.verify(CARD, self.card.bytes(), &signature) {
            return Err(Unfit::Signature);
        }
        if !card.seated.validators.contains(&card.computer) {
            return Err(Unfit::Unseated);
        }
        if card.seated.network != card.founding.network {
            return Err(Unfit::Renamed);
        }
        card.stood(&card.seated)?;
        Ok(card)
    }
}

#[cfg(test)]
mod tests;
