//! The log's index kept as rows: where each held blob's record lies, the tombs still needed and each
//! segment's accounting, read and changed a row at a time, so an open reads only the segments a stop
//! can have left ahead of their rows.

use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::BlobHeader;
use tokio::sync::Notify;

use super::super::rows::{Bump, Rows, Token, Writer};
use super::super::{frames, here};
use super::*;

const ROW_LAID: &[u8] = b"m";
const LAYOUT: &[u8] = b"";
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
const ROW_JUDGED: &[u8] = b"j";
const ROW_KIND: u8 = b'k';
const ROW_STREAM: u8 = b'r';
const ROW_OPEN: u8 = b'x';
const ROW_LEFT_TO_REMOVE: u8 = b'z';
pub(in crate::store) const ROW_LACKED: u8 = b'a';
pub(in crate::store) const ROW_LACKS_LISTED: &[u8] = b"c";
const ROW_DOOMED: u8 = b'y';
const ROW_FREED: u8 = b'f';
const ROW_AWAITED: u8 = b'p';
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

/// A row that names a segment about to go.
pub(super) enum Naming {
    Left(Vec<u8>, BlobId),
    Kept(Vec<u8>, Put),
    Targeted(Vec<u8>, Put),
}

pub(in crate::store) struct Log {
    dir: PathBuf,
    framed: PathBuf,
    segment_bytes: u64,
    next: Arc<AtomicU64>,
    rows: Shared,
    files: Mutex<HashMap<u64, Arc<fs::File>>>,
    kinds: Vec<String>,
    kind_of: HashMap<String, u32>,
    active: u64,
    copying: Option<u64>,
    /// Each segment written since it was last synced, and up to where.
    dirty: BTreeMap<u64, u64>,
    /// The newest segment made since their folder was last synced, or 0.
    made: u64,
    rolling: Duration,
    pins: HashMap<BlobId, u32>,
    /// Doomed blobs whose last delta went: the sweep asks the state about them again.
    freed: BTreeSet<BlobId>,
    /// The rows of `ROW_WORN`: a tidy reads them each round, and a block waits for this lock.
    worn: BTreeSet<(u8, u64)>,
    laying: bool,
    lost: BTreeSet<BlobId>,
    losing: Arc<Notify>,
    awaited: BTreeMap<BlobId, u32>,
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
    let summary = Summary {
        copied: stream == Stream::Copied,
        len: MARKED,
        ..Summary::default()
    };
    let puts = vec![
        (key(ROW_SUMMARY, &[&n.to_be_bytes()]), encoded(&summary)),
        (
            key(ROW_STREAM, &[&[stream_tag(stream)], &n.to_be_bytes()]),
            Vec::new(),
        ),
        (key(ROW_OPEN, &[&n.to_be_bytes()]), Vec::new()),
    ];
    let numbered = |was: Option<&[u8]>| -> Result<Vec<u8>> {
        let recorded = was.map_or(Ok(0), decoded::<u64>)?;
        Ok(encoded(&recorded.max(n + 1)))
    };
    let counted = |was: Option<&[u8]>| -> Result<Vec<u8>> {
        let mut totals = was.map_or(Ok(Totals::default()), decoded::<Totals>)?;
        totals.segments += 1;
        totals.segment_bytes += MARKED;
        Ok(encoded(&totals))
    };
    let by = match stream {
        Stream::Applied => Writer::Block,
        Stream::Copied => Writer::Store,
    };
    let bumps: &[Bump<'_>] = &[(ROW_NEXT, &numbered), (ROW_TOTALS, &counted)];
    rows.write_first(by, puts, bumps)?;
    Ok(n)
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
        let rows = Shared::new(Rows::open(index, ROW_LEFT_TO_REMOVE)?);
        let mut log = Log {
            dir: dir.to_path_buf(),
            framed: framed.to_path_buf(),
            segment_bytes,
            next: Arc::new(AtomicU64::new(1)),
            rows,
            files: Mutex::default(),
            kinds: Vec::new(),
            kind_of: HashMap::new(),
            active: 0,
            copying: None,
            dirty: BTreeMap::new(),
            made: 0,
            rolling: Duration::ZERO,
            pins: HashMap::new(),
            freed: BTreeSet::new(),
            worn: BTreeSet::new(),
            laying: false,
            lost: BTreeSet::new(),
            losing: Arc::new(Notify::new()),
            awaited: BTreeMap::new(),
        };
        let of_this_layout = log.rows.get(ROW_LAID)?.as_deref() == Some(LAYOUT);
        let laid = of_this_layout && heads.join(INDEXED).is_file();
        let laid = laid && log.names_every_segment()?;
        match laid {
            true => log.reopen()?,
            false => log.lay(heads)?,
        }
        drop_heads(heads)?;
        let journal = log.adopt_doomed()?;
        log.freed = log.freed_rows()?;
        log.worn = log.worn_rows()?;
        let left = log.left_behind()?;
        super::super::remove_left(&left)?;
        log.removed(left);
        let token = log.rows().take(Writer::Store);
        log.rows.commit(token)?;
        if let Some(journal) = journal {
            fs::remove_file(journal)?;
        }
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

    pub(in crate::store) fn index(&self) -> Shared {
        self.rows.clone()
    }

    fn files(&self) -> MutexGuard<'_, HashMap<u64, Arc<fs::File>>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The rows locked, to change some. What only reads goes to `self.rows`, which leaves them
    /// unlocked while it waits for the disk.
    fn rows(&self) -> MutexGuard<'_, Rows> {
        self.rows.lock()
    }

    fn load_kinds(&mut self) -> Result<()> {
        let rows = self.rows.range(&[ROW_KIND], &[ROW_KIND + 1], None, false)?;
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
        self.awaited = self.awaited_rows()?;
        let next = match self.rows.get(ROW_NEXT)? {
            Some(bytes) => decoded::<u64>(&bytes)?,
            None => 1,
        };
        self.next.store(next, Ordering::Relaxed);
        let open = self.rows.range(&[ROW_OPEN], &[ROW_OPEN + 1], None, false)?;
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
                    self.rows().delete(row);
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let len = file.metadata()?.len();
            self.files().insert(n, Arc::new(file));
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
            self.file(n)?.sync_data()?;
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

    fn numbers(&self) -> Result<Vec<u64>> {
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
        Ok(numbers)
    }

    fn names_every_segment(&self) -> Result<bool> {
        let next = match self.rows().get(ROW_NEXT)? {
            Some(bytes) => decoded::<u64>(&bytes)?,
            None => 1,
        };
        let newest = self.numbers()?.last().copied();
        let Some(newest) = newest.filter(|newest| *newest >= next) else {
            return Ok(true);
        };
        tracing::warn!(
            target: "ducktape::blobs",
            event = "blob_index_behind",
            next,
            newest,
            "the blob index went back to before segments this store holds; it is laid again from them"
        );
        Ok(false)
    }

    fn lay(&mut self, heads: &Path) -> Result<()> {
        self.laying = true;
        self.rows().clear()?;
        let numbers = self.numbers()?;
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
            self.scan(*n, MARKED, newest, &mut found)?;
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
        self.rows().put(ROW_LAID.to_vec(), LAYOUT.to_vec());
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
        let marked = match filled(&mut &*file, &mut magic) {
            Err(error) if unreadable(&error) => false,
            read => read?,
        };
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
        self.files().insert(n, file);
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

    fn scan(&mut self, n: u64, from: u64, newest: bool, found: &mut Found) -> Result<()> {
        let file = self.file(n)?;
        let len = file.metadata()?.len();
        let mut reader = BufReader::new(&*file);
        reader.seek(SeekFrom::Start(from))?;
        let mut at = from;
        while at < len {
            let (head, head_len) = match next(&mut reader, at, len, newest) {
                Err(Error::Io(error)) if unreadable(&error) => return self.cut_off(n, at, len),
                Err(error) => return Err(error),
                Ok(Scanned::Whole(head, head_len)) => (head, head_len),
                Ok(Scanned::Spoiled(size)) => {
                    self.damage(n, at)?;
                    at += size;
                    reader.seek(SeekFrom::Start(at))?;
                    continue;
                }
                Ok(Scanned::Short) => {
                    let mut rest = vec![0u8; (len - at) as usize];
                    match read_at(&file, &mut rest, at) {
                        Err(error) if unreadable(&error) => return self.cut_off(n, at, len),
                        read => read?,
                    }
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

    fn cut_off(&mut self, n: u64, at: u64, len: u64) -> Result<()> {
        self.damage(n, at)?;
        self.adjust(n, |summary| summary.len = len)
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

    pub(in crate::store) fn file(&self, n: u64) -> Result<Arc<fs::File>> {
        let open = self.files().get(&n).cloned();
        if let Some(file) = open {
            return Ok(file);
        }
        let file = Arc::new(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(self.path(n))?,
        );
        Ok(self.files().entry(n).or_insert(file).clone())
    }

    fn summary_of(&self, n: u64) -> Result<Option<Summary>> {
        match self.rows.get(&key(ROW_SUMMARY, &[&n.to_be_bytes()]))? {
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
        if let Some(rank) = worn_was {
            self.worn.remove(&(rank, n));
        }
        if let Some(rank) = worn_now {
            self.worn.insert((rank, n));
        }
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
        super::super::row_read();
        match self.rows.get(&key(ROW_BLOB, &[&encoded(id)]))? {
            Some(bytes) => decoded(&bytes).map(Some),
            None => Ok(None),
        }
    }

    fn set_blob(&mut self, id: &BlobId, row: &BlobRow) {
        self.rows()
            .put(key(ROW_BLOB, &[&encoded(id)]), encoded(row));
    }

    fn tomb(&self, put: &Put) -> Result<Option<Kept>> {
        match self.rows.get(&key(ROW_TOMB, &[&put_key(put)]))? {
            Some(bytes) => decoded(&bytes).map(Some),
            None => Ok(None),
        }
    }

    fn set_tomb(&mut self, put: &Put, kept: &Kept) {
        self.rows()
            .put(key(ROW_TOMB, &[&put_key(put)]), encoded(kept));
    }

    pub(super) fn damage(&mut self, n: u64, at: u64) -> Result<()> {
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
             and never compacted, and a blob it held there is not here until it is given again"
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
        let Some(mut row) = self.blob(base)? else {
            let deltas = self.awaited.get(base).copied().unwrap_or(0);
            self.await_base(base, deltas + 1);
            return Ok(());
        };
        row.dependents += 1;
        self.set_blob(base, &row);
        Ok(())
    }

    fn hold(&mut self, id: BlobId, logged: Logged) -> Result<()> {
        self.adjust(logged.segment, |summary| {
            summary.live += logged.size();
            summary.records += 1;
            summary.whole += u64::from(logged.unframed());
        })?;
        let old = self.blob(&id)?;
        let awaiting = self.awaited.get(&id).copied();
        let row = BlobRow {
            logged,
            dependents: old
                .as_ref()
                .map_or(awaiting.unwrap_or(0), |old| old.dependents),
            left: old.as_ref().map_or_else(Vec::new, |old| old.left.clone()),
        };
        self.set_blob(&id, &row);
        if awaiting.is_some() {
            self.await_base(&id, 0);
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
            .rows
            .get(&at)?
            .is_some_and(|named| named == encoded(id));
        if names_it {
            self.rows().delete(at);
        }
        let Some(base) = old.base else {
            return Ok(());
        };
        let Some(mut row) = self.blob(&base)? else {
            if let Some(deltas) = self.awaited.get(&base).copied() {
                self.await_base(&base, deltas.saturating_sub(1));
            }
            return Ok(());
        };
        row.dependents = row.dependents.saturating_sub(1);
        self.set_blob(&base, &row);
        if row.dependents == 0 && self.doomed(&base)? {
            self.free(&base);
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
        self.rows().delete(key(ROW_BLOB, &[&encoded(id)]));
        let rested_on = row.dependents > 0;
        if rested_on {
            self.await_base(id, row.dependents);
        }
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
        let was_dirty = self.dirty.remove(&self.active).is_some();
        if was_dirty {
            let last = self.file(self.active)?;
            synced(&last)?;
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
        self.files().insert(n, Arc::new(file));
        self.active = n;
        self.dirty.insert(n, MARKED);
        self.made = n;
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
        self.write(bytes)
    }

    /// Writes at the end of the segment blocks append to, however full it is.
    fn write(&mut self, bytes: &[u8]) -> Result<(u64, u64)> {
        let active = self.active;
        let file = self.file(active)?;
        let at = self.summary(active)?.len;
        write_at(&file, bytes, at)?;
        let end = at + bytes.len() as u64;
        self.adjust(active, |summary| summary.len = end)?;
        self.dirty.insert(active, end);
        Ok((active, at))
    }

    pub(in crate::store) fn appended(&self) -> Vec<PathBuf> {
        let streams = std::iter::once(self.active).chain(self.copying);
        streams.map(|n| self.path(n)).collect()
    }

    #[cfg(test)]
    fn stream_numbers(&self, stream: Stream) -> Result<Vec<u64>> {
        let prefix = key(ROW_STREAM, &[&[stream_tag(stream)]]);
        let rows = self.rows.range(&prefix, &end_of(&prefix), None, false)?;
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
                    .rows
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

    /// The bytes a blob's record takes, or none where it has no record here.
    pub(in crate::store) fn weighs(&self, id: &BlobId) -> Result<Option<u64>> {
        Ok(self.blob(id)?.map(|row| row.logged.size()))
    }

    pub(in crate::store) fn holds(&self, id: &BlobId) -> Result<bool> {
        if self.blob(id)?.is_some() {
            return Ok(true);
        }
        Ok(here(self.framed(id))?.is_some())
    }

    fn framed(&self, id: &BlobId) -> Result<Option<(String, u64)>> {
        frames::header(&self.framed.join(crate::name_of(id)), id)
    }

    pub(in crate::store) fn ids(&self) -> Result<Vec<BlobId>> {
        let rows = self.rows.range(&[ROW_BLOB], &[ROW_BLOB + 1], None, false)?;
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

    pub(in crate::store) fn record(&self, id: &BlobId) -> Result<Option<Logged>> {
        Ok(self.blob(id)?.map(|row| row.logged))
    }

    pub(in crate::store) fn lose(&mut self, id: &BlobId, logged: &Logged) -> Result<bool> {
        let held = self.blob(id)?.is_some_and(|row| row.logged == *logged);
        if !held {
            return Ok(false);
        }
        self.bury_one(id)?;
        self.told_lost(*id);
        Ok(true)
    }

    fn await_base(&mut self, id: &BlobId, deltas: u32) {
        let row = key(ROW_AWAITED, &[&encoded(id)]);
        match deltas {
            0 => {
                self.awaited.remove(id);
                self.rows().delete(row);
            }
            deltas => {
                self.awaited.insert(*id, deltas);
                self.rows().put(row, encoded(&deltas));
            }
        }
    }

    fn awaited_rows(&self) -> Result<BTreeMap<BlobId, u32>> {
        let rows = self
            .rows
            .range(&[ROW_AWAITED], &[ROW_AWAITED + 1], None, false)?;
        rows.iter()
            .map(|(row, deltas)| Ok((decoded(&row[1..])?, decoded(deltas)?)))
            .collect()
    }

    pub(in crate::store) fn told_lost(&mut self, id: BlobId) {
        self.lost.insert(id);
        self.losing.notify_one();
    }

    pub(in crate::store) fn take_lost(&mut self) -> BTreeSet<BlobId> {
        std::mem::take(&mut self.lost)
    }

    pub(in crate::store) fn losing(&self) -> Arc<Notify> {
        self.losing.clone()
    }

    fn file_of(&self, id: &BlobId, n: u64) -> Result<Arc<fs::File>> {
        match self.file(n) {
            Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => Err(
                Error::Corrupt(*id, "the segment its record lies in is gone".into()),
            ),
            file => file,
        }
    }

    fn chain(&self, logged: &Logged) -> Result<Vec<Link>> {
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
                file: self.file_of(&base, row.logged.segment)?,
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

    pub(in crate::store) fn doomed(&self, id: &BlobId) -> Result<bool> {
        self.rows.has(&key(ROW_DOOMED, &[&encoded(id)]))
    }

    pub(in crate::store) fn rebuild(&self, id: &BlobId, limit: u32) -> Result<Option<Rebuild>> {
        let mut at = *id;
        let mut rebuild = Rebuild::default();
        loop {
            let Some(row) = self.blob(&at)? else {
                let framed = self.framed(&at)?;
                return Ok(framed.map(|(_, len)| Rebuild {
                    bytes: rebuild.bytes + len,
                    ..rebuild
                }));
            };
            rebuild.bytes += row.logged.len;
            let Some(base) = row.logged.base else {
                return Ok(Some(rebuild));
            };
            rebuild.depth += 1;
            if rebuild.depth > limit {
                return Ok(None);
            }
            at = base;
        }
    }

    pub(in crate::store) fn packable(&self, cursor: &mut Cursor, limit: usize) -> Result<Page> {
        self.walk(&[Stream::Applied, Stream::Copied], cursor, limit)
    }

    pub(in crate::store) fn copied(&self, cursor: &mut Cursor, limit: usize) -> Result<Page> {
        self.walk(&[Stream::Copied], cursor, limit)
    }

    pub(in crate::store) fn judged(&self) -> Result<Cursor> {
        let row = self.rows.get(ROW_JUDGED)?;
        row.map_or(Ok(Cursor::default()), |row| decoded(&row))
    }

    pub(in crate::store) fn judge_from(&self, cursor: &Cursor) {
        self.rows().put(ROW_JUDGED.to_vec(), encoded(cursor));
    }

    fn walk(&self, streams: &[Stream], cursor: &mut Cursor, limit: usize) -> Result<Page> {
        let mut page = Page::default();
        for stream in streams.iter().copied() {
            let prefix = key(ROW_STREAM, &[&[stream_tag(stream)]]);
            let newest = self
                .rows
                .range(&prefix, &end_of(&prefix), Some(1), true)?
                .first()
                .map(|(row, _)| u64::from_be_bytes(row[2..10].try_into().expect("a segment")));
            let from = match *Log::place(cursor, stream) {
                None => 0,
                Some((segment, u64::MAX)) => segment + 1,
                Some((segment, _)) => segment,
            };
            let start = key(ROW_STREAM, &[&[stream_tag(stream)], &from.to_be_bytes()]);
            let numbers = self
                .rows
                .range(&start, &end_of(&prefix), Some(limit + 1), false)?;
            for (visited, (row, _)) in numbers.iter().enumerate() {
                let n = u64::from_be_bytes(row[2..10].try_into().expect("a segment"));
                if visited >= limit {
                    return Ok(page);
                }
                page.examined += 1;
                let segment = key(ROW_HELD, &[&n.to_be_bytes()]);
                let first = match *Log::place(cursor, stream) {
                    Some((at_segment, at)) if at_segment == n && at < u64::MAX => {
                        key(ROW_HELD, &[&n.to_be_bytes(), &(at + 1).to_be_bytes()])
                    }
                    _ => segment.clone(),
                };
                let want = limit - page.held.len();
                let held = self
                    .rows
                    .range(&first, &end_of(&segment), Some(want + 1), false)?;
                for (row, id) in held {
                    if page.held.len() >= limit {
                        return Ok(page);
                    }
                    let at = u64::from_be_bytes(row[9..17].try_into().expect("an offset"));
                    *Log::place(cursor, stream) = Some((n, at));
                    page.held.push((decoded(&id)?, *cursor));
                }
                let place = Log::place(cursor, stream);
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

    pub(in crate::store) fn header(&self, id: &BlobId) -> Result<Option<BlobHeader>> {
        if let Some(row) = self.blob(id)? {
            return Ok(Some(BlobHeader {
                kind: self.kinds[row.logged.kind as usize].clone(),
                len: row.logged.len,
            }));
        }
        Ok(self.framed(id)?.map(|(kind, len)| BlobHeader { kind, len }))
    }

    pub(in crate::store) fn hit(&self, id: &BlobId) -> Result<Option<Hit>> {
        if let Some(row) = self.blob(id)? {
            return Ok(Some(Hit::Logged {
                file: self.file_of(id, row.logged.segment)?,
                logged: row.logged,
                kind: self.kinds[row.logged.kind as usize].clone(),
                chain: self.chain(&row.logged)?,
            }));
        }
        Ok(self.framed(id)?.map(|_| Hit::Framed))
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

    pub(in crate::store) fn bury(&mut self, id: &BlobId) -> Result<()> {
        match self.based(id)? {
            true => self.doom(id),
            false => self.bury_one(id),
        }
    }

    fn freed_rows(&self) -> Result<BTreeSet<BlobId>> {
        let rows = self
            .rows
            .range(&[ROW_FREED], &[ROW_FREED + 1], None, false)?;
        rows.iter().map(|(row, _)| decoded(&row[1..])).collect()
    }

    /// Doomed blobs whose last delta went. Nothing here buries them: a block may have named one again,
    /// and a stop may have lost the row that said so, so the state is asked first, as for any other.
    pub(in crate::store) fn freed(&self, most: usize) -> Vec<BlobId> {
        self.freed.iter().take(most).copied().collect()
    }

    fn based(&self, id: &BlobId) -> Result<bool> {
        let held = self.blob(id)?;
        Ok(held.is_some_and(|row| row.dependents > 0 || self.pins.contains_key(id)))
    }

    pub(in crate::store) fn pin(&mut self, base: &BlobId) -> Result<bool> {
        let refused = self.blob(base)?.is_none() || self.doomed(base)?;
        if refused {
            return Ok(false);
        }
        *self.pins.entry(*base).or_default() += 1;
        Ok(true)
    }

    pub(in crate::store) fn unpin(&mut self, bases: &[BlobId]) {
        for base in bases {
            let left = self.pins.get_mut(base).map(|n| {
                *n -= 1;
                *n
            });
            if left == Some(0) {
                self.pins.remove(base);
            }
        }
    }

    fn doom(&mut self, id: &BlobId) -> Result<()> {
        let Some(row) = self.blob(id)? else {
            return Ok(());
        };
        if self.doomed(id)? {
            return Ok(());
        }
        self.rows()
            .put(key(ROW_DOOMED, &[&encoded(id)]), Vec::new());
        if row.dependents == 0 {
            self.free(id);
        }
        Ok(())
    }

    fn free(&mut self, id: &BlobId) {
        self.freed.insert(*id);
        self.rows().put(key(ROW_FREED, &[&encoded(id)]), Vec::new());
    }

    pub(in crate::store) fn undoom(&mut self, id: &BlobId) -> Result<()> {
        if self.doomed(id)? {
            self.undoomed(id);
        }
        Ok(())
    }

    fn undoomed(&mut self, id: &BlobId) {
        self.rows().delete(key(ROW_DOOMED, &[&encoded(id)]));
        if self.freed.remove(id) {
            self.rows().delete(key(ROW_FREED, &[&encoded(id)]));
        }
    }

    #[cfg(test)]
    pub(in crate::store) fn walks(&self) -> usize {
        self.rows().walks.get()
    }

    #[cfg(test)]
    pub(in crate::store) fn waited(&self) -> bool {
        self.rows().waited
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

    fn adopt_doomed(&mut self) -> Result<Option<PathBuf>> {
        let path = self.dir.join(DOOMED);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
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
        for id in &doomed {
            self.doom(id)?;
        }
        Ok(Some(path))
    }

    fn bury_one(&mut self, id: &BlobId) -> Result<()> {
        let Some(row) = self.blob(id)? else {
            self.undoomed(id);
            return Ok(());
        };
        let mut targets = self.kill(id)?;
        targets.push(row.logged.segment);
        self.entomb(*id, row.logged.origin, targets)?;
        self.undoomed(id);
        Ok(())
    }

    pub(in crate::store) fn bury_legacy(&mut self, id: &BlobId) -> Result<()> {
        self.entomb(*id, LEGACY, Vec::new())
    }

    /// A tomb opens no new segment, which takes disk writes a block would wait for: the next record a
    /// block puts does.
    fn entomb(&mut self, id: BlobId, origin: Origin, targets: Vec<u64>) -> Result<()> {
        let bytes = tomb(&(id, origin))?;
        let (segment, at) = self.write(&bytes)?;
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
        let totals: Totals = match self.rows.get(ROW_TOTALS)? {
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

    /// The segment blocks append to: it is drained once it is full and another takes its place.
    pub(in crate::store) fn active(&self) -> u64 {
        self.active
    }

    fn worn_rows(&self) -> Result<BTreeSet<(u8, u64)>> {
        let rows = self.rows.range(&[ROW_WORN], &[ROW_WORN + 1], None, false)?;
        let segment = |row: &[u8]| {
            u64::from_be_bytes(row[2..10].try_into().expect("a worn row names a segment"))
        };
        Ok(rows
            .iter()
            .map(|(row, _)| (row[1], segment(row)))
            .collect())
    }

    /// The first `most` worn segments, the most wasted first. A store may hold as many as it has
    /// segments, so a walk over all of them here would make a block wait longer the more was released.
    pub(in crate::store) fn worn(&self, most: usize) -> Vec<u64> {
        self.worn.iter().take(most).map(|(_, n)| *n).collect()
    }

    fn under(&self, tag: u8, n: u64) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        let prefix = key(tag, &[&n.to_be_bytes()]);
        self.rows.range(&prefix, &end_of(&prefix), None, false)
    }

    pub(in crate::store) fn held_in(&self, n: u64) -> Result<Vec<BlobId>> {
        let held = self.under(ROW_HELD, n)?;
        held.iter().map(|(_, id)| decoded(id)).collect()
    }

    pub(super) fn records_in(&self, n: u64) -> Result<u64> {
        Ok(self.summary(n)?.records)
    }

    pub(in crate::store) fn record_in(
        &self,
        n: u64,
        id: &BlobId,
    ) -> Result<Option<(Logged, String)>> {
        let row = self.blob(id)?.filter(|row| row.logged.segment == n);
        Ok(row.map(|row| {
            let kind = self.kinds[row.logged.kind as usize].clone();
            (row.logged, kind)
        }))
    }

    pub(super) fn tombs_in(&self, n: u64) -> Result<Vec<Put>> {
        let kept = self.under(ROW_KEPT, n)?;
        kept.iter().map(|(_, put)| decoded(put)).collect()
    }

    /// Where the segment holds the tomb, while a segment it names is left.
    pub(super) fn needed_in(&self, n: u64, put: &Put) -> Result<Option<(u64, u64)>> {
        let tomb = self.tomb(put)?;
        let needed = tomb.filter(|tomb| tomb.segment == n && !tomb.targets.is_empty());
        Ok(needed.map(|tomb| (tomb.at, tomb.size)))
    }

    pub(super) fn written(&mut self, copier: &mut Copier) -> Result<()> {
        let active = copier.active();
        for (n, (file, len)) in copier.written() {
            self.files().entry(n).or_insert(file);
            self.adjust(n, |summary| summary.len = len)?;
            if Some(n) != active {
                self.rows().delete(key(ROW_OPEN, &[&n.to_be_bytes()]));
            }
        }
        self.copying = active;
        Ok(())
    }

    /// Points the index at one copy; whether it moved an older build's file in.
    pub(super) fn land(&mut self, copied: Copied) -> Result<bool> {
        match copied {
            Copied::Record { id, from, copy } => {
                self.reach(copy.segment, copy.at + copy.size())?;
                let new_delta = from.base.is_none() && copy.base.is_some();
                let base_held = match copy.base {
                    None => true,
                    Some(base) => base != id && self.blob(&base)?.is_some(),
                };
                let now = self.blob(&id)?.map(|row| row.logged);
                let still = now == Some(from) && (!new_delta || base_held);
                self.land_record(id, copy, still)?;
                Ok(false)
            }
            Copied::Tomb {
                put,
                from,
                to,
                size,
            } => {
                self.reach(to.0, to.1 + size)?;
                self.landed_tomb(put, from, to)?;
                Ok(false)
            }
            Copied::Moved {
                id,
                kind,
                copy,
                path,
            } => {
                self.reach(copy.segment, copy.at + copy.size())?;
                let copy = Logged {
                    kind: self.kind(&kind)?,
                    ..copy
                };
                let fresh = path.is_file() && !self.holds(&id)?;
                self.land_record(id, copy, fresh)?;
                let moved = self.holds(&id)?;
                if moved {
                    self.leave(&path)?;
                }
                Ok(moved)
            }
        }
    }

    fn land_record(&mut self, id: BlobId, copy: Logged, wanted: bool) -> Result<()> {
        if wanted {
            return self.held(id, copy);
        }
        self.adjust(copy.segment, |summary| summary.dead += copy.size())?;
        self.stray(id, copy.origin, copy.segment)
    }

    /// The index accounts for the copy stream up to here: after a stop an open reads the rest of it.
    fn reach(&mut self, n: u64, end: u64) -> Result<()> {
        self.adjust(n, |summary| summary.len = summary.len.max(end))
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
            rows.stored.remove(&file.row);
            rows.delete(file.row);
        }
    }

    /// The files whose rows are written, so nothing stored names them any more.
    pub(in crate::store) fn removable(&self) -> Result<Vec<Left>> {
        let stored: Vec<Vec<u8>> = self.rows().stored.iter().cloned().collect();
        self.left_of(stored)
    }

    fn left_behind(&mut self) -> Result<Vec<Left>> {
        let rows = self.rows.range(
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
        for copied in round.copies {
            let (id, copy) = match copied {
                Copied::Record { id, copy, .. } | Copied::Moved { id, copy, .. } => (id, copy),
                Copied::Tomb { .. } => continue,
            };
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

    pub(super) fn drained(&self, n: u64) -> Result<bool> {
        let Some(summary) = self.summary_of(n)? else {
            return Ok(false);
        };
        let empty = summary.records == 0 && summary.tombs == 0;
        let open = n == self.active || Some(n) == self.copying;
        Ok(empty && summary.damaged.is_none() && !open)
    }

    /// The rows elsewhere that name a drained segment.
    pub(super) fn naming(&self, n: u64) -> Result<Vec<Naming>> {
        let mut naming = Vec::new();
        for (row, id) in self.under(ROW_LEFT, n)? {
            naming.push(Naming::Left(row, decoded(&id)?));
        }
        for (row, put) in self.under(ROW_KEPT, n)? {
            naming.push(Naming::Kept(row, decoded(&put)?));
        }
        for (row, put) in self.under(ROW_TARGETED, n)? {
            naming.push(Naming::Targeted(row, decoded(&put)?));
        }
        Ok(naming)
    }

    pub(super) fn unname(&mut self, n: u64, naming: Naming) -> Result<()> {
        match naming {
            Naming::Left(row, id) => {
                if let Some(mut held) = self.blob(&id)? {
                    held.left.retain(|left| *left != n);
                    self.set_blob(&id, &held);
                }
                self.rows().delete(row);
            }
            Naming::Kept(row, put) => {
                let tomb = self.tomb(&put)?.filter(|kept| kept.segment == n);
                let mut rows = self.rows();
                if let Some(kept) = tomb {
                    for target in &kept.targets {
                        rows.delete(key(ROW_TARGETED, &[&target.to_be_bytes(), &put_key(&put)]));
                    }
                    rows.delete(key(ROW_TOMB, &[&put_key(&put)]));
                }
                rows.delete(row);
            }
            Naming::Targeted(row, put) => {
                self.rows().delete(row);
                let Some(mut kept) = self.tomb(&put)? else {
                    return Ok(());
                };
                let needed = !kept.targets.is_empty();
                kept.targets.retain(|target| *target != n);
                let freed = needed && kept.targets.is_empty();
                self.set_tomb(&put, &kept);
                if freed {
                    self.adjust(kept.segment, |summary| {
                        summary.live = summary.live.saturating_sub(kept.size);
                        summary.dead += kept.size;
                        summary.tombs -= 1;
                    })?;
                }
            }
        }
        Ok(())
    }

    /// Drops a drained segment no row elsewhere names, and leaves its file to go once that is written.
    pub(super) fn retire(&mut self, n: u64) -> Result<()> {
        let Some(summary) = self.summary_of(n)? else {
            return Ok(());
        };
        self.dirty.remove(&n);
        self.files().remove(&n);
        let segment = n.to_be_bytes();
        let held = self.under(ROW_HELD, n)?;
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
        if let Some(rank) = summary.worn() {
            self.worn.remove(&(rank, n));
        }
        self.totals(|totals| {
            totals.segments = totals.segments.saturating_sub(1);
            totals.segment_bytes = totals.segment_bytes.saturating_sub(summary.len);
            totals.live = totals.live.saturating_sub(summary.live);
            totals.dead = totals.dead.saturating_sub(summary.dead);
            totals.records = totals.records.saturating_sub(summary.records);
        })?;
        self.leave(&self.path(n))
    }

    #[cfg(any(test, feature = "testkit"))]
    pub(in crate::store) fn record_end(&self, id: &BlobId) -> (PathBuf, u64) {
        let logged = self
            .blob(id)
            .expect("the index reads")
            .expect("a held record")
            .logged;
        (self.path(logged.segment), logged.body() + logged.encoded)
    }

    #[cfg(test)]
    pub(in crate::store) fn segment_of(&self, id: &BlobId) -> Option<u64> {
        self.blob(id).unwrap().map(|row| row.logged.segment)
    }

    #[cfg(test)]
    pub(in crate::store) fn tomb_of(&self, id: &BlobId) -> Option<(u64, Vec<u64>)> {
        let prefix = key(ROW_TOMB, &[&encoded(id)]);
        let rows = self
            .rows
            .range(&prefix, &end_of(&prefix), Some(1), false)
            .unwrap();
        rows.first().map(|(_, kept)| {
            let kept: Kept = decoded(kept).unwrap();
            (kept.segment, kept.targets)
        })
    }

    #[cfg(test)]
    pub(in crate::store) fn indexed(&self) -> Indexed {
        let all = |tag: u8| self.rows.range(&[tag], &[tag + 1], None, false).unwrap();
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
        for (row, _) in all(ROW_WORN) {
            from_maps.insert(format!("worn {row:?}"));
        }
        for (rank, n) in &self.worn {
            from_segments.insert(format!("worn {:?}", worn_key(*rank, *n)));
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

    /// Everything written that is not synced yet, also what another thread is syncing now: a block that
    /// left that to the other thread would commit a state whose blobs are on no disk.
    pub(in crate::store) fn dirty(&mut self, by: Writer) -> Result<Flush> {
        let mut flush = Flush {
            files: Vec::new(),
            ends: Vec::new(),
            made: self.made,
            token: self.rows().take(by),
            rows: self.rows.clone(),
        };
        for (n, end) in self.dirty.clone() {
            if self.summary_of(n)?.is_some() {
                flush.files.push(self.file(n)?);
                flush.ends.push((n, end));
            }
        }
        Ok(flush)
    }

    pub(in crate::store) fn synced(&mut self, flush: &Flush) {
        for (n, end) in &flush.ends {
            let unwritten_since = self.dirty.get(n) == Some(end);
            if unwritten_since {
                self.dirty.remove(n);
            }
        }
        if self.made == flush.made {
            self.made = 0;
        }
    }
}

pub(in crate::store) struct Left {
    row: Vec<u8>,
    pub(in crate::store) path: PathBuf,
}

pub(in crate::store) struct Flush {
    pub(in crate::store) files: Vec<Arc<fs::File>>,
    ends: Vec<(u64, u64)>,
    made: u64,
    token: Token,
    rows: Shared,
}

impl Flush {
    pub(in crate::store) fn made(&self) -> bool {
        self.made != 0
    }

    /// Its files did not sync: stages its rows again.
    pub(in crate::store) fn put_back(self) {
        self.rows.restore(self.token);
    }

    /// Its files are synced: writes its rows, with the log unlocked.
    pub(in crate::store) fn write(self) -> Result<()> {
        self.rows.commit(self.token)
    }
}

fn drop_heads(heads: &Path) -> Result<()> {
    for entry in fs::read_dir(heads)? {
        let entry = entry?;
        if entry.file_name() != INDEXED {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}
