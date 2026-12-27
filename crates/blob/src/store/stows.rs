// What this node knows of the blobs no block reads, as rows of its own: which bodies it let go of,
// which storages said they have each, what is still to ask of a storage or to bring back, and which
// custodies are over. Blocks write what rosters say here; the node's own worker does all the rest.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::BlobId;
use abi::open::Open;
use abi::stowed::{Amount, AtStorage, Stowage, Stowed};
use borsh::{BorshDeserialize, BorshSerialize};
use disk::Table;
use fluent31::{Options, WriteBatch};

use super::Result;
use crate::contract::storage::{Kept, Label};

pub(super) const DIR: &str = "stowed";

/// Each blob's row, by its id.
const BLOB: u8 = b'b';
/// The blobs whose row changed since the worker last weighed it.
const CHANGED: u8 = b'c';
/// The bodies to ask a storage to have, by its label.
const LACKED: u8 = b'l';
/// The bodies this node is to have and has not, each with the bytes it is counted at.
const MISSING: u8 = b'm';
/// The custodies to tell a storage are over, by its label.
const OVER: u8 = b'o';
/// Why a storage did not answer when last asked, by its label.
const UNANSWERED: u8 = b'u';
const COUNTS: &[u8] = b"n";
/// What the missing bodies come to, which the counts have as here.
const AWAY: &[u8] = b"a";
const HEIGHT: &[u8] = b"h";
const WALK: &[u8] = b"w";
const REVIEW: &[u8] = b"r";

/// What of the bodies no block reads this node still has or is to have, what it let go of, and what
/// each storage said it has.
#[derive(Clone, Debug, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Counts {
    here: Amount,
    gone: Amount,
    at: BTreeMap<Label, Amount>,
}

fn more(amount: &mut Amount, bytes: u64) {
    amount.blobs += 1;
    amount.bytes += bytes;
}

fn less(amount: &mut Amount, bytes: u64) {
    amount.blobs = amount.blobs.saturating_sub(1);
    amount.bytes = amount.bytes.saturating_sub(bytes);
}

impl Counts {
    fn each_of(&mut self, row: &Row, change: impl Fn(&mut Amount)) {
        change(match row.gone {
            true => &mut self.gone,
            false => &mut self.here,
        });
        for at in row.at.iter().filter(|at| at.has) {
            change(self.at.entry(at.label).or_default());
        }
    }

    fn add(&mut self, row: &Row) {
        self.each_of(row, |amount| more(amount, row.len));
    }

    fn take(&mut self, row: &Row) {
        self.each_of(row, |amount| less(amount, row.len));
    }
}

/// A storage asked to have a body, and whether it said it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct At {
    pub label: Label,
    pub has: bool,
}

/// One custody of a blob as this node has it. `unread` is what the newest block's roster says.
#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Row {
    pub since: u64,
    pub len: u64,
    pub unread: bool,
    pub gone: bool,
    pub at: Vec<At>,
}

impl Row {
    fn at(&self, label: &Label) -> Option<&At> {
        self.at.iter().find(|at| at.label == *label)
    }

    fn has(&self, label: &Label) -> bool {
        self.at(label).is_some_and(|at| at.has)
    }
}

/// What the network asks of every body no block reads: each listed storage has it, and a node lets
/// go of it once `copies` of them do, or never for 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rule {
    pub listed: Vec<Label>,
    pub copies: u32,
}

impl Rule {
    fn lets_go(&self, row: &Row) -> bool {
        let copies = self.listed.iter().filter(|label| row.has(label));
        let enough = copies.count() as u64 >= u64::from(self.copies);
        row.unread && self.copies > 0 && enough
    }
}

pub struct Stows {
    db: Table,
    /// Held over each read of a row that a write follows.
    writing: Mutex<()>,
    /// Whether a block told of a blob since `stirred` was asked.
    stirred: AtomicBool,
}

/// Rows to weigh, and where the review they are of stood, for those of one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub rows: Vec<(BlobId, Row)>,
    review: Option<Option<BlobId>>,
}

impl Stows {
    pub(super) fn fork_to(&self, to: &Path) -> Result<()> {
        Ok(self.db.fork_to(to, DIR)?)
    }

    pub(super) fn open(dir: &Path) -> Result<Stows> {
        let options = || Options {
            wasm_enabled: false,
            ..Options::default()
        };
        Ok(Stows {
            db: Table::open(&dir.join(DIR), options)?,
            writing: Mutex::default(),
            stirred: AtomicBool::new(false),
        })
    }

    /// Takes what the rosters a block wrote say, none for a blob it leaves unstowed. A block this
    /// node was not told of may have said more, so after one the state is walked anew and every row
    /// weighed again.
    pub fn wrote(&self, height: u64, told: &[(BlobId, Option<Stowed>)]) -> Result<()> {
        let _writing = self.writing();
        let mut batch = Batch::new(self)?;
        let follows = self.height()?.is_some_and(|last| last + 1 == height);
        if !follows {
            batch.put(WALK, &None::<BlobId>);
            batch.put(REVIEW, &None::<BlobId>);
        }
        for (id, stowed) in told {
            self.told(&mut batch, id, stowed.as_ref())?;
        }
        batch.put(HEIGHT, &height);
        batch.write()?;
        if !follows || !told.is_empty() {
            self.stirred.store(true, Ordering::Release);
        }
        Ok(())
    }

    /// Whether a block told of a blob since this was last asked.
    pub fn stirred(&self) -> bool {
        self.stirred.swap(false, Ordering::AcqRel)
    }

    fn told(&self, batch: &mut Batch<'_>, id: &BlobId, stowed: Option<&Stowed>) -> Result<()> {
        let row = self.row(id)?;
        let continues = |row: &Row| stowed.is_some_and(|stowed| stowed.since == row.since);
        if let Some(over) = row.as_ref().filter(|row| !continues(row)) {
            batch.end(id, over);
        }
        let Some(stowed) = stowed else {
            return Ok(());
        };
        let unread = stowed.unread();
        let was = row.filter(continues);
        let starts = was.is_none() && unread;
        let stands = match was {
            None if !starts => return Ok(()),
            None => Row {
                since: stowed.since,
                len: stowed.len,
                unread,
                gone: false,
                at: Vec::new(),
            },
            Some(row) => {
                batch.counts.take(&row);
                let gone = row.gone && unread;
                let comes_back = row.gone && !gone;
                if comes_back {
                    batch.miss(id, Some(row.len));
                }
                Row {
                    unread,
                    gone,
                    ..row
                }
            }
        };
        batch.stand(id, &stands);
        if !stands.gone {
            batch.put(&key(CHANGED, id), &());
        }
        Ok(())
    }

    /// Where the walk of the state's rosters goes on, while one is not at its end.
    pub fn walk(&self) -> Result<Option<Option<BlobId>>> {
        self.read(WALK)
    }

    /// Takes a page of that walk, past `after`, as the block at `height` left it. Answers whether
    /// it did: not where a later block was told since, whose word is newer than the page. A body the
    /// walk finds is missing until it is weighed, since a node that just joined has none of them.
    pub fn walked(
        &self,
        after: Option<BlobId>,
        height: u64,
        page: &[(BlobId, Stowed)],
        next: Option<BlobId>,
    ) -> Result<bool> {
        let _writing = self.writing();
        let as_told = self.height()? == Some(height);
        let goes_on = self.walk()? == Some(after);
        if !(as_told && goes_on) {
            return Ok(false);
        }
        let mut batch = Batch::new(self)?;
        for (id, stowed) in page {
            let knew = self.row(id)?.is_some_and(|row| row.since == stowed.since);
            self.told(&mut batch, id, Some(stowed))?;
            if !knew && stowed.unread() {
                batch.miss(id, Some(stowed.len));
            }
        }
        match next {
            Some(last) => batch.put(WALK, &Some(last)),
            None => batch.delete(WALK.to_vec()),
        }
        batch.write()?;
        Ok(true)
    }

    /// Has the worker weigh every row again, since what the network asks of them changed.
    pub fn review(&self) -> Result<()> {
        let _writing = self.writing();
        let mut batch = Batch::new(self)?;
        batch.put(REVIEW, &None::<BlobId>);
        batch.write()
    }

    /// The next rows to weigh: those of a review first.
    pub fn unweighed(&self, most: usize) -> Result<Page> {
        let _writing = self.writing();
        if let Some(after) = self.read::<Option<BlobId>>(REVIEW)? {
            let rows = self.rows(after.as_ref(), most)?;
            if !rows.is_empty() {
                let review = Some(after);
                return Ok(Page { rows, review });
            }
            let mut batch = Batch::new(self)?;
            batch.delete(REVIEW.to_vec());
            batch.write()?;
        }
        let mut rows = Vec::new();
        for id in self.ids(&[CHANGED], None, most)? {
            match self.row(&id)? {
                Some(row) => rows.push((id, row)),
                None => self.settled(CHANGED, &[id])?,
            }
        }
        Ok(Page { rows, review: None })
    }

    /// Weighs a page of rows, which it leaves as they are then: what is to be asked of which
    /// storage, what is let go of and what is to be brought back. Answers the blobs this node lets
    /// go of whose body it still has, each to be marked released before the page is `weighed`.
    pub fn weigh(
        &self,
        page: &mut Page,
        rule: &Rule,
        has: impl Fn(&BlobId) -> Result<bool>,
    ) -> Result<Vec<BlobId>> {
        let _writing = self.writing();
        let mut batch = Batch::new(self)?;
        let mut let_go = Vec::new();
        for (id, weighed) in &mut page.rows {
            let Some(mut row) = self.row(id)? else {
                continue;
            };
            batch.counts.take(&row);
            for label in rule.listed.iter().filter(|_| row.unread) {
                if row.at(label).is_none() {
                    row.at.push(At {
                        label: *label,
                        has: false,
                    });
                    batch.put(&labelled(LACKED, label, id), &());
                }
            }
            let gone = rule.lets_go(&row);
            let has = has(id)?;
            let missing = !gone && !has;
            batch.miss(id, missing.then_some(row.len));
            if gone && has {
                let_go.push(*id);
            }
            row.gone = gone;
            batch.stand(id, &row);
            *weighed = row;
        }
        batch.write()?;
        Ok(let_go)
    }

    /// The page is done, but for the rows that changed meanwhile.
    pub fn weighed(&self, page: &Page) -> Result<()> {
        let _writing = self.writing();
        let mut batch = Batch::new(self)?;
        for (id, weighed) in &page.rows {
            if self.row(id)?.is_none_or(|row| row == *weighed) {
                batch.delete(key(CHANGED, id));
            }
        }
        let the_same_review = page.review.is_some() && self.read(REVIEW)? == page.review;
        let last = page.rows.last().filter(|_| the_same_review);
        if let Some((last, _)) = last {
            batch.put(REVIEW, &Some(*last));
        }
        batch.write()
    }

    /// The custody of these blobs is over, as the network's state says and no block told this node.
    pub fn ended(&self, blobs: &[Kept]) -> Result<()> {
        let _writing = self.writing();
        let mut batch = Batch::new(self)?;
        for blob in blobs {
            if let Some(row) = self.row(&blob.id)?.filter(|row| row.since == blob.since) {
                batch.end(&blob.id, &row);
            }
        }
        batch.write()
    }

    /// The next bodies the storage of this label did not say it has.
    pub fn lacked(&self, label: &Label, after: Option<&BlobId>, most: usize) -> Result<Vec<Kept>> {
        let mut blobs = Vec::new();
        for id in self.ids(&of_label(LACKED, label), after, most)? {
            let row = self.row(&id)?;
            blobs.extend(row.map(|Row { since, .. }| Kept { id, since }));
        }
        Ok(blobs)
    }

    /// The storage of this label said it has these.
    pub fn said(&self, label: &Label, blobs: &[Kept]) -> Result<()> {
        let _writing = self.writing();
        let mut batch = Batch::new(self)?;
        for blob in blobs {
            let row = self.row(&blob.id)?.filter(|row| row.since == blob.since);
            let Some(mut row) = row else {
                continue;
            };
            let was = row.clone();
            let asked = row.at.iter_mut().find(|at| at.label == *label);
            let Some(at) = asked.filter(|at| !at.has) else {
                continue;
            };
            at.has = true;
            batch.counts.take(&was);
            batch.stand(&blob.id, &row);
            batch.delete(labelled(LACKED, label, &blob.id));
            batch.put(&key(CHANGED, &blob.id), &());
        }
        batch.write()
    }

    /// The next bodies this node is to have and has not.
    pub fn missing(&self, after: Option<&BlobId>, most: usize) -> Result<Vec<BlobId>> {
        let _writing = self.writing();
        let mut missing = Vec::new();
        let mut settled = Vec::new();
        for id in self.ids(&[MISSING], after, most)? {
            match self.row(&id)?.filter(|row| !row.gone) {
                Some(_) => missing.push(id),
                None => settled.push(id),
            }
        }
        self.missing_no_more(&settled)?;
        Ok(missing)
    }

    /// These bodies are here again.
    pub fn found(&self, ids: &[BlobId]) -> Result<()> {
        let _writing = self.writing();
        self.missing_no_more(ids)
    }

    /// Said with `writing` held.
    fn missing_no_more(&self, ids: &[BlobId]) -> Result<()> {
        let mut batch = Batch::new(self)?;
        for id in ids {
            batch.miss(id, None);
        }
        batch.write()
    }

    /// The next custodies to tell the storage of this label are over.
    pub fn over(&self, label: &Label, after: Option<&Kept>, most: usize) -> Result<Vec<Kept>> {
        self.named(&of_label(OVER, label), after, most)
    }

    /// The storage of this label has none of these any more.
    pub fn dropped(&self, label: &Label, blobs: &[Kept]) -> Result<()> {
        let mut batch = WriteBatch::new();
        for blob in blobs {
            batch.delete(labelled(OVER, label, blob));
        }
        Ok(self.db.write(batch)?)
    }

    /// Whether this node let go of the custody of a blob that began at `since`.
    pub fn let_go(&self, id: &BlobId, since: u64) -> Result<bool> {
        let row = self.row(id)?;
        Ok(row.is_some_and(|row| row.gone && row.since == since))
    }

    pub fn row(&self, id: &BlobId) -> Result<Option<Row>> {
        self.read(&key(BLOB, id))
    }

    fn counts(&self) -> Result<Counts> {
        Ok(self.read(COUNTS)?.unwrap_or_default())
    }

    fn away(&self) -> Result<Amount> {
        Ok(self.read(AWAY)?.unwrap_or_default())
    }

    /// Keeps why the storage of this label did not answer, or none once it did. Answers whether that
    /// is news.
    pub fn answered(&self, label: &Label, unanswered: Option<&str>) -> Result<bool> {
        let key = of_label(UNANSWERED, label);
        let kept: Option<String> = self.read(&key)?;
        if kept.as_deref() == unanswered {
            return Ok(false);
        }
        let mut batch = WriteBatch::new();
        match unanswered {
            Some(why) => batch.put(key, abi::encode(&why)),
            None => batch.delete(key),
        }
        self.db.write(batch)?;
        Ok(true)
    }

    /// Counts a body as here only once it is: one still to come back is among the gone, so nobody
    /// who goes by these takes out a storage that has the only copy.
    pub fn stowage(&self) -> Result<Stowage> {
        let _writing = self.writing();
        let Counts { here, gone, at } = self.counts()?;
        let away = self.away()?;
        let unanswered: Vec<Label> = self.named(&[UNANSWERED], None, usize::MAX)?;
        let labels: BTreeSet<Label> = at.keys().copied().chain(unanswered).collect();
        let mut storages = Vec::new();
        for label in labels {
            storages.push(Open::of(&AtStorage {
                label,
                has: at.get(&label).copied().unwrap_or_default(),
                unanswered: self.read(&of_label(UNANSWERED, &label))?,
            }));
        }
        Ok(Stowage {
            here: Amount {
                blobs: here.blobs.saturating_sub(away.blobs),
                bytes: here.bytes.saturating_sub(away.bytes),
            },
            gone: Amount {
                blobs: gone.blobs + away.blobs,
                bytes: gone.bytes + away.bytes,
            },
            storages,
        })
    }

    /// The newest block whose rosters were told here.
    pub fn height(&self) -> Result<Option<u64>> {
        self.read(HEIGHT)
    }

    fn rows(&self, after: Option<&BlobId>, most: usize) -> Result<Vec<(BlobId, Row)>> {
        let mut rows = Vec::new();
        for id in self.ids(&[BLOB], after, most)? {
            rows.extend(self.row(&id)?.map(|row| (id, row)));
        }
        Ok(rows)
    }

    fn ids(&self, prefix: &[u8], after: Option<&BlobId>, most: usize) -> Result<Vec<BlobId>> {
        self.named(prefix, after, most)
    }

    /// What the keys that start with `prefix` name after it, past `after`.
    fn named<T: BorshSerialize + BorshDeserialize>(
        &self,
        prefix: &[u8],
        after: Option<&T>,
        most: usize,
    ) -> Result<Vec<T>> {
        let from = match after {
            Some(after) => [prefix, &abi::encode(after), &[0]].concat(),
            None => prefix.to_vec(),
        };
        let past = past(prefix);
        let mut named = Vec::new();
        for row in self.db.iter(Some(&from[..]), Some(&past[..]), false)? {
            if named.len() == most {
                break;
            }
            let (key, _) = row?;
            let name = key.get(prefix.len()..).unwrap_or_default();
            named.extend(abi::decode::<T>(name).ok());
        }
        Ok(named)
    }

    /// Said with `writing` held, over the rows it was read from.
    fn settled(&self, table: u8, ids: &[BlobId]) -> Result<()> {
        let mut batch = WriteBatch::new();
        for id in ids {
            batch.delete(key(table, id));
        }
        Ok(self.db.write(batch)?)
    }

    fn read<T: BorshDeserialize>(&self, key: &[u8]) -> Result<Option<T>> {
        let Some(row) = self.db.get(key)? else {
            return Ok(None);
        };
        let value = abi::decode(&row).map_err(|refusal| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, refusal.sentence)
        })?;
        Ok(Some(value))
    }

    fn writing(&self) -> MutexGuard<'_, ()> {
        self.writing.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Rows written at once, with the counts as they leave them.
struct Batch<'s> {
    stows: &'s Stows,
    rows: WriteBatch,
    counts_before: Counts,
    counts: Counts,
    /// The bodies last said to be missing, by their bytes, or to be no more.
    missing: BTreeMap<BlobId, Option<u64>>,
}

impl<'s> Batch<'s> {
    fn new(stows: &'s Stows) -> Result<Batch<'s>> {
        let counts = stows.counts()?;
        Ok(Batch {
            stows,
            rows: WriteBatch::new(),
            counts_before: counts.clone(),
            counts,
            missing: BTreeMap::new(),
        })
    }

    fn put(&mut self, key: &[u8], value: &impl BorshSerialize) {
        self.rows.put(key.to_vec(), abi::encode(value));
    }

    fn delete(&mut self, key: Vec<u8>) {
        self.rows.delete(key);
    }

    fn stand(&mut self, id: &BlobId, row: &Row) {
        self.counts.add(row);
        self.put(&key(BLOB, id), row);
    }

    fn miss(&mut self, id: &BlobId, missing: Option<u64>) {
        self.missing.insert(*id, missing);
    }

    /// Writes who is missing with what they come to. A row an earlier release left has no bytes and
    /// was never counted.
    fn count_missing(&mut self) -> Result<()> {
        let before = self.stows.away()?;
        let mut away = before;
        for (id, missing) in std::mem::take(&mut self.missing) {
            let key = key(MISSING, &id);
            let row = self.stows.db.get(&key)?;
            let counted = row.and_then(|bytes| abi::decode::<u64>(&bytes).ok());
            if let Some(bytes) = counted {
                less(&mut away, bytes);
            }
            match missing {
                Some(bytes) => {
                    more(&mut away, bytes);
                    self.put(&key, &bytes);
                }
                None => self.delete(key),
            }
        }
        if away != before {
            self.put(AWAY, &away);
        }
        Ok(())
    }

    fn end(&mut self, id: &BlobId, row: &Row) {
        self.counts.take(row);
        let kept = Kept {
            id: *id,
            since: row.since,
        };
        self.delete(key(BLOB, id));
        self.delete(key(CHANGED, id));
        self.miss(id, None);
        for at in &row.at {
            self.delete(labelled(LACKED, &at.label, id));
            self.put(&labelled(OVER, &at.label, &kept), &());
        }
    }

    fn write(mut self) -> Result<()> {
        self.count_missing()?;
        if self.counts != self.counts_before {
            let counts = std::mem::take(&mut self.counts);
            self.put(COUNTS, &counts);
        }
        Ok(self.stows.db.write(self.rows)?)
    }
}

fn key(table: u8, id: &BlobId) -> Vec<u8> {
    [&[table][..], &abi::encode(id)].concat()
}

fn of_label(table: u8, label: &Label) -> Vec<u8> {
    [&[table][..], label].concat()
}

fn labelled(table: u8, label: &Label, named: &impl BorshSerialize) -> Vec<u8> {
    [of_label(table, label), abi::encode(named)].concat()
}

/// The first key past every one that starts with `prefix`, whose first byte is a table's.
fn past(prefix: &[u8]) -> Vec<u8> {
    let mut past = prefix.to_vec();
    while past.last() == Some(&u8::MAX) {
        past.pop();
    }
    if let Some(last) = past.last_mut() {
        *last += 1;
    }
    past
}

#[cfg(test)]
mod tests;
