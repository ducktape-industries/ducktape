use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::DecodeExt as _;
use commonware_cryptography::{Signer as _, ed25519};
use rand_core::CryptoRng;
use serde::Deserialize;

use crate::config::Settings;
use crate::egress::{Config as EgressConfig, Refused as EgressRefused};
use crate::{Error, Result};

const IDENTITY: &str = "identity.key";
const RETIRED_SEAL_KEY: &str = "seal.key";
const SETUP_CODE: &str = "setup-code";
const DESCRIPTOR: &str = "network";
const ANCHOR: &str = "anchor";
const HTTP: &str = "http";
const SOURCE: &str = "source";
pub const RUNTIME: &str = "runtime";
const EGRESS: &str = "egress.toml";
const EGRESS_FRESH: &str = "egress.toml.fresh";
const EGRESS_BEFORE_JOIN: &str = "egress.toml.before-join";
const EGRESS_GRANTS: &str = "egress-grants";
const OPERATOR: &str = "operator";
const HALO_NODE: &str = "halo-node.toml";
const FORWARD: &str = "forward.toml";
const NODE: &str = "node.toml";
const MACHINE: &str = "machine.key";
pub const MACHINE_SECRET: &str = "machine.secret";
const STAMP: &str = "contract";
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

    pub fn named(&self) -> Result<()> {
        ducklink::network_label(&self.network)
            .map_err(|refused| Error::NetworkName(refused.sentence))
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

    pub fn own_keys_only(&self) -> Result<()> {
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

    pub fn machine_secret(&self) -> PathBuf {
        self.dir.join(MACHINE_SECRET)
    }

    pub fn set_up_machine(&self, mut rng: impl CryptoRng, settings: &str) -> Result<bool> {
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

    pub fn set_up_light(&self, settings: &str) -> Result<bool> {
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

    pub fn prepend_settings(&self, lines: &str) -> Result<()> {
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

    pub fn set_up_egress(&self, text: &str, founder: &[u8]) -> Result<()> {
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

    pub fn join_as_halo_node(&self, halo_node: &HaloNode, operator: &[u8]) -> Result<()> {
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

    pub fn anchor<T: BorshDeserialize>(&self) -> Result<T> {
        self.read_record(ANCHOR)
    }

    pub fn write_anchor<T: BorshSerialize>(&self, anchor: &T) -> Result<()> {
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

    pub fn set_aside(&self, name: &str, stores: &[&str], journals: &str) -> Result<PathBuf> {
        let aside = self.dir.join(name);
        std::fs::create_dir(&aside)?;
        let applied = stores.iter().copied().chain(APPLIED_FILES);
        for applied in applied.filter(|applied| *applied != RUNTIME) {
            let path = self.dir.join(applied);
            if path.exists() {
                std::fs::rename(path, aside.join(applied))?;
            }
        }
        self.runtime_aside(&aside.join(RUNTIME), journals)?;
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

    pub fn forward_offers(&self) -> PathBuf {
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

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::Runner as _;

    use super::{HALO_NODE, HaloNode, Workspace};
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
