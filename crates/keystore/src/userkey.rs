//! A person's key at rest: its seed sealed under a password (argon2id, XChaCha20-Poly1305) in one line that names its
//! scheme, the words a seed is read from (24 are the seed's own bytes, 12 are 16 bytes it is derived from), and the
//! secret its holder opens sealed values with. A line sealed before the scheme was named is an ed25519 key's.

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;

use argon2::{Algorithm, Argon2, Params, Version};
use base64::Engine as _;
use chacha20poly1305::aead::{Aead as _, Payload};
use chacha20poly1305::{KeyInit as _, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use keyscheme::{KeyScheme, Signer};
use rand::RngCore as _;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::kind::{Kind, SEED, Seed, new_seed};

const ED25519_LINE: &str = "ducktape-user-key-v1:";
const LINE: &str = "ducktape-user-key-v2:";

const WRONG_PASSWORD: &str = "corrupt or wrong password";

const SALT: usize = 16;
const NONCE: usize = 24;
const TAG: usize = 16;
const SEALED_SEED: usize = SEED + TAG;
const ED25519_KEY: usize = 32;

const TWELVE_WORDS: usize = 16;
const TWELVE_WORDS_LABEL: &[u8] = b"ducktape-keystore/12-words/v1";

const RECIPIENT_LABEL: &[u8] = b"ducktape-keystore/recipient/v1";

const DEFAULT_COST: Cost = Cost {
    kib: 65536,
    passes: 3,
    lanes: 1,
};

const KIB: std::ops::RangeInclusive<u32> = 8_192..=1_048_576;
const PASSES: std::ops::RangeInclusive<u32> = 1..=64;
const LANES: std::ops::RangeInclusive<u32> = 1..=8;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

pub const MIN_PASSWORD_LEN: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cost {
    kib: u32,
    passes: u32,
    lanes: u32,
}

#[derive(Debug)]
pub struct EncryptedUserKey {
    pub kind: Kind,
    pub pubkey: Vec<u8>,
    salt: [u8; SALT],
    cost: Cost,
    nonce: [u8; NONCE],
    sealed: [u8; SEALED_SEED],
    bound: Vec<u8>,
}

impl Cost {
    fn checked(self) -> Result<Cost, String> {
        let sane = [
            KIB.contains(&self.kib),
            PASSES.contains(&self.passes),
            LANES.contains(&self.lanes),
        ];
        match sane.into_iter().all(|sane| sane) {
            true => Ok(self),
            false => Err(format!("argon2 params out of range: {self:?}")),
        }
    }

    fn encode(self) -> [u8; 12] {
        let mut bytes = [0; 12];
        for (field, word) in bytes
            .chunks_exact_mut(4)
            .zip([self.kib, self.passes, self.lanes])
        {
            field.copy_from_slice(&word.to_le_bytes());
        }
        bytes
    }

    fn password_key(self, password: &str, salt: &[u8; SALT]) -> Result<XChaCha20Poly1305, String> {
        let params = Params::new(self.kib, self.passes, self.lanes, Some(32))
            .map_err(|error| format!("invalid argon2 params: {error}"))?;
        let mut key = Zeroizing::new([0; 32]);
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_bytes(), salt, key.as_mut_slice())
            .map_err(|error| format!("argon2 derivation failed: {error}"))?;
        XChaCha20Poly1305::new_from_slice(key.as_slice()).map_err(|error| error.to_string())
    }
}

struct Fields<'a>(&'a [u8]);

impl Fields<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let (field, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or("the encrypted line is cut short")?;
        self.0 = rest;
        Ok(*field)
    }

    fn cost(&mut self) -> Result<Cost, String> {
        Cost {
            kib: u32::from_le_bytes(self.take()?),
            passes: u32::from_le_bytes(self.take()?),
            lanes: u32::from_le_bytes(self.take()?),
        }
        .checked()
    }

    fn end(&self) -> Result<(), String> {
        match self.0.is_empty() {
            true => Ok(()),
            false => Err("the encrypted line runs on past its end".into()),
        }
    }
}

fn blob(body: &str) -> Result<Vec<u8>, String> {
    B64.decode(body)
        .map_err(|error| format!("encrypted line is not valid base64: {error}"))
}

fn parsed(line: &str) -> Result<EncryptedUserKey, String> {
    if let Some(body) = line.strip_prefix(ED25519_LINE) {
        return parsed_ed25519(&blob(body)?);
    }
    let body = line
        .strip_prefix(LINE)
        .ok_or("not an encrypted user-key line")?;
    let blob = blob(body)?;
    let mut fields = Fields(&blob);
    let [tag] = fields.take()?;
    let kind = KeyScheme::from_tag(tag)
        .and_then(Kind::of)
        .ok_or_else(|| format!("the key is of a scheme ({tag}) this build doesn't know"))?;
    let salt = fields.take()?;
    let cost = fields.cost()?;
    let nonce = fields.take()?;
    let sealed = fields.take()?;
    let pubkey = fields.0.to_vec();
    if !kind.scheme().pubkey_wellformed(&pubkey) {
        return Err(format!("the line names no {kind} public key"));
    }
    Ok(EncryptedUserKey {
        bound: bound(kind, &pubkey),
        kind,
        pubkey,
        salt,
        cost,
        nonce,
        sealed,
    })
}

fn parsed_ed25519(blob: &[u8]) -> Result<EncryptedUserKey, String> {
    let mut fields = Fields(blob);
    let salt = fields.take()?;
    let cost = fields.cost()?;
    let nonce = fields.take()?;
    let pubkey = fields.take::<ED25519_KEY>()?.to_vec();
    let sealed = fields.take()?;
    fields.end()?;
    Ok(EncryptedUserKey {
        kind: Kind::Ed25519,
        pubkey,
        salt,
        cost,
        nonce,
        sealed,
        bound: ED25519_LINE.as_bytes().to_vec(),
    })
}

fn bound(kind: Kind, pubkey: &[u8]) -> Vec<u8> {
    [LINE.as_bytes(), &[kind.scheme().tag()], pubkey].concat()
}

impl EncryptedUserKey {
    fn opened(&self, password: &str) -> Result<Seed, String> {
        let plain = self
            .cost
            .password_key(password, &self.salt)?
            .decrypt(
                XNonce::from_slice(&self.nonce),
                Payload {
                    msg: &self.sealed,
                    aad: &self.bound,
                },
            )
            .map_err(|_| WRONG_PASSWORD.to_string())?;
        let plain = Zeroizing::new(plain);
        let seed = plain
            .as_slice()
            .try_into()
            .map_err(|_| WRONG_PASSWORD.to_string())?;
        let seed: Seed = Zeroizing::new(seed);
        match self.kind.signer(&seed).public_key() == self.pubkey {
            true => Ok(seed),
            false => Err(WRONG_PASSWORD.into()),
        }
    }
}

fn sealed_with(
    kind: Kind,
    seed: &[u8; SEED],
    password: &str,
    salt: &[u8; SALT],
    nonce: &[u8; NONCE],
    cost: Cost,
) -> Result<String, String> {
    let pubkey = kind.signer(seed).public_key();
    let sealed = cost
        .checked()?
        .password_key(password, salt)?
        .encrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: seed,
                aad: &bound(kind, &pubkey),
            },
        )
        .map_err(|error| format!("encryption failed: {error}"))?;
    let tag = [kind.scheme().tag()];
    let blob = [&tag[..], salt, &cost.encode(), nonce, &sealed, &pubkey].concat();
    Ok(format!("{LINE}{}", B64.encode(blob)))
}

pub fn seal_user_key(kind: Kind, seed: &[u8; SEED], password: &str) -> Result<String, String> {
    let mut salt = [0; SALT];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let mut nonce = [0; NONCE];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    sealed_with(kind, seed, password, &salt, &nonce, DEFAULT_COST)
}

pub fn open_user_key(line: &str, password: &str) -> Result<Arc<dyn Signer>, String> {
    let (kind, seed) = seed_of(line, password)?;
    Ok(kind.signer(&seed))
}

fn seed_of(line: &str, password: &str) -> Result<(Kind, Seed), String> {
    let key = parsed(line)?;
    Ok((key.kind, key.opened(password)?))
}

fn read_key_line(path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("read {path:?}: {e}"))?;
    let line = text.trim();
    if line.is_empty() {
        return Err(format!("{path:?} is empty"));
    }
    Ok(line.to_string())
}

pub fn read_user_key_file(path: &Path) -> Result<EncryptedUserKey, String> {
    parsed(&read_key_line(path)?).map_err(|error| format!("{path:?}: {error}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFileState {
    Absent,
    Encrypted,
    Unreadable,
}

impl KeyFileState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Encrypted => "encrypted",
            Self::Unreadable => "unreadable",
        }
    }
}

pub fn key_file_state(path: &Path) -> KeyFileState {
    let missing = matches!(
        std::fs::metadata(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound
    );
    if missing {
        return KeyFileState::Absent;
    }
    match read_user_key_file(path) {
        Ok(_) => KeyFileState::Encrypted,
        Err(_) => KeyFileState::Unreadable,
    }
}

pub fn mnemonic_of_seed(seed: &[u8; SEED]) -> String {
    bip39::Mnemonic::from_entropy(seed.as_slice())
        .expect("32 bytes is always valid bip39 entropy (256 bits)")
        .to_string()
}

pub fn new_words() -> String {
    let mut drawn = Zeroizing::new([0; TWELVE_WORDS]);
    rand::rngs::OsRng.fill_bytes(drawn.as_mut_slice());
    bip39::Mnemonic::from_entropy(drawn.as_slice())
        .expect("16 bytes is always valid bip39 entropy (128 bits)")
        .to_string()
}

pub fn seed_of_mnemonic(words: &str) -> Result<Seed, String> {
    let given = words.split_whitespace().count();
    let is_12_or_24 = matches!(given, 12 | 24);
    if !is_12_or_24 {
        return Err(format!(
            "a key's words are 12 or 24, and {given} were given"
        ));
    }
    let mnemonic =
        bip39::Mnemonic::parse(words.trim()).map_err(|e| format!("invalid mnemonic: {e}"))?;
    let entropy = Zeroizing::new(mnemonic.to_entropy());
    let mut seed = Zeroizing::new([0; SEED]);
    match <&[u8; SEED]>::try_from(entropy.as_slice()) {
        Ok(whole) => *seed = *whole,
        Err(_) => Hkdf::<Sha256>::new(None, &entropy)
            .expand(TWELVE_WORDS_LABEL, seed.as_mut_slice())
            .expect("32 bytes are one HKDF block"),
    }
    Ok(seed)
}

pub fn write_user_key_new(path: &Path, line: &str) -> Result<(), String> {
    crate::new_file(path, format!("{line}\n").as_bytes())
        .map_err(|error| format!("create {path:?}: {error}"))
}

pub fn check_password_len(password: &str) -> Result<(), String> {
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        ));
    }
    Ok(())
}

pub fn open_user_key_at(path: &Path, password: &str) -> Result<Arc<dyn Signer>, String> {
    open_user_key(&read_key_line(path)?, password)
}

/// The seed itself, for a device that keeps the key in its own store from now on.
pub fn user_key_seed_at(path: &Path, password: &str) -> Result<(Kind, Seed), String> {
    seed_of(&read_key_line(path)?, password)
}

/// The X25519 secret that opens what is sealed to this key's holder: the key's words bring it back
/// with the key, and it signs nothing.
pub fn recipient_secret_at(path: &Path, password: &str) -> Result<Seed, String> {
    let (_, seed) = user_key_seed_at(path, password)?;
    let mut secret = Zeroizing::new([0; SEED]);
    Hkdf::<Sha256>::new(None, seed.as_slice())
        .expand(RECIPIENT_LABEL, secret.as_mut_slice())
        .expect("32 bytes are one HKDF block");
    Ok(secret)
}

pub fn words_of_user_key_at(
    path: &Path,
    password: &str,
) -> Result<(String, Arc<dyn Signer>), String> {
    let (kind, seed) = user_key_seed_at(path, password)?;
    Ok((mnemonic_of_seed(&seed), kind.signer(&seed)))
}

pub fn mint_user_key(
    path: &Path,
    kind: Kind,
    password: &str,
) -> Result<(String, Arc<dyn Signer>), String> {
    let seed = new_seed();
    let key = keep_user_key(path, kind, &seed, password)?;
    Ok((mnemonic_of_seed(&seed), key))
}

pub fn restore_user_key_at(
    path: &Path,
    kind: Kind,
    mnemonic: &str,
    password: &str,
) -> Result<Arc<dyn Signer>, String> {
    keep_user_key(path, kind, &seed_of_mnemonic(mnemonic)?, password)
}

fn keep_user_key(
    path: &Path,
    kind: Kind,
    seed: &Seed,
    password: &str,
) -> Result<Arc<dyn Signer>, String> {
    check_password_len(password)?;
    write_user_key_new(path, &seal_user_key(kind, seed, password)?)?;
    reopened(path, password, &kind.signer(seed).public_key())
}

fn reopened(path: &Path, password: &str, public: &[u8]) -> Result<Arc<dyn Signer>, String> {
    let intact = open_user_key_at(path, password)
        .ok()
        .filter(|key| key.public_key() == public);
    if let Some(key) = intact {
        return Ok(key);
    }
    let _ = std::fs::remove_file(path);
    Err(format!(
        "the key just written to {} does not open with the password that sealed it, so it \
         has been removed rather than left unusable — this is a corrupted write (failing \
         memory or a full/faulty disk), not a wrong password. Run the command again; if it \
         happens twice, the host is at fault.",
        path.display()
    ))
}
