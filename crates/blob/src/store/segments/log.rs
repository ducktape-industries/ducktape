//! The log's index kept as rows: where each held blob's record lies, the tombs still needed and each
//! segment's accounting, read and changed a row at a time, so an open reads only the segments a stop
//! can have left ahead of their rows.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::super::frames;
use super::super::rows::{Rows, Token};
use super::*;

const ROW_LAID: &[u8] = b"m";
const ROW_NEXT: &[u8] = b"n";
const ROW_TOTALS: &[u8] = b"u";
const ROW_BLOB: u8 = b'b';
const ROW_TOMB: u8 = b't';
const ROW_SUMMARY: u8 = b's';
const ROW_HELD: u8 = b'h';
const ROW_KEPT: u8 = b'o';
const ROW_TARGETED: u8 = b'g';
const ROW_LEFT: u8 = b'l';
const ROW_WORN: u8 = b'w';
const ROW_LARGE: u8 = b'd';
const ROW_KIND: u8 = b'k';
const ROW_STREAM: u8 = b'r';
const ROW_OPEN: u8 = b'x';
const ROW_LEFT_TO_REMOVE: u8 = b'z';
const INDEXED: &str = "indexed";

type Step = (u64, Option<(BlobId, Logged)>, Option<(Put, u64)>);

#[derive(Clone, BorshSerialize, BorshDeserialize)]
struct BlobRow {
    logged: Logged,
    dependents: u32,
    left: Vec<u64>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub(super) struct Summary {
    copied: bool,
    len: u64,
    live: u64,
    dead: u64,
    records: u64,
    tombs: u64,
    whole: u64,
    damaged: Option<u64>,
}

impl Summary {
    fn stream(&self) -> Stream {
        match self.copied {
            true => Stream::Copied,
            false => Stream::Applied,
        }
    }

    fn worn(&self) -> Option<u8> {
        if self.damaged.is_some() {
            return None;
        }
        let wasted = self.dead > 0 && self.dead >= self.live;
        let unframed = self.whole > 0;
        match (wasted, unframed) {
            (true, _) => Some(0),
            (false, true) => Some(1),
            (false, false) => None,
        }
    }
}

#[derive(Clone, Copy, Default, BorshSerialize, BorshDeserialize)]
struct Totals {
    segments: u64,
    segment_bytes: u64,
    live: u64,
    dead: u64,
    records: u64,
}

pub(in crate::store) type Shared = Arc<Mutex<Rows>>;

pub(in crate::store) struct Log {
    dir: PathBuf,
    framed: PathBuf,
    segment_bytes: u64,
    next: Arc<AtomicU64>,
    rows: Shared,
    files: HashMap<u64, Arc<fs::File>>,
    kinds: Vec<String>,
    kind_of: HashMap<String, u32>,
    active: u64,
    copying: Option<u64>,
    dirty: BTreeSet<u64>,
    made: bool,
    rolling: Duration,
    pins: HashMap<BlobId, u32>,
    doomed: BTreeSet<BlobId>,
    freed: Vec<BlobId>,
    laying: bool,
}

fn key(tag: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut key = vec![tag];
    for part in parts {
        key.extend_from_slice(part);
    }
    key
}

fn encoded<T: BorshSerialize>(value: &T) -> Vec<u8> {
    borsh::to_vec(value).expect("an index row encodes")
}

fn decoded<T: BorshDeserialize>(bytes: &[u8]) -> Result<T> {
    borsh::from_slice(bytes).map_err(|_| {
        Error::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            "a row of the blob index does not decode",
        ))
    })
}

fn put_key(put: &Put) -> Vec<u8> {
    let mut key = encoded(&put.0);
    key.extend_from_slice(&put.1.segment.to_be_bytes());
    key.extend_from_slice(&put.1.at.to_be_bytes());
    key
}

fn end_of(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < u8::MAX {
            end.push(last + 1);
            return end;
        }
    }
    vec![u8::MAX; prefix.len() + 1]
}

fn stream_tag(stream: Stream) -> u8 {
    match stream {
        Stream::Applied => b'a',
        Stream::Copied => b'c',
    }
}

fn worn_key(rank: u8, n: u64) -> Vec<u8> {
    key(ROW_WORN, &[&[rank], &n.to_be_bytes()])
}

pub(super) fn register(rows: &Shared, next: &AtomicU64, stream: Stream) -> Result<u64> {
    let n = next.fetch_add(1, Ordering::Relaxed);
    let mut rows = lock(rows);
    let summary = Summary {
        copied: stream == Stream::Copied,
        len: MARKED,
        ..Summary::default()
    };
    rows.write_through(key(ROW_SUMMARY, &[&n.to_be_bytes()]), encoded(&summary))?;
    rows.write_through(
        key(ROW_STREAM, &[&[stream_tag(stream)], &n.to_be_bytes()]),
        Vec::new(),
    )?;
    rows.write_through(key(ROW_OPEN, &[&n.to_be_bytes()]), Vec::new())?;
    let recorded = match rows.get(ROW_NEXT)? {
        Some(bytes) => decoded::<u64>(&bytes)?,
        None => 0,
    };
    rows.write_through(ROW_NEXT.to_vec(), encoded(&recorded.max(n + 1)))?;
    rows.bump_through(ROW_TOTALS, |bytes| {
        let mut totals = bytes.map_or(Ok(Totals::default()), decoded::<Totals>)?;
        totals.segments += 1;
        totals.segment_bytes += MARKED;
        Ok(encoded(&totals))
    })?;
    Ok(n)
}

fn lock(rows: &Shared) -> MutexGuard<'_, Rows> {
    rows.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Log {
    pub(in crate::store) fn open(
        dir: &Path,
        heads: &Path,
        framed: &Path,
        index: &Path,
        segment_bytes: u64,
        frame: u64,
    ) -> Result<(Log, Copier)> {
        fs::create_dir_all(dir)?;
        fs::create_dir_all(framed)?;
        let rows: Shared = Arc::new(Mutex::new(Rows::open(index)?));
        let mut log = Log {
            dir: dir.to_path_buf(),
            framed: framed.to_path_buf(),
            segment_bytes,
            next: Arc::new(AtomicU64::new(1)),
            rows,
            files: HashMap::new(),
            kinds: Vec::new(),
            kind_of: HashMap::new(),
            active: 0,
            copying: None,
            dirty: BTreeSet::new(),
            made: false,
            rolling: Duration::ZERO,
            pins: HashMap::new(),
            doomed: BTreeSet::new(),
            freed: Vec::new(),
            laying: false,
        };
        let laid = log.rows().has(ROW_LAID)? && heads.join(INDEXED).is_file();
        match laid {
            true => log.reopen()?,
            false => log.lay(heads)?,
        }
        log.load_doomed()?;
        let left = log.left_behind()?;
        super::super::remove_left(&left)?;
        log.removed(left);
        let token = log.rows().take();
        log.rows().commit(token)?;
        let active = match log.copying {
            Some(n) => Some((n, log.file(n)?, log.summary(n)?.len)),
            None => None,
        };
        let copier = Copier {
            dir: dir.to_path_buf(),
            segment_bytes,
            frame,
            next: log.next.clone(),
            rows: log.rows.clone(),
            active,
            touched: BTreeMap::new(),
            dirty: BTreeSet::new(),
            made: false,
            appended: 0,
        };
        Ok((log, copier))
    }

    fn rows(&self) -> MutexGuard<'_, Rows> {
        lock(&self.rows)
    }

    fn load_kinds(&mut self) -> Result<()> {
        let rows = self
            .rows()
            .range(&[ROW_KIND], &[ROW_KIND + 1], None, false)?;
        for (_, name) in rows {
            let name = String::from_utf8(name).map_err(|_| {
                Error::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a kind row is not text",
                ))
            })?;
            let n = self.kinds.len() as u32;
            self.kind_of.insert(name.clone(), n);
            self.kinds.push(name);
        }
        Ok(())
    }

    fn reopen(&mut self) -> Result<()> {
        self.load_kinds()?;
        let next = match self.rows().get(ROW_NEXT)? {
            Some(bytes) => decoded::<u64>(&bytes)?,
            None => 1,
        };
        self.next.store(next, Ordering::Relaxed);
        let open = self
            .rows()
            .range(&[ROW_OPEN], &[ROW_OPEN + 1], None, false)?;
        let mut streams: Vec<(u64, Stream)> = Vec::new();
        for (row, _) in open {
            let n = u64::from_be_bytes(row[1..9].try_into().expect("an open row names a segment"));
            let Some(summary) = self.summary_of(n)? else {
                self.rows().delete(row);
                continue;
            };
            let file = match fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.path(n))
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    self.forget(n, &summary)?;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let len = file.metadata()?.len();
            self.files.insert(n, Arc::new(file));
            if len < summary.len {
                self.adjust(n, |summary| {
                    summary.damaged = Some(summary.damaged.unwrap_or(len).min(len))
                })?;
            }
            streams.push((n, summary.stream()));
        }
        let newest = |want: Stream| {
            streams
                .iter()
                .filter(|(_, stream)| *stream == want)
                .map(|(n, _)| *n)
                .max()
        };
        let (applied, copied) = (newest(Stream::Applied), newest(Stream::Copied));
        for (n, stream) in streams.clone() {
            let newest = Some(n) == applied || Some(n) == copied;
            self.replay(n, stream, newest)?;
            self.files[&n].sync_data()?;
            if !newest {
                self.rows().delete(key(ROW_OPEN, &[&n.to_be_bytes()]));
            }
        }
        let open = |log: &Log, n: u64| -> Result<bool> {
            let summary = log.summary(n)?;
            Ok(summary.len < log.segment_bytes && summary.damaged.is_none())
        };
        match applied {
            Some(n) if open(self, n)? => self.active = n,
            Some(n) => {
                self.rows().delete(key(ROW_OPEN, &[&n.to_be_bytes()]));
                self.roll()?;
            }
            None => self.roll()?,
        }
        self.copying = match copied {
            Some(n) if open(self, n)? => Some(n),
            Some(n) => {
                self.rows().delete(key(ROW_OPEN, &[&n.to_be_bytes()]));
                None
            }
            None => None,
        };
        Ok(())
    }

    fn forget(&mut self, n: u64, summary: &Summary) -> Result<()> {
        let mut rows = self.rows();
        rows.delete(key(ROW_OPEN, &[&n.to_be_bytes()]));
        rows.delete(key(ROW_SUMMARY, &[&n.to_be_bytes()]));
        rows.delete(key(
            ROW_STREAM,
            &[&[stream_tag(summary.stream())], &n.to_be_bytes()],
        ));
        drop(rows);
        self.totals(|totals| {
            totals.segments = totals.segments.saturating_sub(1);
            totals.segment_bytes = totals.segment_bytes.saturating_sub(summary.len);
        })
    }

    fn replay(&mut self, n: u64, stream: Stream, newest: bool) -> Result<()> {
        let from = self.summary(n)?.len;
        let mut found = Found::default();
        self.scan(n, from, newest, &mut found)?;
        let mut steps: Vec<Step> = Vec::new();
        for (id, logged) in found.records {
            steps.push((logged.at, Some((id, logged)), None));
        }
        for (put, _, at, size) in found.tombs {
            steps.push((at, None, Some((put, size))));
        }
        steps.sort_by_key(|(at, _, _)| *at);
        for (at, record, tomb) in steps {
            match (stream, record, tomb) {
                (Stream::Applied, Some((id, logged)), _) => self.held(id, logged)?,
                (Stream::Copied, Some((id, logged)), _) => {
                    self.adjust(n, |summary| summary.dead += logged.size())?;
                    self.stray(id, logged.origin, n)?;
                }
                (Stream::Applied, None, Some((put, size))) => {
                    let held = self.blob(&put.0)?.filter(|row| row.logged.origin == put.1);
                    let targets = match held {
                        Some(row) => {
                            let mut targets = self.kill(&put.0)?;
                            targets.push(row.logged.segment);
                            targets
                        }
                        None => Vec::new(),
                    };
                    self.keep_tomb(put, n, at, size, targets)?;
                }
                (Stream::Copied, None, Some((_, size))) => {
                    self.adjust(n, |summary| summary.dead += size)?;
                }
                (_, None, None) => {}
            }
        }
        Ok(())
    }

    fn lay(&mut self, heads: &Path) -> Result<()> {
        self.laying = true;
        self.rows().clear()?;
        let mut numbers = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let number = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u64>().ok());
            numbers.extend(number);
        }
        numbers.sort_unstable();
        let next = numbers.last().map_or(1, |n| n + 1);
        self.next.store(next, Ordering::Relaxed);
        self.rows().put(ROW_NEXT.to_vec(), encoded(&next));
        let mut streams = Vec::new();
        for n in numbers {
            if let Some(stream) = self.mark(n)? {
                streams.push((n, stream));
            }
        }
        let newest = |want: Stream| {
            streams
                .iter()
                .filter(|(_, stream)| *stream == want)
                .map(|(n, _)| *n)
                .next_back()
        };
        let (applied, copied) = (newest(Stream::Applied), newest(Stream::Copied));
        let mut found = Found::default();
        for (n, _) in &streams {
            let newest = Some(*n) == applied || Some(*n) == copied;
            match newest {
                true => self.scan(*n, MARKED, true, &mut found)?,
                false => self.sealed(heads, *n, &mut found)?,
            }
        }
        self.resolve(found)?;
        let open = |log: &Log, n: &u64| -> Result<bool> {
            let summary = log.summary(*n)?;
            Ok(summary.len < log.segment_bytes && summary.damaged.is_none())
        };
        let applied = match applied {
            Some(n) if open(self, &n)? => Some(n),
            _ => None,
        };
        let copied = match copied {
            Some(n) if open(self, &n)? => Some(n),
            _ => None,
        };
        for n in applied.iter().chain(copied.iter()) {
            self.rows()
                .put(key(ROW_OPEN, &[&n.to_be_bytes()]), Vec::new());
        }
        self.rows().write_now()?;
        match applied {
            Some(n) => self.active = n,
            None => self.roll()?,
        }
        self.copying = copied;
        self.rows().put(ROW_LAID.to_vec(), Vec::new());
        self.rows().write_now()?;
        fs::create_dir_all(heads)?;
        fs::write(heads.join(INDEXED), b"")?;
        synced_dir(heads)?;
        self.laying = false;
        Ok(())
    }

    fn mark(&mut self, n: u64) -> Result<Option<Stream>> {
        let file = Arc::new(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.path(n))?,
        );
        let len = file.metadata()?.len();
        let mut magic = [0u8; 8];
        let marked = filled(&mut &*file, &mut magic)?;
        let stream = match magic {
            APPLIED if marked => Some(Stream::Applied),
            COPIED if marked => Some(Stream::Copied),
            _ => None,
        };
        let made_and_cut = stream.is_none() && len <= MARKED;
        if made_and_cut {
            drop(file);
            gone(fs::remove_file(self.path(n)))?;
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_segment_unmarked_removed",
                path = %self.path(n).display(),
                len,
                "a blob segment a stop cut before its first mark holds no record; it is removed"
            );
            return Ok(None);
        }
        let stream_of = stream.unwrap_or(Stream::Applied);
        let summary = Summary {
            copied: stream_of == Stream::Copied,
            ..Summary::default()
        };
        self.files.insert(n, file);
        self.rows().put(
            key(ROW_STREAM, &[&[stream_tag(stream_of)], &n.to_be_bytes()]),
            Vec::new(),
        );
        self.write_summary(n, None, summary)?;
        self.adjust(n, |summary| summary.len = len)?;
        if stream.is_none() {
            self.damage(n, 0)?;
        }
        Ok(stream)
    }

    fn sealed(&mut self, heads: &Path, n: u64, found: &mut Found) -> Result<()> {
        let len = self.summary(n)?.len;
        if let Some(kept) = read_heads(heads, n)?.filter(|kept| kept.len == len) {
            if let Some(at) = kept.damaged {
                self.damage(n, at)?;
            }
            for (id, kind, mut logged) in kept.records {
                logged.kind = self.kind(&kind)?;
                found.records.push((id, logged));
            }
            found.tombs.extend(kept.tombs);
            return Ok(());
        }
        self.scan(n, MARKED, false, found)
    }

    fn scan(&mut self, n: u64, from: u64, newest: bool, found: &mut Found) -> Result<()> {
        let file = self.file(n)?;
        let len = file.metadata()?.len();
        let mut reader = BufReader::new(&*file);
        reader.seek(SeekFrom::Start(from))?;
        let mut at = from;
        while at < len {
            let (head, head_len) = match next(&mut reader, at, len, newest)? {
                Scanned::Whole(head, head_len) => (head, head_len),
                Scanned::Spoiled(size) => {
                    self.damage(n, at)?;
                    at += size;
                    reader.seek(SeekFrom::Start(at))?;
                    continue;
                }
                Scanned::Short => {
                    let mut rest = vec![0u8; (len - at) as usize];
                    read_at(&file, &mut rest, at)?;
                    let Some(skip) = next_whole(&rest) else {
                        break;
                    };
                    self.damage(n, at)?;
                    at += skip as u64;
                    reader.seek(SeekFrom::Start(at))?;
                    continue;
                }
            };
            let here = Origin { segment: n, at };
            let blob = match head {
                Head::Blob {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                } => Some((id, kind, len, encoded, crc, 0, here, None)),
                Head::Copy {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    origin_segment,
                    origin_at,
                } => {
                    let origin = Origin {
                        segment: origin_segment,
                        at: origin_at,
                    };
                    Some((id, kind, len, encoded, crc, 0, origin, None))
                }
                Head::Framed {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    frame,
                    ..
                } => Some((id, kind, len, encoded, crc, frame, here, None)),
                Head::FramedCopy {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    frame,
                    origin_segment,
                    origin_at,
                    ..
                } => {
                    let origin = Origin {
                        segment: origin_segment,
                        at: origin_at,
                    };
                    Some((id, kind, len, encoded, crc, frame, origin, None))
                }
                Head::DeltaCopy {
                    id,
                    kind,
                    len,
                    encoded,
                    crc,
                    base,
                    origin_segment,
                    origin_at,
                } => {
                    let origin = Origin {
                        segment: origin_segment,
                        at: origin_at,
                    };
                    Some((id, kind, len, encoded, crc, 0, origin, Some(base)))
                }
                Head::Tomb {
                    id,
                    segment,
                    at: killed,
                } => {
                    let size = 8 + u64::from(head_len);
                    let origin = Origin {
                        segment,
                        at: killed,
                    };
                    found.tombs.push(((id, origin), n, at, size));
                    at += size;
                    None
                }
            };
            if let Some((id, kind, body, encoded, crc, frame, origin, base)) = blob {
                let kind = self.kind(&kind)?;
                let logged = Logged {
                    segment: n,
                    at,
                    head: head_len,
                    encoded,
                    crc,
                    kind,
                    len: body,
                    frame,
                    origin,
                    base,
                };
                found.records.push((id, logged));
                at += logged.size();
            }
        }
        let unread = at < len;
        if unread && newest {
            file.set_len(at)?;
            file.sync_data()?;
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_segment_torn",
                path = %self.path(n).display(),
                at,
                cut = len - at,
                "the newest blob segment of its stream ended in a write a stop cut short; its \
                 tail is cut off"
            );
        }
        if unread && !newest {
            self.damage(n, at)?;
        }
        let end = match unread && newest {
            true => at,
            false => len,
        };
        self.adjust(n, |summary| summary.len = end)
    }

    fn resolve(&mut self, found: Found) -> Result<()> {
        for (put, segment, at, size) in found.tombs {
            self.adjust(segment, |summary| summary.dead += size)?;
            let fresh = self.tomb(&put)?.is_none();
            if fresh {
                let kept = Kept {
                    segment,
                    at,
                    size,
                    targets: Vec::new(),
                };
                self.set_tomb(&put, &kept);
                self.index_tomb(&put, &kept);
            }
        }
        let mut live: HashMap<BlobId, Vec<Logged>> = HashMap::new();
        for (id, logged) in found.records {
            let put = (id, logged.origin);
            match self.tomb(&put)?.is_some() {
                true => {
                    self.adjust(logged.segment, |summary| summary.dead += logged.size())?;
                    self.need(put, logged.segment)?;
                }
                false => live.entry(id).or_default().push(logged),
            }
        }
        let mut copied_segments = HashMap::new();
        for logged in live.values().flatten() {
            if let std::collections::hash_map::Entry::Vacant(slot) =
                copied_segments.entry(logged.segment)
            {
                slot.insert(self.summary(logged.segment)?.copied);
            }
        }
        for logged in live.values_mut() {
            logged.sort_by_key(|logged| {
                let copied = copied_segments[&logged.segment];
                (logged.origin, copied, logged.segment, logged.at)
            });
        }
        let unbased = unbased(&mut live);
        let mut bases = Vec::new();
        for (id, mut logged) in live {
            let Some(winner) = logged.pop() else {
                continue;
            };
            self.hold(id, winner)?;
            bases.extend(winner.base);
            for other in logged {
                self.adjust(other.segment, |summary| summary.dead += other.size())?;
                self.stray(id, other.origin, other.segment)?;
            }
            self.spill()?;
        }
        for base in bases {
            self.depend(&base)?;
        }
        for (id, delta) in unbased {
            let kept = self.holds(&id)?;
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_delta_unbased",
                blob = %crate::name_of(&id),
                kept,
                "a delta record whose base is no longer held (a pack round that failed after its \
                 copy was written) gives way to the blob's other records"
            );
            self.adjust(delta.segment, |summary| summary.dead += delta.size())?;
            self.stray(id, delta.origin, delta.segment)?;
        }
        Ok(())
    }

    fn spill(&self) -> Result<()> {
        if self.laying {
            self.rows().spill()?;
        }
        Ok(())
    }

    fn path(&self, n: u64) -> PathBuf {
        self.dir.join(format!("{n:020}"))
    }

    fn file(&mut self, n: u64) -> Result<Arc<fs::File>> {
        if let Some(file) = self.files.get(&n) {
            return Ok(file.clone());
        }
        let file = Arc::new(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.path(n))?,
        );
        self.files.insert(n, file.clone());
        Ok(file)
    }

    fn summary_of(&self, n: u64) -> Result<Option<Summary>> {
        match self.rows().get(&key(ROW_SUMMARY, &[&n.to_be_bytes()]))? {
            Some(bytes) => decoded(&bytes).map(Some),
            None => Ok(None),
        }
    }

    fn summary(&self, n: u64) -> Result<Summary> {
        self.summary_of(n)?.ok_or_else(|| {
            Error::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("the blob index holds no row for segment {n}"),
            ))
        })
    }

    fn write_summary(&mut self, n: u64, was: Option<Summary>, now: Summary) -> Result<()> {
        let mut rows = self.rows();
        rows.put(key(ROW_SUMMARY, &[&n.to_be_bytes()]), encoded(&now));
        let (worn_was, worn_now) = (was.and_then(|was| was.worn()), now.worn());
        if worn_was != worn_now {
            if let Some(rank) = worn_was {
                rows.delete(worn_key(rank, n));
            }
            if let Some(rank) = worn_now {
                rows.put(worn_key(rank, n), Vec::new());
            }
        }
        drop(rows);
        let created = u64::from(was.is_none());
        let was = was.unwrap_or_default();
        self.totals(|totals| {
            totals.segments += created;
            totals.segment_bytes = (totals.segment_bytes + now.len).saturating_sub(was.len);
            totals.live = (totals.live + now.live).saturating_sub(was.live);
            totals.dead = (totals.dead + now.dead).saturating_sub(was.dead);
            totals.records = (totals.records + now.records).saturating_sub(was.records);
        })
    }

    fn adjust(&mut self, n: u64, change: impl FnOnce(&mut Summary)) -> Result<()> {
        let was = self.summary(n)?;
        let mut now = was;
        change(&mut now);
        if now != was {
            self.write_summary(n, Some(was), now)?;
        }
        Ok(())
    }

    fn totals(&mut self, change: impl FnOnce(&mut Totals)) -> Result<()> {
        let mut rows = self.rows();
        let mut totals = match rows.get(ROW_TOTALS)? {
            Some(bytes) => decoded(&bytes)?,
            None => Totals::default(),
        };
        change(&mut totals);
        rows.put(ROW_TOTALS.to_vec(), encoded(&totals));
        Ok(())
    }

    fn blob(&self, id: &BlobId) -> Result<Option<BlobRow>> {
        match self.rows().get(&key(ROW_BLOB, &[&encoded(id)]))? {
            Some(bytes) => decoded(&bytes).map(Some),
            None => Ok(None),
        }
    }

    fn set_blob(&mut self, id: &BlobId, row: &BlobRow) {
        self.rows()
            .put(key(ROW_BLOB, &[&encoded(id)]), encoded(row));
    }

    fn tomb(&self, put: &Put) -> Result<Option<Kept>> {
        match self.rows().get(&key(ROW_TOMB, &[&put_key(put)]))? {
            Some(bytes) => decoded(&bytes).map(Some),
            None => Ok(None),
        }
    }

    fn set_tomb(&mut self, put: &Put, kept: &Kept) {
        self.rows()
            .put(key(ROW_TOMB, &[&put_key(put)]), encoded(kept));
    }

    fn damage(&mut self, n: u64, at: u64) -> Result<()> {
        let first = self.summary(n)?.damaged.is_none_or(|was| at < was);
        if !first {
            return Ok(());
        }
        self.adjust(n, |summary| summary.damaged = Some(at))?;
        tracing::warn!(
            target: "ducktape::blobs",
            event = "blob_segment_damaged",
            path = %self.path(n).display(),
            at,
            "a blob segment holds bytes from this offset on that do not read; it is kept as it is \
             and never compacted, and what it held before the offset still reads"
        );
        Ok(())
    }

    fn kind(&mut self, kind: &str) -> Result<u32> {
        if let Some(n) = self.kind_of.get(kind) {
            return Ok(*n);
        }
        let n = self.kinds.len() as u32;
        self.rows()
            .put(key(ROW_KIND, &[&n.to_be_bytes()]), kind.as_bytes().to_vec());
        self.kinds.push(kind.to_owned());
        self.kind_of.insert(kind.to_owned(), n);
        Ok(n)
    }

    fn held(&mut self, id: BlobId, logged: Logged) -> Result<()> {
        if let Some(base) = logged.base {
            self.depend(&base)?;
        }
        self.hold(id, logged)
    }

    fn depend(&mut self, base: &BlobId) -> Result<()> {
        if let Some(mut row) = self.blob(base)? {
            row.dependents += 1;
            self.set_blob(base, &row);
        }
        Ok(())
    }

    fn hold(&mut self, id: BlobId, logged: Logged) -> Result<()> {
        self.adjust(logged.segment, |summary| {
            summary.live += logged.size();
            summary.records += 1;
            summary.whole += u64::from(logged.unframed());
        })?;
        let old = self.blob(&id)?;
        let row = BlobRow {
            logged,
            dependents: old.as_ref().map_or(0, |old| old.dependents),
            left: old.as_ref().map_or_else(Vec::new, |old| old.left.clone()),
        };
        self.set_blob(&id, &row);
        let large = logged.base.is_some() && logged.len > super::super::pack::MAX_LEN as u64;
        match large {
            true => self
                .rows()
                .put(key(ROW_LARGE, &[&encoded(&id)]), Vec::new()),
            false => self.rows().delete(key(ROW_LARGE, &[&encoded(&id)])),
        }
        if let Some(old) = old {
            self.dropped(&id, &old.logged)?;
            if old.logged.origin == logged.origin {
                self.stray(id, old.logged.origin, old.logged.segment)?;
            }
        }
        self.rows().put(
            key(
                ROW_HELD,
                &[&logged.segment.to_be_bytes(), &logged.at.to_be_bytes()],
            ),
            encoded(&id),
        );
        Ok(())
    }

    fn dropped(&mut self, id: &BlobId, old: &Logged) -> Result<()> {
        self.adjust(old.segment, |summary| {
            summary.live = summary.live.saturating_sub(old.size());
            summary.dead += old.size();
            summary.records -= 1;
            summary.whole -= u64::from(old.unframed());
        })?;
        let at = key(
            ROW_HELD,
            &[&old.segment.to_be_bytes(), &old.at.to_be_bytes()],
        );
        let names_it = self
            .rows()
            .get(&at)?
            .is_some_and(|named| named == encoded(id));
        if names_it {
            self.rows().delete(at);
        }
        let Some(base) = old.base else {
            return Ok(());
        };
        let Some(mut row) = self.blob(&base)? else {
            return Ok(());
        };
        row.dependents = row.dependents.saturating_sub(1);
        self.set_blob(&base, &row);
        if row.dependents == 0 && self.doomed.contains(&base) {
            self.freed.push(base);
        }
        Ok(())
    }

    fn kill(&mut self, id: &BlobId) -> Result<Vec<u64>> {
        let Some(row) = self.blob(id)? else {
            return Ok(Vec::new());
        };
        for n in &row.left {
            self.rows()
                .delete(key(ROW_LEFT, &[&n.to_be_bytes(), &encoded(id)]));
        }
        self.pins.remove(id);
        let mut rows = self.rows();
        rows.delete(key(ROW_BLOB, &[&encoded(id)]));
        rows.delete(key(ROW_LARGE, &[&encoded(id)]));
        drop(rows);
        self.dropped(id, &row.logged)?;
        Ok(row.left)
    }

    fn stray(&mut self, id: BlobId, origin: Origin, segment: u64) -> Result<()> {
        let held = self.blob(&id)?.filter(|row| row.logged.origin == origin);
        match held {
            Some(mut row) => {
                if !row.left.contains(&segment) {
                    row.left.push(segment);
                    self.set_blob(&id, &row);
                }
                if self.summary_of(segment)?.is_some() {
                    self.rows().put(
                        key(ROW_LEFT, &[&segment.to_be_bytes(), &encoded(&id)]),
                        encoded(&id),
                    );
                }
                Ok(())
            }
            None => self.need((id, origin), segment),
        }
    }

    fn need(&mut self, put: Put, target: u64) -> Result<()> {
        let Some(mut kept) = self.tomb(&put)? else {
            return Ok(());
        };
        let known = kept.segment == target || kept.targets.contains(&target);
        if known {
            return Ok(());
        }
        let first = kept.targets.is_empty();
        kept.targets.push(target);
        self.set_tomb(&put, &kept);
        if self.summary_of(target)?.is_some() {
            self.rows().put(
                key(ROW_TARGETED, &[&target.to_be_bytes(), &put_key(&put)]),
                encoded(&put),
            );
        }
        if first {
            let size = kept.size;
            self.adjust(kept.segment, |summary| {
                summary.dead = summary.dead.saturating_sub(size);
                summary.live += size;
                summary.tombs += 1;
            })?;
        }
        Ok(())
    }

    fn roll(&mut self) -> Result<()> {
        let was_dirty = self.dirty.remove(&self.active);
        if was_dirty && let Some(file) = self.files.get(&self.active) {
            file.sync_data()?;
        }
        if self.active != 0 {
            self.rows()
                .delete(key(ROW_OPEN, &[&self.active.to_be_bytes()]));
        }
        let n = register(&self.rows, &self.next, Stream::Applied)?;
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(self.path(n))?;
        write_at(&file, &APPLIED, 0)?;
        self.files.insert(n, Arc::new(file));
        self.active = n;
        self.dirty.insert(n);
        self.made = true;
        Ok(())
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(u64, u64)> {
        let len = self.summary(self.active)?.len;
        let empty = len == MARKED;
        let over = len + bytes.len() as u64 > self.segment_bytes;
        let rolls = over && !empty;
        if rolls {
            let began = Instant::now();
            self.roll()?;
            self.rolling += began.elapsed();
        }
        let active = self.active;
        let file = self.file(active)?;
        let at = self.summary(active)?.len;
        write_at(&file, bytes, at)?;
        self.adjust(active, |summary| summary.len += bytes.len() as u64)?;
        self.dirty.insert(active);
        Ok((active, at))
    }

    pub(in crate::store) fn appended(&self) -> Vec<PathBuf> {
        let streams = std::iter::once(self.active).chain(self.copying);
        streams.map(|n| self.path(n)).collect()
    }

    #[cfg(test)]
    fn stream_numbers(&self, stream: Stream) -> Result<Vec<u64>> {
        let prefix = key(ROW_STREAM, &[&[stream_tag(stream)]]);
        let rows = self.rows().range(&prefix, &end_of(&prefix), None, false)?;
        Ok(rows
            .into_iter()
            .map(|(row, _)| {
                u64::from_be_bytes(row[2..10].try_into().expect("a stream row names a segment"))
            })
            .collect())
    }

    #[cfg(test)]
    pub(in crate::store) fn empty_segments(&self) -> usize {
        let newest = [
            self.stream_numbers(Stream::Applied)
                .unwrap()
                .last()
                .copied(),
            self.stream_numbers(Stream::Copied).unwrap().last().copied(),
        ];
        let mut numbers = self.stream_numbers(Stream::Applied).unwrap();
        numbers.extend(self.stream_numbers(Stream::Copied).unwrap());
        numbers
            .into_iter()
            .filter(|n| {
                let prefix = key(ROW_HELD, &[&n.to_be_bytes()]);
                let empty = self
                    .rows()
                    .range(&prefix, &end_of(&prefix), Some(1), false)
                    .unwrap()
                    .is_empty();
                empty && !newest.contains(&Some(*n))
            })
            .count()
    }

    #[cfg(test)]
    pub(in crate::store) fn applied_segments(&self) -> usize {
        self.stream_numbers(Stream::Applied).unwrap().len()
    }

    #[cfg(test)]
    pub(in crate::store) fn copied_segments(&self) -> usize {
        self.stream_numbers(Stream::Copied).unwrap().len()
    }

    pub(in crate::store) fn rolled(&mut self) -> Duration {
        std::mem::take(&mut self.rolling)
    }

    pub(in crate::store) fn holds(&self, id: &BlobId) -> Result<bool> {
        if self.blob(id)?.is_some() {
            return Ok(true);
        }
        Ok(self.framed(id)?.is_some())
    }

    fn framed(&self, id: &BlobId) -> Result<Option<(String, u64)>> {
        frames::header(&self.framed.join(crate::name_of(id)), id)
    }

    pub(in crate::store) fn ids(&self) -> Result<Vec<BlobId>> {
        let rows = self
            .rows()
            .range(&[ROW_BLOB], &[ROW_BLOB + 1], None, false)?;
        let mut ids = rows
            .into_iter()
            .map(|(row, _)| decoded::<BlobId>(&row[1..]))
            .collect::<Result<Vec<_>>>()?;
        for entry in fs::read_dir(&self.framed)? {
            let name = entry?.file_name();
            if let Some(id) = name.to_str().and_then(super::super::named) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    fn chain(&mut self, logged: &Logged) -> Result<Vec<Link>> {
        let mut chain = Vec::new();
        let mut next = logged.base;
        while let Some(base) = next {
            if chain.len() >= super::super::pack::READ_DEPTH as usize {
                break;
            }
            let Some(row) = self.blob(&base)? else {
                break;
            };
            chain.push(Link {
                id: base,
                file: self.file(row.logged.segment)?,
                logged: row.logged,
                kind: self.kinds[row.logged.kind as usize].clone(),
            });
            next = row.logged.base;
        }
        Ok(chain)
    }

    pub(in crate::store) fn dependents(&self, id: &BlobId) -> Result<u32> {
        Ok(self.blob(id)?.map_or(0, |row| row.dependents))
    }

    pub(in crate::store) fn doomed(&self, id: &BlobId) -> bool {
        self.doomed.contains(id)
    }

    pub(in crate::store) fn depth(&self, id: &BlobId, limit: u32) -> Result<Option<u32>> {
        let mut at = *id;
        let mut depth = 0;
        loop {
            let Some(row) = self.blob(&at)? else {
                return Ok(self.framed(&at)?.map(|_| depth));
            };
            let Some(base) = row.logged.base else {
                return Ok(Some(depth));
            };
            depth += 1;
            if depth > limit {
                return Ok(None);
            }
            at = base;
        }
    }

    pub(in crate::store) fn packable(&self, cursor: &mut Cursor, limit: usize) -> Result<Page> {
        let mut page = Page::default();
        for stream in [Stream::Applied, Stream::Copied] {
            let prefix = key(ROW_STREAM, &[&[stream_tag(stream)]]);
            let newest = self
                .rows()
                .range(&prefix, &end_of(&prefix), Some(1), true)?
                .first()
                .map(|(row, _)| u64::from_be_bytes(row[2..10].try_into().expect("a segment")));
            let place = Log::place(cursor, stream);
            let from = match *place {
                None => 0,
                Some((segment, u64::MAX)) => segment + 1,
                Some((segment, _)) => segment,
            };
            let start = key(ROW_STREAM, &[&[stream_tag(stream)], &from.to_be_bytes()]);
            let numbers = self
                .rows()
                .range(&start, &end_of(&prefix), Some(limit + 1), false)?;
            for (visited, (row, _)) in numbers.iter().enumerate() {
                let n = u64::from_be_bytes(row[2..10].try_into().expect("a segment"));
                if visited >= limit {
                    return Ok(page);
                }
                page.examined += 1;
                let segment = key(ROW_HELD, &[&n.to_be_bytes()]);
                let first = match *place {
                    Some((at_segment, at)) if at_segment == n && at < u64::MAX => {
                        key(ROW_HELD, &[&n.to_be_bytes(), &(at + 1).to_be_bytes()])
                    }
                    _ => segment.clone(),
                };
                let want = limit - page.ids.len();
                let held = self
                    .rows()
                    .range(&first, &end_of(&segment), Some(want + 1), false)?;
                for (row, id) in held {
                    if page.ids.len() >= limit {
                        return Ok(page);
                    }
                    let at = u64::from_be_bytes(row[9..17].try_into().expect("an offset"));
                    page.ids.push(decoded(&id)?);
                    *place = Some((n, at));
                }
                let reached = place.is_none_or(|(at_segment, _)| at_segment < n);
                match Some(n) == newest {
                    false => *place = Some((n, u64::MAX)),
                    true if reached => *place = Some((n, 0)),
                    true => {}
                }
            }
        }
        page.ended = true;
        Ok(page)
    }

    fn place(cursor: &mut Cursor, stream: Stream) -> &mut Option<(u64, u64)> {
        match stream {
            Stream::Applied => &mut cursor.applied,
            Stream::Copied => &mut cursor.copied,
        }
    }

    pub(in crate::store) fn hit(&mut self, id: &BlobId) -> Result<Option<Hit>> {
        if let Some(row) = self.blob(id)? {
            return Ok(Some(Hit::Logged {
                file: self.file(row.logged.segment)?,
                logged: row.logged,
                kind: self.kinds[row.logged.kind as usize].clone(),
                chain: self.chain(&row.logged)?,
            }));
        }
        Ok(self
            .framed(id)?
            .map(|(kind, len)| Hit::Framed { kind, len }))
    }

    pub(in crate::store) fn log(&mut self, record: &Record) -> Result<()> {
        if self.holds(&record.id)? {
            return Ok(());
        }
        let (segment, at) = self.append(&record.bytes)?;
        let kind = self.kind(&record.kind)?;
        let logged = Logged {
            segment,
            at,
            head: record.head,
            encoded: record.encoded,
            crc: record.crc,
            kind,
            len: record.len,
            frame: record.frame,
            origin: Origin { segment, at },
            base: None,
        };
        self.held(record.id, logged)
    }

    pub(in crate::store) fn unframe(&self, id: &BlobId) -> Result<bool> {
        Ok(self.framed(id)?.is_some())
    }

    pub(in crate::store) fn bury(&mut self, id: &BlobId) -> Result<()> {
        if self.based(id)? {
            return self.doom(id);
        }
        self.bury_one(id)?;
        self.bury_freed()
    }

    fn bury_freed(&mut self) -> Result<()> {
        while let Some(base) = self.freed.pop() {
            let waits = self.based(&base)? || !self.doomed(&base);
            if waits {
                continue;
            }
            if let Err(error) = self.bury_one(&base) {
                self.freed.push(base);
                return Err(error);
            }
        }
        Ok(())
    }

    fn based(&self, id: &BlobId) -> Result<bool> {
        let held = self.blob(id)?;
        Ok(held.is_some_and(|row| row.dependents > 0 || self.pins.contains_key(id)))
    }

    pub(in crate::store) fn pin(&mut self, base: &BlobId) -> Result<bool> {
        let refused = self.blob(base)?.is_none() || self.doomed.contains(base);
        if refused {
            return Ok(false);
        }
        *self.pins.entry(*base).or_default() += 1;
        Ok(true)
    }

    pub(in crate::store) fn unpin(&mut self, bases: &[BlobId]) -> Result<()> {
        for base in bases {
            let left = self.pins.get_mut(base).map(|n| {
                *n -= 1;
                *n
            });
            if left == Some(0) {
                self.pins.remove(base);
                self.freed.push(*base);
            }
        }
        self.bury_freed()
    }

    fn doom(&mut self, id: &BlobId) -> Result<()> {
        if self.blob(id)?.is_none() || self.doomed.contains(id) {
            return Ok(());
        }
        self.note_doomed('+', id)?;
        self.doomed.insert(*id);
        Ok(())
    }

    pub(in crate::store) fn undoom(&mut self, id: &BlobId) -> Result<()> {
        if !self.doomed.contains(id) {
            return Ok(());
        }
        self.note_doomed('-', id)?;
        self.doomed.remove(id);
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::store) fn bury_undrained(&mut self, id: &BlobId) -> Result<()> {
        self.bury_one(id)
    }

    #[cfg(test)]
    pub(in crate::store) fn bury_regardless(&mut self, id: &BlobId) -> Result<()> {
        if let Some(mut row) = self.blob(id)? {
            row.dependents = 0;
            self.set_blob(id, &row);
        }
        self.bury_one(id)
    }

    fn note_doomed(&self, op: char, id: &BlobId) -> Result<()> {
        let path = self.dir.join(DOOMED);
        let made = !path.exists();
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        io::Write::write_all(
            &mut file,
            format!("{op}{}\n", crate::name_of(id)).as_bytes(),
        )?;
        file.sync_data()?;
        if made {
            synced_dir(&self.dir)?;
        }
        Ok(())
    }

    fn load_doomed(&mut self) -> Result<()> {
        let path = self.dir.join(DOOMED);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error.into()),
        };
        let mut doomed = BTreeSet::new();
        for line in text.lines() {
            let (op, name) = line.split_at(line.len().min(1));
            let Some(id) = super::super::named(name) else {
                continue;
            };
            match op {
                "+" => doomed.insert(id),
                "-" => doomed.remove(&id),
                _ => false,
            };
        }
        self.freed.clear();
        self.doomed.clear();
        for id in doomed {
            if self.blob(&id)?.is_some() {
                self.doomed.insert(id);
            }
        }
        let part = self.dir.join(format!("{DOOMED}.part"));
        let lines: String = self
            .doomed
            .iter()
            .map(|id| format!("+{}\n", crate::name_of(id)))
            .collect();
        fs::write(&part, lines)?;
        fs::File::open(&part)?.sync_data()?;
        fs::rename(&part, &path)?;
        synced_dir(&self.dir)?;
        let mut free = Vec::new();
        for id in &self.doomed {
            if self.dependents(id)? == 0 {
                free.push(*id);
            }
        }
        self.freed.extend(free);
        self.bury_freed()
    }

    fn bury_one(&mut self, id: &BlobId) -> Result<()> {
        let Some(row) = self.blob(id)? else {
            return Ok(());
        };
        if self.doomed.contains(id) {
            self.note_doomed('-', id)?;
            self.doomed.remove(id);
        }
        let mut targets = self.kill(id)?;
        targets.push(row.logged.segment);
        self.entomb(*id, row.logged.origin, targets)
    }

    pub(in crate::store) fn bury_legacy(&mut self, id: &BlobId) -> Result<()> {
        self.entomb(*id, LEGACY, Vec::new())
    }

    fn entomb(&mut self, id: BlobId, origin: Origin, targets: Vec<u64>) -> Result<()> {
        let head = borsh::to_vec(&Head::Tomb {
            id,
            segment: origin.segment,
            at: origin.at,
        })?;
        let bytes = laid(&head, &[]);
        let (segment, at) = self.append(&bytes)?;
        self.keep_tomb((id, origin), segment, at, bytes.len() as u64, targets)
    }

    fn keep_tomb(
        &mut self,
        put: Put,
        segment: u64,
        at: u64,
        size: u64,
        mut targets: Vec<u64>,
    ) -> Result<()> {
        let mut known = Vec::new();
        for target in targets.drain(..) {
            if target != segment && self.summary_of(target)?.is_some() {
                known.push(target);
            }
        }
        known.sort_unstable();
        known.dedup();
        let needed = !known.is_empty();
        let kept = Kept {
            segment,
            at,
            size,
            targets: known,
        };
        if let Some(was) = self.tomb(&put)? {
            self.unkeep(&was)?;
            self.unindex_tomb(&put, &was);
        }
        self.set_tomb(&put, &kept);
        self.index_tomb(&put, &kept);
        self.adjust(segment, |summary| match needed {
            true => {
                summary.live += size;
                summary.tombs += 1;
            }
            false => summary.dead += size,
        })
    }

    fn index_tomb(&mut self, put: &Put, kept: &Kept) {
        let mut rows = self.rows();
        rows.put(
            key(
                ROW_KEPT,
                &[&kept.segment.to_be_bytes(), &kept.at.to_be_bytes()],
            ),
            encoded(put),
        );
        for target in &kept.targets {
            rows.put(
                key(ROW_TARGETED, &[&target.to_be_bytes(), &put_key(put)]),
                encoded(put),
            );
        }
    }

    fn unindex_tomb(&mut self, put: &Put, kept: &Kept) {
        let at = key(
            ROW_KEPT,
            &[&kept.segment.to_be_bytes(), &kept.at.to_be_bytes()],
        );
        let mut rows = self.rows();
        let this_tomb = rows
            .get(&at)
            .ok()
            .flatten()
            .is_some_and(|named| named == encoded(put));
        if this_tomb {
            rows.delete(at);
        }
        for target in &kept.targets {
            rows.delete(key(ROW_TARGETED, &[&target.to_be_bytes(), &put_key(put)]));
        }
    }

    fn unkeep(&mut self, kept: &Kept) -> Result<()> {
        let needed = !kept.targets.is_empty();
        if !needed || self.summary_of(kept.segment)?.is_none() {
            return Ok(());
        }
        let size = kept.size;
        self.adjust(kept.segment, |summary| {
            summary.live = summary.live.saturating_sub(size);
            summary.dead += size;
            summary.tombs -= 1;
        })
    }

    pub(in crate::store) fn usage(&self) -> Result<Usage> {
        let totals: Totals = match self.rows().get(ROW_TOTALS)? {
            Some(bytes) => decoded(&bytes)?,
            None => Totals::default(),
        };
        Ok(Usage {
            segments: totals.segments,
            segment_bytes: totals.segment_bytes,
            live_bytes: totals.live,
            dead_bytes: totals.dead,
            records: totals.records,
            ..Usage::default()
        })
    }

    pub(in crate::store) fn large_deltas(&self) -> Result<Vec<BlobId>> {
        let rows = self
            .rows()
            .range(&[ROW_LARGE], &[ROW_LARGE + 1], None, false)?;
        rows.into_iter()
            .map(|(row, _)| decoded::<BlobId>(&row[1..]))
            .collect()
    }

    pub(in crate::store) fn appending(&mut self) -> Result<(u64, Arc<fs::File>)> {
        Ok((self.active, self.file(self.active)?))
    }

    pub(in crate::store) fn worn(&self) -> Result<Vec<u64>> {
        let rows = self
            .rows()
            .range(&[ROW_WORN], &[ROW_WORN + 1], None, false)?;
        Ok(rows
            .into_iter()
            .map(|(row, _)| {
                u64::from_be_bytes(row[2..10].try_into().expect("a worn row names a segment"))
            })
            .collect())
    }

    pub(in crate::store) fn plan(&mut self, n: u64, budget: u64, whole: u64) -> Result<Plan> {
        if n == self.active {
            self.roll()?;
        }
        let prefix = key(ROW_HELD, &[&n.to_be_bytes()]);
        let held = self.rows().range(&prefix, &end_of(&prefix), None, false)?;
        let mut records = Vec::new();
        for (_, id) in held {
            let id: BlobId = decoded(&id)?;
            if let Some(row) = self.blob(&id)?.filter(|row| row.logged.segment == n) {
                records.push((id, row.logged));
            }
        }
        let mut bytes = 0u64;
        let mut taken = Vec::new();
        let fits =
            |bytes: u64, size: u64| bytes + size <= budget || (bytes == 0 && budget == whole);
        for (id, logged) in records {
            let copied = logged.size() + logged.grows();
            if !fits(bytes, copied) {
                break;
            }
            bytes += copied;
            let kind = self.kinds[logged.kind as usize].clone();
            taken.push((id, logged, kind));
        }
        let mut tombs = Vec::new();
        let mut tombs_all_taken = false;
        let records_all_taken = taken.len() as u64 == self.summary(n)?.records;
        if records_all_taken {
            let prefix = key(ROW_KEPT, &[&n.to_be_bytes()]);
            let kept_here = self.rows().range(&prefix, &end_of(&prefix), None, false)?;
            let mut kept = Vec::new();
            for (_, put) in kept_here {
                let put: Put = decoded(&put)?;
                if let Some(tomb) = self.tomb(&put)? {
                    let needed_here = tomb.segment == n && !tomb.targets.is_empty();
                    if needed_here {
                        kept.push((put, tomb.at, tomb.size));
                    }
                }
            }
            let needed = kept.len();
            for (put, at, size) in kept {
                if !fits(bytes, size) {
                    break;
                }
                bytes += size;
                tombs.push((put, at, size));
            }
            tombs_all_taken = tombs.len() == needed;
        }
        Ok(Plan {
            segment: n,
            file: self.file(n)?,
            records: taken,
            tombs,
            bytes,
            drains: tombs_all_taken,
        })
    }

    fn written(&mut self, copier: &mut Copier) -> Result<()> {
        let active = copier.active();
        for (n, (file, len)) in copier.written() {
            self.files.entry(n).or_insert(file);
            self.adjust(n, |summary| summary.len = len)?;
            if Some(n) != active {
                self.rows().delete(key(ROW_OPEN, &[&n.to_be_bytes()]));
            }
        }
        self.copying = active;
        Ok(())
    }

    pub(in crate::store) fn land(&mut self, round: Round, copier: &mut Copier) -> Result<Landed> {
        self.written(copier)?;
        for logged in round.spoiled {
            self.damage(logged.segment, logged.at)?;
        }
        for (id, from, copy) in round.records {
            let new_delta = from.base.is_none() && copy.base.is_some();
            let base_held = match copy.base {
                None => true,
                Some(base) => base != id && self.blob(&base)?.is_some(),
            };
            let now = self.blob(&id)?.map(|row| row.logged);
            let still = now == Some(from) && (!new_delta || base_held);
            match still {
                true => self.held(id, copy)?,
                false => {
                    self.adjust(copy.segment, |summary| summary.dead += copy.size())?;
                    self.stray(id, copy.origin, copy.segment)?;
                }
            }
        }
        for (put, from_segment, from_at, segment, at) in round.tombs {
            self.landed_tomb(put, (from_segment, from_at), (segment, at))?;
        }
        let mut moved = 0;
        for (id, kind, copy, path) in round.moved {
            let copy = Logged {
                kind: self.kind(&kind)?,
                ..copy
            };
            let fresh = path.is_file() && !self.holds(&id)?;
            match fresh {
                true => self.held(id, copy)?,
                false => {
                    self.adjust(copy.segment, |summary| summary.dead += copy.size())?;
                    self.stray(id, copy.origin, copy.segment)?;
                }
            }
            if self.holds(&id)? {
                self.leave(&path)?;
                moved += 1;
            }
        }
        let mut retired = 0;
        for n in round.sources {
            if self.drained(n)? {
                let path = self.retire(n)?;
                self.leave(&path)?;
                retired += 1;
            }
        }
        Ok(Landed { retired, moved })
    }

    pub(in crate::store) fn leave(&mut self, path: &Path) -> Result<()> {
        let relative = path
            .strip_prefix(self.root())
            .ok()
            .and_then(Path::to_str)
            .ok_or_else(|| {
                Error::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "a file the store removes lies outside it",
                ))
            })?;
        let row = key(ROW_LEFT_TO_REMOVE, &[relative.as_bytes()]);
        self.rows().put(row, Vec::new());
        Ok(())
    }

    pub(in crate::store) fn removed(&mut self, left: Vec<Left>) {
        let mut rows = self.rows();
        for file in left {
            rows.delete(file.row);
        }
    }

    fn left_behind(&mut self) -> Result<Vec<Left>> {
        let rows = self.rows().range(
            &[ROW_LEFT_TO_REMOVE],
            &[ROW_LEFT_TO_REMOVE + 1],
            None,
            false,
        )?;
        self.left_of(rows.into_iter().map(|(row, _)| row))
    }

    fn left_of(&self, rows: impl IntoIterator<Item = Vec<u8>>) -> Result<Vec<Left>> {
        let root = self.root().to_path_buf();
        let mut left = Vec::new();
        for row in rows {
            let relative = std::str::from_utf8(&row[1..]).map_err(|_| {
                Error::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "a row of a file left to remove is not a path",
                ))
            })?;
            let path = root.join(relative);
            left.push(Left { row, path });
        }
        Ok(left)
    }

    fn root(&self) -> &Path {
        self.dir.parent().unwrap_or(&self.dir)
    }

    pub(in crate::store) fn strays(&mut self, round: Round, copier: &mut Copier) -> Result<()> {
        self.written(copier)?;
        let copies = round.records.into_iter().map(|(id, _, copy)| (id, copy));
        let moved = round.moved.into_iter().map(|(id, _, copy, _)| (id, copy));
        for (id, copy) in copies.chain(moved) {
            self.adjust(copy.segment, |summary| summary.dead += copy.size())?;
            self.stray(id, copy.origin, copy.segment)?;
        }
        Ok(())
    }

    fn landed_tomb(&mut self, put: Put, from: (u64, u64), to: (u64, u64)) -> Result<()> {
        let Some(was) = self.tomb(&put)? else {
            return Ok(());
        };
        let size = was.size;
        let moves = (was.segment, was.at) == from && !was.targets.is_empty();
        if !moves {
            return self.adjust(to.0, |summary| summary.dead += size);
        }
        self.unindex_tomb(&put, &was);
        let mut kept = was.clone();
        kept.segment = to.0;
        kept.at = to.1;
        kept.targets.retain(|target| *target != to.0);
        let needed = !kept.targets.is_empty();
        self.set_tomb(&put, &kept);
        self.index_tomb(&put, &kept);
        self.adjust(from.0, |summary| {
            summary.live = summary.live.saturating_sub(size);
            summary.dead += size;
            summary.tombs -= 1;
        })?;
        self.adjust(to.0, |summary| match needed {
            true => {
                summary.live += size;
                summary.tombs += 1;
            }
            false => summary.dead += size,
        })
    }

    fn drained(&self, n: u64) -> Result<bool> {
        let Some(summary) = self.summary_of(n)? else {
            return Ok(false);
        };
        let empty = summary.records == 0 && summary.tombs == 0;
        let open = n == self.active || Some(n) == self.copying;
        Ok(empty && summary.damaged.is_none() && !open)
    }

    fn retire(&mut self, n: u64) -> Result<PathBuf> {
        let Some(summary) = self.summary_of(n)? else {
            return Ok(self.path(n));
        };
        self.dirty.remove(&n);
        self.files.remove(&n);
        let segment = n.to_be_bytes();
        let left_prefix = key(ROW_LEFT, &[&segment]);
        let left = self
            .rows()
            .range(&left_prefix, &end_of(&left_prefix), None, false)?;
        for (row, id) in left {
            let id: BlobId = decoded(&id)?;
            if let Some(mut held) = self.blob(&id)? {
                held.left.retain(|left| *left != n);
                self.set_blob(&id, &held);
            }
            self.rows().delete(row);
        }
        let kept_prefix = key(ROW_KEPT, &[&segment]);
        let kept_here = self
            .rows()
            .range(&kept_prefix, &end_of(&kept_prefix), None, false)?;
        for (row, put) in kept_here {
            let put: Put = decoded(&put)?;
            if let Some(kept) = self.tomb(&put)?.filter(|kept| kept.segment == n) {
                let mut rows = self.rows();
                for target in &kept.targets {
                    rows.delete(key(ROW_TARGETED, &[&target.to_be_bytes(), &put_key(&put)]));
                }
                rows.delete(key(ROW_TOMB, &[&put_key(&put)]));
            }
            self.rows().delete(row);
        }
        let targeted_prefix = key(ROW_TARGETED, &[&segment]);
        let targeted =
            self.rows()
                .range(&targeted_prefix, &end_of(&targeted_prefix), None, false)?;
        let mut freed = Vec::new();
        for (row, put) in targeted {
            let put: Put = decoded(&put)?;
            self.rows().delete(row);
            let Some(mut kept) = self.tomb(&put)? else {
                continue;
            };
            let had = !kept.targets.is_empty();
            kept.targets.retain(|target| *target != n);
            let freed_now = had && kept.targets.is_empty();
            self.set_tomb(&put, &kept);
            if freed_now {
                freed.push((kept.segment, kept.size));
            }
        }
        for (segment, size) in freed {
            self.adjust(segment, |summary| {
                summary.live = summary.live.saturating_sub(size);
                summary.dead += size;
                summary.tombs -= 1;
            })?;
        }
        let held_prefix = key(ROW_HELD, &[&segment]);
        let held = self
            .rows()
            .range(&held_prefix, &end_of(&held_prefix), None, false)?;
        let mut rows = self.rows();
        for (row, _) in held {
            rows.delete(row);
        }
        if let Some(rank) = summary.worn() {
            rows.delete(worn_key(rank, n));
        }
        rows.delete(key(ROW_SUMMARY, &[&segment]));
        rows.delete(key(
            ROW_STREAM,
            &[&[stream_tag(summary.stream())], &segment],
        ));
        rows.delete(key(ROW_OPEN, &[&segment]));
        drop(rows);
        self.totals(|totals| {
            totals.segments = totals.segments.saturating_sub(1);
            totals.segment_bytes = totals.segment_bytes.saturating_sub(summary.len);
            totals.live = totals.live.saturating_sub(summary.live);
            totals.dead = totals.dead.saturating_sub(summary.dead);
            totals.records = totals.records.saturating_sub(summary.records);
        })?;
        Ok(self.path(n))
    }

    #[cfg(test)]
    pub(in crate::store) fn segment_of(&self, id: &BlobId) -> Option<u64> {
        self.blob(id).unwrap().map(|row| row.logged.segment)
    }

    #[cfg(test)]
    pub(in crate::store) fn tomb_of(&self, id: &BlobId) -> Option<(u64, Vec<u64>)> {
        let prefix = key(ROW_TOMB, &[&encoded(id)]);
        let rows = self
            .rows()
            .range(&prefix, &end_of(&prefix), Some(1), false)
            .unwrap();
        rows.first().map(|(_, kept)| {
            let kept: Kept = decoded(kept).unwrap();
            (kept.segment, kept.targets)
        })
    }

    #[cfg(test)]
    pub(in crate::store) fn indexed(&self) -> Indexed {
        let all = |tag: u8| self.rows().range(&[tag], &[tag + 1], None, false).unwrap();
        let mut from_maps = BTreeSet::new();
        let mut from_segments = BTreeSet::new();
        for (row, value) in all(ROW_BLOB) {
            let id: BlobId = decoded(&row[1..]).unwrap();
            let held: BlobRow = decoded(&value).unwrap();
            from_maps.insert(format!(
                "record {} {} {id:?}",
                held.logged.segment, held.logged.at
            ));
            for segment in &held.left {
                from_maps.insert(format!("left {segment} {id:?}"));
            }
        }
        let mut tombs = 0;
        let mut targets = 0;
        for (row, value) in all(ROW_TOMB) {
            let kept: Kept = decoded(&value).unwrap();
            let put = &row[1..];
            tombs += 1;
            from_maps.insert(format!("tomb {} {} {put:?}", kept.segment, kept.at));
            for target in &kept.targets {
                targets += 1;
                from_maps.insert(format!("target {target} {put:?}"));
            }
        }
        for (row, id) in all(ROW_HELD) {
            let id: BlobId = decoded(&id).unwrap();
            let n = u64::from_be_bytes(row[1..9].try_into().unwrap());
            let at = u64::from_be_bytes(row[9..17].try_into().unwrap());
            from_segments.insert(format!("record {n} {at} {id:?}"));
        }
        for (row, put) in all(ROW_KEPT) {
            let put: Put = decoded(&put).unwrap();
            let n = u64::from_be_bytes(row[1..9].try_into().unwrap());
            let at = u64::from_be_bytes(row[9..17].try_into().unwrap());
            from_segments.insert(format!("tomb {n} {at} {:?}", put_key(&put).as_slice()));
        }
        for (row, put) in all(ROW_TARGETED) {
            let put: Put = decoded(&put).unwrap();
            let n = u64::from_be_bytes(row[1..9].try_into().unwrap());
            from_segments.insert(format!("target {n} {:?}", put_key(&put).as_slice()));
        }
        for (row, id) in all(ROW_LEFT) {
            let id: BlobId = decoded(&id).unwrap();
            let n = u64::from_be_bytes(row[1..9].try_into().unwrap());
            from_segments.insert(format!("left {n} {id:?}"));
        }
        Indexed {
            tombs,
            targets,
            disagreements: from_maps
                .symmetric_difference(&from_segments)
                .cloned()
                .collect(),
        }
    }

    #[cfg(test)]
    pub(in crate::store) fn keep_heads_as_older_builds(&self, heads: &Path) {
        fs::create_dir_all(heads).unwrap();
        let all = |tag: u8| self.rows().range(&[tag], &[tag + 1], None, false).unwrap();
        let number = |row: &[u8]| u64::from_be_bytes(row[1..9].try_into().unwrap());
        let open: BTreeSet<u64> = all(ROW_OPEN).iter().map(|(row, _)| number(row)).collect();
        for (row, summary) in all(ROW_SUMMARY) {
            let n = number(&row);
            if open.contains(&n) {
                continue;
            }
            let summary: Summary = decoded(&summary).unwrap();
            let range = |tag: u8| {
                let prefix = key(tag, &[&n.to_be_bytes()]);
                self.rows()
                    .range(&prefix, &end_of(&prefix), None, false)
                    .unwrap()
            };
            let mut records = Vec::new();
            for (_, id) in range(ROW_HELD) {
                let id: BlobId = decoded(&id).unwrap();
                let held = self.blob(&id).unwrap().unwrap();
                records.push((
                    id,
                    self.kinds[held.logged.kind as usize].clone(),
                    held.logged,
                ));
            }
            let mut tombs = Vec::new();
            for (_, put) in range(ROW_KEPT) {
                let put: Put = decoded(&put).unwrap();
                let kept = self.tomb(&put).unwrap().unwrap();
                tombs.push((put, n, kept.at, kept.size));
            }
            let kept = Heads {
                len: summary.len,
                damaged: summary.damaged,
                records,
                tombs,
            };
            write_heads(heads, n, &kept).unwrap();
        }
    }

    pub(in crate::store) fn dirty(&mut self) -> Result<Flush> {
        let mut flush = Flush {
            files: Vec::new(),
            numbers: Vec::new(),
            made: std::mem::take(&mut self.made),
            token: self.rows().take(),
        };
        for n in std::mem::take(&mut self.dirty) {
            if self.summary_of(n)?.is_some() {
                flush.files.push(self.file(n)?);
                flush.numbers.push(n);
            }
        }
        Ok(flush)
    }

    pub(in crate::store) fn synced(&mut self, flush: Flush) -> Result<Vec<Left>> {
        let written = self.rows().commit(flush.token)?;
        let rows = written
            .into_iter()
            .flatten()
            .filter(|(row, value)| row.first() == Some(&ROW_LEFT_TO_REMOVE) && value.is_some())
            .map(|(row, _)| row);
        self.left_of(rows)
    }

    pub(in crate::store) fn unsynced(&mut self, flush: Flush) {
        self.dirty.extend(flush.numbers);
        self.made |= flush.made;
        self.rows().restore(flush.token);
    }
}

pub(in crate::store) struct Left {
    row: Vec<u8>,
    pub(in crate::store) path: PathBuf,
}

pub(in crate::store) struct Flush {
    pub(in crate::store) files: Vec<Arc<fs::File>>,
    numbers: Vec<u64>,
    pub(in crate::store) made: bool,
    token: Token,
}

impl Log {
    pub(in crate::store) fn flushed(
        &mut self,
        flush: Flush,
        synced: Result<()>,
    ) -> Result<Vec<Left>> {
        match synced {
            Ok(()) => self.synced(flush),
            Err(error) => {
                self.unsynced(flush);
                Err(error)
            }
        }
    }
}
