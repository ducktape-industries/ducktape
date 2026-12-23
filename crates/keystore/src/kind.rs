//! The key kinds a device or a person keeps, each of them made from one 32-byte seed.

use std::sync::Arc;

use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519;
use keyscheme::{KeyScheme, Signer};
use rand::RngCore as _;
use zeroize::Zeroizing;

pub const SEED: usize = 32;

pub type Seed = Zeroizing<[u8; SEED]>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ed25519,
    MlDsa65,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Ed25519, Kind::MlDsa65];

    pub fn scheme(self) -> KeyScheme {
        match self {
            Kind::Ed25519 => KeyScheme::Ed25519,
            Kind::MlDsa65 => KeyScheme::MlDsa65,
        }
    }

    pub fn of(scheme: KeyScheme) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.scheme() == scheme)
    }

    pub fn signer(self, seed: &[u8; SEED]) -> Arc<dyn Signer> {
        match self {
            Kind::Ed25519 => Arc::new(
                ed25519::PrivateKey::decode(Copying(seed.as_slice()))
                    .expect("any 32 bytes are an ed25519 seed"),
            ),
            Kind::MlDsa65 => Arc::new(mldsa::SigningKey::from_seed(seed)),
        }
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.scheme(), f)
    }
}

impl std::str::FromStr for Kind {
    type Err = String;

    fn from_str(name: &str) -> Result<Kind, String> {
        Kind::ALL
            .into_iter()
            .find(|kind| kind.to_string() == name)
            .ok_or_else(|| {
                let [one, other] = Kind::ALL;
                format!("{name} is no scheme a key is kept under: {one} or {other}")
            })
    }
}

pub fn new_seed() -> Seed {
    let mut seed = Zeroizing::new([0; SEED]);
    rand::rngs::OsRng.fill_bytes(seed.as_mut_slice());
    seed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_reads_back_from_its_name_and_its_scheme() {
        assert_eq!(
            Kind::ALL.map(|kind| kind.to_string()),
            ["ed25519", "ml_dsa65"]
        );
        for kind in Kind::ALL {
            assert_eq!(kind.to_string().parse(), Ok(kind));
            assert_eq!(Kind::of(kind.scheme()), Some(kind));
            assert_eq!(kind.signer(&[7; SEED]).scheme(), kind.scheme());
        }
        assert_eq!(Kind::of(KeyScheme::Secp256r1), None);
        assert!("secp256r1".parse::<Kind>().is_err());
    }
}
