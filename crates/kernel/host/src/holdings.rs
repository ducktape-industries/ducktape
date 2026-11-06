//! Blob bytes by holder: every roster of the confirmed `$blobs`, counted by the program that
//! holds each blob, the blob's kind and how it holds it, with the bytes no other holder shares.
#[cfg(test)]
#[path = "holdings/tests.rs"]
mod tests;

use std::collections::BTreeMap;

use abi::{BlobHeader, BlobId, Scan};
use blob::Blobs;
use state::View;

use crate::{BLOBS, Result, corrupt, namespace};

const ROSTER_ROWS_PER_READ: u64 = 4096;

/// Who holds a group of blobs and how; no holder for a roster an older build kept without one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct HoldingKey {
    pub holder: Option<String>,
    pub kind: String,
    pub alone: bool,
    pub on_lines: bool,
}

/// A group's blobs and body bytes, and those of them no other program holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    pub blobs: u64,
    pub bytes: u64,
    pub sole_blobs: u64,
    pub sole_bytes: u64,
}

/// Every roster counted: the blobs it names that this node holds, and those it lacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holdings {
    pub named_blobs: u64,
    pub named_bytes: u64,
    pub absent_blobs: u64,
    pub groups: BTreeMap<HoldingKey, Counted>,
}

pub fn holdings(state: &View<'_>, blobs: &Blobs) -> Result<Holdings> {
    let mut holdings = Holdings::default();
    let mut lo = Vec::new();
    loop {
        let rosters_below_the_index = Scan {
            lo,
            hi: Some(namespace::LINES.to_vec()),
            reverse: false,
            limit: Some(ROSTER_ROWS_PER_READ),
        };
        let rows = state.scan(BLOBS, &rosters_below_the_index)?;
        for row in &rows {
            let id = abi::decode::<BlobId>(&row.key).map_err(corrupt)?;
            holdings.count(blobs.stat(&id)?, &row.value)?;
        }
        let read_the_rest = (rows.len() as u64) < ROSTER_ROWS_PER_READ;
        let Some(last) = rows.into_iter().next_back() else {
            return Ok(holdings);
        };
        if read_the_rest {
            return Ok(holdings);
        }
        lo = last.key;
        lo.push(0);
    }
}

impl Holdings {
    fn count(&mut self, header: Option<BlobHeader>, roster: &[u8]) -> Result<()> {
        let Some(header) = header else {
            self.absent_blobs += 1;
            return Ok(());
        };
        self.named_blobs += 1;
        self.named_bytes += header.len;
        let keys: Vec<HoldingKey> = match namespace::holders(roster)? {
            None => vec![HoldingKey {
                holder: None,
                kind: header.kind.clone(),
                alone: false,
                on_lines: false,
            }],
            Some(holders) => holders
                .into_iter()
                .map(|(program, held)| {
                    let (alone, lines) = held.parts();
                    HoldingKey {
                        holder: Some(program),
                        kind: header.kind.clone(),
                        alone,
                        on_lines: lines > 0,
                    }
                })
                .collect(),
        };
        let held_by_one = keys.len() == 1;
        for key in keys {
            let counted = self.groups.entry(key).or_default();
            counted.blobs += 1;
            counted.bytes += header.len;
            if held_by_one {
                counted.sole_blobs += 1;
                counted.sole_bytes += header.len;
            }
        }
        Ok(())
    }
}
