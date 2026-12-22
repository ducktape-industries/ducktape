use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519;
use rand_core::CryptoRng;
use serde::Deserialize;

use crate::config::Settings;
use crate::{Error, On as _, Result};

const IDENTITY: &str = "identity.key";
const SETUP_CODE: &str = "setup-code";
const DESCRIPTOR: &str = "network";
const ANCHOR: &str = "anchor";
const HTTP: &str = "http";
const SOURCE: &str = "source";
pub const RUNTIME: &str = "runtime";
const HALO_NODE: &str = "halo-node.toml";
const OWNER: &str = "owner";
const NODE: &str = "node.toml";
const COORDINATORS: &str = "coordinators.toml";
const STAMP: &str = "contract";
const FOUNDING: &str = "open-founding";
const APPLIED_FILES: [&str; 3] = [ANCHOR, HTTP, STAMP];
const UNSTAMPED: Stamp = Stamp {
    contract: 9,
    from: 0,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HaloOwner {
    Account(u64),
    Key(Vec<u8>),
}

impl HaloOwner {
    fn text(&self) -> String {
        match self {
            HaloOwner::Account(account) => format!("account {account}\n"),
            HaloOwner::Key(key) => format!("key {}\n", hex::encode(key)),
        }
    }

    fn read(text: &str) -> Result<HaloOwner> {
        let refused = || Error::Setup(format!("{OWNER}: neither `account <number>` nor `key <hex>`"));
        let (kind, value) = text.trim().split_once(' ').ok_or_else(refused)?;
        match kind {
            "account" => value.parse().map(HaloOwner::Account).map_err(|_| refused()),
            "key" => hex::decode(value).map(HaloOwner::Key).map_err(|_| refused()),
            _ => Err(refused()),
        }
    }
}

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

const HALO: &str = "halo";

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct HaloNode {
    pub chain_id: String,
    pub peers: Vec<String>,
    pub owner: u64,
    #[serde(default)]
    pub accepts: Option<Vec<String>>,
    #[serde(default)]
    pub opens: Vec<String>,
}

impl HaloNode {
    fn text(&self) -> String {
        let peers = self
            .peers
            .iter()
            .cloned()
            .map(toml::Value::String)
            .collect();
        let accepts = match &self.accepts {
            Some(accepts) => {
                let named = accepts.iter().cloned().map(toml::Value::String).collect();
                format!("accepts = {}\n", toml::Value::Array(named))
            }
            None => String::new(),
        };
        let opens = match self.opens.is_empty() {
            true => String::new(),
            false => {
                let named = self
                    .opens
                    .iter()
                    .cloned()
                    .map(toml::Value::String)
                    .collect();
                format!("opens = {}\n", toml::Value::Array(named))
            }
        };
        format!(
            "chain_id = {}\npeers = {}\nowner = {}\n{accepts}{opens}",
            toml::Value::String(self.chain_id.clone()),
            toml::Value::Array(peers),
            self.owner,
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

    pub fn halo(&self) -> Workspace {
        Workspace::at(self.dir.join(HALO)).node_keys_in(self.keys.join(HALO))
    }

    pub fn halo_identity(&self, rng: impl CryptoRng) -> Result<ed25519::PrivateKey> {
        let halo = self.halo();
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
            std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
            let minted = node_seal::SetupCode::mint().to_string();
            write_private(&path, minted.as_bytes())?;
        }
        let text = std::fs::read_to_string(&path).on(path.display())?;
        node_seal::SetupCode::parse(text.trim())
            .map_err(|_| Error::Corrupt(format!("{} holds no setup code", path.display())))
    }

    pub fn waiting_setup_code(&self) -> Result<Option<node_seal::SetupCode>> {
        let waits = !self.joined();
        match waits {
            true => self.setup_code().map(Some),
            false => Ok(None),
        }
    }

    pub fn write_founding(&self, record: &[u8]) -> Result<()> {
        write_private(&self.dir.join(FOUNDING), record)?;
        Ok(())
    }

    pub fn founding(&self) -> Result<Option<Vec<u8>>> {
        let path = self.dir.join(FOUNDING);
        match std::fs::read(&path) {
            Ok(record) => Ok(Some(record)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(path.display(), error)),
        }
    }

    pub fn forget_founding(&self) -> Result<()> {
        let path = self.dir.join(FOUNDING);
        let removed = std::fs::remove_file(&path);
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::io(path.display(), error))
            }
            Err(_) | Ok(()) => Ok(()),
        }
    }

    pub fn forget_setup_code(&self) -> Result<()> {
        let path = self.dir.join(SETUP_CODE);
        let removed = std::fs::remove_file(&path);
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(Error::io(path.display(), error))
            }
            Err(_) | Ok(()) => Ok(()),
        }
    }

    pub fn set_up_light(&self, settings: &str) -> Result<bool> {
        if self.settings()?.light.is_some() {
            return Ok(false);
        }
        self.append_settings(settings)?;
        Ok(true)
    }

    fn append_settings(&self, settings: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        let path = self.dir.join(NODE);
        let mut node = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .on(path.display())?;
        std::io::Write::write_all(&mut node, settings.as_bytes()).on(path.display())?;
        Ok(())
    }

    fn key(&self, name: &str) -> Result<ed25519::PrivateKey> {
        let path = self.keys.join(name);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Error::NoKey(path));
            }
            Err(error) => return Err(Error::io(path.display(), error)),
        };
        let seed = hex::decode(text.trim()).map_err(|error| Error::Corrupt(error.to_string()))?;
        ed25519::PrivateKey::decode(Copying(seed.as_slice()))
            .map_err(|error| Error::Corrupt(error.to_string()))
    }

    fn minted(&self, name: &str, mut rng: impl CryptoRng) -> Result<()> {
        let exists = self.keys.join(name).exists();
        if exists {
            return Ok(());
        }
        std::fs::create_dir_all(&self.keys).on(self.keys.display())?;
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
            Err(error) => return Err(Error::io(path.display(), error)),
        };
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        std::fs::write(&path, format!("{lines}{kept}")).on(path.display())?;
        Ok(())
    }

    pub fn joined(&self) -> bool {
        self.dir.join(DESCRIPTOR).exists()
    }

    pub fn halo_node(&self) -> Result<Option<HaloNode>> {
        let path = self.dir.join(HALO_NODE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io(path.display(), error)),
        };
        toml::from_str::<HaloNode>(&text)
            .map(Some)
            .map_err(|error| Error::Setup(format!("{HALO_NODE}: {error}")))
    }

    pub fn join_as_halo_node(&self, halo_node: &HaloNode) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        let path = self.dir.join(HALO_NODE);
        std::fs::write(&path, halo_node.text()).on(path.display())?;
        Ok(())
    }

    pub fn halo_owner(&self) -> Result<Option<HaloOwner>> {
        let path = self.dir.join(OWNER);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(Error::io(path.display(), error)),
        };
        HaloOwner::read(&text).map(Some)
    }

    pub fn set_halo_owner(&self, owner: &HaloOwner) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        let path = self.dir.join(OWNER);
        std::fs::write(&path, owner.text()).on(path.display())?;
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
        let path = self.dir.join(STAMP);
        match std::fs::read(&path) {
            Ok(bytes) => abi::decode(&bytes).map_err(|refusal| Error::Corrupt(refusal.sentence)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(UNSTAMPED),
            Err(error) => Err(Error::io(path.display(), error)),
        }
    }

    pub fn write_stamp(&self, stamp: &Stamp) -> Result<()> {
        self.write_record(STAMP, stamp)
    }

    pub fn set_aside(&self, name: &str, stores: &[&str], journals: &str) -> Result<PathBuf> {
        let aside = self.dir.join(name);
        std::fs::create_dir(&aside).on(aside.display())?;
        let applied = stores.iter().copied().chain(APPLIED_FILES);
        for applied in applied.filter(|applied| *applied != RUNTIME) {
            let path = self.dir.join(applied);
            if path.exists() {
                std::fs::rename(&path, aside.join(applied)).on(path.display())?;
            }
        }
        self.runtime_aside(&aside.join(RUNTIME), journals)?;
        Ok(aside)
    }

    fn runtime_aside(&self, to: &Path, journals: &str) -> Result<()> {
        let runtime = self.runtime_dir();
        let listed = match std::fs::read_dir(&runtime) {
            Ok(listed) => listed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(Error::io(runtime.display(), error)),
        };
        std::fs::create_dir(to).on(to.display())?;
        for entry in listed {
            let entry = entry.on(runtime.display())?;
            let journal = entry.file_name().to_string_lossy().starts_with(journals);
            if !journal {
                let from = entry.path();
                std::fs::rename(&from, to.join(entry.file_name())).on(from.display())?;
            }
        }
        Ok(())
    }

    pub fn http(&self) -> Result<SocketAddr> {
        let path = self.dir.join(HTTP);
        let text = std::fs::read_to_string(&path).on(path.display())?;
        text.trim()
            .parse()
            .map_err(|error: std::net::AddrParseError| Error::Corrupt(error.to_string()))
    }

    pub fn write_http(&self, address: SocketAddr) -> Result<()> {
        let path = self.dir.join(HTTP);
        std::fs::write(&path, address.to_string()).on(path.display())
    }

    pub fn source(&self) -> Result<Option<String>> {
        let path = self.dir.join(SOURCE);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text.trim().to_owned())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(path.display(), error)),
        }
    }

    pub fn write_source(&self, base: &str) -> Result<()> {
        let path = self.dir.join(SOURCE);
        std::fs::write(&path, base).on(path.display())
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
            Err(error) => return Err(Error::io(path.display(), error)),
        };
        Settings::parse(&text).map_err(|reason| Error::Settings { path, reason })
    }

    pub fn coordinators(&self) -> Result<abi::role::halo::Coordinators> {
        let path = self.dir.join(COORDINATORS);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(abi::role::halo::Coordinators::default());
            }
            Err(error) => return Err(Error::io(path.display(), error)),
        };
        crate::config::coordinators(&text).map_err(|reason| Error::Settings { path, reason })
    }

    fn read_record<T: BorshDeserialize>(&self, name: &str) -> Result<T> {
        let path = self.dir.join(name);
        let bytes = std::fs::read(&path).on(path.display())?;
        abi::decode(&bytes).map_err(|refusal| Error::Corrupt(refusal.sentence))
    }

    fn write_record<T: BorshSerialize>(&self, name: &str, record: &T) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        let path = self.dir.join(name);
        std::fs::write(&path, abi::encode(record)).on(path.display())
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
        .open(path)
        .on(path.display())?;
    file.write_all(bytes).on(path.display())
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes).on(path.display())
}

#[cfg(test)]
mod tests {
    use commonware_cryptography::Signer as _;
    use commonware_runtime::Runner as _;

    use super::{HALO_NODE, HaloNode, Workspace};
    use crate::Error;

    #[test]
    fn a_file_that_is_not_there_is_named_in_its_failure() {
        let dir = tempfile::tempdir().unwrap();
        let missing = Workspace::at(dir.path()).http().unwrap_err().to_string();
        let named = dir.path().join("http").display().to_string();
        assert!(missing.starts_with(&named), "{missing}");
    }

    #[test]
    fn a_joined_halo_node_reads_back_as_written_with_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let written = HaloNode {
            chain_id: "duckpond".to_owned(),
            peers: vec!["duckpond.ducktape.industries:9100".to_owned()],
            owner: 15,
            accepts: Some(vec!["http".to_owned(), "submit".to_owned()]),
            opens: vec!["/private/var/folders/ab/cdef".to_owned()],
        };
        workspace.join_as_halo_node(&written).unwrap();
        assert!(dir.path().join(HALO_NODE).exists());
        assert_eq!(workspace.halo_node().unwrap(), Some(written));
    }

    #[test]
    fn a_halo_node_toml_written_before_evict_left_still_reads() {
        let dir = tempfile::tempdir().unwrap();
        let text = "chain_id = \"duckpond\"\npeers = []\nowner = 15\nevict = true\n";
        std::fs::write(dir.path().join(HALO_NODE), text).unwrap();
        let read = Workspace::at(dir.path()).halo_node().unwrap().unwrap();
        assert_eq!(read.owner, 15);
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
                .halo()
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
    fn the_node_halo_lives_in_the_halo_folder_with_its_key_among_the_node_keys() {
        let home = tempfile::tempdir().unwrap();
        let keys = tempfile::tempdir().unwrap();
        let halo = Workspace::at(home.path())
            .node_keys_in(keys.path())
            .halo();
        assert_eq!(halo.dir(), home.path().join("halo"));
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            halo.create_identity(&mut context).unwrap();
            assert!(keys.path().join("halo").join("identity.key").exists());
        });
    }

    #[test]
    fn the_halo_folder_keeps_the_owner_written_to_it_and_refuses_anything_else() {
        let home = tempfile::tempdir().unwrap();
        let halo = Workspace::at(home.path()).halo();
        assert_eq!(halo.halo_owner().unwrap(), None);
        for owner in [super::HaloOwner::Account(7), super::HaloOwner::Key(vec![4; 32])] {
            halo.set_halo_owner(&owner).unwrap();
            assert_eq!(halo.halo_owner().unwrap(), Some(owner));
        }
        std::fs::write(home.path().join("halo").join("owner"), "nobody\n").unwrap();
        assert!(halo.halo_owner().is_err());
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
    fn a_workspace_hands_out_the_same_setup_code_until_a_network_is_written_there() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let code = workspace.waiting_setup_code().unwrap();
        let again = workspace.waiting_setup_code().unwrap();
        assert!(code.is_some() && again == code);
        std::fs::write(dir.path().join("network"), b"").unwrap();
        assert!(workspace.waiting_setup_code().unwrap().is_none());
    }

    #[test]
    fn node_keys_named_elsewhere_sign_and_a_copy_of_the_home_holds_none() {
        let home = tempfile::tempdir().unwrap();
        let keys = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path()).node_keys_in(keys.path());
        commonware_runtime::deterministic::Runner::default().start(|mut context| async move {
            let identity = workspace.identity_or_create(&mut context).unwrap();
            assert_eq!(
                workspace.identity().unwrap().public_key(),
                identity.public_key()
            );
            assert!(keys.path().join("identity.key").exists());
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
