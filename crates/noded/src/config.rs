//! The node's settings resolved into what `run` starts with.

use std::time::Duration;

use consensus::Timeouts;

use crate::OwnHalo;
use crate::run::{HaloConfig, Listen, LoadConfig};
use crate::{Error, Result, Workspace};

pub use node_home::{
    ArtifactSettings, ConsensusSettings, CpuList, DEFAULT_HTTP, DEFAULT_LOG, LightSettings,
    LoadSettings, Settings, permits,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeConfig {
    pub listen: Listen,
    pub log: String,
    pub halo: HaloConfig,
    pub load: LoadConfig,
    pub timeouts: Timeouts,
    pub block_cpus: Option<CpuList>,
    pub unread: Vec<String>,
}

pub trait Resolve {
    fn resolve(self) -> Result<NodeConfig>;
}

impl Resolve for Settings {
    fn resolve(self) -> Result<NodeConfig> {
        let p2p = self.listen.ok_or(Error::NoListen)?;
        let halo = self.halo.ok_or(Error::NoHalo)?;
        let timeouts = timeouts(self.consensus).sound()?;
        let default = HaloConfig::default();
        Ok(NodeConfig {
            listen: Listen {
                p2p,
                http: self.http.unwrap_or(DEFAULT_HTTP),
                tls: self.tls,
                halo,
                live: self.live,
            },
            log: self.log.unwrap_or_else(|| DEFAULT_LOG.to_string()),
            halo: HaloConfig {
                own: OwnHalo::of(self.own_halo, self.halo_owner),
                router_port: self.router_port.unwrap_or(default.router_port),
                ..halo_config(self.load)
            },
            load: load_config(self.load),
            timeouts,
            block_cpus: self.block_cpus,
            unread: self.unread,
        })
    }
}

impl NodeConfig {
    pub fn load(workspace: &Workspace, flags: Settings) -> Result<NodeConfig> {
        let file = workspace.settings()?;
        flags.over(file).resolve()
    }
}

fn halo_config(load: LoadSettings) -> HaloConfig {
    let default = HaloConfig::default();
    HaloConfig {
        egress_bytes_per_sec: load.halo_egress.or(default.egress_bytes_per_sec),
        inbound_streams: load.halo_inbound_streams.unwrap_or(default.inbound_streams),
        datagrams: load.halo_datagrams.unwrap_or(default.datagrams),
        ..default
    }
}

fn load_config(load: LoadSettings) -> LoadConfig {
    let default = LoadConfig::default();
    LoadConfig {
        blob_backlog: load.blob_backlog.unwrap_or(default.blob_backlog),
        blob_serves_in_flight: load
            .blob_serves_in_flight
            .unwrap_or(default.blob_serves_in_flight),
        blob_gatherers: load.blob_gatherers.unwrap_or(default.blob_gatherers),
        live_session_inbound: load
            .live_session_inbound
            .unwrap_or(default.live_session_inbound),
        live_session_outbound: load
            .live_session_outbound
            .unwrap_or(default.live_session_outbound),
        live_group_queue: load.live_group_queue.unwrap_or(default.live_group_queue),
        live_peer_queue: load.live_peer_queue.unwrap_or(default.live_peer_queue),
        live_lane_backlog: load.live_lane_backlog.unwrap_or(default.live_lane_backlog),
        live_lane_per_sender: load
            .live_lane_per_sender
            .unwrap_or(default.live_lane_per_sender),
        live_linger: load
            .live_linger_ms
            .map_or(default.live_linger, |ms| Duration::from_millis(ms.get())),
        halo_lane_backlog: load.halo_lane_backlog.unwrap_or(default.halo_lane_backlog),
        rpc_cpus: None,
        asks_at_once: load.asks_at_once,
        query_fuel: load.query_fuel,
        proven_closes: load.proven_closes.unwrap_or(default.proven_closes),
        prepares: None,
    }
}

fn timeouts(consensus: ConsensusSettings) -> Timeouts {
    Timeouts {
        leader: consensus.leader_timeout_ms.map(Duration::from_millis),
        certification: consensus
            .certification_timeout_ms
            .map(Duration::from_millis),
        retry: consensus.timeout_retry_ms.map(Duration::from_millis),
    }
}

#[cfg(test)]
mod tests;
