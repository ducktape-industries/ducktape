//! A placed program's secrets under its folder's `secrets`, written whole and renamed over: values
//! it puts or the halo makes once and values sealed to this node for it alone; and the halo's own
//! randomness and keys for it: sealed values, fresh bytes, view statements signed, keys it reads as.
use std::io::Write as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use abi::role::halo::SecretAsk;
use abi::{ProgramId, Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _, Encode as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use rand::RngCore as _;
use rand::rngs::OsRng;

pub(super) const SECRETS: &str = "secrets";
const KEYS: &str = ".keys";

pub(crate) struct NodeKey {
    seed: [u8; delivery::KEY],
    key: PrivateKey,
    program: ProgramId,
    earlier: Vec<ProgramId>,
}

impl NodeKey {
    pub(crate) fn new(key: &PrivateKey, program: &str, earlier: &[ProgramId]) -> NodeKey {
        let mut seed = [0; delivery::KEY];
        seed.copy_from_slice(&key.encode());
        NodeKey {
            seed,
            key: key.clone(),
            program: program.to_owned(),
            earlier: earlier.to_vec(),
        }
    }

    fn sign(&self, purpose: &str, message: &[u8]) -> Vec<u8> {
        let statement = abi::view_sign::statement(&self.program, purpose, message);
        let namespace = abi::view_sign::VIEW_SIGN.as_bytes();
        let signature = self.key.sign(namespace, &statement);
        abi::encode(&signature.as_ref().to_vec())
    }

    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, Refusal> {
        let opened = delivery::open_as_node(&self.seed, sealed).map_err(|refused| {
            Refusal::new(
                reason::INVALID_INPUT,
                format!("the sealed value does not open: {refused}"),
            )
        })?;
        let (program, value): (ProgramId, Vec<u8>) = abi::decode(&opened)?;
        match program == self.program || self.earlier.contains(&program) {
            true => Ok(abi::encode(&value)),
            false => Err(Refusal::new(
                reason::UNAUTHORIZED,
                format!("the sealed value is for {program}, not {}", self.program),
            )),
        }
    }
}

pub(crate) async fn asked(
    folder: PathBuf,
    node: NodeKey,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let ask: SecretAsk = abi::decode(payload)?;
    tokio::task::spawn_blocking(move || answered(&folder.join(SECRETS), &node, ask))
        .await
        .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?
}

fn answered(dir: &Path, node: &NodeKey, ask: SecretAsk) -> Result<Vec<u8>, Refusal> {
    match ask {
        SecretAsk::Get { name } => match std::fs::read(dir.join(named(&name)?)) {
            Ok(value) => Ok(abi::encode(&Some(value))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(abi::encode(&None::<Vec<u8>>))
            }
            Err(error) => Err(failed(&name, &error)),
        },
        SecretAsk::Put { name, value } => {
            let file = named(&name)?;
            kept(dir, file, &value).map_err(|error| failed(&name, &error))?;
            Ok(Vec::new())
        }
        SecretAsk::Open { sealed } => node.open(&sealed),
        SecretAsk::Seal { to, plain } => sealed(&to, &plain),
        SecretAsk::Make { name, len } => made(dir, &name, len).map(|value| abi::encode(&value)),
        SecretAsk::Random { len } => Ok(abi::encode(&random(len))),
        SecretAsk::Sign { purpose, message } => Ok(node.sign(&purpose, &message)),
        SecretAsk::Remove { name } => removed(dir, &name),
        SecretAsk::Key { name } => {
            held(&dir.join(KEYS), &name).map(|key| abi::encode(&key.public_key().as_ref().to_vec()))
        }
    }
}

fn held(keys: &Path, name: &str) -> Result<PrivateKey, Refusal> {
    seeded(name, &made(keys, name, delivery::KEY as u8)?)
}

pub(crate) async fn key_of(folder: PathBuf, name: String) -> Result<PrivateKey, Refusal> {
    let keys = folder.join(SECRETS).join(KEYS);
    tokio::task::spawn_blocking(move || kept_key(&keys, &name))
        .await
        .map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?
}

fn kept_key(keys: &Path, name: &str) -> Result<PrivateKey, Refusal> {
    match std::fs::read(keys.join(named(name)?)) {
        Ok(seed) => seeded(name, &seed),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(Refusal::new(
            reason::NOT_FOUND,
            format!("no key {name} is kept: secrets Key makes it"),
        )),
        Err(error) => Err(failed(name, &error)),
    }
}

fn seeded(name: &str, seed: &[u8]) -> Result<PrivateKey, Refusal> {
    PrivateKey::decode(Copying(seed)).map_err(|_| {
        Refusal::new(
            reason::WRONG_STATE,
            format!("the key {name} kept is no Ed25519 seed"),
        )
    })
}

fn removed(dir: &Path, name: &str) -> Result<Vec<u8>, Refusal> {
    match std::fs::remove_file(dir.join(named(name)?)) {
        Ok(()) => Ok(Vec::new()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(failed(name, &error)),
    }
}

fn random(len: u8) -> Vec<u8> {
    let mut value = vec![0; len as usize];
    OsRng.fill_bytes(&mut value);
    value
}

fn made(dir: &Path, name: &str, len: u8) -> Result<Vec<u8>, Refusal> {
    let file = named(name)?;
    let failing = |error: std::io::Error| failed(name, &error);
    let value = random(len);
    let mut tag = [0u8; 8];
    OsRng.fill_bytes(&mut tag);
    let fresh = format!("{file}.{}", abi::hex(&tag));
    kept(dir, &fresh, &value).map_err(failing)?;
    let linked = std::fs::hard_link(dir.join(&fresh), dir.join(file));
    let _ = std::fs::remove_file(dir.join(&fresh));
    match linked {
        Ok(()) => Ok(value),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::read(dir.join(file)).map_err(failing)
        }
        Err(error) => Err(failing(error)),
    }
}

fn sealed(to: &[u8], plain: &[u8]) -> Result<Vec<u8>, Refusal> {
    let invalid = |why: String| Refusal::new(reason::INVALID_INPUT, why);
    let recipient: [u8; delivery::KEY] = to.try_into().map_err(|_| {
        invalid(format!(
            "a recipient is {} bytes, not {}",
            to.len(),
            delivery::KEY
        ))
    })?;
    let mut seeds = delivery::Seeds {
        ephemeral: [0; delivery::KEY],
        file_key: [0; delivery::FILE_KEY],
        nonce: [0; delivery::PAYLOAD_NONCE],
    };
    OsRng.fill_bytes(&mut seeds.ephemeral);
    OsRng.fill_bytes(&mut seeds.file_key);
    OsRng.fill_bytes(&mut seeds.nonce);
    let file = delivery::seal(recipient, &seeds, plain)
        .map_err(|refused| invalid(format!("the value does not seal: {refused}")))?;
    Ok(abi::encode(&file))
}

fn named(name: &str) -> Result<&str, Refusal> {
    let plain = (name.bytes()).all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    match plain && !name.is_empty() && !name.starts_with('.') {
        true => Ok(name),
        false => Err(Refusal::new(
            reason::INVALID_INPUT,
            format!(
                "{name:?} is no secret name: letters, digits, '.', '_' and '-', not led by '.'"
            ),
        )),
    }
}

fn kept(dir: &Path, name: &str, value: &[u8]) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let fresh = dir.join(format!(".{name}.new"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&fresh)?;
    file.write_all(value)?;
    file.sync_all()?;
    std::fs::rename(&fresh, dir.join(name))
}

fn failed(name: &str, error: &std::io::Error) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("the secret {name} is not kept: {error}"),
    )
}

#[cfg(test)]
mod tests;
