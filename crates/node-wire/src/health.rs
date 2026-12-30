//! What `/v1/health` answers, in JSON: whether the chain is slow and why. A field added since the
//! first node that answered it is read as its default, so a client reads the nodes before it.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize, Serializer};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Health {
    pub network: String,
    /// The key of the node that answers, for whoever asks through a halo that is linked with several.
    #[serde(default)]
    pub node: String,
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
    #[serde(default)]
    pub frames: Vec<Framed>,
    pub remembered: Remembered,
    /// Every block the node applied since it started (`build.started_at`), slow or not.
    #[serde(default)]
    pub applied: Applied,
    /// The queries it answered off the chain since then, by program, most fuel first.
    #[serde(default)]
    pub queried: Vec<Queried>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queries: Option<Vec<Answered>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routes: Option<Vec<Served>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<Vec<Stored>>,
    /// The most memory one run of each program held since then, most first.
    #[serde(default)]
    pub memory: Vec<Held>,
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
    #[serde(default)]
    pub instances_ms: u64,
}

/// One program's time inside the slow blocks answered: its own, making and dropping the instances it
/// ran in, and its waits while it ran.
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
    #[serde(default)]
    pub instances_ms: u64,
}

/// What blocks spent in microseconds, whole and by program, most time first. A reader who wants a
/// stretch of them takes one answer from another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Applied {
    pub blocks: u64,
    pub total_us: u64,
    pub executing_us: u64,
    pub committing_us: u64,
    /// How many blocks took how long, whole: `abi::spread`'s buckets, each with its count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spread: Vec<(u16, u64)>,
    #[serde(default)]
    pub steps: Vec<Stepped>,
    pub programs: Vec<Ran>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counted: Option<Counted>,
}

/// A part of those blocks. The parts within one thing add up to it, save what it did between them;
/// `block` is the whole.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stepped {
    pub within: String,
    pub step: String,
    pub us: u64,
}

/// One program's runs in those blocks: their own time, making and dropping the instances they ran in,
/// and their waits.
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
    #[serde(default)]
    pub instances_us: u64,
}

/// A program and what it was called for. An op or a query has the name the program's code gives it,
/// or its tag as `#7` where the code gives none; `kernel` is what the kernel calls programs for. No
/// program stands where none runs under the name a frame asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Kind {
    #[serde(serialize_with = "shown_if_named")]
    pub program: Option<String>,
    pub call: Call,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    #[default]
    Op,
    Query,
    Kernel,
}

/// How a frame came to a block: signed and sent, booked with the scheduler, as a hook told what the
/// block's frames did, or owed by one before it, as an answer or a reply is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Came {
    #[default]
    Sent,
    Booked,
    Hook,
    Owed,
}

/// What blocks did by kind of work, in the lists a request asked for, each whole and with its most
/// first: of every program, or of `program` alone where the request named one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counted {
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "shown_if_named"
    )]
    pub program: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<Vec<Framed>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runs: Option<Vec<Worked>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub questions: Option<Vec<Asked>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tables: Option<Vec<Table>>,
}

/// Frames of one kind, with the time of all they ran: what one leaves owed is a frame of its own.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Framed {
    pub came: Came,
    #[serde(flatten)]
    pub kind: Kind,
    pub frames: u64,
    pub us: u64,
    /// How many took how long: `abi::spread`'s buckets, each with its count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spread: Vec<(u16, u64)>,
}

/// Runs of one kind, at any depth of any frame, how many of them were refused or faulted, and the time
/// that was theirs as [`Ran`] splits it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worked {
    #[serde(flatten)]
    pub kind: Kind,
    pub runs: u64,
    #[serde(default)]
    pub refused: u64,
    pub own_us: u64,
    pub state_us: u64,
    pub blobs_us: u64,
    pub queries_us: u64,
    pub loading_us: u64,
    pub parking_us: u64,
    pub instances_us: u64,
    /// How many took how long, all of that together: `abi::spread`'s buckets, each with its count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spread: Vec<(u16, u64)>,
}

/// One question and the program it was asked by, none where the kernel asked between runs. Of its
/// askings `again` were answered with what the block kept, and `anew` had been asked before in the
/// block but were run again, since what the answer stood on had moved. `us` is their whole time.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    #[serde(serialize_with = "shown_if_named")]
    pub by: Option<String>,
    #[serde(flatten)]
    pub kind: Kind,
    pub asked: u64,
    pub again: u64,
    pub anew: u64,
    pub us: u64,
    /// How many took how long: `abi::spread`'s buckets, each with its count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spread: Vec<(u16, u64)>,
}

/// One table by the prefix the program's code declares, none for the rows under no declared one: the
/// keys and scans the program asked for, whoever had them, and the rows its blocks left written, of
/// which `added` were not there before, or deleted, with the bytes of their keys and values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub table: Option<String>,
    pub gets: u64,
    pub scans: u64,
    pub scanned: u64,
    pub written: u64,
    #[serde(default)]
    pub added: u64,
    pub deleted: u64,
    pub bytes: u64,
}

/// How many rows a program keeps, and the bytes of their keys and values.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stored {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub rows: u64,
    pub bytes: u64,
}

/// The most bytes one run of a program held, its tables with its memory: in a block, in a query a
/// client or the node asked, or in one a program asked through `$reads`. A network's memory limit
/// holds each of these runs alone.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    #[serde(serialize_with = "shown")]
    pub program: String,
    pub most_bytes: u64,
}

/// One kind of query the node ran apart from its blocks, by who asked it and how: how many, how many
/// ran out of fuel, the fuel and the time they took, and the most that one did.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    pub by: By,
    pub way: Way,
    #[serde(flatten)]
    pub kind: Kind,
    pub queries: u64,
    pub ran_out: u64,
    pub fuel: u64,
    pub most_fuel: u64,
    pub us: u64,
    pub most_us: u64,
    /// How many took how long: `abi::spread`'s buckets, each with its count.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spread: Vec<(u16, u64)>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// A key an account here holds, and no halo does.
    #[default]
    Account,
    /// A member's halo, or a coordinator.
    Halo,
    /// The halo of a linked network.
    Network,
    /// A key nobody here is known by, or none.
    Stranger,
    /// A program, through `$reads`.
    Program,
    /// The node itself, such as to judge who may read.
    Node,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Way {
    /// Asked for one answer.
    #[default]
    Once,
    /// Left to stand on a watch, and answered for the first time.
    Standing,
    /// Run again as it stands, since something it had read was written.
    Rerun,
    /// Run again so, and answered what it had last answered: nobody needed it.
    Same,
}

/// What answering one route took, by the kind of whoever asked it: how many answers, a websocket one of
/// them, their bytes as the route made them and as they left, and the processor time of it all, on however
/// many threads, `coding_cpu_us` of it to compress them. The row without a route is what the threads that
/// answer did for no ask.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Served {
    pub route: Option<String>,
    pub by: By,
    pub answers: u64,
    pub bytes: u64,
    pub sent_bytes: u64,
    pub cpu_us: u64,
    pub coding_cpu_us: u64,
}

/// One program's queries that a client asked for one answer: how many, how many ran out of fuel, and
/// the fuel they burned.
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
