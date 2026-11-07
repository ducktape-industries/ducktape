//! The settings a node home keeps in `node.toml`, overridden by run flags.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::num::{NonZeroU64, NonZeroUsize};

use serde::{Deserialize, Deserializer};

use crate::cpus::CpuList;
use crate::{Error, Result};

pub const DEFAULT_HTTP: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
pub const DEFAULT_LOG: &str = "info";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub listen: Option<SocketAddr>,
    pub http: Option<SocketAddr>,
    pub tls: Option<SocketAddr>,
    pub halo: Option<SocketAddr>,
    pub live: Option<SocketAddr>,
    pub log: Option<String>,
    #[serde(default, deserialize_with = "cpu_list")]
    pub block_cpus: Option<CpuList>,
    #[serde(default)]
    pub load: LoadSettings,
    #[serde(default)]
    pub consensus: ConsensusSettings,
    pub machine: Option<MachineSettings>,
    pub light: Option<LightSettings>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub live_lane_backlog: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub live_lane_per_sender: Option<NonZeroUsize>,
    pub live_linger_ms: Option<NonZeroU64>,
    #[serde(default, deserialize_with = "held_permits")]
    pub egress_lane_backlog: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub forward_lane_backlog: Option<NonZeroUsize>,
    #[serde(default, deserialize_with = "held_permits")]
    pub state_lane_backlog: Option<NonZeroUsize>,
    pub query_fuel: Option<NonZeroU64>,
    pub proven_closes: Option<NonZeroUsize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsensusSettings {
    pub leader_timeout_ms: Option<u64>,
    pub certification_timeout_ms: Option<u64>,
    pub timeout_retry_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineSettings {
    #[serde(default, deserialize_with = "cpu_list")]
    pub cpus: Option<CpuList>,
    pub nice: Option<i32>,
    #[serde(default, deserialize_with = "memory")]
    pub memory: Option<u64>,
    pub work: Option<std::path::PathBuf>,
    pub secret: Option<std::path::PathBuf>,
    pub bwrap: Option<std::path::PathBuf>,
    pub pasta: Option<std::path::PathBuf>,
    #[serde(default)]
    pub machines: Vec<MachineEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightSettings {
    pub network: String,
    pub epoch_length: u64,
    pub epoch: u64,
    pub validators: Vec<String>,
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineEntry {
    pub name: String,
    #[serde(default)]
    pub labels: Vec<String>,
    pub capacity: u64,
    pub serves: Option<u64>,
    pub service: String,
    pub listen: std::net::SocketAddr,
    pub read: Vec<std::path::PathBuf>,
    pub connect: Option<Vec<u16>>,
    pub cache: Option<std::path::PathBuf>,
    #[serde(default, deserialize_with = "memory")]
    pub cache_bound: Option<u64>,
    #[serde(default)]
    pub toolchains: std::collections::BTreeMap<String, std::path::PathBuf>,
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

fn cpu_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<CpuList>, D::Error> {
    let text = String::deserialize(deserializer)?;
    CpuList::parse(&text)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Quantity {
    Bytes(u64),
    Text(String),
}

fn memory<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<u64>, D::Error> {
    let text = match Quantity::deserialize(deserializer)? {
        Quantity::Bytes(bytes) => return Ok(Some(bytes)),
        Quantity::Text(text) => text,
    };
    memory_quantity(&text).map(Some).ok_or_else(|| {
        serde::de::Error::custom(format!(
            "{text:?} is no memory quantity such as 32Gi, 512Mi or 1G"
        ))
    })
}

pub fn memory_quantity(quantity: &str) -> Option<u64> {
    const UNITS: [(&str, u64); 12] = [
        ("Ki", 1 << 10),
        ("Mi", 1 << 20),
        ("Gi", 1 << 30),
        ("Ti", 1 << 40),
        ("Pi", 1 << 50),
        ("Ei", 1 << 60),
        ("k", 1_000),
        ("M", 1_000_000),
        ("G", 1_000_000_000),
        ("T", 1_000_000_000_000),
        ("P", 1_000_000_000_000_000),
        ("E", 1_000_000_000_000_000_000),
    ];
    let (number, unit) = UNITS
        .iter()
        .find_map(|(suffix, unit)| quantity.strip_suffix(suffix).map(|number| (number, *unit)))
        .unwrap_or((quantity, 1));
    let bytes = u128::from(thousandths(number)?) * u128::from(unit) / 1000;
    u64::try_from(bytes).ok()
}

fn thousandths(number: &str) -> Option<u64> {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let (whole, fraction) = number.split_once('.').unwrap_or((number, "0"));
    let decimal = digits(whole) && digits(fraction) && fraction.len() <= 3;
    if !decimal {
        return None;
    }
    let whole: u64 = whole.parse().ok()?;
    let fraction: u64 = format!("{fraction:0<3}").parse().ok()?;
    whole.checked_mul(1000)?.checked_add(fraction)
}

impl Settings {
    pub fn parse(text: &str) -> std::result::Result<Settings, String> {
        toml::from_str(text).map_err(|error| refusal(text, &error))
    }

    pub fn over(self, under: Settings) -> Settings {
        Settings {
            listen: self.listen.or(under.listen),
            http: self.http.or(under.http),
            tls: self.tls.or(under.tls),
            halo: self.halo.or(under.halo),
            live: self.live.or(under.live),
            log: self.log.or(under.log),
            block_cpus: self.block_cpus.or(under.block_cpus),
            load: self.load.over(under.load),
            consensus: self.consensus.over(under.consensus),
            machine: self.machine.or(under.machine),
            light: self.light.or(under.light),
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
            live_lane_backlog: self.live_lane_backlog.or(under.live_lane_backlog),
            live_lane_per_sender: self.live_lane_per_sender.or(under.live_lane_per_sender),
            live_linger_ms: self.live_linger_ms.or(under.live_linger_ms),
            egress_lane_backlog: self.egress_lane_backlog.or(under.egress_lane_backlog),
            forward_lane_backlog: self.forward_lane_backlog.or(under.forward_lane_backlog),
            state_lane_backlog: self.state_lane_backlog.or(under.state_lane_backlog),
            query_fuel: self.query_fuel.or(under.query_fuel),
            proven_closes: self.proven_closes.or(under.proven_closes),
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

fn refusal(text: &str, error: &toml::de::Error) -> String {
    let Some(span) = error.span() else {
        return error.message().to_string();
    };
    let line = text[..span.start].matches('\n').count() + 1;
    format!("line {line}: {}", error.message())
}
