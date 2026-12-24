//! What a client holds to reach a node from anywhere: the node's own signed word of its key, the
//! name of its network and that network's coordinators with their sequence, maybe with an
//! invite's secret; and the proof a device key carries so that node's halo admits it.
use abi::open::{self, Open};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey, Signature};
use commonware_cryptography::{Signer as _, Verifier as _};

use crate::{read_letters, write_letters};

const ACCESS: &[u8] = b"ducktape access";
const INVITED: &[u8] = b"ducktape invite admits a device";
pub const VOUCHED: &[u8] = b"ducktape account vouches a halo key";
const PREFIX: &str = "ducktape-access:";
const OPEN_PREFIX: &str = "ducktape-home:";
const MARK: &str = "🦆";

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

/// The text access info is in: `Strict` is what a node answers and every app reads. `Open` may gain
/// a field or a way to a coordinator, and is written again only as it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Strict,
    Open,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signed {
    pub access: Access,
    pub signature: Vec<u8>,
    told: Vec<u8>,
    form: Form,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pass {
    pub signed: Signed,
    pub invite: Option<[u8; 32]>,
}

/// A coordinator in the open text: a reader takes the first way there it knows, and a coordinator
/// with none is left out.
#[derive(BorshDeserialize)]
struct Listed {
    key: [u8; 32],
    ways: Vec<Open<Way>>,
}

#[derive(BorshDeserialize)]
enum Way {
    /// The `host:port` it answers halo's UDP at.
    Halo(String),
}

#[derive(BorshDeserialize)]
struct Told {
    node: [u8; 32],
    chain: String,
    coordinators: Vec<Open<Listed>>,
    sequence: u64,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Text {
    told: Vec<u8>,
    signature: Vec<u8>,
    invite: Option<[u8; 32]>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct StrictText {
    access: Access,
    signature: Vec<u8>,
    invite: Option<[u8; 32]>,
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
    #[error("access info begins with {MARK} or {PREFIX}")]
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
        let told = written(&self);
        let signature = node.sign(ACCESS, &told);
        Signed {
            access: self,
            signature: signature.as_ref().to_vec(),
            told,
            form: Form::Strict,
        }
    }

    fn of(told: &[u8]) -> Option<Access> {
        let told: Told = open::read(told)?;
        let dialable = |listed: Open<Listed>| {
            let listed = listed.read()?;
            let Way::Halo(at) = listed.ways.iter().find_map(Open::read)?;
            Some(Coordinator {
                key: listed.key,
                at,
            })
        };
        Some(Access {
            node: told.node,
            chain: told.chain,
            coordinators: told.coordinators.into_iter().filter_map(dialable).collect(),
            sequence: told.sequence,
        })
    }
}

fn written<T: BorshSerialize>(value: &T) -> Vec<u8> {
    borsh::to_vec(value).expect("borsh writes to memory")
}

impl Signed {
    pub fn holds(&self) -> bool {
        let Ok(node) = PublicKey::decode(Copying(self.access.node.as_slice())) else {
            return false;
        };
        let Ok(signature) = Signature::decode(Copying(self.signature.as_slice())) else {
            return false;
        };
        node.verify(ACCESS, &self.told, &signature)
    }
}

impl Pass {
    pub fn write(&self) -> String {
        let signature = self.signed.signature.clone();
        let invite = self.invite;
        let (prefix, bytes) = match self.signed.form {
            Form::Open => {
                let text = Text {
                    told: self.signed.told.clone(),
                    signature,
                    invite,
                };
                (OPEN_PREFIX, written(&text))
            }
            Form::Strict => {
                let text = StrictText {
                    access: self.signed.access.clone(),
                    signature,
                    invite,
                };
                (PREFIX, written(&text))
            }
        };
        format!("{prefix}{}", write_letters(&bytes).to_ascii_lowercase())
    }

    pub fn copied(&self) -> String {
        let written = self.write();
        format!("{MARK}{}", written.strip_prefix(PREFIX).unwrap_or(&written))
    }

    pub fn linked(&self, page: &str) -> String {
        format!("{page}#{}", self.write().to_ascii_uppercase())
    }

    pub fn read(text: &str) -> Result<Pass, Unread> {
        let held = (text.rsplit_once('#')).map(|(_, held)| held.to_ascii_lowercase());
        let text = held.as_deref().unwrap_or(text).trim();
        let marked = text.strip_prefix(MARK).map(str::trim_start);
        let text = marked.unwrap_or(text);
        let open = text.strip_prefix(OPEN_PREFIX);
        let letters = open
            .or_else(|| text.strip_prefix(PREFIX))
            .or(marked)
            .ok_or(Unread::Prefix)?;
        let bytes = read_letters(letters).ok_or(Unread::Letters)?;
        let pass = match open {
            Some(_) => Pass::told(&bytes),
            None => Pass::strict(&bytes),
        };
        let pass = pass.ok_or(Unread::Shape)?;
        match pass.signed.holds() {
            true => Ok(pass),
            false => Err(Unread::Signature),
        }
    }

    fn told(bytes: &[u8]) -> Option<Pass> {
        let text: Text = open::read(bytes)?;
        Some(Pass {
            signed: Signed {
                access: Access::of(&text.told)?,
                signature: text.signature,
                told: text.told,
                form: Form::Open,
            },
            invite: text.invite,
        })
    }

    fn strict(bytes: &[u8]) -> Option<Pass> {
        let text = StrictText::try_from_slice(bytes).ok()?;
        Some(Pass {
            signed: Signed {
                told: written(&text.access),
                access: text.access,
                signature: text.signature,
                form: Form::Strict,
            },
            invite: text.invite,
        })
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
