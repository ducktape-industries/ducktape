#[cfg(test)]
#[path = "namespace/tests.rs"]
mod tests;

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use abi::{BlobId, ProgramId, Refusal, reason};
use borsh::{BorshDeserialize, BorshSerialize};

use crate::{Error, Result, SubmissionId, corrupt};

pub const BLOBS: &str = "$blobs";
pub const PROGRAMS: &str = "$programs";
pub const NETWORK: &str = "$network";
pub use abi::chain::RECENT;
pub const SPENT: &str = "$spent";
pub const PARKED: &str = "$parked";
pub const RESERVED: [&str; 6] = [BLOBS, PROGRAMS, NETWORK, RECENT, SPENT, PARKED];

pub const ID: &[u8] = b"id";
pub const LIMITS: &[u8] = b"limits";
pub const EPOCH_LENGTH: &[u8] = b"epoch_length";
pub const MEMBER_CAP: &[u8] = b"member_cap";
pub const ROLES: &[u8] = b"roles";
pub const NEXT_ITEM: &[u8] = b"next_item";
pub const LINES: &[u8] = b"line/";
pub const ON: &[u8] = b"on/";
pub const INDEXED_AT: &[u8] = b"indexed_at";
pub const PLACES: &[u8] = b"place/";
pub const PARENT: &[u8] = b"parent";
pub const READ_ROWS: &[u8] = b"read/";
pub const PREPARATION_ROWS: &[u8] = b"prepare/";
pub const READS_DUE: &[u8] = b"read-due/";
pub const EPOCHS: &[u8] = b"epoch/";

const UNANNOUNCED: Option<u64> = None;
const LAYOUT_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(905000)), (b"sealpond", UNANNOUNCED)];
const READS_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(553015)), (b"sealpond", Some(857000))];
const MEASURED_DEPTH_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(700000)), (b"sealpond", UNANNOUNCED)];
const COUNTED_DEPTH_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(1100000)), (b"sealpond", UNANNOUNCED)];
const RENAMED_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(1320000)), (b"sealpond", UNANNOUNCED)];
const CARRIER_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(2640000)), (b"sealpond", UNANNOUNCED)];
const KERNEL_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(2640000)), (b"sealpond", UNANNOUNCED)];
const FOLLOWS_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(4280000)), (b"sealpond", UNANNOUNCED)];
const CALLS_FOLLOW_FROM: [(&[u8], Option<u64>); 2] =
    [(b"duckpond", Some(4800000)), (b"sealpond", UNANNOUNCED)];
const DUCKPOND_RESPONDER: &[u8] = &[
    0x75, 0xbf, 0x26, 0x5d, 0x1e, 0x35, 0x10, 0x36, 0x77, 0xd0, 0x09, 0xf4, 0xfb, 0xba, 0x04, 0x01,
    0x99, 0x6c, 0x43, 0x7f, 0x56, 0xe0, 0x48, 0x1b, 0x3a, 0x9f, 0x9c, 0x1e, 0x53, 0xaf, 0xe3, 0x7d,
];
const READ_RESPONDER_FROM: u64 = 763050;
const HEIGHT_BYTES: usize = size_of::<u64>();
const ID_BYTES: usize = size_of::<SubmissionId>();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Responder {
    pub from: u64,
    pub key: &'static [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub fn of(network: &[u8], parent: Option<&[u8]>) -> Activations {
        let lineage = parent.unwrap_or(network);
        Activations {
            layout_from: announced(&LAYOUT_FROM, lineage),
            reads_from: announced(&READS_FROM, lineage),
            preparation_responder: match lineage {
                b"duckpond" => Some(Responder {
                    from: 563700,
                    key: DUCKPOND_RESPONDER,
                }),
                _ => None,
            },
            read_responder: match lineage {
                b"duckpond" => Some(Responder {
                    from: READ_RESPONDER_FROM,
                    key: DUCKPOND_RESPONDER,
                }),
                _ => None,
            },
            measured_depth_from: announced(&MEASURED_DEPTH_FROM, lineage),
            counted_depth_from: announced(&COUNTED_DEPTH_FROM, lineage),
            renamed_from: announced(&RENAMED_FROM, lineage),
            carrier_from: announced(&CARRIER_FROM, lineage),
            kernel_from: announced(&KERNEL_FROM, lineage),
            follows_from: announced(&FOLLOWS_FROM, lineage),
            calls_follow_from: announced(&CALLS_FOLLOW_FROM, lineage),
        }
    }
}

fn announced(table: &[(&[u8], Option<u64>)], network: &[u8]) -> u64 {
    match table.iter().find(|(named, _)| *named == network) {
        Some((_, Some(height))) => *height,
        Some((_, None)) => u64::MAX,
        None => 0,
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

pub fn epoch_validators(number: u64) -> Vec<u8> {
    format!("validators/{number}").into_bytes()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Held {
    Alone,
    Lines { alone: bool, lines: NonZeroU32 },
}

impl Held {
    fn of(alone: bool, lines: u32) -> Option<Held> {
        match (alone, NonZeroU32::new(lines)) {
            (false, None) => None,
            (true, None) => Some(Held::Alone),
            (alone, Some(lines)) => Some(Held::Lines { alone, lines }),
        }
    }

    pub(crate) fn parts(self) -> (bool, u32) {
        match self {
            Held::Alone => (true, 0),
            Held::Lines { alone, lines } => (alone, lines.get()),
        }
    }
}

pub enum Change {
    Alone,
    List,
    Unlist,
    Release,
}

pub enum Roster {
    Unchanged,
    Written(Vec<u8>),
    Dropped,
}

type Holders = BTreeMap<ProgramId, Held>;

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
    let before = held.get(program).copied();
    let (alone, lines) = before.map_or((false, 0), Held::parts);
    let (alone, lines) = match change {
        Change::Alone => (true, lines),
        Change::List => (alone, one_more(program, lines)?),
        Change::Unlist => (alone, lines.saturating_sub(1)),
        Change::Release => (false, 0),
    };
    let after = Held::of(alone, lines);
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
