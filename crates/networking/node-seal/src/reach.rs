//! What a client holds to reach a node from anywhere: the node's own signed word of its key, the
//! chain its halo links under and its network's coordinators with their sequence, maybe with an
//! invite's secret; and the proof a device key carries so that node's halo admits it.
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey, Signature};
use commonware_cryptography::{Signer as _, Verifier as _};

use crate::{read_letters, write_letters};

const ACCESS: &[u8] = b"ducktape access";
const INVITED: &[u8] = b"ducktape invite admits a device";
pub const VOUCHED: &[u8] = b"ducktape account vouches a halo key";
const PREFIX: &str = "ducktape-access:";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Coordinator {
    pub key: [u8; 32],
    pub at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Access {
    pub node: [u8; 32],
    pub chain: String,
    pub coordinators: Vec<Coordinator>,
    pub sequence: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Signed {
    pub access: Access,
    pub signature: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Pass {
    pub signed: Signed,
    pub invite: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Proof {
    Setup([u8; 32]),
    Invite {
        key: [u8; 32],
        signature: Vec<u8>,
    },
    Account {
        scheme: abi::Scheme,
        key: Vec<u8>,
        signature: Vec<u8>,
    },
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unread {
    #[error("access info begins with {PREFIX}")]
    Prefix,
    #[error("access info is letters A to Z and digits 2 to 7 after its prefix")]
    Letters,
    #[error("these are not access info's bytes")]
    Shape,
    #[error("the node's signature does not hold over this access info")]
    Signature,
}

impl Access {
    pub fn sign(self, node: &PrivateKey) -> Signed {
        let signature = node.sign(
            ACCESS,
            &borsh::to_vec(&self).expect("borsh writes to memory"),
        );
        Signed {
            access: self,
            signature: signature.as_ref().to_vec(),
        }
    }
}

impl Signed {
    pub fn holds(&self) -> bool {
        let Ok(node) = PublicKey::decode(Copying(self.access.node.as_slice())) else {
            return false;
        };
        let Ok(signature) = Signature::decode(Copying(self.signature.as_slice())) else {
            return false;
        };
        let signed = borsh::to_vec(&self.access).expect("borsh writes to memory");
        node.verify(ACCESS, &signed, &signature)
    }
}

impl Pass {
    pub fn write(&self) -> String {
        let bytes = borsh::to_vec(self).expect("borsh writes to memory");
        format!("{PREFIX}{}", write_letters(&bytes).to_ascii_lowercase())
    }

    pub fn read(text: &str) -> Result<Pass, Unread> {
        let letters = text.trim().strip_prefix(PREFIX).ok_or(Unread::Prefix)?;
        let bytes = read_letters(letters).ok_or(Unread::Letters)?;
        let pass = Pass::try_from_slice(&bytes).map_err(|_| Unread::Shape)?;
        match pass.signed.holds() {
            true => Ok(pass),
            false => Err(Unread::Signature),
        }
    }

    pub fn inviting(signed: Signed) -> Pass {
        Pass {
            signed,
            invite: Some(rand::random()),
        }
    }

    pub fn invite_key(&self) -> Option<[u8; 32]> {
        let secret = PrivateKey::decode(Copying(self.invite?.as_slice())).ok()?;
        secret.public_key().as_ref().try_into().ok()
    }

    pub fn invite_signs(&self, namespace: &[u8], message: &[u8]) -> Option<Vec<u8>> {
        let secret = PrivateKey::decode(Copying(self.invite?.as_slice())).ok()?;
        Some(secret.sign(namespace, message).as_ref().to_vec())
    }

    pub fn invited(&self, device: &[u8]) -> Option<Proof> {
        let secret = PrivateKey::decode(Copying(self.invite?.as_slice())).ok()?;
        Some(Proof::invited(&secret, &self.signed.access.node, device))
    }
}

impl Proof {
    pub fn invited(secret: &PrivateKey, node: &[u8], device: &[u8]) -> Proof {
        let signature = secret.sign(INVITED, &[node, device].concat());
        let key = secret.public_key();
        Proof::Invite {
            key: key.as_ref().try_into().expect("an ed25519 key is 32 bytes"),
            signature: signature.as_ref().to_vec(),
        }
    }

    pub fn invite(&self, node: &[u8], device: &[u8]) -> Option<[u8; 32]> {
        let Proof::Invite { key, signature } = self else {
            return None;
        };
        let invite = PublicKey::decode(Copying(key.as_slice())).ok()?;
        let signature = Signature::decode(Copying(signature.as_slice())).ok()?;
        invite
            .verify(INVITED, &[node, device].concat(), &signature)
            .then_some(*key)
    }

    pub fn vouched(node: &[u8], device: &[u8]) -> Vec<u8> {
        [node, device].concat()
    }

    pub fn write(&self) -> Vec<u8> {
        borsh::to_vec(self).expect("borsh writes to memory")
    }

    pub fn read(bytes: &[u8]) -> Option<Proof> {
        Proof::try_from_slice(bytes).ok()
    }
}

#[cfg(test)]
mod tests;
