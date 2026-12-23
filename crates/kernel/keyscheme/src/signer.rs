//! A key that signs, whatever its scheme: what a client holds to sign a frame or a consent.

use std::sync::Arc;

use commonware_cryptography::ed25519;

use crate::KeyScheme;

pub trait Signer: Send + Sync {
    fn scheme(&self) -> KeyScheme;
    fn public_key(&self) -> Vec<u8>;
    fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8>;
}

impl<S: Signer + ?Sized> Signer for Arc<S> {
    fn scheme(&self) -> KeyScheme {
        (**self).scheme()
    }

    fn public_key(&self) -> Vec<u8> {
        (**self).public_key()
    }

    fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8> {
        (**self).sign(ns, preimage)
    }
}

impl Signer for ed25519::PrivateKey {
    fn scheme(&self) -> KeyScheme {
        KeyScheme::Ed25519
    }

    fn public_key(&self) -> Vec<u8> {
        commonware_cryptography::Signer::public_key(self)
            .as_ref()
            .to_vec()
    }

    fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8> {
        commonware_cryptography::Signer::sign(self, ns, preimage)
            .as_ref()
            .to_vec()
    }
}

#[cfg(feature = "signer")]
impl Signer for mldsa::SigningKey {
    fn scheme(&self) -> KeyScheme {
        KeyScheme::MlDsa65
    }

    fn public_key(&self) -> Vec<u8> {
        mldsa::SigningKey::public_key(self)
    }

    fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8> {
        mldsa::SigningKey::sign(self, ns, preimage)
    }
}

#[cfg(all(test, feature = "signer"))]
mod tests {
    use super::*;
    use commonware_cryptography::Signer as _;

    #[test]
    fn what_a_signer_signs_its_own_scheme_verifies() {
        let signers: [Box<dyn Signer>; 2] = [
            Box::new(ed25519::PrivateKey::from_seed(7)),
            Box::new(mldsa::SigningKey::from_seed(&[7; mldsa::SEED_LEN])),
        ];
        for signer in signers {
            let (scheme, key) = (signer.scheme(), signer.public_key());
            let proof = signer.sign(b"ns", b"preimage");
            assert!(scheme.pubkey_wellformed(&key), "{scheme:?}");
            assert!(
                scheme.verify(&key, b"ns", b"preimage", &proof),
                "{scheme:?}"
            );
            assert!(!scheme.verify(&key, b"ns", b"other", &proof), "{scheme:?}");
        }
    }
}
