// The code a new device shows and a device already on the account takes: 3 letters for the place its
// request stands at on the network, and 5 that only the two devices ever hold. The 5 are the password
// of a SPAKE2 exchange, so nothing that crosses the network lets anyone test a guess at them. `Joining`
// and `Request` are the two sides of the join itself, over whatever the caller's `Network` speaks.

mod approving;
mod joining;
mod network;

use std::fmt;

use abi::Scheme;
use abi::kernel::identity::Consent;
use chacha20poly1305::aead::{Aead as _, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit as _, Nonce};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng as _;
use sha2::{Digest as _, Sha256};
use spake2::{Ed25519Group, Identity, Password, Spake2};

pub use approving::Request;
pub use joining::{Joining, Landed, Next};
pub use network::{Asked, Asking, Fault, Holder, Network, Standing, Unjoined, takes_codes};

const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

const PLACE_LETTERS: usize = 3;

const SECRET_LETTERS: usize = 5;

const PLACES: u64 = 32 * 32 * 32;

const ANSWERING_DEVICE: &[u8] = b"ducktape:device-code:v1";

type Secret = [u8; SECRET_LETTERS];

type Seed = [u8; 32];

/// The 8 letters: where the request stands, and what only the two devices know.
#[derive(Clone, PartialEq, Eq)]
pub struct Code {
    place: u64,
    secret: Secret,
}

impl Code {
    pub fn typed(text: &str) -> Option<Code> {
        let values: Option<Vec<u8>> = text
            .chars()
            .filter(|typed| !typed.is_whitespace() && *typed != '-')
            .map(value_of)
            .collect();
        let values: [u8; PLACE_LETTERS + SECRET_LETTERS] = values?.try_into().ok()?;
        let (place, secret) = values.split_at(PLACE_LETTERS);
        let mut letters = [0; SECRET_LETTERS];
        for (letter, value) in letters.iter_mut().zip(secret) {
            *letter = letter_of(u64::from(*value));
        }
        Some(Code {
            place: place
                .iter()
                .fold(0, |place, value| place * 32 + u64::from(*value)),
            secret: letters,
        })
    }

    pub fn place(&self) -> u64 {
        self.place
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let place = [self.place >> 10, self.place >> 5, self.place].map(letter_of);
        let letters: String = place
            .iter()
            .chain(&self.secret)
            .map(|letter| char::from(*letter))
            .collect();
        write!(f, "{}-{}", &letters[..4], &letters[4..])
    }
}

/// The key that asks to join, as its request says it on the network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewKey {
    pub network: Vec<u8>,
    pub scheme: Scheme,
    pub key: Vec<u8>,
}

impl NewKey {
    fn identity(&self) -> Identity {
        Identity::new(&abi::encode(&(&self.network, self.scheme, &self.key)))
    }
}

/// A new device while it asks: the secret it drew, and its side of the exchange.
pub struct Asker {
    key: NewKey,
    secret: Secret,
    seed: Seed,
}

impl Asker {
    pub fn new(key: NewKey) -> Asker {
        let drawn: Secret = rand::random();
        Asker {
            key,
            secret: drawn.map(|byte| letter_of(u64::from(byte))),
            seed: rand::random(),
        }
    }

    pub fn hello(&self) -> Vec<u8> {
        self.begun().1
    }

    pub fn code(&self, place: u64) -> Option<Code> {
        (place < PLACES).then_some(Code {
            place,
            secret: self.secret,
        })
    }

    pub fn open(&self, request: u64, hello: &[u8], sealed: &[u8]) -> Option<Consent> {
        let (side, _) = self.begun();
        let key = side.finish(hello).ok()?;
        let bound = request.to_le_bytes();
        let sealed = Payload {
            msg: sealed,
            aad: &bound,
        };
        let opened = cipher(&key).decrypt(&Nonce::default(), sealed).ok()?;
        abi::decode(&opened).ok()
    }

    fn begun(&self) -> (Spake2<Ed25519Group>, Vec<u8>) {
        Spake2::start_a_with_rng(
            &Password::new(self.secret),
            &self.key.identity(),
            &Identity::new(ANSWERING_DEVICE),
            ChaCha20Rng::from_seed(self.seed),
        )
    }
}

/// What the other device sends back: its half of the exchange, and its consent sealed under the key
/// only the device that shows the code reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub hello: Vec<u8>,
    pub sealed: Vec<u8>,
}

pub fn answer(
    code: &Code,
    asking: &NewKey,
    request: u64,
    hello: &[u8],
    consent: &Consent,
) -> Option<Answer> {
    answer_drawn(rand::random(), code, asking, request, hello, consent)
}

fn answer_drawn(
    seed: Seed,
    code: &Code,
    asking: &NewKey,
    request: u64,
    hello: &[u8],
    consent: &Consent,
) -> Option<Answer> {
    let (side, back) = Spake2::<Ed25519Group>::start_b_with_rng(
        &Password::new(code.secret),
        &asking.identity(),
        &Identity::new(ANSWERING_DEVICE),
        ChaCha20Rng::from_seed(seed),
    );
    let key = side.finish(hello).ok()?;
    let consent = abi::encode(consent);
    let bound = request.to_le_bytes();
    let consent = Payload {
        msg: &consent,
        aad: &bound,
    };
    let sealed = cipher(&key)
        .encrypt(&Nonce::default(), consent)
        .expect("a consent is shorter than the cipher's bound");
    Some(Answer {
        hello: back,
        sealed,
    })
}

pub fn fingerprint(key: &[u8]) -> String {
    let hex = hex::encode_upper(&Sha256::digest(key)[..4]);
    format!("{} {}", &hex[..4], &hex[4..])
}

fn cipher(key: &[u8]) -> ChaCha20Poly1305 {
    ChaCha20Poly1305::new(Key::from_slice(key))
}

fn letter_of(value: u64) -> u8 {
    LETTERS[(value & 31) as usize]
}

fn value_of(typed: char) -> Option<u8> {
    match typed.to_ascii_uppercase() {
        'O' => Some(0),
        'I' | 'L' => Some(1),
        typed => {
            let value = LETTERS
                .iter()
                .position(|letter| char::from(*letter) == typed);
            value.map(|value| value as u8)
        }
    }
}

#[cfg(test)]
mod join_tests;

#[cfg(test)]
mod tests;
