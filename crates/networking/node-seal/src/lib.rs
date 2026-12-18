//! The setup channel a client speaks to a node before it is founded, each ask and answer closed
//! under a key derived from the code the node prints; and, in `reach`, what a client holds to reach
//! a node from anywhere and the proof its device key carries for the node to admit it.
use std::fmt;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};

const SETUP: &[u8] = b"ducktape setup";
#[cfg(feature = "reach")]
const PROVES: &[u8] = b"ducktape setup proves a device";
const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const CODE_BYTES: usize = 20;
const GROUP: usize = 4;
const NONCE: usize = 12;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unsealed {
    #[error("it was not closed under this code, or it changed on the way")]
    Mismatched,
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
        let bytes = read_letters(text).ok_or(Unsealed::Code)?;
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

    pub fn close(&self, plain: &[u8]) -> Result<Vec<u8>, Unsealed> {
        let nonce: [u8; NONCE] = rand::random();
        let text = cipher(self.key()).encrypt(Nonce::from_slice(&nonce), plain);
        let text = text.map_err(|_| Unsealed::Mismatched)?;
        Ok([nonce.as_slice(), &text].concat())
    }

    pub fn open(&self, closed: &[u8]) -> Result<Vec<u8>, Unsealed> {
        let Some((nonce, text)) = closed.split_at_checked(NONCE) else {
            return Err(Unsealed::Mismatched);
        };
        let opened = cipher(self.key()).decrypt(Nonce::from_slice(nonce), text);
        opened.map_err(|_| Unsealed::Mismatched)
    }

    fn key(&self) -> [u8; 32] {
        let hashed = Sha256::new().chain_update(SETUP).chain_update(self.0);
        hashed.finalize().into()
    }
}

impl fmt::Display for SetupCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let letters = write_letters(&self.0);
        let groups: Vec<&str> = letters
            .as_bytes()
            .chunks(GROUP)
            .filter_map(|group| std::str::from_utf8(group).ok())
            .collect();
        formatter.write_str(&groups.join("-"))
    }
}

pub(crate) fn write_letters(bytes: &[u8]) -> String {
    let mut letters = String::new();
    let (mut held, mut bits) = (0u32, 0u32);
    for byte in bytes {
        held = (held << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            letters.push(char::from(LETTERS[((held >> bits) & 31) as usize]));
        }
        held &= (1 << bits) - 1;
    }
    if bits > 0 {
        letters.push(char::from(LETTERS[((held << (5 - bits)) & 31) as usize]));
    }
    letters
}

pub(crate) fn read_letters(text: &str) -> Option<Vec<u8>> {
    let letters = text
        .chars()
        .filter(|letter| !matches!(letter, '-' | ' ' | '\n' | '\r'))
        .map(|letter| letter.to_ascii_uppercase());
    let mut bytes = Vec::new();
    let (mut held, mut bits) = (0u32, 0u32);
    for letter in letters {
        let value = LETTERS
            .iter()
            .position(|known| char::from(*known) == letter)? as u32;
        held = (held << 5) | value;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits) as u8);
            held &= (1 << bits) - 1;
        }
    }
    Some(bytes)
}

fn cipher(key: [u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&key.into())
}

#[cfg(feature = "reach")]
pub mod reach;

#[cfg(test)]
mod tests;
