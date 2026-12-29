//! An invite's secret, as a network's link carries it: an Ed25519 private key whose public key the
//! network lists, and whose signature for one key brings that key in and spends the invite.
use abi::kernel::identity::{INVITE_NAMESPACE, InviteUse};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Invite(pub [u8; 32]);

impl Invite {
    pub fn mint() -> Invite {
        Invite(rand::random())
    }

    pub fn key(&self) -> [u8; 32] {
        let key = self.secret().public_key();
        key.as_ref().try_into().expect("an ed25519 key is 32 bytes")
    }

    /// This invite's word for the key `used` names, as the network checks it.
    pub fn proves(&self, used: &InviteUse) -> Vec<u8> {
        let proof = self.secret().sign(INVITE_NAMESPACE, &used.preimage());
        proof.as_ref().to_vec()
    }

    fn secret(&self) -> PrivateKey {
        PrivateKey::decode(Copying(self.0.as_slice())).expect("any 32 bytes are an ed25519 key")
    }
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Verifier as _;
    use commonware_cryptography::ed25519::{PublicKey, Signature};

    use super::*;

    #[test]
    fn an_invite_signs_for_one_key_on_one_network_as_identity_checks_it() {
        for secret in [[0; 32], [0xff; 32], Invite::mint().0] {
            let invite = Invite(secret);
            let used = InviteUse {
                network: b"home".to_vec(),
                scheme: abi::Scheme::Ed25519,
                key: vec![3; 32],
            };
            let by = PublicKey::decode(Copying(invite.key().as_slice())).unwrap();
            let proof = invite.proves(&used);
            let proof = Signature::decode(Copying(proof.as_slice())).unwrap();
            assert!(by.verify(INVITE_NAMESPACE, &used.preimage(), &proof));
        }
    }
}
