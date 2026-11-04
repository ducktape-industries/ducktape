//! The setup channel a client speaks to a node before it is founded: each ask and answer closed
//! under a key derived from the code the node prints.
use std::fmt;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};

const SETUP: &[u8] = b"ducktape setup";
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
        let letters = text
            .chars()
            .filter(|letter| !matches!(letter, '-' | ' '))
            .map(|letter| letter.to_ascii_uppercase());
        let mut bytes = Vec::with_capacity(CODE_BYTES);
        let (mut held, mut bits) = (0u32, 0u32);
        for letter in letters {
            let found = LETTERS
                .iter()
                .position(|known| char::from(*known) == letter);
            let value = found.ok_or(Unsealed::Code)? as u32;
            held = (held << 5) | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                bytes.push((held >> bits) as u8);
                held &= (1 << bits) - 1;
            }
        }
        let whole: [u8; CODE_BYTES] = bytes.try_into().map_err(|_| Unsealed::Code)?;
        Ok(SetupCode(whole))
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
        let mut letters = String::new();
        let (mut held, mut bits) = (0u32, 0u32);
        for byte in self.0 {
            held = (held << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                letters.push(char::from(LETTERS[((held >> bits) & 31) as usize]));
            }
            held &= (1 << bits) - 1;
        }
        let groups: Vec<&str> = letters
            .as_bytes()
            .chunks(GROUP)
            .filter_map(|group| std::str::from_utf8(group).ok())
            .collect();
        formatter.write_str(&groups.join("-"))
    }
}

fn cipher(key: [u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&key.into())
}

#[cfg(test)]
mod tests;
