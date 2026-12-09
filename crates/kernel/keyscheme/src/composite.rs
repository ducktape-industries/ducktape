//! Composite ML-DSA-44 + Ed25519, id-MLDSA44-Ed25519-SHA512 of draft-ietf-lamps-pq-composite-sigs-19:
//! a key is the ML-DSA-44 key then the Ed25519 key, a proof both signatures over one message
//! representative of `union_unique(ns, preimage)`, and it verifies only when both do.

use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa44, Signature, VerifyingKey};
use sha2::{Digest as _, Sha512};

pub const PREFIX: &[u8] = b"CompositeAlgorithmSignatures2025";
pub const LABEL: &[u8] = b"COMPSIG-MLDSA44-Ed25519-SHA512";
const MLDSA_PUBLIC_KEY_LEN: usize = 1312;
const MLDSA_SIGNATURE_LEN: usize = 2420;
const ED25519_PUBLIC_KEY_LEN: usize = 32;
const ED25519_SIGNATURE_LEN: usize = 64;
pub const PUBLIC_KEY_LEN: usize = MLDSA_PUBLIC_KEY_LEN + ED25519_PUBLIC_KEY_LEN;
pub const PROOF_LEN: usize = MLDSA_SIGNATURE_LEN + ED25519_SIGNATURE_LEN;
pub const SECRET_LEN: usize = 64;
pub const SEED_LEN: usize = 32;
const SEED_DOMAIN: &[u8] = b"ducktape composite account key v1";

pub fn message(ns: &[u8], preimage: &[u8]) -> Vec<u8> {
    representative(&commonware_utils::union_unique(ns, preimage))
}

fn representative(m: &[u8]) -> Vec<u8> {
    let empty_context_len = 0u8;
    let digest = Sha512::digest(m);
    let mut out = Vec::with_capacity(PREFIX.len() + LABEL.len() + 1 + digest.len());
    out.extend_from_slice(PREFIX);
    out.extend_from_slice(LABEL);
    out.push(empty_context_len);
    out.extend_from_slice(&digest);
    out
}

pub(crate) fn wellformed(pubkey: &[u8]) -> bool {
    pubkey.len() == PUBLIC_KEY_LEN
}

pub(crate) fn verify(pubkey: &[u8], ns: &[u8], preimage: &[u8], proof: &[u8]) -> bool {
    verify_representative(pubkey, &message(ns, preimage), proof)
}

fn verify_representative(pubkey: &[u8], representative: &[u8], proof: &[u8]) -> bool {
    let key_fits = pubkey.len() == PUBLIC_KEY_LEN;
    let proof_fits = proof.len() == PROOF_LEN;
    if !(key_fits && proof_fits) {
        return false;
    }
    let (mldsa_key, ed25519_key) = pubkey.split_at(MLDSA_PUBLIC_KEY_LEN);
    let (mldsa_signature, ed25519_signature) = proof.split_at(MLDSA_SIGNATURE_LEN);
    verify_mldsa(mldsa_key, representative, mldsa_signature)
        && verify_ed25519(ed25519_key, representative, ed25519_signature)
}

fn verify_mldsa(key: &[u8], representative: &[u8], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (
        EncodedVerifyingKey::<MlDsa44>::try_from(key),
        EncodedSignature::<MlDsa44>::try_from(signature),
    ) else {
        return false;
    };
    let Some(signature) = Signature::<MlDsa44>::decode(&signature) else {
        return false;
    };
    VerifyingKey::<MlDsa44>::decode(&key).verify_with_context(representative, LABEL, &signature)
}

fn verify_ed25519(key: &[u8], representative: &[u8], signature: &[u8]) -> bool {
    let Ok(key) = <[u8; ED25519_PUBLIC_KEY_LEN]>::try_from(key) else {
        return false;
    };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&key) else {
        return false;
    };
    let Ok(signature) = ed25519_dalek::Signature::from_slice(signature) else {
        return false;
    };
    key.verify_strict(representative, &signature).is_ok()
}

#[cfg(feature = "signer")]
pub struct SigningKey {
    mldsa: ml_dsa::SigningKey<MlDsa44>,
    ed25519: ed25519_dalek::SigningKey,
}

#[cfg(feature = "signer")]
impl SigningKey {
    pub fn from_bytes(secret: &[u8; SECRET_LEN]) -> SigningKey {
        let (mldsa_seed, ed25519_seed) = secret.split_at(SECRET_LEN / 2);
        let mldsa_seed: [u8; 32] = mldsa_seed.try_into().expect("half of 64 bytes is 32");
        let ed25519_seed: [u8; 32] = ed25519_seed.try_into().expect("half of 64 bytes is 32");
        SigningKey {
            mldsa: ml_dsa::SigningKey::<MlDsa44>::from_seed(&ml_dsa::Seed::from(mldsa_seed)),
            ed25519: ed25519_dalek::SigningKey::from_bytes(&ed25519_seed),
        }
    }

    pub fn from_seed(seed: &[u8; SEED_LEN]) -> SigningKey {
        let mut secret = [0u8; SECRET_LEN];
        secret.copy_from_slice(
            &Sha512::new()
                .chain_update(SEED_DOMAIN)
                .chain_update(seed)
                .finalize(),
        );
        let key = SigningKey::from_bytes(&secret);
        secret.fill(0);
        key
    }

    pub fn public_key(&self) -> Vec<u8> {
        let mut key = Vec::with_capacity(PUBLIC_KEY_LEN);
        key.extend_from_slice(&self.mldsa.expanded_key().verifying_key().encode());
        key.extend_from_slice(self.ed25519.verifying_key().as_bytes());
        key
    }

    pub fn sign(&self, ns: &[u8], preimage: &[u8]) -> Vec<u8> {
        self.sign_representative(&message(ns, preimage))
    }

    fn sign_representative(&self, representative: &[u8]) -> Vec<u8> {
        use ed25519_dalek::Signer as _;
        let mldsa = self
            .mldsa
            .expanded_key()
            .sign_deterministic(representative, LABEL)
            .expect("the label fits an ML-DSA context and signing ends");
        let ed25519 = self.ed25519.sign(representative);
        let mut proof = Vec::with_capacity(PROOF_LEN);
        proof.extend_from_slice(&mldsa.encode());
        proof.extend_from_slice(&ed25519.to_bytes());
        proof
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &[u8] = b"ducktape-test-ns-v1";
    const OTHER_NS: &[u8] = b"ducktape-other-ns-v1";
    const KAT: &str = include_str!("../fixtures/mldsa44-ed25519-sha512.json");

    struct Kat {
        message: Vec<u8>,
        pubkey: Vec<u8>,
        secret: [u8; SECRET_LEN],
        proof: Vec<u8>,
    }

    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).expect("hex"))
            .collect()
    }

    fn kat() -> Kat {
        let json: serde_json::Value = serde_json::from_str(KAT).expect("the fixture is json");
        let field = |name: &str| unhex(json[name].as_str().expect("a hex field"));
        Kat {
            message: field("m"),
            pubkey: field("pk"),
            secret: field("sk").try_into().expect("a 64-byte secret"),
            proof: field("s"),
        }
    }

    fn key(seed: u8) -> SigningKey {
        SigningKey::from_bytes(&[seed; SECRET_LEN])
    }

    #[test]
    fn the_drafts_vector_verifies() {
        let kat = kat();
        let drafted = representative(&kat.message);
        assert!(verify_representative(&kat.pubkey, &drafted, &kat.proof));
        assert!(!verify_representative(
            &kat.pubkey,
            &representative(b"other"),
            &kat.proof
        ));
    }

    #[test]
    fn the_drafts_secret_makes_its_public_key() {
        let kat = kat();
        let key = SigningKey::from_bytes(&kat.secret);
        assert_eq!(key.public_key(), kat.pubkey);
        let proof = key.sign_representative(&representative(&kat.message));
        assert!(verify_representative(
            &kat.pubkey,
            &representative(&kat.message),
            &proof
        ));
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
    fn both_signatures_must_hold() {
        let signer = key(7);
        let pubkey = signer.public_key();
        let preimage = b"both";
        let proof = signer.sign(NS, preimage);
        let mut mldsa_broken = proof.clone();
        mldsa_broken[0] ^= 1;
        assert!(!verify(&pubkey, NS, preimage, &mldsa_broken));
        let mut ed25519_broken = proof.clone();
        ed25519_broken[PROOF_LEN - 1] ^= 1;
        assert!(!verify(&pubkey, NS, preimage, &ed25519_broken));
        let other = key(8).sign(NS, preimage);
        let mut spliced = proof[..MLDSA_SIGNATURE_LEN].to_vec();
        spliced.extend_from_slice(&other[MLDSA_SIGNATURE_LEN..]);
        assert!(!verify(&pubkey, NS, preimage, &spliced));
    }

    #[test]
    fn a_bare_ed25519_signature_is_no_component() {
        use ed25519_dalek::Signer as _;
        let secret = [7u8; SECRET_LEN];
        let signer = SigningKey::from_bytes(&secret);
        let pubkey = signer.public_key();
        let preimage = b"stripped";
        let proof = signer.sign(NS, preimage);
        let ed25519 = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let bare = ed25519.sign(&commonware_utils::union_unique(NS, preimage));
        let mut swapped = proof[..MLDSA_SIGNATURE_LEN].to_vec();
        swapped.extend_from_slice(&bare.to_bytes());
        assert!(!verify(&pubkey, NS, preimage, &swapped));
    }

    #[test]
    fn a_seed_names_one_key_apart_from_its_bare_ed25519_key() {
        let seed = [9u8; SEED_LEN];
        let key = SigningKey::from_seed(&seed);
        assert_eq!(key.public_key(), SigningKey::from_seed(&seed).public_key());
        assert_ne!(
            key.public_key(),
            SigningKey::from_seed(&[10u8; SEED_LEN]).public_key()
        );
        let bare = ed25519_dalek::SigningKey::from_bytes(&seed);
        assert_ne!(
            &key.public_key()[MLDSA_PUBLIC_KEY_LEN..],
            bare.verifying_key().as_bytes()
        );
        let proof = key.sign(NS, b"seeded");
        assert!(verify(&key.public_key(), NS, b"seeded", &proof));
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
