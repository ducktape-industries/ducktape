//! The node's settings resolved against its network descriptor into what `run` starts with.

use std::time::Duration;

use consensus::{Cadence, Timeouts};

use crate::home::DescriptorChain as _;
use crate::mesh;
use crate::run::{HaloConfig, Listen, LoadConfig};
use crate::{Descriptor, Error, Result, Workspace};

pub use node_home::{
    ConsensusSettings, CpuList, DEFAULT_HTTP, DEFAULT_LOG, LightSettings, LoadSettings,
    MachineEntry, MachineSettings, Settings, memory_quantity, permits,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeConfig {
    pub listen: Listen,
    pub log: String,
    pub halo: HaloConfig,
    pub load: LoadConfig,
    pub cadence: Cadence,
    pub block_cpus: Option<CpuList>,
}

pub trait Resolve {
    fn resolve(self, descriptor: &Descriptor) -> Result<NodeConfig>;
}

impl Resolve for Settings {
    fn resolve(self, descriptor: &Descriptor) -> Result<NodeConfig> {
        let p2p = self.listen.ok_or(Error::NoListen)?;
        let halo = self.halo.ok_or(Error::NoHalo)?;
        let cadence = descriptor.cadence(timeouts(self.consensus))?;
        Ok(NodeConfig {
            listen: Listen {
                p2p,
                http: self.http.unwrap_or(DEFAULT_HTTP),
                tls: self.tls,
                halo,
                live: self.live,
            },
            log: self.log.unwrap_or_else(|| DEFAULT_LOG.to_string()),
            halo: halo_config(self.load),
            load: load_config(self.load),
            cadence,
            block_cpus: self.block_cpus,
        })
    }
}

impl NodeConfig {
    pub fn load(workspace: &Workspace, flags: Settings) -> Result<NodeConfig> {
        let file = workspace.settings()?;
        let descriptor = workspace.descriptor()?;
        flags.over(file).resolve(&descriptor)
    }

    pub fn link_timeout(&self) -> Duration {
        mesh::link_timeout(self.cadence)
    }
}

fn halo_config(load: LoadSettings) -> HaloConfig {
    let default = HaloConfig::default();
    HaloConfig {
        egress_bytes_per_sec: load.halo_egress.or(default.egress_bytes_per_sec),
        inbound_streams: load.halo_inbound_streams.unwrap_or(default.inbound_streams),
        datagrams: load.halo_datagrams.unwrap_or(default.datagrams),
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
        egress_lane_backlog: load
            .egress_lane_backlog
            .unwrap_or(default.egress_lane_backlog),
        forward_lane_backlog: load
            .forward_lane_backlog
            .unwrap_or(default.forward_lane_backlog),
        state_lane_backlog: load
            .state_lane_backlog
            .unwrap_or(default.state_lane_backlog),
        rpc_cpus: None,
        rpc_blocking_threads: None,
        query_fuel: load.query_fuel,
        proven_closes: load.proven_closes.unwrap_or(default.proven_closes),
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
