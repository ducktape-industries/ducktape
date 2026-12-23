//! The setup channel's exchange. An ask is closed under the code and the node's run, so no other
//! start of the node takes it, and the node takes each ask once; its answer is closed over that
//! whole ask, so it answers no other.
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use sha2::{Digest, Sha256};

use crate::SetupCode;

const ASK: &[u8] = b"ducktape setup ask";
const ANSWER: &[u8] = b"ducktape setup answer";
const RUN: usize = 16;
const NONCE: usize = 12;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Untaken {
    #[error("it was closed for another start of this node")]
    AnotherRun,
    #[error("the setup code does not open this ask")]
    Mismatched,
    #[error("this ask was taken already")]
    Taken,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unanswered {
    #[error("the ask could not be closed")]
    Unclosed,
    #[error("the answer was not closed under this code over this ask, or it changed on the way")]
    Mismatched,
    #[error("the node did not name the start it takes asks for")]
    Unnamed,
}

/// One start of a node's setup, which every ask it takes is closed under.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Run([u8; RUN]);

impl Run {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The client's end: the code and the node's run it heard last.
#[derive(Clone)]
pub struct Asking {
    code: SetupCode,
    run: Arc<Mutex<Run>>,
}

/// An ask on its way, and the key its one answer opens under.
pub struct Asked {
    closed: Vec<u8>,
    answer: Key,
}

/// The node's end: its run and every ask it took in it.
pub struct Answering {
    code: SetupCode,
    run: Run,
    taken: Mutex<HashSet<[u8; NONCE]>>,
}

/// The key a taken ask's answer is closed under.
pub struct Owed(Key);

#[derive(Clone, Copy)]
struct Key([u8; 32]);

impl Asking {
    pub fn new(code: SetupCode) -> Asking {
        Asking {
            code,
            run: Arc::default(),
        }
    }

    pub fn code(&self) -> &SetupCode {
        &self.code
    }

    pub fn ask(&self, plain: &[u8]) -> Result<Asked, Unanswered> {
        let run = *held(&self.run);
        let sealed = Key::of_asks(&self.code, &run)
            .close(plain)
            .ok_or(Unanswered::Unclosed)?;
        let closed = [run.bytes(), &sealed].concat();
        let answer = Key::of_answer(&self.code, &closed);
        Ok(Asked { closed, answer })
    }

    pub fn heard_run(&self, named: &[u8]) -> Result<(), Unanswered> {
        let run = named.try_into().map_err(|_| Unanswered::Unnamed)?;
        *held(&self.run) = Run(run);
        Ok(())
    }
}

impl Asked {
    pub fn closed(&self) -> &[u8] {
        &self.closed
    }

    pub fn open(&self, answer: &[u8]) -> Result<Vec<u8>, Unanswered> {
        self.answer.open(answer).ok_or(Unanswered::Mismatched)
    }
}

impl Answering {
    pub fn new(code: SetupCode) -> Answering {
        Answering {
            code,
            run: Run(rand::random()),
            taken: Mutex::default(),
        }
    }

    pub fn run(&self) -> Run {
        self.run
    }

    pub fn take(&self, closed: &[u8]) -> Result<(Vec<u8>, Owed), Untaken> {
        let (run, sealed) = closed.split_at_checked(RUN).ok_or(Untaken::Mismatched)?;
        if run != self.run.bytes() {
            return Err(Untaken::AnotherRun);
        }
        let plain = Key::of_asks(&self.code, &self.run)
            .open(sealed)
            .ok_or(Untaken::Mismatched)?;
        let nonce = *sealed.first_chunk().ok_or(Untaken::Mismatched)?;
        let first = held(&self.taken).insert(nonce);
        if !first {
            return Err(Untaken::Taken);
        }
        Ok((plain, Owed(Key::of_answer(&self.code, closed))))
    }
}

impl Owed {
    pub fn close(&self, answer: &[u8]) -> Option<Vec<u8>> {
        self.0.close(answer)
    }
}

impl Key {
    fn of_asks(code: &SetupCode, run: &Run) -> Key {
        Key::hashed(&[ASK, &code.0, run.bytes()])
    }

    fn of_answer(code: &SetupCode, closed_ask: &[u8]) -> Key {
        Key::hashed(&[ANSWER, &code.0, closed_ask])
    }

    fn hashed(parts: &[&[u8]]) -> Key {
        let mut hashed = Sha256::new();
        for part in parts {
            hashed.update(part);
        }
        Key(hashed.finalize().into())
    }

    fn cipher(self) -> ChaCha20Poly1305 {
        ChaCha20Poly1305::new(&self.0.into())
    }

    fn close(self, plain: &[u8]) -> Option<Vec<u8>> {
        let nonce: [u8; NONCE] = rand::random();
        let text = self.cipher().encrypt(Nonce::from_slice(&nonce), plain);
        Some([nonce.as_slice(), &text.ok()?].concat())
    }

    fn open(self, sealed: &[u8]) -> Option<Vec<u8>> {
        let (nonce, text) = sealed.split_at_checked(NONCE)?;
        self.cipher().decrypt(Nonce::from_slice(nonce), text).ok()
    }
}

fn held<T>(at: &Mutex<T>) -> MutexGuard<'_, T> {
    at.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
