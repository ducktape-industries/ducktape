//! The code a node prints before it is founded, by which alone an app finds the node and is let in, and, in
//! `channel`, the setup channel it keys, where an ask is taken once and an answer opens only over its ask; and, in
//! `reach`, what a client holds to reach a node from anywhere and the proof its device key carries for the node to
//! admit it; and, in `invite`, the secret of an invite.
use std::fmt;

use ducklink::letters;

#[cfg(feature = "reach")]
use commonware_codec::{Copying, DecodeExt as _};
#[cfg(feature = "reach")]
use commonware_cryptography::ed25519::PrivateKey;
use sha2::{Digest, Sha256};

#[cfg(feature = "reach")]
const SETUP: &[u8] = b"ducktape setup";
#[cfg(feature = "reach")]
const PROVES: &[u8] = b"ducktape setup proves a device";
#[cfg(feature = "reach")]
const MET: &[u8] = b"ducktape setup meets a device";
const CHECKS: &[u8] = b"ducktape setup code checks";
const CODE_BYTES: usize = 20;
const RANDOM_BYTES: usize = CODE_BYTES - 1;
const GROUP: usize = 4;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unsealed {
    #[error("a setup code is 32 of the letters A to Z and digits 2 to 7")]
    Code,
}

#[derive(Clone, PartialEq, Eq)]
pub struct SetupCode([u8; CODE_BYTES]);

impl SetupCode {
    pub fn mint() -> SetupCode {
        SetupCode::of(rand::random())
    }

    fn of(random: [u8; RANDOM_BYTES]) -> SetupCode {
        let mut code = [check(&random); CODE_BYTES];
        code[..RANDOM_BYTES].copy_from_slice(&random);
        SetupCode(code)
    }

    pub fn parse(text: &str) -> Result<SetupCode, Unsealed> {
        let bytes = letters::read(text).ok_or(Unsealed::Code)?;
        let whole: [u8; CODE_BYTES] = bytes.try_into().map_err(|_| Unsealed::Code)?;
        Ok(SetupCode(whole))
    }

    /// Whether its last byte is the check over the others, as in each code minted here. One letter typed wrong shows
    /// in all but one case of 256. A core from before the check printed codes that seldom pass it.
    pub fn is_checked(&self) -> bool {
        let [random @ .., checked] = &self.0;
        check(random) == *checked
    }

    /// The key a computer that waits under this code links by. Whoever holds the code works it out too and has a
    /// coordinator introduce them to it, and the coordinator, which sees the public key, cannot tell the code by it.
    #[cfg(feature = "reach")]
    pub fn met_by(&self) -> PrivateKey {
        let seed: [u8; 32] = Sha256::new()
            .chain_update(MET)
            .chain_update(self.0)
            .finalize()
            .into();
        PrivateKey::decode(Copying(seed.as_slice())).expect("any 32 bytes are an ed25519 key")
    }

    #[cfg(feature = "reach")]
    pub fn prove(&self, node: &[u8], device: &[u8]) -> reach::Proof {
        reach::Proof::Setup(self.proven(node, device))
    }

    #[cfg(feature = "reach")]
    pub fn proves(&self, proof: &reach::Proof, node: &[u8], device: &[u8]) -> bool {
        let reach::Proof::Setup(said) = proof else {
            return false;
        };
        let owed = self.proven(node, device);
        said.iter()
            .zip(owed)
            .fold(0u8, |differ, (a, b)| differ | (a ^ b))
            == 0
    }

    #[cfg(feature = "reach")]
    fn proven(&self, node: &[u8], device: &[u8]) -> [u8; 32] {
        let hashed = Sha256::new()
            .chain_update(PROVES)
            .chain_update(self.key())
            .chain_update(node)
            .chain_update(device);
        hashed.finalize().into()
    }

    #[cfg(feature = "reach")]
    fn key(&self) -> [u8; 32] {
        let hashed = Sha256::new().chain_update(SETUP).chain_update(self.0);
        hashed.finalize().into()
    }
}

fn check(random: &[u8]) -> u8 {
    let hashed = Sha256::new().chain_update(CHECKS).chain_update(random);
    hashed.finalize()[0]
}

impl fmt::Display for SetupCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let letters = letters::write(&self.0);
        let groups: Vec<&str> = letters
            .as_bytes()
            .chunks(GROUP)
            .filter_map(|group| std::str::from_utf8(group).ok())
            .collect();
        formatter.write_str(&groups.join("-"))
    }
}

pub mod channel;
#[cfg(feature = "reach")]
pub mod invite;
#[cfg(feature = "reach")]
pub mod reach;

#[cfg(test)]
mod tests;
