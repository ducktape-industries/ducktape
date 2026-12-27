//! The blobs whose bodies no block reads, once the network keeps such bodies in storages: from the
//! blobs program's `stowing` row on, each holder's entry in a roster says so, with what is kept of
//! the body. A member may have let go of one that every holder's entry says it of.
#[cfg(test)]
#[path = "stowed/tests.rs"]
mod tests;

use abi::stowed::{HeldAs, Stowed};
use abi::{BlobId, ProgramId, Scan};
use state::View;

use crate::namespace::{self, BLOBS, Body, Held, Holders, LINES};
use crate::{Result, corrupt};

/// The kinds of blob a program says none of its blocks read, by the program.
const UNREAD: &[u8] = b"unread/";
/// The code of a program that ran as a block of it read a body no block was to read, by where the
/// program keeps its rows.
const READERS: &[u8] = b"reader/";

pub fn kinds(holder: &str) -> Vec<u8> {
    [UNREAD, &abi::encode(&holder)].concat()
}

pub fn kind(holder: &str, kind: &str) -> Vec<u8> {
    [kinds(holder), abi::encode(&kind)].concat()
}

/// The kinds this program says none of its blocks read.
pub fn kinds_of(view: &View<'_>, holder: &str) -> Result<Vec<String>> {
    let prefix = kinds(holder);
    let rows = view.scan(BLOBS, &Scan::prefix(&prefix))?;
    let said = |row: &abi::Entry| abi::decode(row.key.get(prefix.len()..).unwrap_or_default());
    rows.iter().map(|row| said(row).map_err(corrupt)).collect()
}

/// How many kinds programs say no block of theirs reads.
pub fn said(view: &View<'_>) -> Result<u64> {
    Ok(view.scan(BLOBS, &Scan::prefix(UNREAD))?.len() as u64)
}

pub fn reader(place: &str) -> Vec<u8> {
    [READERS, &abi::encode(&place)].concat()
}

pub fn readers() -> Scan {
    Scan::prefix(READERS)
}

/// Where the program a row of `readers` is of keeps its rows.
pub fn reads_at(key: &[u8]) -> Result<String> {
    abi::decode(key.get(READERS.len()..).unwrap_or_default()).map_err(corrupt)
}

/// Whether a row of `$blobs` is no blob's roster.
pub fn names_no_blob(key: &[u8]) -> bool {
    namespace::is_index(key) || key.starts_with(UNREAD) || key.starts_with(READERS)
}

/// The rosters past `after`, in the order of their blobs.
pub fn rosters(after: Option<&BlobId>, limit: u32) -> Scan {
    let from = after.map_or_else(Vec::new, |id| [&namespace::blob(id)[..], &[0]].concat());
    Scan::range(from, Some(LINES.to_vec())).limit(u64::from(limit))
}

/// What a roster says of its blob, or none where every holder's blocks may read it.
pub fn told(roster: Option<&[u8]>) -> Result<Option<Stowed>> {
    let holders = roster.map(namespace::holders).transpose()?.flatten();
    Ok(holders.as_ref().and_then(of_holders))
}

/// What is kept of a body blocks are refused, whoever comes to hold it: members may have let go of it.
pub fn refused(roster: Option<&[u8]>) -> Result<Option<Body>> {
    Ok(told(roster)?.filter(Stowed::unread).map(Body::from))
}

pub fn of(view: &View<'_>, id: &BlobId) -> Result<Option<Stowed>> {
    told(view.get(BLOBS, &namespace::blob(id))?.as_deref())
}

/// Whether every holder this roster names says none of its blocks read a body of this kind: `says`
/// answers whether such a row of `$blobs` stands.
pub fn no_block_reads(
    roster: &[u8],
    blob_kind: &str,
    says: impl Fn(&[u8]) -> Result<bool>,
) -> Result<bool> {
    let holders = namespace::holders(roster)?.unwrap_or_default();
    for holder in holders.keys() {
        if !says(&kind(holder, blob_kind))? {
            return Ok(false);
        }
    }
    Ok(!holders.is_empty())
}

/// Whether every member is to have the body this roster is of: a block may read it.
pub fn expects(roster: &[u8]) -> Result<bool> {
    Ok(!told(Some(roster))?.is_some_and(|stowed| stowed.unread()))
}

/// Whether the network keeps the blob, and every member is to have its body.
pub fn is_expected(view: &View<'_>, id: &BlobId) -> Result<bool> {
    let roster = view.get(BLOBS, &namespace::blob(id))?;
    Ok(roster.as_deref().map(expects).transpose()?.unwrap_or(false))
}

fn of_holders(holders: &Holders) -> Option<Stowed> {
    let body = holders.values().find_map(Held::unread)?;
    let read = holders.values().any(|held| held.unread().is_none());
    let uploaded = holders
        .values()
        .all(|held| matches!(held, Held::Uploaded(_)));
    let holding = match (read, uploaded) {
        (true, _) => HeldAs::Read,
        (false, true) => HeldAs::Uploaded,
        (false, false) => HeldAs::Unread,
    };
    Some(Stowed {
        kind: body.kind.clone(),
        len: body.len,
        since: body.since,
        holding,
    })
}

impl From<Stowed> for Body {
    fn from(stowed: Stowed) -> Body {
        Body {
            kind: stowed.kind,
            len: stowed.len,
            since: stowed.since,
        }
    }
}

/// The roster an upload leaves a blob once no program holds it: the blobs program's own entry.
pub fn uploaded(blobs: &str, body: Body) -> Vec<u8> {
    let holders = Holders::from([(ProgramId::from(blobs), Held::Uploaded(body))]);
    abi::encode(&holders)
}
