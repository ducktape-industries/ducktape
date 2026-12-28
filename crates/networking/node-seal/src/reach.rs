//! What a client holds to reach a node from anywhere: the node's own signed word of its key, its network's
//! name and coordinators with their sequence, maybe with an invite's secret, or the same as a program wrote
//! it, unsigned, to add a computer by; and the proof a device key carries so that node's halo admits it.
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
const LINK: &str = "duck://#";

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
/// a field or a way to a coordinator, and is written again only as it came. Its bytes tell which.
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

/// What a text no node signed tells beside: more members, each as good as the first.
#[derive(BorshDeserialize)]
struct ToldByNoNode {
    _told: Told,
    others: Vec<[u8; 32]>,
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
    #[error("access info begins with {LINK}, {MARK} or {PREFIX}")]
    Prefix,
    #[error("access info is letters A to Z and digits 2 to 7 after what it begins with")]
    Letters,
    #[error("these are not access info's bytes")]
    Shape,
    #[error("the node's signature does not hold over this access info")]
    Signature,
    #[error(
        "no node signed this access info, so it adds a computer by `halo join` and nothing else"
    )]
    Unsigned,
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

/// The letters `text` carries as access info: what follows the `#` of a link, less any mark or
/// prefix written before them. None where nothing says they are access info.
fn letters_in(text: &str) -> Option<String> {
    let text = text.trim();
    let (is_ours, held) = match text.rfind('#') {
        Some(at) => {
            let (link, held) = text.split_at(at + 1);
            let is_ours = link.to_ascii_lowercase().ends_with(LINK);
            (is_ours, held.to_ascii_lowercase())
        }
        None => (false, text.to_owned()),
    };
    let held = held.trim();
    let marked = held.strip_prefix(MARK).map(str::trim_start);
    let held = marked.unwrap_or(held);
    let named = (held.strip_prefix(PREFIX)).or_else(|| held.strip_prefix(OPEN_PREFIX));
    let is_access = is_ours || marked.is_some() || named.is_some();
    is_access.then(|| named.unwrap_or(held).to_owned())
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

    fn by_no_node(&self) -> bool {
        self.form == Form::Open && self.signature.is_empty()
    }

    fn members(&self) -> Vec<[u8; 32]> {
        let others = open::read(&self.told).map_or_else(Vec::new, |told: ToldByNoNode| told.others);
        [vec![self.access.node], others].concat()
    }
}

impl Pass {
    /// The prefix a node and a device write this under, and its letters.
    fn lettered(&self) -> (&'static str, String) {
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
        (prefix, write_letters(&bytes))
    }

    pub fn write(&self) -> String {
        let (prefix, letters) = self.lettered();
        format!("{prefix}{}", letters.to_ascii_lowercase())
    }

    /// The one text a person copies, sends or scans: a press opens it in the app, and a QR code
    /// writes its capitals short.
    pub fn linked(&self) -> String {
        let (_, letters) = self.lettered();
        format!("{LINK}{letters}")
    }

    pub fn read(text: &str) -> Result<Pass, Unread> {
        Pass::written_in(text)?.signed_by_its_node()
    }

    /// The passes of a text somebody handed over to add a computer by: the one its node signed, or,
    /// of a text no node signed, one for each member it names, any of which leads in. Such a text is
    /// worth what whoever handed it over is, so what a node's address answers is read by `read` first.
    pub fn handed(text: &str) -> Result<Vec<Pass>, Unread> {
        let pass = Pass::written_in(text)?;
        if !pass.signed.by_no_node() {
            return pass.signed_by_its_node().map(|pass| vec![pass]);
        }
        let members = pass.signed.members().into_iter();
        Ok(members.map(|node| pass.at(node)).collect())
    }

    /// This pass at another member of its network, which takes a computer in by the same invite. The
    /// node that signed it said nothing of that member.
    pub fn at(&self, node: [u8; 32]) -> Pass {
        let mut pass = self.clone();
        pass.signed.access.node = node;
        pass
    }

    fn written_in(text: &str) -> Result<Pass, Unread> {
        let letters = letters_in(text).ok_or(Unread::Prefix)?;
        let bytes = read_letters(&letters).ok_or(Unread::Letters)?;
        let pass = Pass::strict(&bytes).or_else(|| Pass::told(&bytes));
        pass.ok_or(Unread::Shape)
    }

    fn signed_by_its_node(self) -> Result<Pass, Unread> {
        if self.signed.by_no_node() {
            return Err(Unread::Unsigned);
        }
        match self.signed.holds() {
            true => Ok(self),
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
