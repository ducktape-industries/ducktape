//! The blob store's index as rows of a database of its own. Rows a segment says again are staged
//! until it is synced, then written in that order by one thread at a time, all that are ready in one
//! write, and others at once, with the rows unlocked as for a lookup. The store's thread leaves no
//! rows to a block.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use disk::Table;
use fluent31::{Options, WriteBatch};

use super::{Error, Result, index_reading, index_writing};

type Row = (Vec<u8>, Vec<u8>);
type Batch = BTreeMap<Vec<u8>, Option<Vec<u8>>>;
type Overlay = Box<dyn Iterator<Item = (Vec<u8>, Option<Vec<u8>>)>>;

/// A row and what it becomes, given what it was.
pub(super) type Bump<'a> = (&'a [u8], &'a dyn Fn(Option<&[u8]>) -> Result<Vec<u8>>);

pub(super) struct Rows {
    db: Arc<Table>,
    bound: usize,
    staged: Batch,
    staged_bytes: usize,
    sent: VecDeque<Sent>,
    next: u64,
    disk: Disk,
    watched: u8,
    /// The rows put under `watched` that are written.
    pub(super) stored: BTreeSet<Vec<u8>>,
    /// Whether a thread has waited for its rows to be stored.
    #[cfg(test)]
    pub(super) waited: bool,
    #[cfg(test)]
    pub(super) walks: std::cell::Cell<usize>,
}

/// Whose rows a batch is: a block's, or an upload's, which no block waits for either, or those of the
/// thread that deletes and tidies.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Writer {
    Block,
    Store,
}

/// What the index's files are doing. `Broken` has no way back but an open: the database takes no write
/// after one failed, and a thread left to wait for that write holds up every block and says nothing.
enum Disk {
    Idle,
    /// The first this many of the sent batches are being written.
    Writing(usize),
    Broken(String),
}

struct Sent {
    seq: u64,
    by: Writer,
    batch: Arc<Batch>,
    bytes: usize,
    synced: bool,
}

#[must_use]
pub(super) struct Token(u64);

#[derive(Clone)]
pub(super) struct Shared {
    open: Arc<Open>,
}

struct Open {
    rows: Mutex<Rows>,
    landed: Condvar,
}

/// Tells every thread that waits for this write if it unwinds.
struct Unwound<'a>(&'a Shared);

impl Drop for Unwound<'_> {
    fn drop(&mut self) {
        self.0.lock().disk = Disk::Broken("the thread that wrote it panicked".to_owned());
        self.0.open.landed.notify_all();
    }
}

impl Shared {
    pub(super) fn new(rows: Rows) -> Shared {
        Shared {
            open: Arc::new(Open {
                rows: Mutex::new(rows),
                landed: Condvar::new(),
            }),
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Rows> {
        self.open
            .rows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let db = {
            let rows = self.lock();
            if let Some(row) = rows.unwritten(key) {
                return Ok(row.clone());
            }
            rows.db.clone()
        };
        index_reading();
        Ok(db.get(key)?)
    }

    pub(super) fn has(&self, key: &[u8]) -> Result<bool> {
        Ok(self.get(key)?.is_some())
    }

    pub(super) fn range(
        &self,
        from: &[u8],
        to: &[u8],
        limit: Option<usize>,
        reverse: bool,
    ) -> Result<Vec<Row>> {
        let (layered, db, stood) = {
            let rows = self.lock();
            #[cfg(test)]
            rows.walks.set(rows.walks.get() + 1);
            let mut layered: Batch = BTreeMap::new();
            let layers = rows.sent.iter().map(|sent| &*sent.batch);
            for layer in layers.chain(std::iter::once(&rows.staged)) {
                for (key, value) in layer.range(from.to_vec()..to.to_vec()) {
                    layered.insert(key.clone(), value.clone());
                }
            }
            (layered, rows.db.clone(), rows.db.snapshot())
        };
        index_reading();
        let mut stored = db
            .iter_at(Some(from), Some(to), reverse, &stood)?
            .peekable();
        let mut overlay: Overlay = match reverse {
            false => Box::new(layered.into_iter()),
            true => Box::new(layered.into_iter().rev()),
        };
        let mut over = overlay.next();
        let mut rows = Vec::new();
        let wanted = |rows: &Vec<Row>| limit.is_none_or(|limit| rows.len() < limit);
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

    /// The bytes these rows name are synced: writes them once every row staged before them is. A block
    /// leaves them to the thread whose rows are ahead and returns at once, for a segment holds what
    /// they say. The store's thread returns only once its rows are stored: it drops the marks it read
    /// after that, and a mark dropped before leaves a blob nothing deletes any more.
    pub(super) fn commit(&self, token: Token) -> Result<()> {
        let mut rows = self.lock();
        let Some(sent) = rows.sent.iter_mut().find(|sent| sent.seq == token.0) else {
            return Ok(());
        };
        sent.synced = true;
        let by = sent.by;
        let until = (by == Writer::Store).then_some(token.0);
        self.write_ready(rows, by, until)
    }

    /// Writes these rows before any staged so far, whose bumped rows are bumped with them: once this
    /// returns they are stored.
    pub(super) fn write_first(&self, by: Writer, puts: Vec<Row>, bumps: &[Bump<'_>]) -> Result<()> {
        let mut rows = self.lock();
        let seq = rows.stage_first(by, puts, bumps)?;
        self.write_ready(rows, by, Some(seq))
    }

    pub(super) fn store(
        &self,
        rows: impl IntoIterator<Item = (Vec<u8>, Option<Vec<u8>>)>,
    ) -> Result<()> {
        let (db, bound) = {
            let rows = self.lock();
            (rows.db.clone(), rows.bound)
        };
        index_writing();
        write_all(&db, bound, rows)
    }

    /// Deletes the rows of a range that were stored as they were said.
    pub(super) fn clear_stored(&self, from: &[u8], to: &[u8]) -> Result<()> {
        let (db, bound) = {
            let rows = self.lock();
            (rows.db.clone(), rows.bound)
        };
        index_writing();
        clear_range(&db, bound, Some(from), Some(to))
    }

    /// The segments of these rows did not sync: stages them again.
    pub(super) fn restore(&self, token: Token) {
        self.lock().restore(token);
        self.open.landed.notify_all();
    }

    /// Writes the batches this writer may, in order, and waits until the one named is stored.
    fn write_ready<'a>(
        &'a self,
        mut rows: MutexGuard<'a, Rows>,
        by: Writer,
        until: Option<u64>,
    ) -> Result<()> {
        loop {
            let idle = match &rows.disk {
                Disk::Idle => true,
                Disk::Writing(_) => false,
                Disk::Broken(why) => return Err(Error::IndexBroken(why.clone())),
            };
            let ready = match idle {
                true => rows.ready(by),
                false => Vec::new(),
            };
            if !ready.is_empty() {
                rows.disk = Disk::Writing(ready.len());
                let db = rows.db.clone();
                drop(rows);
                let unwound = Unwound(self);
                index_writing();
                let wrote = db.write(batch_of(&ready));
                rows = self.lock();
                std::mem::forget(unwound);
                rows.disk = match &wrote {
                    Ok(()) => Disk::Idle,
                    Err(error) => Disk::Broken(error.to_string()),
                };
                if wrote.is_ok() {
                    rows.landed(ready.len());
                }
                self.open.landed.notify_all();
                wrote?;
                continue;
            }
            let stored = until.is_none_or(|seq| rows.sent.iter().all(|sent| sent.seq != seq));
            if stored {
                return Ok(());
            }
            #[cfg(test)]
            {
                rows.waited = true;
            }
            rows = self
                .open
                .landed
                .wait(rows)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Rows {
    pub(super) fn open(dir: &Path, watched: u8) -> Result<Rows> {
        let options = || Options {
            wasm_enabled: false,
            max_key_size: usize::MAX,
            max_value_size: usize::MAX,
            max_txn_write_bytes: usize::MAX,
            ..Options::default()
        };
        let bound = options().memtable_size;
        Ok(Rows {
            db: Arc::new(Table::open(dir, options)?),
            bound,
            staged: Batch::new(),
            staged_bytes: 0,
            sent: VecDeque::new(),
            next: 0,
            disk: Disk::Idle,
            watched,
            stored: BTreeSet::new(),
            #[cfg(test)]
            waited: false,
            #[cfg(test)]
            walks: std::cell::Cell::new(0),
        })
    }

    pub(super) fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        match self.unwritten(key) {
            Some(row) => Ok(row.clone()),
            None => Ok(self.db.get(key)?),
        }
    }

    /// What the database does not hold yet of the row: its newest staged or sent value.
    fn unwritten(&self, key: &[u8]) -> Option<&Option<Vec<u8>>> {
        let sent = || self.sent.iter().rev().find_map(|sent| sent.batch.get(key));
        self.staged.get(key).or_else(sent)
    }

    /// The row as the first `sent` batches leave it.
    fn sent_or_stored(&self, sent: usize, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let row = self
            .sent
            .iter()
            .take(sent)
            .rev()
            .find_map(|sent| sent.batch.get(key));
        match row {
            Some(row) => Ok(row.clone()),
            None => Ok(self.db.get(key)?),
        }
    }

    pub(super) fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.staged_bytes += key.len() + value.len();
        self.staged.insert(key, Some(value));
    }

    pub(super) fn delete(&mut self, key: Vec<u8>) {
        self.staged_bytes += key.len();
        self.staged.insert(key, None);
    }

    pub(super) fn take(&mut self, by: Writer) -> Token {
        self.staged_bytes = 0;
        let batch = std::mem::take(&mut self.staged);
        let at = self.sent.len();
        Token(self.send(by, at, batch, false))
    }

    fn send(&mut self, by: Writer, at: usize, batch: Batch, synced: bool) -> u64 {
        let seq = self.next;
        self.next += 1;
        let bytes = |(key, value): (&Vec<u8>, &Option<Vec<u8>>)| {
            key.len() + value.as_ref().map_or(0, Vec::len)
        };
        let sent = Sent {
            seq,
            by,
            bytes: batch.iter().map(bytes).sum(),
            batch: Arc::new(batch),
            synced,
        };
        self.sent.insert(at, sent);
        seq
    }

    fn stage_first(&mut self, by: Writer, puts: Vec<Row>, bumps: &[Bump<'_>]) -> Result<u64> {
        let at = match self.disk {
            Disk::Writing(sent) => sent,
            Disk::Idle | Disk::Broken(_) => 0,
        };
        let mut first: Batch = puts
            .into_iter()
            .map(|(key, value)| (key, Some(value)))
            .collect();
        for (key, bump) in bumps {
            let was = self.sent_or_stored(at, key)?;
            first.insert(key.to_vec(), Some(bump(was.as_deref())?));
            let later = self.sent.iter_mut().skip(at);
            let layers = later.map(|sent| Arc::make_mut(&mut sent.batch));
            for layer in layers.chain(std::iter::once(&mut self.staged)) {
                if let Some(Some(row)) = layer.get_mut(*key) {
                    *row = bump(Some(row))?;
                }
            }
        }
        Ok(self.send(by, at, first, true))
    }

    /// The batches this writer may write next, one or as many more as stay within the database's bound:
    /// one write for each would let those that come meanwhile pile up, and every lookup reads through
    /// what is piled up. A block that wrote the store's rows would wait for a deletion.
    fn ready(&self, by: Writer) -> Vec<Arc<Batch>> {
        let may = |sent: &&Sent| sent.synced && (by == Writer::Store || sent.by == Writer::Block);
        let mut bytes = 0;
        self.sent
            .iter()
            .take_while(may)
            .take_while(|sent| {
                let fits = bytes == 0 || bytes + sent.bytes <= self.bound;
                bytes += sent.bytes;
                fits
            })
            .map(|sent| sent.batch.clone())
            .collect()
    }

    fn landed(&mut self, count: usize) {
        for sent in self.sent.drain(..count) {
            let watched = |(row, value): &(&Vec<u8>, &Option<Vec<u8>>)| {
                row.first() == Some(&self.watched) && value.is_some()
            };
            let stored = sent.batch.iter().filter(watched);
            self.stored.extend(stored.map(|(row, _)| row.clone()));
        }
    }

    fn restore(&mut self, token: Token) {
        let Some(at) = self.sent.iter().position(|sent| sent.seq == token.0) else {
            return;
        };
        let Some(sent) = self.sent.remove(at) else {
            return;
        };
        for (key, value) in Arc::unwrap_or_clone(sent.batch) {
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

    pub(super) fn spill(&mut self) -> Result<()> {
        if self.staged_bytes >= self.bound {
            self.write_now()?;
        }
        Ok(())
    }

    pub(super) fn write_now(&mut self) -> Result<()> {
        let staged = std::mem::take(&mut self.staged);
        self.staged_bytes = 0;
        write_all(&self.db, self.bound, staged)
    }

    pub(super) fn clear(&mut self) -> Result<()> {
        self.staged.clear();
        self.staged_bytes = 0;
        self.sent.clear();
        clear_range(&self.db, self.bound, None, None)
    }
}

fn clear_range(db: &Table, bound: usize, from: Option<&[u8]>, to: Option<&[u8]>) -> Result<()> {
    let mut batch = WriteBatch::new();
    let mut bytes = 0;
    for row in db.iter(from, to, false)? {
        let (key, _) = row?;
        bytes += key.len();
        batch.delete(key);
        if bytes >= bound {
            db.write(std::mem::replace(&mut batch, WriteBatch::new()))?;
            bytes = 0;
        }
    }
    Ok(db.write(batch)?)
}

fn write_all(
    db: &Table,
    bound: usize,
    rows: impl IntoIterator<Item = (Vec<u8>, Option<Vec<u8>>)>,
) -> Result<()> {
    let mut batch = WriteBatch::new();
    let mut bytes = 0;
    for (key, value) in rows {
        bytes += key.len() + value.as_ref().map_or(0, Vec::len);
        match value {
            Some(value) => batch.put(key, value),
            None => batch.delete(key),
        }
        if bytes >= bound {
            db.write(std::mem::replace(&mut batch, WriteBatch::new()))?;
            bytes = 0;
        }
    }
    Ok(db.write(batch)?)
}

/// These batches as one, a row as the last of them has it.
fn batch_of(sent: &[Arc<Batch>]) -> WriteBatch {
    let mut rows: BTreeMap<&Vec<u8>, &Option<Vec<u8>>> = BTreeMap::new();
    for batch in sent {
        rows.extend(batch.iter());
    }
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

    fn shared(dir: &tempfile::TempDir) -> Shared {
        Shared::new(Rows::open(&dir.path().join("index"), b'z').unwrap())
    }

    fn keys(rows: Vec<Row>) -> Vec<Vec<u8>> {
        rows.into_iter().map(|(key, _)| key).collect()
    }

    fn stored(open: &Shared, key: &[u8]) -> Option<Vec<u8>> {
        open.lock().db.get(key).unwrap()
    }

    fn plus_ten(row: Option<&[u8]>) -> Result<Vec<u8>> {
        Ok(vec![row.map_or(0, |row| row[0]) + 10])
    }

    #[test]
    fn a_staged_row_reads_at_once_and_after_a_reopen_only_once_committed() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"a".to_vec(), b"1".to_vec());
        assert_eq!(open.lock().get(b"a").unwrap(), Some(b"1".to_vec()));
        let _unsynced = open.lock().take(Writer::Block);
        assert_eq!(open.lock().get(b"a").unwrap(), Some(b"1".to_vec()));
        drop(open);
        let again = shared(&dir);
        assert_eq!(again.lock().get(b"a").unwrap(), None);
        again.lock().put(b"a".to_vec(), b"1".to_vec());
        let token = again.lock().take(Writer::Block);
        again.commit(token).unwrap();
        drop(again);
        assert_eq!(stored(&shared(&dir), b"a"), Some(b"1".to_vec()));
    }

    #[test]
    fn a_later_token_synced_first_commits_only_once_every_earlier_one_has() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"k".to_vec(), b"first".to_vec());
        let first = open.lock().take(Writer::Block);
        open.lock().put(b"k".to_vec(), b"second".to_vec());
        let second = open.lock().take(Writer::Block);
        open.commit(second).unwrap();
        assert_eq!(stored(&open, b"k"), None);
        assert_eq!(open.lock().get(b"k").unwrap(), Some(b"second".to_vec()));
        open.commit(first).unwrap();
        assert_eq!(stored(&open, b"k"), Some(b"second".to_vec()));
        assert!(open.lock().sent.is_empty());
    }

    #[test]
    fn a_restored_token_goes_back_under_what_was_staged_since() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"a".to_vec(), b"old".to_vec());
        open.lock().put(b"b".to_vec(), b"only".to_vec());
        let failed = open.lock().take(Writer::Block);
        open.lock().put(b"a".to_vec(), b"new".to_vec());
        open.restore(failed);
        assert!(open.lock().sent.is_empty());
        let token = open.lock().take(Writer::Block);
        open.commit(token).unwrap();
        assert_eq!(stored(&open, b"a"), Some(b"new".to_vec()));
        assert_eq!(stored(&open, b"b"), Some(b"only".to_vec()));
    }

    #[test]
    fn a_range_merges_stored_sent_and_staged_rows_either_way_and_drops_deleted_ones() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(&dir);
        let mut open = shared.lock();
        open.put(b"a1".to_vec(), b"x".to_vec());
        open.put(b"a2".to_vec(), b"x".to_vec());
        open.put(b"a4".to_vec(), b"x".to_vec());
        open.write_now().unwrap();
        open.delete(b"a1".to_vec());
        let token = open.take(Writer::Block);
        open.put(b"a3".to_vec(), b"y".to_vec());
        open.put(b"b1".to_vec(), b"z".to_vec());
        drop(open);
        let forward = keys(shared.range(b"a", b"b", None, false).unwrap());
        assert_eq!(
            forward,
            vec![b"a2".to_vec(), b"a3".to_vec(), b"a4".to_vec()]
        );
        let first = keys(shared.range(b"a", b"b", Some(2), false).unwrap());
        assert_eq!(first, vec![b"a2".to_vec(), b"a3".to_vec()]);
        let last = keys(shared.range(b"a", b"b", Some(2), true).unwrap());
        assert_eq!(last, vec![b"a4".to_vec(), b"a3".to_vec()]);
        shared.commit(token).unwrap();
    }

    #[test]
    fn rows_written_first_are_stored_at_once_and_bump_every_layer_staged_before() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"c".to_vec(), vec![1]);
        open.lock().write_now().unwrap();
        open.lock().put(b"c".to_vec(), vec![5]);
        let unsynced = open.lock().take(Writer::Store);
        open.lock().put(b"c".to_vec(), vec![6]);
        let puts = vec![(b"n".to_vec(), b"2".to_vec())];
        open.write_first(Writer::Block, puts, &[(b"c", &plus_ten)])
            .unwrap();
        assert_eq!(stored(&open, b"n"), Some(b"2".to_vec()));
        assert_eq!(stored(&open, b"c"), Some(vec![11]));
        assert_eq!(open.lock().get(b"c").unwrap(), Some(vec![16]));
        open.commit(unsynced).unwrap();
        assert_eq!(stored(&open, b"c"), Some(vec![15]));
    }

    #[test]
    fn rows_that_come_while_others_are_written_are_written_after_them_by_the_same_thread() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"c".to_vec(), vec![1]);
        let first = open.lock().take(Writer::Block);
        let (reached, at_the_write) = std::sync::mpsc::sync_channel(0);
        let (go, going) = std::sync::mpsc::sync_channel::<()>(0);
        let writer = std::thread::spawn({
            let open = open.clone();
            move || {
                let mut once = Some(());
                super::super::on_disk(move |_| {
                    if once.take().is_some() {
                        reached.send(()).unwrap();
                        going.recv().unwrap();
                    }
                });
                open.commit(first).unwrap();
            }
        });
        at_the_write.recv().unwrap();
        open.lock().put(b"c".to_vec(), vec![2]);
        open.lock().put(b"zeta".to_vec(), Vec::new());
        let second = open.lock().take(Writer::Block);
        open.commit(second).unwrap();
        assert_eq!(stored(&open, b"c"), None, "the first write is still held");
        assert_eq!(open.lock().get(b"c").unwrap(), Some(vec![2]));
        assert!(open.lock().stored.is_empty());
        let ahead = std::thread::spawn({
            let open = open.clone();
            move || {
                let puts = vec![(b"n".to_vec(), b"2".to_vec())];
                open.write_first(Writer::Block, puts, &[(b"c", &plus_ten)])
                    .unwrap();
                stored(&open, b"n")
            }
        });
        go.send(()).unwrap();
        writer.join().unwrap();
        assert_eq!(ahead.join().unwrap(), Some(b"2".to_vec()));
        assert_eq!(stored(&open, b"c"), Some(vec![12]));
        assert!(open.lock().stored.contains(&b"zeta"[..]));
        assert!(open.lock().sent.is_empty());
    }

    #[test]
    fn every_batch_that_comes_while_one_is_written_is_written_with_the_next() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        let writes = std::rc::Rc::new(std::cell::Cell::new(0));
        super::super::on_disk({
            let (open, writes) = (open.clone(), writes.clone());
            move |_| {
                writes.set(writes.get() + 1);
                let first = writes.get() == 1;
                if !first {
                    return;
                }
                for n in 0..100u8 {
                    open.lock().put(vec![b'k', n], vec![n]);
                    open.lock().put(b"newest".to_vec(), vec![n]);
                    let token = open.lock().take(Writer::Block);
                    open.commit(token).unwrap();
                }
            }
        });
        open.lock().put(b"first".to_vec(), Vec::new());
        let first = open.lock().take(Writer::Block);
        open.commit(first).unwrap();
        assert_eq!(writes.get(), 2, "the first alone, then a hundred at once");
        assert!(open.lock().sent.is_empty());
        assert_eq!(stored(&open, &[b'k', 42]), Some(vec![42]));
        assert_eq!(stored(&open, b"newest"), Some(vec![99]));
    }

    #[test]
    fn a_block_leaves_the_stores_rows_to_its_thread_which_returns_once_they_are_stored() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"block".to_vec(), b"1".to_vec());
        let block = open.lock().take(Writer::Block);
        open.lock().put(b"store".to_vec(), b"2".to_vec());
        let store = open.lock().take(Writer::Store);
        let blocking = std::thread::spawn({
            let open = open.clone();
            move || {
                let writes = std::rc::Rc::new(std::cell::Cell::new(0));
                super::super::on_disk({
                    let (open, writes) = (open.clone(), writes.clone());
                    move |_| {
                        writes.set(writes.get() + 1);
                        while open.lock().sent.iter().any(|sent| !sent.synced) {
                            std::thread::yield_now();
                        }
                    }
                });
                open.commit(block).unwrap();
                writes.get()
            }
        });
        open.commit(store).unwrap();
        assert_eq!(stored(&open, b"store"), Some(b"2".to_vec()));
        assert_eq!(blocking.join().unwrap(), 1, "the block wrote its own rows");
    }

    #[test]
    fn a_write_that_breaks_off_is_told_to_the_block_that_waits_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"store".to_vec(), b"1".to_vec());
        let store = open.lock().take(Writer::Store);
        let (reached, at_the_write) = std::sync::mpsc::sync_channel(0);
        let (go, going) = std::sync::mpsc::sync_channel::<()>(0);
        let writer = std::thread::spawn({
            let open = open.clone();
            move || {
                super::super::on_disk(move |_| {
                    reached.send(()).unwrap();
                    going.recv().unwrap();
                    panic!("the disk is gone");
                });
                let _ = open.commit(store);
            }
        });
        at_the_write.recv().unwrap();
        let block = std::thread::spawn({
            let open = open.clone();
            move || {
                let puts = vec![(b"segment".to_vec(), b"2".to_vec())];
                open.write_first(Writer::Block, puts, &[])
            }
        });
        while !open.lock().waited {
            std::thread::yield_now();
        }
        go.send(()).unwrap();
        assert!(writer.join().is_err());
        let told = block.join().unwrap();
        assert!(matches!(told, Err(Error::IndexBroken(_))), "{told:?}");
        open.lock().put(b"later".to_vec(), b"3".to_vec());
        let later = open.lock().take(Writer::Block);
        assert!(open.commit(later).is_err());
    }

    #[test]
    fn a_row_is_read_from_the_disk_with_the_rows_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let open = shared(&dir);
        open.lock().put(b"a".to_vec(), b"1".to_vec());
        open.lock().write_now().unwrap();
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        super::super::on_index_read({
            let (open, reads) = (open.clone(), reads.clone());
            move || {
                assert!(open.open.rows.try_lock().is_ok(), "the rows are held");
                reads.set(reads.get() + 1);
            }
        });
        assert_eq!(open.get(b"a").unwrap(), Some(b"1".to_vec()));
        let all = open.range(b"a", b"b", None, false).unwrap();
        assert_eq!(keys(all), vec![b"a".to_vec()]);
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn a_clear_leaves_no_row() {
        let dir = tempfile::tempdir().unwrap();
        let shared = shared(&dir);
        let mut open = shared.lock();
        open.put(b"a".to_vec(), b"x".to_vec());
        open.write_now().unwrap();
        open.put(b"b".to_vec(), b"x".to_vec());
        open.clear().unwrap();
        drop(open);
        assert!(shared.range(b"", b"\xff", None, false).unwrap().is_empty());
    }
}
