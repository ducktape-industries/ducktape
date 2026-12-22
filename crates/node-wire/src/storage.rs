//! Node-local storage as one read observes it: the filesystem, the workspace's entries, the blob
//! log and a page of state namespaces; and the blobs the state names, by holder.
use borsh::{BorshDeserialize, BorshSerialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Ask {
    pub namespace_after: Option<String>,
    pub namespace_limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Page {
    pub node_key: Vec<u8>,
    pub observed_at_ms: u64,
    pub tip_height: u64,
    pub disk: Option<Disk>,
    pub workspace: Vec<WorkspaceEntry>,
    pub blobs: BlobLog,
    pub namespaces: NamespacePage,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Disk {
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct WorkspaceEntry {
    pub name: String,
    pub allocated_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BlobLog {
    pub segments: u64,
    pub segment_bytes: u64,
    pub live_bytes: u64,
    pub dead_bytes: u64,
    pub records: u64,
    pub framed_files: u64,
    pub framed_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Namespace {
    pub namespace: String,
    pub programs: Vec<String>,
    pub keys: u64,
    pub key_bytes: u64,
    pub value_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct NamespacePage {
    pub total: u64,
    pub rows: Vec<Namespace>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HoldingsAsk {
    pub after: Option<HoldingKey>,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, BorshSerialize, BorshDeserialize)]
pub struct HoldingKey {
    pub holder: Option<String>,
    pub kind: String,
    pub alone: bool,
    pub on_lines: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Holding {
    pub key: HoldingKey,
    pub blobs: u64,
    pub bytes: u64,
    pub sole_blobs: u64,
    pub sole_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct HoldingsPage {
    pub node_key: Vec<u8>,
    pub observed_at_ms: u64,
    pub tip_height: u64,
    pub named_blobs: u64,
    pub named_bytes: u64,
    pub absent_blobs: u64,
    pub groups: u64,
    pub rows: Vec<Holding>,
    pub next: Option<HoldingKey>,
}
