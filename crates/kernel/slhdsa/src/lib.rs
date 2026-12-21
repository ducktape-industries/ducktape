//! SLH-DSA-SHA2-192s (FIPS 205), pure: a key is its 48-byte encoding, a proof its 16224-byte
//! signature over commonware's `union_unique(ns, preimage)` framing with an empty context, and a
//! signer is its 72 bytes of FIPS 205 key material (SK.seed, SK.prf, PK.seed).

use slh_dsa::{Sha2_192s, Signature, VerifyingKey};

pub const PUBLIC_KEY_LEN: usize = 48;
pub const PROOF_LEN: usize = 16224;
pub const SEED_LEN: usize = 72;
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
        VerifyingKey::<Sha2_192s>::try_from(pubkey),
        Signature::<Sha2_192s>::try_from(proof),
    ) else {
        return false;
    };
    let message = framed(ns, preimage);
    key.try_verify_with_context(&message, CONTEXT, &signature)
        .is_ok()
}

#[cfg(feature = "signer")]
pub struct SigningKey(slh_dsa::SigningKey<Sha2_192s>);

#[cfg(feature = "signer")]
impl SigningKey {
    pub fn from_seed(seed: &[u8; SEED_LEN]) -> SigningKey {
        let (sk_seed, rest) = seed.split_at(SEED_LEN / 3);
        let (sk_prf, pk_seed) = rest.split_at(SEED_LEN / 3);
        SigningKey(slh_dsa::SigningKey::<Sha2_192s>::slh_keygen_internal(
            sk_seed, sk_prf, pk_seed,
        ))
    }

    pub fn public_key(&self) -> Vec<u8> {
        let key: &VerifyingKey<Sha2_192s> = self.0.as_ref();
        key.to_bytes().to_vec()
    }

    pub fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8> {
        let message = framed(ns, preimage);
        self.0
            .try_sign_with_context(&message, CONTEXT, None)
            .expect("an empty context fits")
            .to_bytes()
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
    fn a_proof_is_bound_to_namespace_preimage_and_key_and_its_lengths_are_exact() {
        let signer = key(7);
        let pubkey = signer.public_key();
        let preimage = b"chain|scheme|newkey|gen";
        let proof = signer.sign(NS, preimage);
        assert_eq!(pubkey.len(), PUBLIC_KEY_LEN);
        assert_eq!(proof.len(), PROOF_LEN);
        assert!(wellformed(&pubkey));
        assert!(verify(&pubkey, NS, preimage, &proof));
        assert_eq!(signer.sign(NS, preimage), proof);
        assert!(!verify(&pubkey, OTHER_NS, preimage, &proof));
        assert!(!verify(&pubkey, NS, b"other", &proof));
        assert!(!verify(&key(8).public_key(), NS, preimage, &proof));

        let mut broken = proof.clone();
        broken[PROOF_LEN / 2] ^= 1;
        assert!(!verify(&pubkey, NS, preimage, &broken));
        let mut moved = pubkey.clone();
        moved[PUBLIC_KEY_LEN - 1] ^= 1;
        assert!(!verify(&moved, NS, preimage, &proof));

        assert!(!wellformed(&pubkey[..PUBLIC_KEY_LEN - 1]));
        assert!(!wellformed(&[0u8; 32]));
        assert!(!verify(&pubkey[..PUBLIC_KEY_LEN - 1], NS, preimage, &proof));
        assert!(!verify(&pubkey, NS, preimage, &proof[..PROOF_LEN - 1]));
        let mut longer = proof;
        longer.push(0);
        assert!(!verify(&pubkey, NS, preimage, &longer));
    }

    #[test]
    fn a_seed_names_one_key() {
        assert_eq!(key(9).public_key(), key(9).public_key());
        assert_ne!(key(9).public_key(), key(10).public_key());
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
}
