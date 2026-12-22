//! Current node-local traffic observations, with explicit lifetimes and independent cursors.
use borsh::{BorshDeserialize, BorshSerialize};

use super::PeerStatus;

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Ask {
    pub halo_after: Option<HaloKey>,
    pub halo_limit: u32,
    pub peer_after: Option<Vec<u8>>,
    pub peer_limit: u32,
    pub egress_after: Option<String>,
    pub egress_limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Page {
    pub node_key: Vec<u8>,
    pub observed_at_ms: u64,
    pub node_started_at_ms: u64,
    pub node_started_at_height: u64,
    pub tip_height: u64,
    pub halo: HaloPage,
    pub peers: PeerPage,
    pub blobs: BlobTransfers,
    pub http: HttpCounts,
    pub egress: EgressPage,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HaloKey {
    pub lane: String,
    pub peer: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HaloRow {
    pub key: HaloKey,
    pub counts: HaloCounts,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HaloPage {
    pub total: HaloCounts,
    pub rows: Vec<HaloRow>,
    pub next: Option<HaloKey>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum PeerPath {
    Direct,
    Relayed,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Peer {
    pub status: PeerStatus,
    pub local: bool,
    pub paths: Option<Vec<PeerPath>>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct PeerPage {
    pub total: u64,
    pub rows: Vec<Peer>,
    pub next: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BlobTransfers {
    pub fetching: TransferCounts,
    pub serving: TransferCounts,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EgressRow {
    pub service: String,
    pub counts: EgressCounts,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EgressPage {
    pub total: EgressCounts,
    pub rows: Vec<EgressRow>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HaloCounts {
    pub bytes_received: u64,
    pub bytes_sent: u64,
    pub streams_opened: u64,
    pub streams_active: u64,
    pub datagrams_received: u64,
    pub datagrams_sent: u64,
    pub open_failures: u64,
    pub read_failures: u64,
    pub write_failures: u64,
    pub datagram_failures: u64,
    pub datagrams_dropped: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct TransferCounts {
    pub started: u64,
    pub in_flight: u64,
    pub completed: u64,
    pub unserved: u64,
    pub failed: u64,
    pub superseded: u64,
    pub cancelled: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HttpCounts {
    pub requests: u64,
    pub in_flight: u64,
    pub response_heads: u64,
    pub client_errors: u64,
    pub server_errors: u64,
    pub completed: u64,
    pub body_errors: u64,
    pub cancelled: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EgressCounts {
    pub requests: u64,
    pub in_flight: u64,
    pub response_heads: u64,
    pub completed: u64,
    pub failed: u64,
    pub cancelled: u64,
    pub client_errors: u64,
    pub server_errors: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
}
