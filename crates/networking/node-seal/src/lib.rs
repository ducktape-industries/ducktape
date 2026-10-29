//! What a client keeps secret on its way to a node: a secret sealed to the node's X25519 seal key
//! with a one-time key of the sender's, and the setup channel keyed by the code a node prints
//! before it is founded.
use std::fmt;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};

const SEALED: &[u8] = b"ducktape seal";
const SETUP: &[u8] = b"ducktape setup";
const LETTERS: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
const CODE_BYTES: usize = 20;
const GROUP: usize = 4;
const NONCE: usize = 12;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unsealed {
    #[error("its one-time key is not a key")]
    NotAKey,
    #[error("it was not sealed with this key, or it changed on the way")]
    Mismatched,
    #[error("a setup code is 32 of the letters A to Z and digits 2 to 7")]
    Code,
}

pub struct SealKey(StaticSecret);

impl SealKey {
    pub fn from_seed(seed: [u8; 32]) -> SealKey {
        SealKey(StaticSecret::from(seed))
    }

    pub fn public(&self) -> [u8; 32] {
        PublicKey::from(&self.0).to_bytes()
    }

    pub fn open(&self, from: [u8; 32], text: &[u8]) -> Result<Vec<u8>, Unsealed> {
        let shared = self.0.diffie_hellman(&PublicKey::from(from));
        if !shared.was_contributory() {
            return Err(Unsealed::NotAKey);
        }
        let key = derived(&[SEALED, shared.as_bytes(), &from, &self.public()]);
        let opened = cipher(key).decrypt(&Nonce::default(), text);
        opened.map_err(|_| Unsealed::Mismatched)
    }
}

pub fn seed() -> [u8; 32] {
    rand::random()
}

pub fn seal(to: [u8; 32], plain: &[u8]) -> Result<([u8; 32], Vec<u8>), Unsealed> {
    let one_time = StaticSecret::from(rand::random::<[u8; 32]>());
    let from = PublicKey::from(&one_time).to_bytes();
    let shared = one_time.diffie_hellman(&PublicKey::from(to));
    if !shared.was_contributory() {
        return Err(Unsealed::NotAKey);
    }
    let key = derived(&[SEALED, shared.as_bytes(), &from, &to]);
    let text = cipher(key).encrypt(&Nonce::default(), plain);
    Ok((from, text.map_err(|_| Unsealed::Mismatched)?))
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
        derived(&[SETUP, &self.0])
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

fn derived(parts: &[&[u8]]) -> [u8; 32] {
    let hashed = parts
        .iter()
        .fold(Sha256::new(), |hash, part| hash.chain_update(part));
    hashed.finalize().into()
}

fn cipher(key: [u8; 32]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(&key.into())
}

#[cfg(test)]
mod tests;
