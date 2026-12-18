//! ML-DSA-65 (FIPS 204), pure: a key is its 1952-byte encoding, a proof its 3309-byte signature
//! over commonware's `union_unique(ns, preimage)` framing (the namespace's length as a varint, the
//! namespace, the preimage) with an empty context, and a signer is its 32-byte seed.

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, VerifyingKey};

pub const PUBLIC_KEY_LEN: usize = 1952;
pub const PROOF_LEN: usize = 3309;
pub const SEED_LEN: usize = 32;
const CONTEXT: &[u8] = b"";

pub fn wellformed(pubkey: &[u8]) -> bool {
    pubkey.len() == PUBLIC_KEY_LEN
}

fn framed(ns: &[u8], preimage: &[u8]) -> Vec<u8> {
    let mut length = u32::try_from(ns.len()).expect("a namespace's length fits in a u32");
    let mut message = Vec::with_capacity(5 + ns.len() + preimage.len());
    while length >= 0x80 {
        message.push((length & 0x7f) as u8 | 0x80);
        length >>= 7;
    }
    message.push(length as u8);
    message.extend_from_slice(ns);
    message.extend_from_slice(preimage);
    message
}

pub fn verify(pubkey: &[u8], ns: &[u8], preimage: &[u8], proof: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (
        EncodedVerifyingKey::<MlDsa65>::try_from(pubkey),
        EncodedSignature::<MlDsa65>::try_from(proof),
    ) else {
        return false;
    };
    let Some(signature) = Signature::<MlDsa65>::decode(&signature) else {
        return false;
    };
    let message = framed(ns, preimage);
    VerifyingKey::<MlDsa65>::decode(&key).verify_with_context(&message, CONTEXT, &signature)
}

#[cfg(feature = "signer")]
pub struct SigningKey(ml_dsa::SigningKey<MlDsa65>);

#[cfg(feature = "signer")]
impl SigningKey {
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> SigningKey {
        SigningKey(ml_dsa::SigningKey::<MlDsa65>::from_seed(
            &ml_dsa::Seed::from(*seed),
        ))
    }

    pub fn public_key(&self) -> Vec<u8> {
        self.0.expanded_key().verifying_key().encode().to_vec()
    }

    pub fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8> {
        let message = framed(ns, preimage);
        self.0
            .expanded_key()
            .sign_deterministic(&message, CONTEXT)
            .expect("an empty context fits and signing ends")
            .encode()
            .to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &[u8] = b"ducktape-test-ns-v1";
    const OTHER_NS: &[u8] = b"ducktape-other-ns-v1";

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_seed(&[seed; SEED_LEN])
    }

    #[test]
    fn a_proof_is_bound_to_namespace_preimage_and_key() {
        let signer = key(7);
        let pubkey = signer.public_key();
        let preimage = b"chain|scheme|newkey|gen";
        let proof = signer.sign(NS, preimage);
        assert_eq!(pubkey.len(), PUBLIC_KEY_LEN);
        assert_eq!(proof.len(), PROOF_LEN);
        assert!(verify(&pubkey, NS, preimage, &proof));
        assert!(!verify(&pubkey, OTHER_NS, preimage, &proof));
        assert!(!verify(&pubkey, NS, b"other", &proof));
        assert!(!verify(&key(8).public_key(), NS, preimage, &proof));
    }

    #[test]
    fn a_flipped_bit_fails() {
        let signer = key(7);
        let pubkey = signer.public_key();
        let proof = signer.sign(NS, b"flip");
        let mut broken = proof.clone();
        broken[0] ^= 1;
        assert!(!verify(&pubkey, NS, b"flip", &broken));
        let mut moved = pubkey.clone();
        moved[0] ^= 1;
        assert!(!verify(&moved, NS, b"flip", &proof));
    }

    #[test]
    fn a_seed_names_one_key() {
        let seed = [9u8; SEED_LEN];
        assert_eq!(
            SigningKey::from_seed(&seed).public_key(),
            SigningKey::from_seed(&seed).public_key()
        );
        assert_ne!(
            SigningKey::from_seed(&seed).public_key(),
            SigningKey::from_seed(&[10u8; SEED_LEN]).public_key()
        );
    }

    #[test]
    fn the_framing_is_commonwares_union_unique() {
        for length in [0, 1, 19, 127, 128, 300, 16_384] {
            let ns = vec![b'n'; length];
            assert_eq!(
                framed(&ns, b"preimage"),
                commonware_utils::union_unique(&ns, b"preimage")
            );
        }
    }

    #[test]
    fn lengths_are_exact() {
        let signer = key(7);
        let pubkey = signer.public_key();
        let proof = signer.sign(NS, b"len");
        assert!(wellformed(&pubkey));
        assert!(!wellformed(&pubkey[..PUBLIC_KEY_LEN - 1]));
        assert!(!wellformed(&[0u8; 32]));
        assert!(!verify(&pubkey[..PUBLIC_KEY_LEN - 1], NS, b"len", &proof));
        assert!(!verify(&pubkey, NS, b"len", &proof[..PROOF_LEN - 1]));
        let mut longer = proof.clone();
        longer.push(0);
        assert!(!verify(&pubkey, NS, b"len", &longer));
    }
}
