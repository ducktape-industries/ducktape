//! The blob store's index as rows of a database of its own. Writes are staged until the segment
//! bytes they name are synced, then committed in the order they were staged.
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

use fluent31::{Db, Options, WriteBatch};

use super::Result;

pub(super) type Batch = BTreeMap<Vec<u8>, Option<Vec<u8>>>;
type Overlay = Box<dyn Iterator<Item = (Vec<u8>, Option<Vec<u8>>)>>;

pub(super) struct Rows {
    db: Db,
    bound: usize,
    staged: Batch,
    staged_bytes: usize,
    sent: VecDeque<Sent>,
    next: u64,
}

struct Sent {
    seq: u64,
    batch: Batch,
    synced: bool,
}

#[must_use]
pub(super) struct Token(u64);

impl Rows {
    pub(super) fn open(dir: &Path) -> Result<Rows> {
        let options = Options {
            wasm_enabled: false,
            max_key_size: usize::MAX,
            max_value_size: usize::MAX,
            max_txn_write_bytes: usize::MAX,
            ..Options::default()
        };
        let bound = options.memtable_size;
        Ok(Rows {
            db: Db::open(dir, options)?,
            bound,
            staged: Batch::new(),
            staged_bytes: 0,
            sent: VecDeque::new(),
            next: 0,
        })
    }

    pub(super) fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(staged) = self.staged.get(key) {
            return Ok(staged.clone());
        }
        let sent = self.sent.iter().rev().find_map(|sent| sent.batch.get(key));
        match sent {
            Some(row) => Ok(row.clone()),
            None => Ok(self.db.get(key)?),
        }
    }

    pub(super) fn has(&self, key: &[u8]) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    pub(super) fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.staged_bytes += key.len() + value.len();
        self.staged.insert(key, Some(value));
    }

    pub(super) fn delete(&mut self, key: Vec<u8>) {
        self.staged_bytes += key.len();
        self.staged.insert(key, None);
    }

    pub(super) fn range(
        &self,
        from: &[u8],
        to: &[u8],
        limit: Option<usize>,
        reverse: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let mut layered: Batch = BTreeMap::new();
        let layers = self.sent.iter().map(|sent| &sent.batch);
        for layer in layers.chain(std::iter::once(&self.staged)) {
            for (key, value) in layer.range(from.to_vec()..to.to_vec()) {
                layered.insert(key.clone(), value.clone());
            }
        }
        let mut stored = self.db.iter(Some(from), Some(to), reverse)?.peekable();
        let mut overlay: Overlay = match reverse {
            false => Box::new(layered.into_iter()),
            true => Box::new(layered.into_iter().rev()),
        };
        let mut over = overlay.next();
        let mut rows = Vec::new();
        let wanted = |rows: &Vec<(Vec<u8>, Vec<u8>)>| limit.is_none_or(|limit| rows.len() < limit);
        while wanted(&rows) {
            let next_stored = match stored.peek() {
                Some(Ok((key, _))) => Some(key.clone()),
                Some(Err(_)) => {
                    stored.next().transpose()?;
                    continue;
                }
                None => None,
            };
            let take_over = match (&over, &next_stored) {
                (None, None) => break,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (Some((over_key, _)), Some(stored_key)) => match reverse {
                    false => over_key <= stored_key,
                    true => over_key >= stored_key,
                },
            };
            match take_over {
                true => {
                    let (key, value) = over.take().expect("an overlay row is next");
                    if next_stored.as_ref() == Some(&key) {
                        stored.next();
                    }
                    if let Some(value) = value {
                        rows.push((key, value));
                    }
                    over = overlay.next();
                }
                false => {
                    let (key, value) = stored.next().expect("a stored row is next")?;
                    rows.push((key, value));
                }
            }
        }
        Ok(rows)
    }

    pub(super) fn take(&mut self) -> Token {
        let seq = self.next;
        self.next += 1;
        self.staged_bytes = 0;
        self.sent.push_back(Sent {
            seq,
            batch: std::mem::take(&mut self.staged),
            synced: false,
        });
        Token(seq)
    }

    pub(super) fn commit(&mut self, token: Token) -> Result<Vec<Batch>> {
        if let Some(sent) = self.sent.iter_mut().find(|sent| sent.seq == token.0) {
            sent.synced = true;
        }
        let mut written = Vec::new();
        while let Some(sent) = self.sent.front().filter(|sent| sent.synced) {
            self.db.write(batch_of(&sent.batch))?;
            written.extend(self.sent.pop_front().map(|sent| sent.batch));
        }
        Ok(written)
    }

    pub(super) fn restore(&mut self, token: Token) {
        let Some(at) = self.sent.iter().position(|sent| sent.seq == token.0) else {
            return;
        };
        let Some(sent) = self.sent.remove(at) else {
            return;
        };
        for (key, value) in sent.batch {
            let newer = self.staged.contains_key(&key)
                || self
                    .sent
                    .range(at..)
                    .any(|later| later.batch.contains_key(&key));
            if !newer {
                self.staged_bytes += key.len() + value.as_ref().map_or(0, Vec::len);
                self.staged.insert(key, value);
            }
        }
    }

    pub(super) fn write_through(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        self.db.put(key.clone(), value.clone())?;
        for sent in &mut self.sent {
            if let Some(row) = sent.batch.get_mut(&key) {
                *row = Some(value.clone());
            }
        }
        if let Some(row) = self.staged.get_mut(&key) {
            *row = Some(value);
        }
        Ok(())
    }

    pub(super) fn bump_through(
        &mut self,
        key: &[u8],
        bump: impl Fn(Option<&[u8]>) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let stored = self.db.get(key)?;
        self.db.put(key.to_vec(), bump(stored.as_deref())?)?;
        let layers = self.sent.iter_mut().map(|sent| &mut sent.batch);
        for layer in layers.chain(std::iter::once(&mut self.staged)) {
            if let Some(Some(row)) = layer.get_mut(key) {
                *row = bump(Some(row))?;
            }
        }
        Ok(())
    }

    pub(super) fn spill(&mut self) -> Result<()> {
        if self.staged_bytes >= self.bound {
            self.write_now()?;
        }
        Ok(())
    }

    pub(super) fn write_now(&mut self) -> Result<()> {
        let staged = std::mem::take(&mut self.staged);
        self.staged_bytes = 0;
        let mut batch = WriteBatch::new();
        let mut bytes = 0;
        for (key, value) in staged {
            bytes += key.len() + value.as_ref().map_or(0, Vec::len);
            match value {
                Some(value) => batch.put(key, value),
                None => batch.delete(key),
            }
            if bytes >= self.bound {
                self.db
                    .write(std::mem::replace(&mut batch, WriteBatch::new()))?;
                bytes = 0;
            }
        }
        Ok(self.db.write(batch)?)
    }

    pub(super) fn clear(&mut self) -> Result<()> {
        self.staged.clear();
        self.staged_bytes = 0;
        self.sent.clear();
        let mut batch = WriteBatch::new();
        let mut bytes = 0;
        for row in self.db.iter(None, None, false)? {
            let (key, _) = row?;
            bytes += key.len();
            batch.delete(key);
            if bytes >= self.bound {
                self.db
                    .write(std::mem::replace(&mut batch, WriteBatch::new()))?;
                bytes = 0;
            }
        }
        Ok(self.db.write(batch)?)
    }
}

fn batch_of(rows: &Batch) -> WriteBatch {
    let mut batch = WriteBatch::new();
    for (key, value) in rows {
        match value {
            Some(value) => batch.put(key.clone(), value.clone()),
            None => batch.delete(key.clone()),
        }
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(dir: &tempfile::TempDir) -> Rows {
        Rows::open(&dir.path().join("index")).unwrap()
    }

    fn keys(rows: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<Vec<u8>> {
        rows.into_iter().map(|(key, _)| key).collect()
    }

    #[test]
    fn a_staged_row_reads_at_once_and_after_a_reopen_only_once_committed() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"a".to_vec(), b"1".to_vec());
        assert_eq!(open.get(b"a").unwrap(), Some(b"1".to_vec()));
        let _unsynced = open.take();
        assert_eq!(open.get(b"a").unwrap(), Some(b"1".to_vec()));
        drop(open);
        let mut again = rows(&dir);
        assert_eq!(again.get(b"a").unwrap(), None);
        again.put(b"a".to_vec(), b"1".to_vec());
        let token = again.take();
        again.commit(token).unwrap();
        drop(again);
        assert_eq!(rows(&dir).get(b"a").unwrap(), Some(b"1".to_vec()));
    }

    #[test]
    fn a_later_token_synced_first_commits_only_once_every_earlier_one_has() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"k".to_vec(), b"first".to_vec());
        let first = open.take();
        open.put(b"k".to_vec(), b"second".to_vec());
        let second = open.take();
        open.commit(second).unwrap();
        assert_eq!(open.db.get(b"k").unwrap(), None);
        assert_eq!(open.get(b"k").unwrap(), Some(b"second".to_vec()));
        open.commit(first).unwrap();
        assert_eq!(open.db.get(b"k").unwrap(), Some(b"second".to_vec()));
        assert!(open.sent.is_empty());
    }

    #[test]
    fn a_restored_token_goes_back_under_what_was_staged_since() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"a".to_vec(), b"old".to_vec());
        open.put(b"b".to_vec(), b"only".to_vec());
        let failed = open.take();
        open.put(b"a".to_vec(), b"new".to_vec());
        open.restore(failed);
        assert!(open.sent.is_empty());
        let token = open.take();
        open.commit(token).unwrap();
        assert_eq!(open.db.get(b"a").unwrap(), Some(b"new".to_vec()));
        assert_eq!(open.db.get(b"b").unwrap(), Some(b"only".to_vec()));
    }

    #[test]
    fn a_range_merges_stored_sent_and_staged_rows_either_way_and_drops_deleted_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"a1".to_vec(), b"x".to_vec());
        open.put(b"a2".to_vec(), b"x".to_vec());
        open.put(b"a4".to_vec(), b"x".to_vec());
        open.write_now().unwrap();
        open.delete(b"a1".to_vec());
        let token = open.take();
        open.put(b"a3".to_vec(), b"y".to_vec());
        open.put(b"b1".to_vec(), b"z".to_vec());
        let forward = keys(open.range(b"a", b"b", None, false).unwrap());
        assert_eq!(
            forward,
            vec![b"a2".to_vec(), b"a3".to_vec(), b"a4".to_vec()]
        );
        let first = keys(open.range(b"a", b"b", Some(2), false).unwrap());
        assert_eq!(first, vec![b"a2".to_vec(), b"a3".to_vec()]);
        let last = keys(open.range(b"a", b"b", Some(2), true).unwrap());
        assert_eq!(last, vec![b"a4".to_vec(), b"a3".to_vec()]);
        open.commit(token).unwrap();
    }

    #[test]
    fn a_row_written_through_reads_the_same_from_every_layer_and_after_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"n".to_vec(), b"1".to_vec());
        let _unsynced = open.take();
        open.write_through(b"n".to_vec(), b"2".to_vec()).unwrap();
        assert_eq!(open.get(b"n").unwrap(), Some(b"2".to_vec()));
        drop(open);
        assert_eq!(rows(&dir).get(b"n").unwrap(), Some(b"2".to_vec()));
    }

    #[test]
    fn a_bump_through_reaches_the_store_and_every_layer_holding_the_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"c".to_vec(), vec![1]);
        open.write_now().unwrap();
        open.put(b"c".to_vec(), vec![5]);
        let _unsynced = open.take();
        let add = |row: Option<&[u8]>| Ok(vec![row.map_or(0, |row| row[0]) + 10]);
        open.bump_through(b"c", add).unwrap();
        assert_eq!(open.get(b"c").unwrap(), Some(vec![15]));
        drop(open);
        assert_eq!(rows(&dir).get(b"c").unwrap(), Some(vec![11]));
    }

    #[test]
    fn a_clear_leaves_no_row() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = rows(&dir);
        open.put(b"a".to_vec(), b"x".to_vec());
        open.write_now().unwrap();
        open.put(b"b".to_vec(), b"x".to_vec());
        open.clear().unwrap();
        assert!(open.range(b"", b"\xff", None, false).unwrap().is_empty());
    }
}
