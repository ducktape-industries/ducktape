#[cfg(test)]
#[path = "namespace/tests.rs"]
mod tests;

use std::collections::BTreeMap;
use std::num::{NonZeroU32, NonZeroU64};

use abi::version::Version;
use abi::{BlobId, ProgramId, Refusal, reason};
use borsh::{BorshDeserialize, BorshSerialize};

use crate::{Error, Result, SubmissionId, corrupt};

pub const BLOBS: &str = "$blobs";
pub const PROGRAMS: &str = "$programs";
pub use abi::chain::RECENT;
pub use abi::prove::{NETWORK, validators_key as epoch_validators};
pub const SPENT: &str = "$spent";
pub const PARKED: &str = "$parked";
pub const RESERVED: [&str; 6] = [BLOBS, PROGRAMS, NETWORK, RECENT, SPENT, PARKED];

pub const ID: &[u8] = b"id";
pub const LIMITS: &[u8] = b"limits";
pub const BOUNDS: &[u8] = b"bounds";
pub const CANCELLING: &[u8] = b"cancelling/";
pub const WAITING: &[u8] = b"waiting/";
pub const UNTOLD: &[u8] = b"untold/";
pub const SCHEDULED: &[u8] = b"scheduled";
pub const EPOCH_LENGTH: &[u8] = b"epoch_length";
pub const BLOCK_TIME_MS: &[u8] = b"block_time_ms";
pub const PACED_SINCE: &[u8] = b"paced_since";
pub const ROLES: &[u8] = b"roles";
pub const NEXT_ITEM: &[u8] = b"next_item";
pub const LINES: &[u8] = b"line/";
pub const ON: &[u8] = b"on/";
pub const INDEXED_AT: &[u8] = b"indexed_at";
pub const LACKED_AT: &[u8] = b"lacked_at";
pub const PLACES: &[u8] = b"place/";
pub const PARENT: &[u8] = b"parent";
pub const FORK: &[u8] = b"protocol/fork";
pub const READ_ROWS: &[u8] = b"read/";
pub const PREPARATION_ROWS: &[u8] = b"prepare/";
pub const READS_DUE: &[u8] = b"read-due/";
pub const EPOCHS: &[u8] = b"epoch/";

const HEIGHT_BYTES: usize = size_of::<u64>();
const ID_BYTES: usize = size_of::<SubmissionId>();

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Responder {
    pub from: u64,
    pub key: Vec<u8>,
}

impl Responder {
    pub(crate) fn applies(&self, made: u64) -> bool {
        made >= self.from
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activations {
    pub layout_from: u64,
    pub reads_from: u64,
    pub preparation_responder: Option<Responder>,
    pub read_responder: Option<Responder>,
    pub measured_depth_from: u64,
    pub counted_depth_from: u64,
    pub renamed_from: u64,
    pub carrier_from: u64,
    pub kernel_from: u64,
    pub follows_from: u64,
    pub calls_follow_from: u64,
}

impl Activations {
    pub(crate) fn until(history: &crate::protocol::History, until: u64) -> Self {
        let pin = |assignment: crate::protocol::Assignment| Responder {
            from: assignment.from,
            key: assignment.key.to_vec(),
        };
        Self {
            layout_from: history.layout.unwrap_or(until),
            reads_from: history.reads.unwrap_or(until),
            preparation_responder: history.preparation_responder.map(pin),
            read_responder: history.read_responder.map(pin),
            measured_depth_from: history.measured_depth.unwrap_or(until),
            counted_depth_from: history.counted_depth.unwrap_or(until),
            renamed_from: history.renamed.unwrap_or(until),
            carrier_from: history.carrier.unwrap_or(until),
            kernel_from: history.kernel.unwrap_or(until),
            follows_from: history.follows.unwrap_or(until),
            calls_follow_from: history.calls_follow.unwrap_or(until),
        }
    }
}

pub const UNADMITTED: &[u8] = b"unadmitted/";
/// The code a program is to run once a quorum of the validators signed that they prepared it.
pub const UNPREPARED: &[u8] = b"unprepared/";
/// The code a program ran before the one it runs, which it may go back to and be replayed on.
pub const BEFORE: &[u8] = b"before/";
/// The bytes one preparation of a code may hold, where a vote moved it.
pub const PREPARATION_MEMORY: &[u8] = b"preparation_memory";

/// A roster entry whose code the kernel refused: that code, a digest of what decided it, and why.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Unadmitted {
    pub code: BlobId,
    pub roster: [u8; 32],
    pub refusal: Refusal,
}

/// A program whose code changed or went, and the first frame it parked after that: every older one is
/// cancelled, over as many blocks as it takes.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Cancelling {
    pub program: ProgramId,
    pub below: u64,
}

pub fn cancelling(parked_as: &str) -> Vec<u8> {
    [CANCELLING, parked_as.as_bytes()].concat()
}

pub fn waiting(program: &str) -> Vec<u8> {
    [WAITING, program.as_bytes()].concat()
}

pub fn untold(place: &str) -> Vec<u8> {
    [UNTOLD, place.as_bytes()].concat()
}

pub fn unadmitted(program: &str) -> Vec<u8> {
    [UNADMITTED, program.as_bytes()].concat()
}

pub fn unprepared(program: &str) -> Vec<u8> {
    [UNPREPARED, program.as_bytes()].concat()
}

pub fn before(program: &str) -> Vec<u8> {
    [BEFORE, program.as_bytes()].concat()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub row: &'static [u8],
    pub since: Option<&'static [u8]>,
    pub began: Version,
}

pub fn setting(name: &str, value: &[u8]) -> Option<Setting> {
    match name {
        abi::kernel::validators::LIMITS => {
            let limits = abi::decode::<Option<crate::Limits>>(value).ok()?;
            let runs_a_vote = limits.is_none_or(|limits| limits.short().is_none());
            runs_a_vote.then_some(Setting {
                row: BOUNDS,
                since: None,
                began: Version::Limits,
            })
        }
        abi::kernel::validators::BLOCK_TIME_MS => {
            abi::decode::<NonZeroU64>(value).is_ok().then_some(Setting {
                row: BLOCK_TIME_MS,
                since: Some(PACED_SINCE),
                began: Version::Growth,
            })
        }
        abi::kernel::validators::PREPARATION_MEMORY => {
            abi::decode::<u64>(value).is_ok().then_some(Setting {
                row: PREPARATION_MEMORY,
                since: None,
                began: Version::Prepared,
            })
        }
        _ => None,
    }
}

pub fn place(program: &str) -> Vec<u8> {
    [PLACES, program.as_bytes()].concat()
}

pub fn blob(id: &BlobId) -> Vec<u8> {
    abi::encode(id)
}

pub fn lines(holder: &str) -> Vec<u8> {
    [LINES, abi::encode(&holder).as_slice()].concat()
}

pub fn line(holder: &str, line: &[u8]) -> Vec<u8> {
    [lines(holder).as_slice(), line].concat()
}

pub fn on(id: &BlobId, holder: &str, line: &[u8]) -> Vec<u8> {
    [ON, abi::encode(&(id, holder, line)).as_slice()].concat()
}

pub fn on_every_line(id: &BlobId) -> Vec<u8> {
    [ON, blob(id).as_slice()].concat()
}

pub fn holder_and_line_on(key: &[u8]) -> Result<(ProgramId, Vec<u8>)> {
    let named = key.get(ON.len()..).unwrap_or_default();
    let (_, holder, line): (BlobId, _, _) = abi::decode(named).map_err(corrupt)?;
    Ok((holder, line))
}

pub fn on_lines(id: &BlobId, holder: &str) -> Vec<u8> {
    [ON, abi::encode(&(id, holder)).as_slice()].concat()
}

pub fn line_on(key: &[u8], prefix: &[u8]) -> Result<Vec<u8>> {
    let rest = key.get(prefix.len()..).unwrap_or_default();
    abi::decode(rest).map_err(corrupt)
}

pub fn is_index(key: &[u8]) -> bool {
    key.starts_with(LINES) || key.starts_with(ON)
}

pub fn height(height: u64) -> Vec<u8> {
    height.to_be_bytes().to_vec()
}

pub fn spent(anchor: u64, id: &SubmissionId) -> Vec<u8> {
    [height(anchor), id.to_vec()].concat()
}

pub fn ids(row: &[u8]) -> Result<std::slice::ChunksExact<'_, u8>> {
    let ids = row.chunks_exact(ID_BYTES);
    if !ids.remainder().is_empty() {
        return Err(Error::Corrupt(format!(
            "a spent row of {} bytes is not whole submission ids",
            row.len()
        )));
    }
    Ok(ids)
}

pub fn carried<'a>(key: &'a [u8], row: &'a [u8]) -> Result<Vec<&'a [u8]>> {
    match key.len() {
        HEIGHT_BYTES => Ok(ids(row)?.collect()),
        len if len == HEIGHT_BYTES + ID_BYTES => Ok(vec![&key[HEIGHT_BYTES..]]),
        len => Err(Error::Corrupt(format!(
            "a spent key of {len} bytes is neither a block's row nor an anchored frame"
        ))),
    }
}

pub fn epoch(number: u64) -> Vec<u8> {
    [EPOCHS, number.to_string().as_bytes()].concat()
}

/// What the network keeps of a body, whoever still has it. `since` is the block its custody began.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Body {
    pub kind: String,
    pub len: u64,
    pub since: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Held {
    Alone,
    Lines {
        alone: bool,
        lines: NonZeroU32,
    },
    /// By a program none of whose blocks read the body.
    Unread {
        alone: bool,
        lines: u32,
        body: Body,
    },
    /// By no program: the blobs program's entry, while an upload still names the blob.
    Uploaded(Body),
}

impl Held {
    fn of(alone: bool, lines: u32, unread: Option<Body>) -> Option<Held> {
        let held = alone || lines > 0;
        if let Some(body) = unread.filter(|_| held) {
            return Some(Held::Unread { alone, lines, body });
        }
        match (alone, NonZeroU32::new(lines)) {
            (false, None) => None,
            (true, None) => Some(Held::Alone),
            (alone, Some(lines)) => Some(Held::Lines { alone, lines }),
        }
    }

    fn parts(&self) -> (bool, u32) {
        match self {
            Held::Alone => (true, 0),
            Held::Lines { alone, lines } => (*alone, lines.get()),
            Held::Unread { alone, lines, .. } => (*alone, *lines),
            Held::Uploaded(_) => (false, 0),
        }
    }

    /// What is kept of the body, where this holder's blocks do not read it.
    pub(crate) fn unread(&self) -> Option<&Body> {
        match self {
            Held::Alone | Held::Lines { .. } => None,
            Held::Unread { body, .. } | Held::Uploaded(body) => Some(body),
        }
    }

    pub(crate) fn stowed(&self, body: Body) -> Held {
        let (alone, lines) = self.parts();
        Held::Unread { alone, lines, body }
    }
}

/// What a holder does with a blob; a hold says what is kept of a body its blocks do not read.
pub enum Change {
    Alone(Option<Body>),
    List(Option<Body>),
    /// Holds it on the line it was on already.
    Relist(Option<Body>),
    Unlist,
    Release,
}

pub enum Roster {
    Unchanged,
    Written(Vec<u8>),
    Dropped,
}

pub(crate) type Holders = BTreeMap<ProgramId, Held>;

pub(crate) fn holders(value: &[u8]) -> Result<Option<Holders>> {
    let unknown = value.is_empty();
    if unknown {
        return Ok(None);
    }
    abi::decode(value).map(Some).map_err(corrupt)
}

pub fn changed(row: Option<&[u8]>, program: &str, change: Change) -> Result<Roster> {
    let mut held = match row {
        None => Holders::new(),
        Some(value) => match holders(value)? {
            Some(held) => held,
            None => return Ok(Roster::Unchanged),
        },
    };
    let before = held.get(program).cloned();
    let (alone, lines) = before.as_ref().map_or((false, 0), Held::parts);
    let unread = before.as_ref().and_then(Held::unread).cloned();
    let (alone, lines, unread) = match change {
        Change::Alone(unread) => (true, lines, unread),
        Change::List(unread) => (alone, one_more(program, lines)?, unread),
        Change::Relist(unread) => (alone, lines, unread),
        Change::Unlist => (alone, lines.saturating_sub(1), unread),
        Change::Release => (false, 0, None),
    };
    let after = Held::of(alone, lines, unread);
    if after == before {
        return Ok(Roster::Unchanged);
    }
    match after {
        Some(kept) => held.insert(program.to_owned(), kept),
        None => held.remove(program),
    };
    if held.is_empty() {
        return Ok(Roster::Dropped);
    }
    Ok(Roster::Written(abi::encode(&held)))
}

/// Whether a program holds a blob on a line. Each line's `on` row is written as the roster counts the
/// line, so where the roster counts none no such row stands; one that never said who holds it can't tell.
pub fn may_be_on_a_line(row: Option<&[u8]>, program: &str) -> Result<bool> {
    let Some(held) = row.map(holders).transpose()? else {
        return Ok(false);
    };
    Ok(held.is_none_or(|held| held.get(program).is_some_and(|held| held.parts().1 > 0)))
}

fn one_more(program: &str, lines: u32) -> Result<u32> {
    lines.checked_add(1).ok_or_else(|| {
        corrupt(Refusal::new(
            reason::CORRUPT,
            format!("{program} holds one blob on more lines than a u32 counts"),
        ))
    })
}

pub fn on_line(value: &[u8]) -> Result<BlobId> {
    abi::decode(value).map_err(corrupt)
}

pub fn latest(value: Option<&[u8]>) -> Result<Option<BlobId>> {
    value.map(on_line).transpose()
}
