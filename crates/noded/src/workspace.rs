use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use abi::role::validators::{Member, QueryPolicy};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::{Signer as _, ed25519};
use consensus::{Anchor, Cadence, CadenceError, Timeouts};
use host::{Founding as FoundingProgram, FoundingView, Genesis, Limits};
use node::Block;
use rand_core::CryptoRng;
use serde::Deserialize;

use crate::config::Settings;
use crate::egress::config::{Config as EgressConfig, Refused as EgressRefused};
use crate::endpoint::Endpoint;
use crate::{Error, Result};

const IDENTITY: &str = "identity.key";
const RETIRED_SEAL_KEY: &str = "seal.key";
const SETUP_CODE: &str = "setup-code";
const DESCRIPTOR: &str = "network";
const ANCHOR: &str = "anchor";
const HTTP: &str = "http";
const SOURCE: &str = "source";
const RUNTIME: &str = "runtime";
const EGRESS: &str = "egress.toml";
const EGRESS_FRESH: &str = "egress.toml.fresh";
const EGRESS_BEFORE_JOIN: &str = "egress.toml.before-join";
const EGRESS_GRANTS: &str = "egress-grants";
const OPERATOR: &str = "operator";
const HALO_NODE: &str = "halo-node.toml";
const FORWARD: &str = "forward.toml";
const NODE: &str = "node.toml";
const MACHINE: &str = "machine.key";
pub(crate) const MACHINE_SECRET: &str = "machine.secret";
const STAMP: &str = "contract";
pub(crate) const STORE_DIRS: [&str; 6] = [
    crate::activity::DIR,
    host::BLOBS_DIR,
    crate::history::DIR,
    RUNTIME,
    crate::snapshot::DIR,
    host::STATE_DIR,
];
const APPLIED_FILES: [&str; 3] = [ANCHOR, HTTP, STAMP];
const UNSTAMPED: Stamp = Stamp {
    contract: 9,
    from: 0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Stamp {
    pub contract: u32,
    pub from: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Descriptor {
    pub network: String,
    pub time: u64,
    pub block_time_ms: u64,
}

impl Descriptor {
    pub fn id(&self) -> Vec<u8> {
        self.network.as_bytes().to_vec()
    }

    pub fn genesis_block(&self) -> Block {
        Block::genesis(self.network.as_bytes(), self.time)
    }

    pub fn named(&self) -> Result<()> {
        ducklink::network_label(&self.network)
            .map_err(|refused| Error::NetworkName(refused.sentence))
    }

    pub fn cadence(&self, timeouts: Timeouts) -> std::result::Result<Cadence, CadenceError> {
        Cadence::new(Duration::from_millis(self.block_time_ms), timeouts)
    }
}

const FOUNDER_HALO: &str = "halo";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct HaloNode {
    pub chain_id: String,
    pub peers: Vec<String>,
}

#[derive(Deserialize)]
struct BeforePeers {
    network: String,
    relay_halo: String,
    source: String,
}

fn relayed_through(source: &str) -> Option<String> {
    if let Some(host) = source.strip_prefix("https://") {
        return Some(format!("wss://{host}"));
    }
    source
        .strip_prefix("http://")
        .map(|host| format!("ws://{host}"))
}

impl HaloNode {
    fn text(&self) -> String {
        let peers = self
            .peers
            .iter()
            .cloned()
            .map(toml::Value::String)
            .collect();
        format!(
            "chain_id = {}\npeers = {}\n",
            toml::Value::String(self.chain_id.clone()),
            toml::Value::Array(peers),
        )
    }
}

#[derive(Clone, Debug)]
pub struct Workspace {
    dir: PathBuf,
    keys: PathBuf,
}

impl Workspace {
    pub fn at(dir: impl Into<PathBuf>) -> Workspace {
        let dir = dir.into();
        Workspace {
            keys: dir.clone(),
            dir,
        }
    }

    pub fn node_keys_in(self, keys: impl Into<PathBuf>) -> Workspace {
        Workspace {
            keys: keys.into(),
            ..self
        }
    }

    pub(crate) fn own_keys_only(&self) -> Result<()> {
        let keys_elsewhere = self.keys != self.dir;
        if keys_elsewhere {
            return Err(Error::ForeignForkKeys(self.keys.clone()));
        }
        Ok(())
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn keys_dir(&self) -> &Path {
        &self.keys
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.dir.join(RUNTIME)
    }

    pub fn identity(&self) -> Result<ed25519::PrivateKey> {
        self.key(IDENTITY)
    }

    pub fn founder_halo(&self) -> Workspace {
        self.clone().node_keys_in(self.keys.join(FOUNDER_HALO))
    }

    pub fn halo_identity(&self, rng: impl CryptoRng) -> Result<ed25519::PrivateKey> {
        let halo = self.founder_halo();
        let keys_elsewhere = self.keys != self.dir;
        if keys_elsewhere {
            return halo.identity();
        }
        halo.identity_or_create(rng)
    }

    pub fn identity_or_create(&self, rng: impl CryptoRng) -> Result<ed25519::PrivateKey> {
        self.minted(IDENTITY, rng)?;
        self.identity()
    }

    pub fn create_identity(&self, rng: impl CryptoRng) -> Result<ed25519::PrivateKey> {
        let path = self.keys.join(IDENTITY);
        if path.exists() {
            return Err(Error::KeyExists(path));
        }
        self.minted(IDENTITY, rng)?;
        self.identity()
    }

    pub fn setup_code(&self) -> Result<node_seal::SetupCode> {
        let path = self.dir.join(SETUP_CODE);
        let held = path.exists();
        if !held {
            std::fs::create_dir_all(&self.dir)?;
            let minted = node_seal::SetupCode::mint().to_string();
            write_private(&path, minted.as_bytes())?;
        }
        let text = std::fs::read_to_string(&path)?;
        node_seal::SetupCode::parse(text.trim())
            .map_err(|_| Error::Corrupt(format!("{SETUP_CODE} holds no setup code")))
    }

    pub fn forget_setup_code(&self) -> Result<()> {
        let removed = std::fs::remove_file(self.dir.join(SETUP_CODE));
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            Err(_) | Ok(()) => Ok(()),
        }
    }

    pub fn machine_key(&self) -> Result<ed25519::PrivateKey> {
        let key = self.key(MACHINE)?;
        let has_identity = self.keys.join(IDENTITY).exists();
        if !has_identity {
            return Ok(key);
        }
        let shared = self.identity()?.public_key() == key.public_key();
        if shared {
            return Err(Error::MachineIsIdentity);
        }
        Ok(key)
    }

    pub fn machine_key_or_create(&self, rng: impl CryptoRng) -> Result<ed25519::PrivateKey> {
        self.minted(MACHINE, rng)?;
        self.machine_key()
    }

    pub fn forget_seal_key(&self) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(RETIRED_SEAL_KEY)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub(crate) fn machine_secret(&self) -> PathBuf {
        self.dir.join(MACHINE_SECRET)
    }

    pub(crate) fn set_up_machine(&self, mut rng: impl CryptoRng, settings: &str) -> Result<bool> {
        if self.settings()?.machine.is_some() {
            return Ok(false);
        }
        self.minted(MACHINE, &mut rng)?;
        let mut secret = [0u8; 32];
        rng.fill_bytes(&mut secret);
        write_private(&self.machine_secret(), hex::encode(secret).as_bytes())?;
        self.append_settings(settings)?;
        Ok(true)
    }

    pub(crate) fn set_up_light(&self, settings: &str) -> Result<bool> {
        if self.settings()?.light.is_some() {
            return Ok(false);
        }
        self.append_settings(settings)?;
        Ok(true)
    }

    fn append_settings(&self, settings: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let mut node = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(NODE))?;
        std::io::Write::write_all(&mut node, settings.as_bytes())?;
        Ok(())
    }

    fn key(&self, name: &str) -> Result<ed25519::PrivateKey> {
        let path = self.keys.join(name);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NoKey(path));
            }
            Err(error) => return Err(error.into()),
        };
        let seed = hex::decode(text.trim()).map_err(|error| Error::Corrupt(error.to_string()))?;
        ed25519::PrivateKey::decode(seed.as_slice())
            .map_err(|error| Error::Corrupt(error.to_string()))
    }

    fn minted(&self, name: &str, mut rng: impl CryptoRng) -> Result<()> {
        let exists = self.keys.join(name).exists();
        if exists {
            return Ok(());
        }
        std::fs::create_dir_all(&self.keys)?;
        let mut seed = [0u8; 32];
        rng.fill_bytes(&mut seed);
        write_private(&self.keys.join(name), hex::encode(seed).as_bytes())
    }

    pub(crate) fn prepend_settings(&self, lines: &str) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(NODE);
        let kept = match std::fs::read_to_string(&path) {
            Ok(kept) => kept,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        std::fs::create_dir_all(&self.dir)?;
        std::fs::write(&path, format!("{lines}{kept}"))?;
        Ok(())
    }

    pub(crate) fn set_up_egress(&self, text: &str, founder: &[u8]) -> Result<()> {
        std::fs::write(self.dir.join(EGRESS), text)?;
        let granted = format!("{}\n", hex::encode(founder));
        std::fs::write(self.dir.join(EGRESS_GRANTS), &granted)?;
        std::fs::write(self.dir.join(OPERATOR), granted)?;
        Ok(())
    }

    pub fn joined(&self) -> bool {
        self.dir.join(DESCRIPTOR).exists()
    }

    pub fn halo_node(&self) -> Result<Option<HaloNode>> {
        let text = match std::fs::read_to_string(self.dir.join(HALO_NODE)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let error = match toml::from_str::<HaloNode>(&text) {
            Ok(halo_node) => return Ok(Some(halo_node)),
            Err(error) => error,
        };
        let Ok(before) = toml::from_str::<BeforePeers>(&text) else {
            return Err(Error::Setup(format!("{HALO_NODE}: {error}")));
        };
        let relayed = relayed_through(&before.source);
        Ok(Some(HaloNode {
            chain_id: before.network,
            peers: std::iter::once(before.relay_halo).chain(relayed).collect(),
        }))
    }

    pub(crate) fn join_as_halo_node(&self, halo_node: &HaloNode, operator: &[u8]) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let egress_unset = !self.dir.join(EGRESS).exists();
        if egress_unset {
            std::fs::write(self.dir.join(EGRESS), "")?;
        }
        let granted = format!("{}\n", hex::encode(operator));
        std::fs::write(self.dir.join(EGRESS_GRANTS), &granted)?;
        std::fs::write(self.dir.join(OPERATOR), granted)?;
        std::fs::write(self.dir.join(HALO_NODE), halo_node.text())?;
        Ok(())
    }

    pub fn descriptor(&self) -> Result<Descriptor> {
        self.read_record(DESCRIPTOR)
    }

    pub fn write_descriptor(&self, descriptor: &Descriptor) -> Result<()> {
        self.write_record(DESCRIPTOR, descriptor)
    }

    pub fn anchor(&self) -> Result<Anchor> {
        self.read_record(ANCHOR)
    }

    pub fn write_anchor(&self, anchor: &Anchor) -> Result<()> {
        self.write_record(ANCHOR, anchor)
    }

    pub fn stamp(&self) -> Result<Stamp> {
        match std::fs::read(self.dir.join(STAMP)) {
            Ok(bytes) => abi::decode(&bytes).map_err(|refusal| Error::Corrupt(refusal.sentence)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(UNSTAMPED),
            Err(error) => Err(error.into()),
        }
    }

    pub fn write_stamp(&self, stamp: &Stamp) -> Result<()> {
        self.write_record(STAMP, stamp)
    }

    pub(crate) fn set_aside(&self, name: &str) -> Result<PathBuf> {
        let journals = consensus::journals(&self.descriptor()?.network);
        let aside = self.dir.join(name);
        std::fs::create_dir(&aside)?;
        let applied = STORE_DIRS.into_iter().chain(APPLIED_FILES);
        for applied in applied.filter(|applied| *applied != RUNTIME) {
            let path = self.dir.join(applied);
            if path.exists() {
                std::fs::rename(path, aside.join(applied))?;
            }
        }
        self.runtime_aside(&aside.join(RUNTIME), &journals)?;
        Ok(aside)
    }

    pub fn egress_aside(&self) -> Result<Option<PathBuf>> {
        let aside = self.dir.join(EGRESS_BEFORE_JOIN);
        match std::fs::rename(self.dir.join(EGRESS), &aside) {
            Ok(()) => Ok(Some(aside)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn runtime_aside(&self, to: &Path, journals: &str) -> Result<()> {
        let listed = match std::fs::read_dir(self.runtime_dir()) {
            Ok(listed) => listed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        std::fs::create_dir(to)?;
        for entry in listed {
            let entry = entry?;
            let journal = entry.file_name().to_string_lossy().starts_with(journals);
            if !journal {
                std::fs::rename(entry.path(), to.join(entry.file_name()))?;
            }
        }
        Ok(())
    }

    pub fn http(&self) -> Result<SocketAddr> {
        let text = std::fs::read_to_string(self.dir.join(HTTP))?;
        text.trim()
            .parse()
            .map_err(|error: std::net::AddrParseError| Error::Corrupt(error.to_string()))
    }

    pub fn write_http(&self, address: SocketAddr) -> Result<()> {
        Ok(std::fs::write(self.dir.join(HTTP), address.to_string())?)
    }

    pub fn source(&self) -> Result<Option<String>> {
        match std::fs::read_to_string(self.dir.join(SOURCE)) {
            Ok(text) => Ok(Some(text.trim().to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn write_source(&self, base: &str) -> Result<()> {
        Ok(std::fs::write(self.dir.join(SOURCE), base)?)
    }

    pub fn egress(&self) -> std::result::Result<EgressConfig, EgressRefused> {
        let text = match std::fs::read_to_string(self.dir.join(EGRESS)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(EgressConfig::default());
            }
            Err(error) => return Err(EgressRefused::Unread(error)),
        };
        self.egress_from(&text)
    }

    pub fn egress_from(&self, text: &str) -> std::result::Result<EgressConfig, EgressRefused> {
        EgressConfig::parse(
            text,
            |variable| std::env::var(variable).ok(),
            |file| std::fs::read_to_string(self.dir.join(file)),
        )
    }

    pub fn write_egress(&self, text: &str) -> std::io::Result<()> {
        let fresh = self.dir.join(EGRESS_FRESH);
        std::fs::write(&fresh, text)?;
        std::fs::rename(fresh, self.dir.join(EGRESS))
    }

    pub fn egress_grants(&self) -> std::io::Result<Vec<Vec<u8>>> {
        let text = match std::fs::read_to_string(self.dir.join(EGRESS_GRANTS)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        text.lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| {
                hex::decode(line).map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{line}: {error}"))
                })
            })
            .collect()
    }

    pub fn operator(&self) -> std::io::Result<Option<Vec<u8>>> {
        let text = match std::fs::read_to_string(self.dir.join(OPERATOR)) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let line = text.trim();
        hex::decode(line).map(Some).map_err(|error| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{line}: {error}"))
        })
    }

    pub(crate) fn forward_offers(&self) -> PathBuf {
        self.dir.join(FORWARD)
    }

    pub fn settings_file(&self) -> PathBuf {
        self.dir.join(NODE)
    }

    pub fn settings(&self) -> Result<Settings> {
        let path = self.settings_file();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Settings::default());
            }
            Err(error) => return Err(error.into()),
        };
        Settings::parse(&text).map_err(|reason| Error::Settings { path, reason })
    }

    fn read_record<T: BorshDeserialize>(&self, name: &str) -> Result<T> {
        let bytes = std::fs::read(self.dir.join(name))?;
        abi::decode(&bytes).map_err(|refusal| Error::Corrupt(refusal.sentence))
    }

    fn write_record<T: BorshSerialize>(&self, name: &str, record: &T) -> Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        Ok(std::fs::write(self.dir.join(name), abi::encode(record))?)
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    Ok(file.write_all(bytes)?)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    Ok(std::fs::write(path, bytes)?)
}

#[derive(Debug, Deserialize)]
pub struct Founding {
    pub network: String,
    pub time: u64,
    pub epoch_length: u64,
    pub block_time_ms: u64,
    /// How many members the network ever holds at once, 1 to 128; 16 when
    /// the file leaves it out.
    #[serde(default = "default_member_cap")]
    pub member_cap: u32,
    pub validators: Vec<Validator>,
    pub programs: Vec<Program>,
    #[serde(default)]
    pub views: Vec<View>,
    #[serde(default)]
    pub hooks: Vec<String>,
    #[serde(default)]
    pub limits: Metering,
    #[serde(default)]
    pub queries: Queries,
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub founder: Option<String>,
}

fn default_member_cap() -> u32 {
    16
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Queries {
    #[default]
    Signed,
    Open,
}

impl Queries {
    fn policy(&self) -> QueryPolicy {
        match self {
            Queries::Signed => QueryPolicy::Signed,
            Queries::Open => QueryPolicy::Open,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct Metering {
    pub fuel: Option<u64>,
    pub memory_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Validator {
    pub key: String,
    pub address: Option<String>,
    pub halo: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct Program {
    pub id: String,
    pub code: PathBuf,
    pub params: Option<PathBuf>,
    #[serde(default)]
    pub roles: Vec<String>,
}

/// A view with no program behind it, listed by the programs role under `name`.
#[derive(Debug, Deserialize)]
pub struct View {
    pub name: String,
    pub code: PathBuf,
}

impl Founding {
    pub fn read(path: &Path) -> Result<(Founding, PathBuf)> {
        let text = std::fs::read_to_string(path)?;
        let founding: Founding = toml::from_str(&text)?;
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok((founding, base))
    }

    pub fn seat_halo(&mut self, key: &[u8], halo: &str) -> Result<()> {
        let halo = halo_address(halo)?;
        for validator in &mut self.validators {
            let mine = hex::decode(&validator.key).is_ok_and(|named| named == key);
            if !mine {
                continue;
            }
            let named = validator.halo.get_or_insert_with(|| halo.clone());
            if *named != halo {
                return Err(Error::Address(format!(
                    "the founding file seats this node at halo {named}, not {halo}"
                )));
            }
        }
        Ok(())
    }

    pub fn descriptor(&self) -> Descriptor {
        Descriptor {
            network: self.network.clone(),
            time: self.time,
            block_time_ms: self.block_time_ms,
        }
    }

    pub fn genesis(&self, base: &Path) -> Result<Genesis> {
        let validators = self
            .validators
            .iter()
            .map(|validator| {
                let address = validator
                    .address
                    .as_deref()
                    .map(str::parse::<Endpoint>)
                    .transpose()
                    .map_err(Error::Address)?;
                let Some(halo) = &validator.halo else {
                    return Err(Error::Address(format!(
                        "validator {} names no halo address",
                        validator.key
                    )));
                };
                Ok(Member {
                    key: hex::decode(&validator.key)?,
                    address: address.as_ref().map(Endpoint::to_string),
                    halo: halo_address(halo)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let programs = self
            .programs
            .iter()
            .map(|program| {
                let params = match &program.params {
                    Some(path) => std::fs::read(base.join(path))?,
                    None => Vec::new(),
                };
                Ok(FoundingProgram {
                    program: program.id.clone(),
                    code: std::fs::read(base.join(&program.code))?,
                    params,
                    roles: program.roles.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let views = self
            .views
            .iter()
            .map(|view| {
                Ok(FoundingView {
                    name: view.name.clone(),
                    view: std::fs::read(base.join(&view.code))?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let holder = self.founder.as_deref().map(hex::decode).transpose()?;
        let namespaces = self
            .namespaces
            .iter()
            .map(|name| abi::role::programs::Namespace {
                name: name.clone(),
                holder: holder.clone(),
            })
            .collect();
        Ok(Genesis {
            network: self.network.as_bytes().to_vec(),
            validators,
            programs,
            views,
            hooks: self.hooks.clone(),
            limits: Limits {
                fuel: self.limits.fuel,
                memory_bytes: self.limits.memory_bytes,
            },
            epoch_length: self.epoch_length,
            time: self.time,
            member_cap: self.member_cap,
            queries: self.queries.policy(),
            namespaces,
        })
    }
}

pub fn halo_address(text: &str) -> Result<String> {
    abi::role::validators::registered_halo(text).map_err(Error::Refused)?;
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use abi::role::validators::QueryPolicy;
    use commonware_cryptography::Signer as _;
    use commonware_runtime::Runner as _;

    use super::{Descriptor, Founding, HALO_NODE, HaloNode, Workspace, halo_address};
    use crate::Error;

    #[test]
    fn a_halo_node_file_from_before_peers_reads_as_its_relay_and_source_and_is_left_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let before = include_str!("workspace/compute-halo.halo-node.toml");
        std::fs::write(dir.path().join(HALO_NODE), before).unwrap();
        let workspace = Workspace::at(dir.path());
        let read = workspace.halo_node().unwrap().unwrap();
        let wanted = HaloNode {
            chain_id: "duckpond".to_owned(),
            peers: vec![
                "duckpond.ducktape.industries:9100".to_owned(),
                "wss://duckpond.ducktape.industries".to_owned(),
            ],
        };
        assert_eq!(read, wanted);
        let kept = std::fs::read_to_string(dir.path().join(HALO_NODE)).unwrap();
        assert_eq!(kept, before);
    }

    fn genesis_of(text: &str) -> host::Genesis {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("code.wasm"), b"code").unwrap();
        let founding: Founding = toml::from_str(text).unwrap();
        founding.genesis(dir.path()).unwrap()
    }

    fn refused_for_its_halo(outcome: crate::Result<impl std::fmt::Debug>) {
        let Err(Error::Refused(refusal)) = outcome else {
            panic!("not refused: {outcome:?}");
        };
        assert_eq!(refusal.reason, abi::reason::INVALID_INPUT);
        assert!(
            refusal.sentence.starts_with("halo: "),
            "{}",
            refusal.sentence
        );
    }

    const FILE: &str = "network = \"n\"\ntime = 0\nepoch_length = 4\nblock_time_ms = 1000\n\
         HOOKS\
         [[validators]]\nkey = \"00\"\nhalo = \"n0.example.org:1\"\n\
         [[programs]]\nid = \"activity\"\ncode = \"code.wasm\"\nROLES";

    #[test]
    fn a_network_is_founded_and_started_only_under_a_label_name() {
        let named = |network: &str| {
            Descriptor {
                network: network.into(),
                time: 0,
                block_time_ms: 1000,
            }
            .named()
        };
        assert!(named("duckpond").is_ok());
        for network in ["Dachshund", "duck pond", "duck.pond", ""] {
            let refused = named(network);
            assert!(matches!(refused, Err(Error::NetworkName(_))), "{network}");
        }
    }

    #[test]
    fn a_founding_program_declares_the_roles_it_fills_or_none() {
        let filling = genesis_of(
            &FILE
                .replace("HOOKS", "")
                .replace("ROLES", "roles = [\"egress\", \"later\"]\n"),
        );
        assert_eq!(filling.programs[0].roles, ["egress", "later"]);
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert!(plain.programs[0].roles.is_empty());
    }

    #[test]
    fn the_founding_file_names_its_hooks_or_none() {
        let hooked = genesis_of(
            &FILE
                .replace("HOOKS", "hooks = [\"activity\"]\n")
                .replace("ROLES", ""),
        );
        assert_eq!(hooked.hooks, ["activity"]);
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert!(plain.hooks.is_empty());
    }

    #[test]
    fn a_founding_answers_only_signed_queries_unless_it_opens_them() {
        let plain = genesis_of(&FILE.replace("HOOKS", "").replace("ROLES", ""));
        assert_eq!(plain.queries, QueryPolicy::Signed);
        let open = genesis_of(
            &FILE
                .replace("HOOKS", "queries = \"open\"\n")
                .replace("ROLES", ""),
        );
        assert_eq!(open.queries, QueryPolicy::Open);
    }

    #[test]
    fn a_library_caller_registers_only_a_halo_address_other_members_dial() {
        assert_eq!(
            halo_address("n0.example.org:9100").unwrap(),
            "n0.example.org:9100"
        );
        for unregistrable in [
            "127.0.0.1:9100",
            "0.0.0.0:9100",
            "[::1]:9100",
            "localhost:9100",
        ] {
            refused_for_its_halo(halo_address(unregistrable));
            let dir = tempfile::tempdir().unwrap();
            let file = FILE
                .replace("HOOKS", "")
                .replace("ROLES", "")
                .replace("n0.example.org:1", unregistrable);
            let founding: Founding = toml::from_str(&file).unwrap();
            refused_for_its_halo(
                founding
                    .genesis(dir.path())
                    .map(|genesis| genesis.validators),
            );
            let mut unseated: Founding =
                toml::from_str(&file.replace(&format!("halo = \"{unregistrable}\"\n"), ""))
                    .unwrap();
            refused_for_its_halo(unseated.seat_halo(&[0], unregistrable));
        }
    }

    #[test]
    fn identity_only_reads_and_create_refuses_a_held_key() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let path = dir.path().join("identity.key");
        assert!(matches!(workspace.identity(), Err(Error::NoKey(missing)) if missing == path));
        assert!(!path.exists());
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            let minted = workspace.create_identity(&mut context).unwrap();
            let read = workspace.identity().unwrap();
            assert_eq!(read.public_key(), minted.public_key());
            assert!(matches!(
                workspace.create_identity(&mut context),
                Err(Error::KeyExists(held)) if held == path
            ));
            let kept = workspace.identity().unwrap();
            assert_eq!(kept.public_key(), minted.public_key());
        });
    }

    #[test]
    fn the_halo_key_is_read_from_the_node_keys_and_minted_only_in_a_workspace_holding_its_own() {
        let home = tempfile::tempdir().unwrap();
        let keys = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let deployed = Workspace::at(home.path()).node_keys_in(keys.path());
        let path = keys.path().join("halo").join("identity.key");
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            let refused = deployed.halo_identity(&mut context);
            assert!(matches!(refused, Err(Error::NoKey(missing)) if missing == path));
            assert!(!home.path().join("halo").exists());
            assert!(!path.exists());
            let held = Workspace::at(keys.path())
                .founder_halo()
                .create_identity(&mut context)
                .unwrap();
            let read = deployed.halo_identity(&mut context).unwrap();
            assert_eq!(read.public_key(), held.public_key());
            assert!(!home.path().join("halo").exists());
            let founder = Workspace::at(own.path());
            let minted = founder.halo_identity(&mut context).unwrap();
            assert!(own.path().join("halo").join("identity.key").exists());
            let kept = founder.halo_identity(&mut context).unwrap();
            assert_eq!(kept.public_key(), minted.public_key());
        });
    }

    #[test]
    fn a_machine_key_is_private_reads_back_and_is_never_the_identity_key() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            let identity = workspace.identity_or_create(&mut context).unwrap();
            let machine = workspace.machine_key_or_create(&mut context).unwrap();
            assert_ne!(machine.public_key(), identity.public_key());
            let again = workspace.machine_key_or_create(&mut context).unwrap();
            assert_eq!(again.public_key(), machine.public_key());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = std::fs::metadata(dir.path().join("machine.key"))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            std::fs::copy(
                dir.path().join("identity.key"),
                dir.path().join("machine.key"),
            )
            .unwrap();
            assert!(matches!(
                workspace.machine_key(),
                Err(Error::MachineIsIdentity)
            ));
            let refused = workspace.machine_key_or_create(&mut context);
            assert!(matches!(refused, Err(Error::MachineIsIdentity)));
        });
    }

    #[test]
    fn a_setup_code_is_kept_private_and_the_same_until_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let code = workspace.setup_code().unwrap();
        assert!(workspace.setup_code().unwrap() == code);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join("setup-code"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        workspace.forget_setup_code().unwrap();
        workspace.forget_setup_code().unwrap();
        assert!(!dir.path().join("setup-code").exists());
        assert!(workspace.setup_code().unwrap() != code);
    }

    #[test]
    fn a_machine_set_up_mints_its_key_and_secret_and_names_it_in_the_settings_once() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            let settings = "[machine]\nnice = 10\n";
            assert!(workspace.set_up_machine(&mut context, settings).unwrap());
            assert!(workspace.machine_key().is_ok());
            let secret = std::fs::read_to_string(workspace.machine_secret()).unwrap();
            assert_eq!(secret.len(), 64);
            assert_eq!(
                workspace.settings().unwrap().machine.unwrap().nice,
                Some(10)
            );
            assert!(!workspace.set_up_machine(&mut context, settings).unwrap());
            let kept = std::fs::read_to_string(dir.path().join("node.toml")).unwrap();
            assert_eq!(kept.matches("[machine]").count(), 1);
        });
    }

    #[test]
    fn setting_a_workspace_aside_leaves_its_vote_journals_in_its_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        workspace
            .write_descriptor(&Descriptor {
                network: "n".into(),
                time: 0,
                block_time_ms: 1000,
            })
            .unwrap();
        let journals = ["n-simplex-6", "n-simplex-7"];
        let others = ["n-blocks-z", "commitment-harness-log", "m-simplex-7"];
        for partition in journals.into_iter().chain(others) {
            let at = workspace.runtime_dir().join(partition);
            std::fs::create_dir_all(&at).unwrap();
            std::fs::write(at.join("0000"), partition).unwrap();
        }
        std::fs::create_dir_all(dir.path().join("state")).unwrap();
        let aside = workspace.set_aside("pre-roll-9").unwrap();
        for journal in journals {
            let kept = workspace.runtime_dir().join(journal).join("0000");
            assert_eq!(
                std::fs::read(&kept).ok(),
                Some(journal.as_bytes().to_vec()),
                "{journal}"
            );
            assert!(!aside.join("runtime").join(journal).exists(), "{journal}");
        }
        for other in others {
            let moved = aside.join("runtime").join(other).join("0000");
            assert_eq!(
                std::fs::read(&moved).ok(),
                Some(other.as_bytes().to_vec()),
                "{other}"
            );
            assert!(!workspace.runtime_dir().join(other).exists(), "{other}");
        }
        assert!(aside.join("state").exists());
        assert!(!dir.path().join("state").exists());
    }

    #[test]
    fn node_keys_named_elsewhere_sign_and_a_copy_of_the_home_holds_none() {
        let home = tempfile::tempdir().unwrap();
        let keys = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path()).node_keys_in(keys.path());
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            let identity = workspace.identity_or_create(&mut context).unwrap();
            let machine = workspace.machine_key_or_create(&mut context).unwrap();
            assert_eq!(
                workspace.identity().unwrap().public_key(),
                identity.public_key()
            );
            assert_eq!(
                workspace.machine_key().unwrap().public_key(),
                machine.public_key()
            );
            assert!(keys.path().join("identity.key").exists());
            assert!(keys.path().join("machine.key").exists());
            let in_the_home = std::fs::read_dir(home.path()).unwrap().count();
            assert_eq!(
                in_the_home, 0,
                "a key named elsewhere is written into the home"
            );
            let copy = Workspace::at(home.path());
            let Err(refused) = copy.identity() else {
                panic!("a copy of a home whose keys live elsewhere signed");
            };
            let names_the_copy =
                matches!(&refused, Error::NoKey(path) if *path == home.path().join("identity.key"));
            assert!(names_the_copy, "{refused}");
            assert!(
                refused.to_string().contains("ducktape fork new"),
                "{refused}"
            );
        });
    }

    #[test]
    fn only_a_workspace_holding_its_own_keys_passes_as_a_fork() {
        let home = tempfile::tempdir().unwrap();
        let keys = tempfile::tempdir().unwrap();
        assert!(Workspace::at(home.path()).own_keys_only().is_ok());
        let refused = Workspace::at(home.path())
            .node_keys_in(keys.path())
            .own_keys_only();
        let names_the_keys =
            matches!(&refused, Err(Error::ForeignForkKeys(path)) if path == keys.path());
        assert!(names_the_keys, "{refused:?}");
    }
}
