//! The code a node prints before it is founded and, in `channel`, the setup channel it keys, where an
//! ask is taken once and an answer opens only over its ask; and, in `reach`, what a client holds to
//! reach a node from anywhere and the proof its device key carries for the node to admit it; and, in
//! `invite`, the secret of an invite.
use std::fmt;

use ducklink::letters;

#[cfg(feature = "reach")]
use sha2::{Digest, Sha256};

#[cfg(feature = "reach")]
const SETUP: &[u8] = b"ducktape setup";
#[cfg(feature = "reach")]
const PROVES: &[u8] = b"ducktape setup proves a device";
const CODE_BYTES: usize = 20;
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
        SetupCode(rand::random())
    }

    pub fn parse(text: &str) -> Result<SetupCode, Unsealed> {
        let bytes = letters::read(text).ok_or(Unsealed::Code)?;
        let whole: [u8; CODE_BYTES] = bytes.try_into().map_err(|_| Unsealed::Code)?;
        Ok(SetupCode(whole))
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
