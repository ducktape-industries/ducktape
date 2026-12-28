//! Node-local storage as one read observes it: the filesystem, the workspace's entries, the blob
//! log and a page of state namespaces; and the blobs the state names, by holder.
use abi::open::Later;
use borsh::{BorshDeserialize, BorshSerialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Ask {
    pub namespace_after: Option<String>,
    pub namespace_limit: u32,
    /// A reader that has the workspace's bytes says so, and none come: the node counts them file by
    /// file, so what they cost grows with its history.
    pub without_workspace: Later<bool>,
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
