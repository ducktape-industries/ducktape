use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use abi::carrier::valset::{Grant, INVITE_NAMESPACE, Invite};
use abi::role::halo::{Coordinator, Coordinators};
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::{Signer as _, ed25519};
use rand_core::CryptoRng;
use serde::Deserialize;
use stored::Stored;

use crate::config::{LightSettings, Settings, cpu_list};
use crate::names::{
    ANCHOR, CARRIED, COORDINATORS, COORDINATORS_LISTED as LISTED, COORDINATORS_TOLD as TOLD, CORE,
    DESCRIPTOR, FOUNDING, HALO, HALO_NODE, HTTP, IDENTITY, INTRODUCED, KNOWN_NETWORK, NODE,
    OLDER_WAYS, OWNER, PROGRAMS, REMEMBERED, RUNTIME, SETUP_CODE, SOURCE, STOOD, UNLISTED, UPDATES,
};
use crate::{CpuList, Error, Hold, On as _, Place, Result, whole};

/// All a coordinator keeps that the next core has to read.
const OF_A_COORDINATOR: [&str; 5] = [IDENTITY, NODE, REMEMBERED, CARRIED, OLDER_WAYS];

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
        let refused = || {
            Error::Setup(format!(
                "{OWNER}: neither `account <number>` nor `key <hex>`"
            ))
        };
        let (kind, value) = text.trim().split_once(' ').ok_or_else(refused)?;
        match kind {
            "account" => value.parse().map(HaloOwner::Account).map_err(|_| refused()),
            "key" => hex::decode(value)
                .map(HaloOwner::Key)
                .map_err(|_| refused()),
            _ => Err(refused()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Descriptor {
    pub network: String,
    pub time: u64,
    pub block_time_ms: u64,
}

impl Stored for Descriptor {
    const RECORD: &'static str = "the workspace's descriptor";
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Listed {
    coordinators: Vec<ListedCoordinator>,
    sequence: u64,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct ListedCoordinator {
    key: Vec<u8>,
    at: String,
}

impl Stored for Listed {
    const RECORD: &'static str = "the workspace's listed coordinators";
}

impl From<&Coordinators> for Listed {
    fn from(listed: &Coordinators) -> Listed {
        let coordinators = listed.list.iter().map(|coordinator| ListedCoordinator {
            key: coordinator.key.clone(),
            at: coordinator.at.clone(),
        });
        Listed {
            coordinators: coordinators.collect(),
            sequence: listed.sequence,
        }
    }
}

impl From<Listed> for Coordinators {
    fn from(kept: Listed) -> Coordinators {
        let list = kept.coordinators.into_iter().map(|kept| Coordinator {
            key: kept.key,
            at: kept.at,
        });
        Coordinators {
            sequence: kept.sequence,
            list: list.collect(),
        }
    }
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct HaloNode {
    pub chain_id: String,
    pub peers: Vec<String>,
    pub owner: u64,
    #[serde(default)]
    pub accepts: Option<Vec<String>>,
    #[serde(default)]
    pub opens: Vec<String>,
    #[serde(default, deserialize_with = "cpu_list")]
    pub run_cpus: Option<CpuList>,
    #[serde(default)]
    pub light: Option<LightSettings>,
    #[serde(default)]
    pub invited: Option<Invited>,
}

/// The invite a halo joined by, in hex: its key, and its secret's word that it is for this halo's
/// key, which is of no use to any other.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Invited {
    pub invite: String,
    pub proof: String,
}

impl Invited {
    fn text(&self) -> String {
        format!(
            "\n[invited]\ninvite = {}\nproof = {}\n",
            toml::Value::String(self.invite.clone()),
            toml::Value::String(self.proof.clone()),
        )
    }
}

impl HaloNode {
    pub fn trusts(&self, set: Option<LightSettings>) -> Result<Option<LightSettings>> {
        let (light, file, mend) = match (set, self.light.clone()) {
            (Some(set), _) => (
                set,
                NODE,
                "take [light] out of it, and the halo trusts the validators its join kept",
            ),
            (None, Some(joined)) => (
                joined,
                HALO_NODE,
                "leave out --chain-id to run on the network it joined, or join the other one in a \
                 workspace of its own",
            ),
            (None, None) => return Ok(None),
        };
        let same_network = light.network == self.chain_id;
        if !same_network {
            return Err(Error::Setup(format!(
                "[light] in {file} trusts the validators of {}, and this halo runs on {}: {mend}",
                light.network, self.chain_id
            )));
        }
        Ok(Some(light))
    }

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
        let run_cpus = match &self.run_cpus {
            Some(cpus) => format!("run_cpus = {}\n", toml::Value::String(cpus.to_string())),
            None => String::new(),
        };
        let light = self.light.as_ref().map(LightSettings::text);
        let light = light.unwrap_or_default();
        let invited = self.invited.as_ref().map(Invited::text);
        let invited = invited.unwrap_or_default();
        format!(
            "chain_id = {}\npeers = {}\nowner = {}\n{accepts}{opens}{run_cpus}{light}{invited}",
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

    /// Where a workspace keeps a `ducktape` of its own, in place of the one it is started with.
    pub fn programs_dir(&self) -> PathBuf {
        self.dir.join(PROGRAMS)
    }

    pub fn own_program(&self) -> Option<PathBuf> {
        let program = self.programs_dir().join(crate::release::DUCKTAPE);
        Some(program).filter(|program| program.exists())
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

    /// The key of the halo beside this workspace's node, which its computer acts with too. None where it runs none.
    pub fn halo_beside(&self) -> Result<Option<ed25519::PrivateKey>> {
        match self.halo().identity() {
            Ok(key) => Ok(Some(key)),
            Err(Error::NoKey(_)) => Ok(None),
            Err(error) => Err(error),
        }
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

    pub fn identity_path(&self) -> PathBuf {
        self.keys.join(IDENTITY)
    }

    pub fn create_identity(&self, rng: impl CryptoRng) -> Result<ed25519::PrivateKey> {
        let path = self.identity_path();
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
            whole::create_private(&path, minted.as_bytes())?;
        }
        let text = std::fs::read_to_string(&path).on(path.display())?;
        node_seal::SetupCode::parse(text.trim())
            .map_err(|_| Error::Corrupt(format!("{} holds no setup code", path.display())))
    }

    /// The code this workspace waits to be set up under.
    pub fn waiting_setup_code(&self) -> Result<Option<node_seal::SetupCode>> {
        let waits = !self.joined();
        match waits {
            true => self.setup_code().map(Some),
            false => Ok(None),
        }
    }

    /// The code a node that starts here now waits under. One that an earlier core minted lacks the check an app reads
    /// it by, so whoever starts a node mints it again: the hold says that no node answers under it.
    pub fn starting_setup_code(&self, _: &Hold) -> Result<Option<node_seal::SetupCode>> {
        let unchecked = self
            .waiting_setup_code()?
            .is_some_and(|code| !code.is_checked());
        if unchecked {
            self.forget_setup_code()?;
        }
        self.waiting_setup_code()
    }

    pub fn write_founding<T: Stored>(&self, record: &T) -> Result<()> {
        whole::replace_private(&self.dir.join(FOUNDING), &stored::encode(record))
    }

    pub fn founding_goes_on(&self) -> Result<bool> {
        let path = self.dir.join(FOUNDING);
        path.try_exists().on(path.display())
    }

    pub fn founding<T: Stored>(&self) -> Result<Option<T>> {
        let path = self.dir.join(FOUNDING);
        match std::fs::read(&path) {
            Ok(record) => read(&record).map(Some),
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
        whole::create_private(&self.keys.join(name), hex::encode(seed).as_bytes())
    }

    /// Keeps under each key the address the node picked for it, and in `picked` that nobody chose it:
    /// a person who writes another in its place has chosen that one.
    pub(crate) fn keep_picked(&self, picks: &[(&str, SocketAddr)]) -> Result<()> {
        if picks.is_empty() {
            return Ok(());
        }
        let kept = self.settings()?;
        let kept = [
            ("listen", kept.listen),
            ("http", kept.http),
            ("halo", kept.halo),
        ];
        let picked: toml_edit::Array = kept
            .into_iter()
            .filter(|(key, _)| picks.iter().all(|(pick, _)| pick != key))
            .filter_map(|(_, place)| place?.usual_at())
            .chain(picks.iter().map(|(_, at)| *at))
            .map(|at| at.to_string())
            .collect();
        self.edit_settings(|settings| {
            for (key, at) in picks {
                settings[*key] = toml_edit::value(at.to_string());
            }
            settings["picked"] = toml_edit::value(picked);
        })
    }

    /// Has the node serve at `http` from its next start, in place of the address its settings name.
    /// Whoever chose that one, the node or a person, has chosen this one.
    pub fn keep_http(&self, http: SocketAddr) -> Result<()> {
        let kept = self.settings()?.http;
        let is_kept = kept.map(Place::at) == Some(http);
        if is_kept {
            return Ok(());
        }
        let a_person_chose = matches!(kept, Some(Place::Only(named)) if named.port() != 0);
        match a_person_chose {
            true => self.edit_settings(|settings| {
                settings["http"] = toml_edit::value(http.to_string());
            }),
            false => self.keep_picked(&[("http", http)]),
        }
    }

    fn edit_settings(&self, edit: impl FnOnce(&mut toml_edit::DocumentMut)) -> Result<()> {
        let parsed = self.settings_text()?.parse::<toml_edit::DocumentMut>();
        let mut settings = parsed.map_err(|error| self.refused_settings(error.to_string()))?;
        edit(&mut settings);
        self.write_settings(&settings.to_string())
    }

    fn settings_text(&self) -> Result<String> {
        let path = self.settings_file();
        match std::fs::read_to_string(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            read => read.on(path.display()),
        }
    }

    fn write_settings(&self, text: &str) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        whole::replace(&self.settings_file(), text.as_bytes())
    }

    fn refused_settings(&self, reason: String) -> Error {
        let path = self.settings_file();
        Error::Settings { path, reason }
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

    pub fn listed_halo_node(&self) -> Result<Option<HaloNode>> {
        match self.unlisted() {
            Some(_) => Ok(None),
            None => self.halo_node(),
        }
    }

    pub fn holds_a_halo_node(&self) -> bool {
        self.dir.join(HALO_NODE).exists()
    }

    pub fn join_as_halo_node(&self, halo_node: &HaloNode) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        whole::replace(&self.dir.join(HALO_NODE), halo_node.text().as_bytes())?;
        self.forget_unlisted()
    }

    pub fn mark_unlisted(&self, why: &str) -> Result<()> {
        whole::replace(&self.dir.join(UNLISTED), why.as_bytes())
    }

    pub fn unlisted(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.join(UNLISTED)).ok()
    }

    pub fn forget_unlisted(&self) -> Result<()> {
        removed([self.dir.join(UNLISTED)].into_iter())
    }

    pub fn leave_as_halo_node(&self, left: &[&str]) -> Result<()> {
        let left = left.iter().copied().chain([RUNTIME, HALO_NODE]);
        let kept_here = left.map(|name| self.dir.join(name));
        removed([self.identity_path()].into_iter().chain(kept_here))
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
        whole::replace(&self.dir.join(OWNER), owner.text().as_bytes())
    }

    pub fn descriptor(&self) -> Result<Descriptor> {
        self.read_record(DESCRIPTOR)
    }

    pub fn mark_founded<T: Stored>(
        &self,
        descriptor: &Descriptor,
        anchor: Option<&T>,
    ) -> Result<()> {
        if let Some(anchor) = anchor {
            self.write_anchor(anchor)?;
        }
        self.write_record(DESCRIPTOR, descriptor)
    }

    pub fn anchor<T: Stored>(&self) -> Result<T> {
        self.read_record(ANCHOR)
    }

    pub fn last_anchor<T: Stored>(&self) -> Result<Option<T>> {
        self.kept_record(ANCHOR)
    }

    pub fn write_anchor<T: Stored>(&self, anchor: &T) -> Result<()> {
        self.write_record(ANCHOR, anchor)
    }

    pub fn known_network<T: Stored>(&self) -> Result<Option<T>> {
        self.kept_record(KNOWN_NETWORK)
    }

    pub fn write_known_network<T: Stored>(&self, network: &T) -> Result<()> {
        self.write_record(KNOWN_NETWORK, network)
    }

    /// The networks this workspace's coordinator remembers, each a file of its own under its name, less those that do
    /// not read.
    pub fn remembered<T: Stored>(&self) -> Result<Vec<T>> {
        let mut networks = Vec::new();
        for (name, network) in self.each_remembered()? {
            match network {
                Ok(network) => networks.push(network),
                Err(error) => {
                    tracing::error!(event = "network_unread", path = %self.dir.join(name).display(), %error, "a network this coordinator knew does not read, so it registers or is entered again");
                }
            }
        }
        Ok(networks)
    }

    /// Every network it remembers, or which of them does not read.
    pub fn all_remembered<T: Stored>(&self) -> Result<Vec<T>> {
        let each = self.each_remembered()?.into_iter();
        let read = each.map(|(name, network)| {
            network.map_err(|unread| Error::Corrupt(format!("{}: {unread}", name.display())))
        });
        read.collect()
    }

    /// Each it remembers, by its file's place in the workspace.
    fn each_remembered<T: Stored>(
        &self,
    ) -> Result<Vec<(PathBuf, std::result::Result<T, stored::Unread>)>> {
        let folder = self.dir.join(REMEMBERED);
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(Error::io(folder.display(), error)),
        };
        let mut networks = Vec::new();
        for entry in entries {
            let entry = entry.on(folder.display())?;
            let path = entry.path();
            let half_written = path.extension().is_some();
            if half_written {
                continue;
            }
            let kept = std::fs::read(&path).on(path.display())?;
            let name = Path::new(REMEMBERED).join(entry.file_name());
            networks.push((name, stored::decode(&kept)));
        }
        Ok(networks)
    }

    pub fn remember<T: Stored>(&self, name: &str, network: &T) -> Result<()> {
        let folder = self.dir.join(REMEMBERED);
        std::fs::create_dir_all(&folder).on(folder.display())?;
        whole::replace(&folder.join(name), &stored::encode(network))
    }

    pub fn forget(&self, name: &str) -> Result<()> {
        removed([self.dir.join(REMEMBERED).join(name)].into_iter())
    }

    /// Deletes what cores before a network could choose to be found kept, unasked, of each that listed
    /// this coordinator.
    pub fn forget_unasked(&self) -> Result<()> {
        removed([self.dir.join(INTRODUCED)].into_iter())
    }

    /// What the links this workspace's coordinator carried took of a day.
    pub fn carried<T: Stored>(&self) -> Result<Option<T>> {
        self.kept_record(CARRIED)
    }

    pub fn keep_carried<T: Stored>(&self, carried: &T) -> Result<()> {
        self.write_record(CARRIED, carried)
    }

    /// That somebody went `way`, a way only an older build goes: an empty file whose date says when.
    pub fn went_older_way(&self, way: &str) -> Result<()> {
        let folder = self.dir.join(OLDER_WAYS);
        std::fs::create_dir_all(&folder).on(folder.display())?;
        whole::replace(&folder.join(way), &[])
    }

    /// The networks that stood with this workspace's coordinator as it left for a later core, until that one worked.
    pub fn stood<T: Stored>(&self) -> Result<Option<T>> {
        self.kept_record(STOOD)
    }

    pub fn keep_stood<T: Stored>(&self, stood: &T) -> Result<()> {
        self.write_record(STOOD, stood)
    }

    pub fn forget_stood(&self) -> Result<()> {
        removed([self.dir.join(STOOD)].into_iter())
    }

    /// What a coordinator that updates itself last left for its operator to read.
    pub fn updates(&self) -> Result<Option<Vec<u8>>> {
        let path = self.dir.join(UPDATES);
        match std::fs::read(&path) {
            Ok(updates) => Ok(Some(updates)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(path.display(), error)),
        }
    }

    pub fn write_updates(&self, updates: &[u8]) -> Result<()> {
        whole::replace(&self.dir.join(UPDATES), updates)
    }

    /// A copy of what this workspace's coordinator keeps, its key too, for a later core to be tried on.
    pub fn copied_for_a_trial(&self) -> Result<Workspace> {
        use std::os::unix::fs::DirBuilderExt as _;
        self.forget_the_trial()?;
        let copy = self.trial();
        let mut private = std::fs::DirBuilder::new();
        let made = private.recursive(true).mode(0o700).create(&copy);
        made.on(copy.display())?;
        for name in OF_A_COORDINATOR {
            copied(&self.dir.join(name), &copy.join(name))?;
        }
        Ok(Workspace::at(copy))
    }

    pub fn forget_the_trial(&self) -> Result<()> {
        removed([self.trial()].into_iter())
    }

    fn trial(&self) -> PathBuf {
        self.dir.join(CORE).join("trial")
    }

    pub fn clear_unfounded(&self, left: &[&str]) -> Result<()> {
        if self.joined() {
            return Ok(());
        }
        let left = left
            .iter()
            .copied()
            .chain([ANCHOR, SOURCE, LISTED, TOLD, KNOWN_NETWORK]);
        removed(left.map(|name| self.dir.join(name)))
    }

    pub fn http(&self) -> Result<SocketAddr> {
        let path = self.dir.join(HTTP);
        let text = std::fs::read_to_string(&path).on(path.display())?;
        text.trim()
            .parse()
            .map_err(|error: std::net::AddrParseError| Error::Corrupt(error.to_string()))
    }

    /// Where the workspace's node or halo answers, or will: as its run wrote, else the address its settings keep, as of
    /// one that waits for its founding or has not come up yet. None where neither says.
    pub fn address(&self) -> Result<Option<SocketAddr>> {
        match self.http() {
            Ok(answered) => Ok(Some(answered)),
            Err(_) => Ok(self.settings()?.http.map(Place::at)),
        }
    }

    pub fn write_http(&self, address: SocketAddr) -> Result<()> {
        whole::replace(&self.dir.join(HTTP), address.to_string().as_bytes())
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
        whole::replace(&self.dir.join(SOURCE), base.as_bytes())
    }

    /// The coordinators this workspace's network listed when it last read them, for a sync that
    /// starts with no state to read them from.
    pub fn listed_coordinators(&self) -> Result<Coordinators> {
        self.kept_coordinators(LISTED)
    }

    pub fn write_listed_coordinators(&self, listed: &Coordinators) -> Result<()> {
        self.keep_coordinators(LISTED, listed)
    }

    /// The coordinators this workspace's node told of its network, each until it said that it forgot
    /// it: whoever takes the network's choice back has them all to tell, listed still or not.
    pub fn told_coordinators(&self) -> Result<Coordinators> {
        self.kept_coordinators(TOLD)
    }

    pub fn write_told_coordinators(&self, told: &Coordinators) -> Result<()> {
        self.keep_coordinators(TOLD, told)
    }

    fn kept_coordinators(&self, name: &str) -> Result<Coordinators> {
        let kept = self.kept_record::<Listed>(name)?;
        Ok(kept.map(Coordinators::from).unwrap_or_default())
    }

    fn keep_coordinators(&self, name: &str, coordinators: &Coordinators) -> Result<()> {
        let held = self.kept_coordinators(name);
        let unmoved = held.is_ok_and(|held| held == *coordinators);
        match unmoved {
            true => Ok(()),
            false => self.write_record(name, &Listed::from(coordinators)),
        }
    }

    pub fn settings_file(&self) -> PathBuf {
        self.dir.join(NODE)
    }

    pub fn settings(&self) -> Result<Settings> {
        Settings::parse(&self.settings_text()?).map_err(|reason| self.refused_settings(reason))
    }

    pub fn coordinators(&self) -> Result<Option<Coordinators>> {
        coordinators_in(&self.dir)
    }

    fn read_record<T: Stored>(&self, name: &str) -> Result<T> {
        let path = self.dir.join(name);
        let bytes = std::fs::read(&path).on(path.display())?;
        read(&bytes)
    }

    fn kept_record<T: Stored>(&self, name: &str) -> Result<Option<T>> {
        let path = self.dir.join(name);
        match std::fs::read(&path) {
            Ok(bytes) => read(&bytes).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(Error::io(path.display(), error)),
        }
    }

    fn write_record<T: Stored>(&self, name: &str, record: &T) -> Result<()> {
        std::fs::create_dir_all(&self.dir).on(self.dir.display())?;
        whole::replace(&self.dir.join(name), &stored::encode(record))
    }
}

/// What lets whoever holds it join the network `grant` names, signed by a node's key: a network takes a validator's.
pub fn invite(identity: &ed25519::PrivateKey, grant: Grant) -> Invite {
    let signature = identity.sign(INVITE_NAMESPACE, &grant.preimage());
    Invite {
        issuer: identity.public_key().as_ref().to_vec(),
        grant,
        signature: signature.as_ref().to_vec(),
    }
}

fn read<T: Stored>(bytes: &[u8]) -> Result<T> {
    stored::decode(bytes).map_err(|unread| Error::Corrupt(unread.to_string()))
}

/// Copies a file, or a folder of files, where there is one.
fn copied(from: &Path, to: &Path) -> Result<()> {
    let files = match std::fs::read_dir(from) {
        Ok(files) => files,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => {
            return std::fs::copy(from, to).map(drop).on(from.display());
        }
        Err(error) => return Err(Error::io(from.display(), error)),
    };
    std::fs::create_dir(to).on(to.display())?;
    for file in files {
        let name = file.on(from.display())?.file_name();
        let from = from.join(&name);
        std::fs::copy(&from, to.join(&name)).on(from.display())?;
    }
    Ok(())
}

fn removed(paths: impl Iterator<Item = PathBuf>) -> Result<()> {
    for path in paths {
        let removed = match path.is_dir() {
            true => std::fs::remove_dir_all(&path),
            false => std::fs::remove_file(&path),
        };
        match removed {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(Error::io(path.display(), error));
            }
            Err(_) | Ok(()) => {}
        }
    }
    Ok(())
}

/// The coordinators a folder's `coordinators.toml` lists; an empty file lists none.
pub fn coordinators_in(folder: &Path) -> Result<Option<Coordinators>> {
    let path = folder.join(COORDINATORS);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(path.display(), error)),
    };
    let listed = crate::config::coordinators(&text);
    listed
        .map(Some)
        .map_err(|reason| Error::Settings { path, reason })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_halo_the_network_does_not_list_has_its_settings_unread() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = super::Workspace::at(dir.path());
        assert!(!workspace.holds_a_halo_node());
        std::fs::write(dir.path().join(HALO_NODE), b"damaged").unwrap();
        assert!(workspace.listed_halo_node().is_err());
        workspace.mark_unlisted("used already").unwrap();
        assert_eq!(workspace.listed_halo_node().unwrap(), None);
        assert!(workspace.holds_a_halo_node());
    }

    #[test]
    fn a_halo_that_leaves_its_network_forgets_it_and_its_key_and_keeps_what_was_made_here() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = super::Workspace::at(dir.path());
        assert_eq!(workspace.unlisted(), None);
        workspace.mark_unlisted("used already").unwrap();
        assert_eq!(workspace.unlisted().as_deref(), Some("used already"));
        std::fs::create_dir_all(workspace.runtime_dir()).unwrap();
        std::fs::create_dir_all(dir.path().join("notes")).unwrap();
        for left in ["identity.key", "halo-node.toml", "book.json", "node.toml"] {
            std::fs::write(dir.path().join(left), b"").unwrap();
        }
        workspace.leave_as_halo_node(&["book.json"]).unwrap();
        let mut kept: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept, ["node.toml", "notes", "unlisted"]);
        workspace.leave_as_halo_node(&[]).unwrap();
    }

    use commonware_cryptography::Signer as _;
    use commonware_runtime::Runner as _;

    use super::{Coordinator, Coordinators, Descriptor, HALO_NODE, HaloNode, LISTED, Workspace};
    use crate::{CpuList, Error, Holder, LightSettings, Place, Settings};

    fn light(network: &str) -> LightSettings {
        LightSettings {
            network: network.to_owned(),
            epoch_length: 600,
            epoch: 7,
            validators: vec!["aa".repeat(32), "bb".repeat(32)],
            verify: true,
        }
    }

    #[test]
    fn a_file_that_is_not_there_is_named_in_its_failure() {
        let dir = tempfile::tempdir().unwrap();
        let missing = Workspace::at(dir.path()).http().unwrap_err().to_string();
        let named = dir.path().join("http").display().to_string();
        assert!(missing.starts_with(&named), "{missing}");
    }

    #[test]
    fn a_node_keeps_the_address_it_is_given_in_place_of_the_one_named_and_nothing_else_moves() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        assert_eq!(workspace.settings().unwrap(), Settings::default());
        let http = "127.0.0.1:62409".parse().unwrap();
        let given = "http = \"127.0.0.1:62409\"\n";
        let picked = "picked = [\"127.0.0.1:62409\"]\n";
        let log = "# mine\nlog = \"debug\"\n";
        let load = "\n[load]\nquery_fuel = 7\n";
        let written = [
            (String::new(), format!("{given}{picked}")),
            (
                format!("http = \"127.0.0.1:0\"\n{log}{load}"),
                format!("{given}{log}{picked}{load}"),
            ),
            (
                format!("http = \"127.0.0.1:8844\"\n{log}{load}"),
                format!("{given}{log}{load}"),
            ),
            (format!("{given}{log}{load}"), format!("{given}{log}{load}")),
        ];
        for (named, kept) in written {
            std::fs::write(workspace.settings_file(), named).unwrap();
            workspace.keep_http(http).unwrap();
            let read = std::fs::read_to_string(workspace.settings_file()).unwrap();
            assert_eq!(read, kept);
        }
        std::fs::write(workspace.settings_file(), format!("{log}{load}")).unwrap();
        workspace.keep_http(http).unwrap();
        let settings = workspace.settings().unwrap();
        assert_eq!(settings.http, Some(Place::Usual(http)));
        assert_eq!(settings.log.as_deref(), Some("debug"));
        assert_eq!(settings.load.query_fuel.map(u64::from), Some(7));
    }

    #[test]
    fn a_joined_halo_node_reads_back_as_written_with_its_owner() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let written = HaloNode {
            chain_id: "duckpond".to_owned(),
            peers: vec!["node.example.org:9100".to_owned()],
            owner: 15,
            accepts: Some(vec!["http".to_owned(), "submit".to_owned()]),
            opens: vec!["/private/var/folders/ab/cdef".to_owned()],
            run_cpus: Some(CpuList::parse("0").unwrap()),
            light: Some(light("duckpond")),
            invited: Some(super::Invited {
                invite: "09".repeat(32),
                proof: "07".repeat(64),
            }),
        };
        workspace.mark_unlisted("used already").unwrap();
        workspace.join_as_halo_node(&written).unwrap();
        assert_eq!(workspace.unlisted(), None);
        assert!(dir.path().join(HALO_NODE).exists());
        assert_eq!(workspace.halo_node().unwrap(), Some(written));
    }

    #[test]
    fn a_halo_node_file_another_build_wrote_reads_without_the_keys_this_one_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let text = "chain_id = \"duckpond\"\npeers = []\nowner = 15\nelsewhere = 1\n\n[light]\n\
                    network = \"duckpond\"\nepoch_length = 600\nepoch = 7\n\
                    validators = [\"aa\"]\nsources = []\nverify = false\n";
        std::fs::write(dir.path().join(HALO_NODE), text).unwrap();
        let light = workspace.halo_node().unwrap().unwrap().light.unwrap();
        assert_eq!((light.network.as_str(), light.epoch), ("duckpond", 7));
        assert_eq!(light.validators, ["aa"]);
    }

    #[test]
    fn a_halo_trusts_the_validators_of_the_network_it_joined_alone() {
        let joined = HaloNode {
            chain_id: "duckpond".to_owned(),
            peers: Vec::new(),
            owner: 15,
            accepts: None,
            opens: Vec::new(),
            run_cpus: None,
            light: Some(light("duckpond")),
            invited: None,
        };
        assert_eq!(joined.trusts(None).unwrap(), joined.light);
        let set = LightSettings {
            epoch: 9,
            ..light("duckpond")
        };
        assert_eq!(joined.trusts(Some(set.clone())).unwrap(), Some(set));
        let set_elsewhere = joined.trusts(Some(light("dachshund"))).unwrap_err();
        let said = set_elsewhere.to_string();
        assert!(said.contains("[light] in node.toml"), "{said}");
        let run_elsewhere = HaloNode {
            chain_id: "dachshund".to_owned(),
            ..joined
        };
        let said = run_elsewhere.trusts(None).unwrap_err().to_string();
        assert!(said.contains("[light] in halo-node.toml"), "{said}");
    }

    #[test]
    fn a_folder_counts_as_founded_only_once_everything_else_it_needs_is_written() {
        let descriptor = Descriptor {
            network: "duckpond".to_owned(),
            time: 1,
            block_time_ms: 1000,
        };
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let in_the_way = dir.path().join("anchor");
        std::fs::create_dir(&in_the_way).unwrap();
        let marked = workspace.mark_founded(&descriptor, Some(&descriptor));
        assert!(marked.is_err() && !workspace.joined());
        std::fs::remove_dir(&in_the_way).unwrap();
        workspace
            .mark_founded(&descriptor, Some(&descriptor))
            .unwrap();
        assert_eq!(workspace.descriptor().unwrap(), descriptor);
        assert_eq!(workspace.anchor::<Descriptor>().unwrap(), descriptor);
    }

    #[test]
    fn a_folder_no_founding_marked_is_cleared_and_keeps_its_key_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let kept = ["identity.key", "node.toml", "open-founding"];
        let left = ["anchor", "source", "coordinators", "known-network"];
        let fill = || {
            std::fs::create_dir_all(dir.path().join("state/log")).unwrap();
            for name in kept.iter().chain(&left) {
                std::fs::write(dir.path().join(name), name).unwrap();
            }
        };
        let holds = |name: &str| dir.path().join(name).exists();
        fill();
        workspace.clear_unfounded(&["state", "blobs"]).unwrap();
        assert!(!holds("state") && !left.iter().any(|name| holds(name)));
        assert!(kept.iter().all(|name| holds(name)));
        fill();
        std::fs::write(dir.path().join("network"), b"").unwrap();
        workspace.clear_unfounded(&["state", "blobs"]).unwrap();
        assert!(holds("state") && left.iter().all(|name| holds(name)));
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
        assert_eq!(Workspace::at(dir.path()).identity_path(), path);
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
        let halo = Workspace::at(home.path()).node_keys_in(keys.path()).halo();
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
        for owner in [
            super::HaloOwner::Account(7),
            super::HaloOwner::Key(vec![4; 32]),
        ] {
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
    fn a_code_an_earlier_core_left_without_its_check_is_minted_again_as_a_node_starts() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let unchecked = "AAAA-".repeat(8);
        let unchecked = node_seal::SetupCode::parse(unchecked.trim_end_matches('-')).unwrap();
        assert!(!unchecked.is_checked());
        std::fs::write(dir.path().join("setup-code"), unchecked.to_string()).unwrap();
        assert!(workspace.waiting_setup_code().unwrap() == Some(unchecked));
        let hold = workspace.hold(Holder::Start).unwrap();
        let code = workspace.starting_setup_code(&hold).unwrap();
        assert!(code.as_ref().unwrap().is_checked());
        assert!(workspace.starting_setup_code(&hold).unwrap() == code);
        assert!(workspace.waiting_setup_code().unwrap() == code);
    }

    #[test]
    fn a_trial_is_given_what_a_coordinator_keeps_and_changes_none_of_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(dir.path().join("hold"), "").unwrap();
        std::fs::write(dir.path().join("identity.key"), "key").unwrap();
        std::fs::create_dir(dir.path().join("remembered")).unwrap();
        std::fs::write(dir.path().join("remembered/7577"), "network").unwrap();
        workspace.copied_for_a_trial().unwrap();
        let copy = workspace.copied_for_a_trial().unwrap();
        let mode = std::fs::metadata(copy.dir()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let kept = |of: &Workspace, name: &str| std::fs::read_to_string(of.dir().join(name)).ok();
        assert_eq!(kept(&copy, "identity.key").as_deref(), Some("key"));
        assert_eq!(kept(&copy, "hold"), None);
        std::fs::write(copy.dir().join("remembered/7577"), "another").unwrap();
        let own = kept(&workspace, "remembered/7577");
        assert_eq!(own.as_deref(), Some("network"));
        workspace.forget_the_trial().unwrap();
        assert!(!copy.dir().exists());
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
    fn a_workspace_holds_the_coordinators_its_network_listed_last() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let none = Coordinators::default();
        assert_eq!(workspace.listed_coordinators().unwrap(), none);
        let moved = |sequence, at: &str| Coordinators {
            sequence,
            list: vec![Coordinator {
                key: vec![7; 32],
                at: at.to_owned(),
            }],
        };
        for listed in [moved(1, "a.example:9100"), moved(2, "b.example:9100"), none] {
            workspace.write_listed_coordinators(&listed).unwrap();
            assert_eq!(workspace.listed_coordinators().unwrap(), listed);
        }
        let layout_1 = concat!(
            "01000000200000000707070707070707070707070707070707070707070707070707070707070707",
            "0e000000612e6578616d706c653a393130300200000000000000",
        );
        std::fs::write(dir.path().join(LISTED), hex::decode(layout_1).unwrap()).unwrap();
        let read = workspace.listed_coordinators().unwrap();
        assert_eq!(read, moved(2, "a.example:9100"));
        std::fs::write(dir.path().join(LISTED), b"\xff").unwrap();
        assert!(workspace.listed_coordinators().is_err());
        let again = moved(3, "c.example:9100");
        workspace.write_listed_coordinators(&again).unwrap();
        assert_eq!(workspace.listed_coordinators().unwrap(), again);
        let told = moved(1, "a.example:9100");
        workspace.write_told_coordinators(&told).unwrap();
        assert_eq!(workspace.told_coordinators().unwrap(), told);
        assert_eq!(workspace.listed_coordinators().unwrap(), again);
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
