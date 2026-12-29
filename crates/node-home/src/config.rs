//! The settings a node home keeps in `node.toml`, overridden by run flags. A build reads the keys it
//! has and names the rest: the file may be of an earlier build, or of the core the network voted.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::str::FromStr;

use serde::{Deserialize, Deserializer};

use crate::cpus::CpuList;
use crate::sockets::Place;
use crate::{Error, Result};

pub const DEFAULT_HTTP: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
pub const DEFAULT_LOG: &str = "info";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Settings {
    pub listen: Option<Place>,
    pub http: Option<Place>,
    pub tls: Option<SocketAddr>,
    pub halo: Option<Place>,
    pub own_halo: Option<bool>,
    pub router_port: Option<bool>,
    pub follow_core: Option<bool>,
    pub halo_owner: Option<u64>,
    pub live: Option<SocketAddr>,
    /// The addresses of `listen`, `http` and `halo` that the node picked itself.
    #[serde(default)]
    pub picked: Vec<SocketAddr>,
    pub log: Option<String>,
    #[serde(default, deserialize_with = "cpu_list")]
    pub block_cpus: Option<CpuList>,
    #[serde(default)]
    pub load: LoadSettings,
    #[serde(default)]
    pub consensus: ConsensusSettings,
    pub light: Option<LightSettings>,
    #[serde(default)]
    pub artifact: ArtifactSettings,
    /// The settings `node.toml` names that this build does not have.
    #[serde(skip)]
    pub unread: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct LoadSettings {
    pub halo_egress: Option<u64>,
    #[serde(default, deserialize_with = "held_permits")]
    pub halo_inbound_streams: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub halo_datagrams: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub blob_serves_in_flight: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub blob_backlog: Option<NonZeroUsize>,
    pub blob_gatherers: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub live_session_inbound: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub live_session_outbound: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub live_group_queue: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub live_peer_queue: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub live_lane_per_sender: Option<NonZeroUsize>,
    pub live_linger_ms: Option<NonZeroU64>,
    #[serde(default, deserialize_with = "held_permits")]
    pub asks_at_once: Option<NonZeroUsize>,
    pub query_fuel: Option<NonZeroU64>,
    pub proven_closes: Option<NonZeroUsize>,
    pub keep_blocks_days: Option<KeepBlocks>,
}

/// How far back a node keeps the blocks of its network, where its owner said so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeepBlocks {
    All,
    Days(NonZeroU32),
}

impl KeepBlocks {
    const ALL: &str = "all";
    const TAKEN: &str = "a number of days above 0, or \"all\"";
}

impl FromStr for KeepBlocks {
    type Err = String;

    fn from_str(text: &str) -> std::result::Result<KeepBlocks, String> {
        if text == KeepBlocks::ALL {
            return Ok(KeepBlocks::All);
        }
        let days = text.parse().map(KeepBlocks::Days);
        days.map_err(|_| format!("{text:?} is not {}", KeepBlocks::TAKEN))
    }
}

impl<'de> Deserialize<'de> for KeepBlocks {
    fn deserialize<D: Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<KeepBlocks, D::Error> {
        let text = match toml::Value::deserialize(deserializer)? {
            toml::Value::String(text) => text,
            other => other.to_string(),
        };
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ConsensusSettings {
    pub leader_timeout_ms: Option<u64>,
    pub certification_timeout_ms: Option<u64>,
    pub timeout_retry_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LightSettings {
    pub network: String,
    pub epoch_length: u64,
    pub epoch: u64,
    pub validators: Vec<String>,
    #[serde(default)]
    pub verify: bool,
}

impl LightSettings {
    pub(crate) fn text(&self) -> String {
        let quoted = |text: &str| toml::Value::String(text.to_owned());
        let listed =
            |texts: &[String]| toml::Value::Array(texts.iter().map(|t| quoted(t)).collect());
        format!(
            "\n[light]\nnetwork = {}\nepoch_length = {}\nepoch = {}\nvalidators = {}\nverify = {}\n",
            quoted(&self.network),
            self.epoch_length,
            self.epoch,
            listed(&self.validators),
            self.verify,
        )
    }
}

/// The artifact origin whose loader the node serves and the page origins that loader takes messages from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct ArtifactSettings {
    pub origin: Option<String>,
    #[serde(default)]
    pub pages: Vec<String>,
}

pub fn permits(count: NonZeroUsize) -> Result<NonZeroUsize> {
    let most = tokio::sync::Semaphore::MAX_PERMITS;
    let held = count.get() <= most;
    if !held {
        return Err(Error::PastPermits { count, most });
    }
    Ok(count)
}

fn held_permits<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<NonZeroUsize>, D::Error> {
    let count = NonZeroUsize::deserialize(deserializer)?;
    permits(count).map(Some).map_err(serde::de::Error::custom)
}

pub(crate) fn cpu_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<CpuList>, D::Error> {
    let text = String::deserialize(deserializer)?;
    CpuList::parse(&text)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

impl Settings {
    pub fn parse(text: &str) -> std::result::Result<Settings, String> {
        let mut unread = Vec::new();
        let read = serde_ignored::deserialize(toml::Deserializer::new(text), |path| {
            unread.push(path.to_string().replace("?.", ""));
        });
        let settings: Settings = read.map_err(|error| refusal(text, &error))?;
        let known = |place: Option<Place>| Some(place?.among(&settings.picked));
        Ok(Settings {
            listen: known(settings.listen),
            http: known(settings.http),
            halo: known(settings.halo),
            unread,
            ..settings
        })
    }

    /// Whether what runs here becomes the core its network's vote names, or stays the file it was started as.
    pub fn follows_the_core(&self) -> bool {
        self.follow_core.unwrap_or(true)
    }

    pub fn over(self, under: Settings) -> Settings {
        Settings {
            listen: self.listen.or(under.listen),
            http: self.http.or(under.http),
            tls: self.tls.or(under.tls),
            halo: self.halo.or(under.halo),
            own_halo: self.own_halo.or(under.own_halo),
            router_port: self.router_port.or(under.router_port),
            follow_core: self.follow_core.or(under.follow_core),
            halo_owner: self.halo_owner.or(under.halo_owner),
            live: self.live.or(under.live),
            picked: [self.picked, under.picked].concat(),
            log: self.log.or(under.log),
            block_cpus: self.block_cpus.or(under.block_cpus),
            load: self.load.over(under.load),
            consensus: self.consensus.over(under.consensus),
            light: self.light.or(under.light),
            artifact: self.artifact.over(under.artifact),
            unread: [self.unread, under.unread].concat(),
        }
    }
}

impl ArtifactSettings {
    pub(crate) fn over(self, under: ArtifactSettings) -> ArtifactSettings {
        let pages = match self.pages.is_empty() {
            true => under.pages,
            false => self.pages,
        };
        ArtifactSettings {
            origin: self.origin.or(under.origin),
            pages,
        }
    }
}

impl LoadSettings {
    fn over(self, under: LoadSettings) -> LoadSettings {
        LoadSettings {
            halo_egress: self.halo_egress.or(under.halo_egress),
            halo_inbound_streams: self.halo_inbound_streams.or(under.halo_inbound_streams),
            halo_datagrams: self.halo_datagrams.or(under.halo_datagrams),
            blob_serves_in_flight: self.blob_serves_in_flight.or(under.blob_serves_in_flight),
            blob_backlog: self.blob_backlog.or(under.blob_backlog),
            blob_gatherers: self.blob_gatherers.or(under.blob_gatherers),
            live_session_inbound: self.live_session_inbound.or(under.live_session_inbound),
            live_session_outbound: self.live_session_outbound.or(under.live_session_outbound),
            live_group_queue: self.live_group_queue.or(under.live_group_queue),
            live_peer_queue: self.live_peer_queue.or(under.live_peer_queue),
            live_lane_per_sender: self.live_lane_per_sender.or(under.live_lane_per_sender),
            live_linger_ms: self.live_linger_ms.or(under.live_linger_ms),
            asks_at_once: self.asks_at_once.or(under.asks_at_once),
            query_fuel: self.query_fuel.or(under.query_fuel),
            proven_closes: self.proven_closes.or(under.proven_closes),
            keep_blocks_days: self.keep_blocks_days.or(under.keep_blocks_days),
        }
    }
}

impl ConsensusSettings {
    fn over(self, under: ConsensusSettings) -> ConsensusSettings {
        ConsensusSettings {
            leader_timeout_ms: self.leader_timeout_ms.or(under.leader_timeout_ms),
            certification_timeout_ms: self
                .certification_timeout_ms
                .or(under.certification_timeout_ms),
            timeout_retry_ms: self.timeout_retry_ms.or(under.timeout_retry_ms),
        }
    }
}

#[derive(Deserialize)]
struct CoordinatorsFile {
    #[serde(default)]
    sequence: u64,
    #[serde(default)]
    list: Vec<CoordinatorEntry>,
}

#[derive(Deserialize)]
struct CoordinatorEntry {
    key: String,
    at: String,
}

pub fn coordinators(text: &str) -> std::result::Result<abi::role::halo::Coordinators, String> {
    let file: CoordinatorsFile = toml::from_str(text).map_err(|error| refusal(text, &error))?;
    let list = file
        .list
        .into_iter()
        .map(|entry| {
            let key = hex::decode(&entry.key)
                .map_err(|error| format!("coordinator key {}: {error}", entry.key))?;
            Ok(abi::role::halo::Coordinator { key, at: entry.at })
        })
        .collect::<std::result::Result<Vec<_>, String>>()?;
    Ok(abi::role::halo::Coordinators {
        sequence: file.sequence,
        list,
    })
}

fn refusal(text: &str, error: &toml::de::Error) -> String {
    let Some(span) = error.span() else {
        return error.message().to_string();
    };
    let line = text[..span.start].matches('\n').count() + 1;
    format!("line {line}: {}", error.message())
}

#[cfg(test)]
mod tests;
