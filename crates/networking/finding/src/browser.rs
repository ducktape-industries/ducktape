//! What a browser and a computer of a network hand each other to link by WebRTC: the browser's offer,
//! signed by the key in the link that led it there, and that computer's answer, signed over both.
//! Whoever passes them on can put neither in the place of another.
use abi::Scheme;
use abi::open::Open;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::{PrivateKey, PublicKey, Signature};
use commonware_cryptography::{Signer as _, Verifier as _};

/// The longest an offer may be with its signature, and the answer to it, in bytes: a browser's own is a few
/// hundred, and an introducer that passed on more would carry whatever two ends wrote there.
pub const MOST_OFFERED: usize = 4 << 10;
/// What an offer is signed under.
pub const OFFERING: &[u8] = b"ducktape browser offer";

const MEETING: &[u8] = b"ducktape browser meeting";

/// One browser's end of a link to a network, as WebRTC writes it. Where the browser is counts for
/// nothing here, whatever `sdp` says: only a check it sends shows that.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Offer {
    /// The network's id, so that no other network takes it.
    pub network: String,
    pub sdp: String,
}

/// An offer and the key that signed its bytes under [`OFFERING`].
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Offered {
    pub scheme: Scheme,
    pub key: Vec<u8>,
    pub offer: Open<Offer>,
    pub signature: Vec<u8>,
}

/// A computer's answer to an offer, which says where that computer is.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Met {
    pub answer: String,
    /// The computer's own, over the offer and the answer together.
    pub signature: Vec<u8>,
}

impl Met {
    pub fn signed(computer: &PrivateKey, offer: &Open<Offer>, answer: String) -> Met {
        let signature = computer.sign(MEETING, &both(offer, &answer));
        Met {
            answer,
            signature: signature.as_ref().to_vec(),
        }
    }

    /// Whether this computer answered this very offer so.
    pub fn is_by(&self, computer: &PublicKey, offer: &Open<Offer>) -> bool {
        Signature::decode(Copying(self.signature.as_slice()))
            .is_ok_and(|signature| computer.verify(MEETING, &both(offer, &self.answer), &signature))
    }
}

fn both(offer: &Open<Offer>, answer: &str) -> Vec<u8> {
    abi::encode(&(offer, answer))
}

#[cfg(test)]
mod tests;
