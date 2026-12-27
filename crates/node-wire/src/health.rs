//! What `/v1/health` answers, in JSON: whether the chain is slow and why. A field added since the
//! first node that answered it is read as its default, so a client reads the nodes before it.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub network: String,
    pub contract: u32,
    pub build: Build,
    pub now_ms: u64,
    pub block_time_ms: u64,
    pub epoch_length: u64,
    pub tip: Tipped,
    pub rate: Rate,
    pub slow: Vec<Slow>,
    #[serde(default)]
    pub programs: Vec<Spent>,
    pub remembered: Remembered,
    /// Every block the node applied since it started (`build.started_at`), slow or not.
    #[serde(default)]
    pub applied: Applied,
    /// The queries it answered off the chain since then, by program, most fuel first.
    #[serde(default)]
    pub queried: Vec<Queried>,
    pub members: Vec<Member>,
    #[serde(default)]
    pub halo: Vec<HaloLinked>,
    pub roles: BTreeMap<String, String>,
    #[serde(default)]
    pub blob_store: BlobStore,
    #[serde(default)]
    pub requests: Vec<Requests>,
    pub activity: Option<Activity>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub error: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Build {
    pub commit: Option<String>,
    pub started_ms: u64,
    pub started_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tipped {
    pub height: u64,
    pub time_ms: u64,
    pub age_ms: u64,
    pub epoch: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub since: u64,
    pub blocks: u64,
    pub seconds: f64,
    pub blocks_per_s: Option<f64>,
    pub floor: f64,
    pub below_floor: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slow {
    pub height: u64,
    pub total_ms: u64,
    pub behind_ms: u64,
    pub commands: u64,
    pub commands_ms: u64,
    pub executing_ms: u64,
    pub committing_ms: u64,
    #[serde(default)]
    pub releasing_ms: u64,
    pub verifying_ms: u64,
    pub publishing_ms: u64,
    pub recording_ms: u64,
    pub proposer_ms: u64,
    pub history_ms: u64,
    pub receipting_ms: u64,
    pub seating_ms: u64,
    pub snapshot_ms: u64,
    pub slowest: Option<Slowest>,
    pub commit_step: Option<Step>,
    pub execute_step: Option<Step>,
    pub scheduled: Option<Scheduled>,
    #[serde(default)]
    pub inside: Inside,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Slowest {
    pub ms: u64,
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub position: u32,
    pub tx: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub step: String,
    #[serde(serialize_with = "shown_if_named")]
    pub program: Option<String>,
    pub ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scheduled {
    pub entry: u64,
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inside {
    #[serde(serialize_with = "shown_if_named")]
    pub program: Option<String>,
    pub program_ms: u64,
    pub programs_ms: u64,
    pub state_ms: u64,
    pub blobs_ms: u64,
    pub queries_ms: u64,
    pub loading_ms: u64,
    pub parking_ms: u64,
}

/// One program's time inside the slow blocks answered: its own, and its waits while it ran.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub own_ms: u64,
    pub state_ms: u64,
    pub blobs_ms: u64,
    pub queries_ms: u64,
    pub loading_ms: u64,
    pub parking_ms: u64,
}

/// What blocks spent in microseconds, whole and by program, most time first. A reader who wants a
/// stretch of them takes one answer from another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub blocks: u64,
    pub total_us: u64,
    pub executing_us: u64,
    pub committing_us: u64,
    pub programs: Vec<Ran>,
}

/// One program's runs in those blocks: their own time, and their waits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub runs: u64,
    pub own_us: u64,
    pub state_us: u64,
    pub blobs_us: u64,
    pub queries_us: u64,
    pub loading_us: u64,
    pub parking_us: u64,
}

/// One program's queries: how many, how many ran out of fuel, and the fuel they burned.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queried {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub queries: u64,
    pub ran_out: u64,
    pub fuel: u64,
    pub most_fuel: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remembered {
    pub blocks: u64,
    pub from: Option<u64>,
    pub by_program: Vec<ByProgram>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByProgram {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub blocks: u64,
    #[serde(default)]
    pub max_ms: u64,
    #[serde(default)]
    pub sum_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub key: String,
    pub signed: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HaloLinked {
    pub key: String,
    pub member: bool,
    pub path: String,
    pub since_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobStore {
    pub segments: u64,
    pub segment_bytes: u64,
    pub live_bytes: u64,
    pub dead_bytes: u64,
    pub records: u64,
    pub framed_files: u64,
    pub framed_bytes: u64,
    #[serde(default)]
    pub released_bytes: u64,
    #[serde(default)]
    pub held_from: Option<u64>,
}

/// The requests of one route the node is answering, asked by one halo over its link or by all others.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requests {
    pub route: String,
    pub halo: Option<String>,
    pub open: u64,
    pub oldest_began_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Activity {
    Opening,
    Open { from: u64, height: u64 },
    Failed { why: String },
}

fn shown<S: Serializer>(program: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(abi::shown_name(program))
}

fn shown_if_named<S: Serializer>(
    program: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match program {
        Some(program) => serializer.serialize_some(abi::shown_name(program)),
        None => serializer.serialize_none(),
    }
}
