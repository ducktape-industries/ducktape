// The activity index: each frame a block carried under the account it acted as, newest first, each
// account's frames per program and why a frame did not apply, in a store of the node's own that no
// commitment covers. A thread of its own writes it, so it may lag the chain and never holds a block.

mod kept;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use abi::AccountNumber;
use abi::hook::Record;
use abi::{Entry, Outcome, Receipt, Refusal, Scan, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use disk::Table;
use fluent31::{Options, Snapshot, SyncMode, WriteBatch};
use tokio::sync::watch;

use crate::wire::MOST_LISTED;
use crate::wire::activity::{Frame, Indexed, PageRequest, PageResponse, Query, Reply, Used};
use crate::{Error, Result};

pub(crate) const DIR: &str = node_home::names::ACTIVITY;
pub(crate) const PROGRAM: &str = "ducktape-industries/activity";

const FRAMES: &[u8] = b"f/";
const SIGNED: &[u8] = b"k/";
const ACTED: &[u8] = b"a/";
const USED: &[u8] = b"u/";
const REFUSED: &[u8] = b"r/";
const TABLES: [&[u8]; 2] = [ACTED, USED];
const HEIGHT: &[u8] = b"\xffheight";
const FROM: &[u8] = b"\xfffrom";

pub(crate) struct Block {
    pub(crate) height: u64,
    pub(crate) time: u64,
    pub(crate) records: Vec<Record>,
    pub(crate) refused: Vec<(u32, Refusal)>,
    pub(crate) settles: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Lag {
    pub(crate) from: u64,
    pub(crate) epoch: u64,
}

/// Answers a page of the rows a seed holds, as the scan asks.
type Paged = Box<dyn Fn(&Scan) -> Result<Vec<Entry>>>;

pub(crate) struct Seed {
    pub(crate) height: u64,
    pub(crate) rows: Paged,
}

enum Event {
    Block(Block),
    Close,
}

enum Flow {
    Indexing,
    Closed,
}

enum Place {
    Behind,
    Next,
    Past,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Cursor {
    height: u64,
    scope: Vec<u8>,
    after: Vec<u8>,
}

type Answer<T> = Result<std::result::Result<T, Refusal>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Opening,
    Open(Indexed),
    Failed(String),
}

pub(crate) struct Index {
    reads: Reads,
    feed: mpsc::Sender<Event>,
    lag: Lag,
    lagging: AtomicBool,
    closing: Arc<AtomicBool>,
    held_through_at_open: Option<u64>,
}

#[derive(Clone)]
pub(crate) struct Reads {
    db: Arc<Table>,
    standing: watch::Receiver<Standing>,
}

struct Writer {
    db: Arc<Table>,
    standing: watch::Sender<Standing>,
    closing: Arc<AtomicBool>,
}

struct Listing<'a> {
    db: &'a Table,
    snapshot: &'a Snapshot,
    height: u64,
}

struct Rows {
    items: Vec<(Vec<u8>, Vec<u8>)>,
    next: Option<Vec<u8>>,
}

impl Index {
    pub(crate) fn open<S>(dir: &Path, lag: Lag, seed: S) -> Result<Index>
    where
        S: FnOnce() -> Result<Seed> + Send + 'static,
    {
        let (db, held) = disk::reopened(|| spanned(dir), Error::of_a_table)?;
        let db = Arc::new(db);
        let (feed, events) = mpsc::channel();
        let (told, standing) = watch::channel(Standing::Opening);
        let closing = Arc::new(AtomicBool::new(false));
        let writer = Writer {
            db: db.clone(),
            standing: told,
            closing: closing.clone(),
        };
        std::thread::Builder::new()
            .name("activity".into())
            .spawn(move || writer.run(seed, events))?;
        Ok(Index {
            reads: Reads { db, standing },
            feed,
            lag,
            lagging: AtomicBool::new(false),
            closing,
            held_through_at_open: held.map(|span| span.height),
        })
    }

    pub(crate) fn held_through_at_open(&self) -> Option<u64> {
        self.held_through_at_open
    }

    pub(crate) fn offer(&self, block: Block) {
        let indexed = match *self.reads.standing.borrow() {
            Standing::Opening => self.lag.from,
            Standing::Open(span) => span.height,
            Standing::Failed(_) => return,
        };
        let lag = block.height.saturating_sub(indexed);
        let was = self.lagging.load(Ordering::Relaxed);
        let Lagged { behind, logs } = lagged(was, lag, self.lag.epoch);
        self.lagging.store(behind, Ordering::Relaxed);
        if logs {
            tracing::info!(
                target: "ducktape::activity",
                event = "activity_lag",
                lag,
                height = block.height,
                indexed,
                reason = "index_behind",
                "the activity index is more than an epoch behind the chain"
            );
        }
        let _ = self.feed.send(Event::Block(block));
    }

    pub(crate) async fn close(&self) {
        self.closing.store(true, Ordering::Relaxed);
        let _ = self.feed.send(Event::Close);
        let mut standing = self.reads.standing.clone();
        while standing.changed().await.is_ok() {}
    }

    pub(crate) fn reads(&self) -> Reads {
        self.reads.clone()
    }

    pub(crate) fn standing(&self) -> Standing {
        self.reads.standing.borrow().clone()
    }
}

impl Writer {
    fn run<S: FnOnce() -> Result<Seed>>(self, seed: S, events: mpsc::Receiver<Event>) {
        crate::server::lowest_priority();
        let span = match self.opened(seed) {
            Ok(Some(span)) => span,
            Ok(None) => return,
            Err(error) => {
                tracing::error!(
                    target: "ducktape::activity",
                    event = "activity_unopened",
                    %error,
                    "the activity index did not open"
                );
                self.standing
                    .send_replace(Standing::Failed(error.to_string()));
                return;
            }
        };
        self.standing.send_replace(Standing::Open(span));
        self.unframed();
        while let Ok(event) = events.recv() {
            let flow = match event {
                Event::Block(block) => self.took(block),
                Event::Close => self.closed(),
            };
            if let Flow::Closed = flow {
                return;
            }
        }
    }

    fn opened<S: FnOnce() -> Result<Seed>>(&self, seed: S) -> Result<Option<Indexed>> {
        let snapshot = self.db.snapshot();
        if let Some(span) = span_at(&self.db, &snapshot)? {
            return Ok(Some(span));
        }
        let closing = || self.closing.load(Ordering::Relaxed);
        let seeded = seeded(&self.db, seed()?, options().memtable_size, closing)?;
        let Some(seeded) = seeded else {
            return Ok(None);
        };
        let Seeded {
            span,
            rows,
            largest_batch,
        } = seeded;
        tracing::info!(
            target: "ducktape::activity",
            event = "activity_seeded",
            height = span.height,
            from = span.from,
            rows,
            largest_batch,
            "the activity index opened"
        );
        Ok(Some(span))
    }

    fn took(&self, block: Block) -> Flow {
        let Standing::Open(span) = *self.standing.borrow() else {
            return Flow::Indexing;
        };
        let from = match place(span, block.height) {
            Place::Behind => return Flow::Indexing,
            Place::Next => span.from,
            Place::Past => skipped(span, block.height),
        };
        let span = Indexed {
            from,
            height: block.height,
        };
        match written(&self.db, &block, span) {
            Ok(()) => {
                self.standing.send_replace(Standing::Open(span));
            }
            Err(error) => tracing::warn!(
                target: "ducktape::activity",
                event = "activity_unwritten",
                height = block.height,
                %error,
                reason = "store_failed",
                "the activity index did not keep a block"
            ),
        }
        Flow::Indexing
    }

    fn unframed(&self) {
        match unframed(&self.db) {
            Ok(0) => {}
            Ok(heights) => tracing::info!(
                target: "ducktape::activity",
                event = "activity_unframed",
                heights,
                "the activity index let go of the frames it kept network-wide and by signing key"
            ),
            Err(error) => tracing::warn!(
                target: "ducktape::activity",
                event = "activity_unframed",
                %error,
                reason = "store_failed",
                "the activity index did not let go of the frames it kept network-wide and by signing key"
            ),
        }
    }

    fn closed(&self) -> Flow {
        if let Err(error) = self.db.flush() {
            tracing::warn!(
                target: "ducktape::activity",
                event = "activity_unflushed",
                %error,
                reason = "store_failed",
                "the activity index did not flush as it closed"
            );
        }
        Flow::Closed
    }
}

/// Why each frame of an account did not apply. A frame of a key on none is listed under nobody, so
/// what refused it is not kept for good either.
pub(crate) fn refused(records: &[Record], receipts: &[Receipt]) -> Vec<(u32, Refusal)> {
    records
        .iter()
        .filter(|record| !record.applied && record.account.is_some())
        .filter_map(|record| {
            let receipt = receipts.get(record.position as usize)?;
            let Outcome::Rejected(refusal) = &receipt.outcome else {
                return None;
            };
            Some((record.position, refusal.clone()))
        })
        .collect()
}

struct Lagged {
    behind: bool,
    logs: bool,
}

fn lagged(was_behind: bool, lag: u64, epoch: u64) -> Lagged {
    let past_an_epoch = lag > epoch;
    let caught_up = lag <= 1;
    match (was_behind, past_an_epoch, caught_up) {
        (false, true, _) => Lagged {
            behind: true,
            logs: true,
        },
        (true, _, true) => Lagged {
            behind: false,
            logs: false,
        },
        (behind, _, _) => Lagged {
            behind,
            logs: false,
        },
    }
}

fn place(span: Indexed, height: u64) -> Place {
    let behind = height <= span.height;
    let next = height == span.height + 1;
    match (behind, next) {
        (true, _) => Place::Behind,
        (false, true) => Place::Next,
        (false, false) => Place::Past,
    }
}

fn skipped(span: Indexed, height: u64) -> u64 {
    tracing::warn!(
        target: "ducktape::activity",
        event = "activity_gap",
        indexed = span.height,
        height,
        reason = "blocks_unindexed",
        "the activity index missed blocks and holds a whole history only from this one"
    );
    height
}

fn newest(height: u64, position: u32) -> Vec<u8> {
    [
        (u64::MAX - height).to_be_bytes().as_slice(),
        &(u32::MAX - position).to_be_bytes(),
    ]
    .concat()
}

fn escaped(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 2);
    for &byte in bytes {
        out.push(byte);
        if byte == 0 {
            out.push(0xFF);
        }
    }
    out.extend_from_slice(&[0, 0]);
    out
}

fn unescaped(mut bytes: &[u8]) -> Option<Vec<u8>> {
    let mut value = Vec::new();
    loop {
        match bytes {
            [0, 0] => return Some(value),
            [0, 0xFF, rest @ ..] => {
                value.push(0);
                bytes = rest;
            }
            [byte, rest @ ..] if *byte != 0 => {
                value.push(*byte);
                bytes = rest;
            }
            _ => return None,
        }
    }
}

fn used_key(account: AccountNumber, program: &str) -> Vec<u8> {
    [USED, &account.to_be_bytes(), &escaped(program.as_bytes())].concat()
}

fn written(db: &Table, block: &Block, span: Indexed) -> Result<()> {
    let mut batch = WriteBatch::new();
    let mut used: BTreeMap<Vec<u8>, u64> = BTreeMap::new();
    for record in &block.records {
        let Some(account) = record.account else {
            continue;
        };
        let acted = kept::Acted {
            height: record.height,
            position: record.position,
            time: block.time,
            signer: record.signer.clone(),
            target: record.target.clone(),
            applied: record.applied,
        };
        let at = newest(acted.height, acted.position);
        batch.put(
            [ACTED, &account.to_be_bytes(), &at].concat(),
            stored::encode(&acted),
        );
        let key = used_key(account, &acted.target);
        let frames = match used.remove(&key) {
            Some(frames) => frames,
            None => counted(db, &key)?,
        };
        used.insert(key, frames + 1);
    }
    for (key, frames) in used {
        batch.put(key, abi::encode(&frames));
    }
    for (position, refusal) in &block.refused {
        let at = newest(block.height, *position);
        batch.put(
            [REFUSED, &at].concat(),
            stored::encode(&kept::Refused::from(refusal)),
        );
    }
    batch.put(HEIGHT, abi::encode(&span.height));
    batch.put(FROM, abi::encode(&span.from));
    db.write(batch)?;
    if block.settles {
        db.sync()?;
    }
    Ok(())
}

fn unframed(db: &Table) -> Result<u64> {
    let snapshot = db.snapshot();
    let end = abi::prefix_end(FRAMES);
    let mut batch = WriteBatch::new();
    let mut at: Option<Vec<u8>> = None;
    let mut heights = 0;
    for row in db.iter_at(Some(FRAMES), end.as_deref(), false, &snapshot)? {
        let (key, value) = row?;
        let newest = key[FRAMES.len()..].to_vec();
        let height = newest.get(..size_of::<u64>()).map(<[u8]>::to_vec);
        let moved_on = at.as_ref().is_some_and(|at| Some(at) != height.as_ref());
        if moved_on {
            db.write(batch)?;
            batch = WriteBatch::new();
            heights += 1;
        }
        at = height;
        let acted: kept::Acted = stored::decode(&value)?;
        batch.delete([SIGNED, &escaped(&acted.signer), &newest].concat());
        batch.delete(key);
    }
    if at.is_some() {
        db.write(batch)?;
        heights += 1;
    }
    Ok(heights)
}

fn counted(db: &Table, key: &[u8]) -> Result<u64> {
    let Some(bytes) = db.get(key)? else {
        return Ok(0);
    };
    decoded(&bytes)
}

struct Seeded {
    span: Indexed,
    rows: u64,
    largest_batch: usize,
}

/// A seeding takes the seed a page at a time into batches of about `bound` bytes. The span comes last and
/// is what says the index holds its seed, so one cut before it is cleared and taken again.
fn seeded(
    db: &Table,
    seed: Seed,
    bound: usize,
    closing: impl Fn() -> bool,
) -> Result<Option<Seeded>> {
    let mut batches = Batches::of(db, bound);
    for row in db.iter(None, None, false)? {
        batches.delete(row?.0)?;
    }
    let mut from = seed.height + 1;
    let mut rows: u64 = 0;
    for table in TABLES {
        let mut scan = Scan::prefix(table).limit(u64::from(MOST_LISTED));
        loop {
            if closing() {
                return Ok(None);
            }
            let page = (seed.rows)(&scan)?;
            let Some(last) = page.last() else {
                break;
            };
            scan = scan.after(&last.key);
            rows += page.len() as u64;
            for Entry { key, value } in page {
                from = from.min(framed_at(&key).unwrap_or(from));
                batches.put(key, value)?;
            }
        }
    }
    let span = Indexed {
        from,
        height: seed.height,
    };
    batches.put(HEIGHT.to_vec(), abi::encode(&span.height))?;
    batches.put(FROM.to_vec(), abi::encode(&span.from))?;
    Ok(Some(Seeded {
        span,
        rows,
        largest_batch: batches.end()?,
    }))
}

struct Batches<'a> {
    db: &'a Table,
    bound: usize,
    batch: WriteBatch,
    bytes: usize,
    largest: usize,
}

impl<'a> Batches<'a> {
    fn of(db: &'a Table, bound: usize) -> Self {
        Batches {
            db,
            bound,
            batch: WriteBatch::new(),
            bytes: 0,
            largest: 0,
        }
    }

    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) -> Result<()> {
        let bytes = key.len() + value.len();
        self.batch.put(key, value);
        self.took(bytes)
    }

    fn delete(&mut self, key: Vec<u8>) -> Result<()> {
        let bytes = key.len();
        self.batch.delete(key);
        self.took(bytes)
    }

    fn took(&mut self, bytes: usize) -> Result<()> {
        self.bytes += bytes;
        self.largest = self.largest.max(self.bytes);
        if self.bytes < self.bound {
            return Ok(());
        }
        self.bytes = 0;
        Ok(self.db.write(std::mem::take(&mut self.batch))?)
    }

    fn end(self) -> Result<usize> {
        self.db.write(self.batch)?;
        self.db.sync()?;
        Ok(self.largest)
    }
}

fn framed_at(key: &[u8]) -> Option<u64> {
    let acted = key.strip_prefix(ACTED)?.get(size_of::<AccountNumber>()..)?;
    let newest = acted.get(..size_of::<u64>())?;
    Some(u64::MAX - u64::from_be_bytes(newest.try_into().ok()?))
}

fn options() -> Options {
    Options {
        sync: SyncMode::Never,
        wasm_enabled: false,
        max_key_size: usize::MAX,
        max_value_size: usize::MAX,
        max_txn_write_bytes: usize::MAX,
        ..Options::default()
    }
}

fn spanned(dir: &Path) -> Result<(Table, Option<Indexed>)> {
    let db = Table::open(dir, options)?;
    let span = span_at(&db, &db.snapshot())?;
    Ok((db, span))
}

fn span_at(db: &Table, snapshot: &Snapshot) -> Result<Option<Indexed>> {
    let height = db.get_at(HEIGHT, snapshot)?;
    let from = db.get_at(FROM, snapshot)?;
    let (Some(height), Some(from)) = (height, from) else {
        return Ok(None);
    };
    Ok(Some(Indexed {
        from: decoded(&from)?,
        height: decoded(&height)?,
    }))
}

fn decoded<T: BorshDeserialize>(bytes: &[u8]) -> Result<T> {
    abi::decode(bytes).map_err(|refusal| {
        Error::Corrupt(format!(
            "an activity row does not decode: {}",
            refusal.sentence
        ))
    })
}

impl Reads {
    pub(crate) fn read(&self, query: Query) -> Answer<Reply> {
        let snapshot = self.db.snapshot();
        let Some(span) = span_at(&self.db, &snapshot)? else {
            return Ok(Err(self.unopened()));
        };
        let listing = Listing {
            db: &self.db,
            snapshot: &snapshot,
            height: span.height,
        };
        match query {
            Query::Acted { account, page } => {
                listing.frames([ACTED, &account.to_be_bytes()].concat(), &page)
            }
            Query::Signed { .. } => Ok(Err(unkept("every frame by signing key"))),
            Query::Used { page } => listing.used(&page),
            Query::Frames { .. } => Ok(Err(unkept("every frame"))),
            Query::Indexed => Ok(Ok(Reply::Indexed(span))),
            Query::Refusal { height, position } => listing.refusal(height, position),
        }
    }

    fn unopened(&self) -> Refusal {
        match &*self.standing.borrow() {
            Standing::Failed(why) => Refusal::new(
                reason::CORRUPT,
                format!("the activity index did not open: {why}"),
            ),
            Standing::Opening | Standing::Open(_) => {
                Refusal::new(reason::NOT_YET, "the activity index is still opening")
            }
        }
    }
}

fn unkept(what: &str) -> Refusal {
    Refusal::new(
        reason::UNSUPPORTED,
        format!(
            "the activity index no longer keeps {what}: /v1/blocks lists every frame a block carried"
        ),
    )
}

impl Listing<'_> {
    fn refusal(&self, height: u64, position: u32) -> Answer<Reply> {
        let key = [REFUSED, &newest(height, position)].concat();
        let kept = self.db.get_at(&key, self.snapshot)?;
        let refused: Option<kept::Refused> =
            kept.map(|bytes| stored::decode(&bytes)).transpose()?;
        Ok(Ok(Reply::Refusal(refused.map(Refusal::from))))
    }

    fn frames(&self, scope: Vec<u8>, page: &PageRequest) -> Answer<Reply> {
        let rows = match self.rows(scope, page)? {
            Ok(rows) => rows,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let items = rows
            .items
            .iter()
            .map(|(_, value)| Ok(Frame::from(stored::decode::<kept::Acted>(value)?)))
            .collect::<Result<_>>()?;
        Ok(Ok(Reply::Frames(PageResponse {
            height: self.height,
            items,
            next: rows.next,
        })))
    }

    fn used(&self, page: &PageRequest) -> Answer<Reply> {
        let rows = match self.rows(USED.to_vec(), page)? {
            Ok(rows) => rows,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let items = rows
            .items
            .iter()
            .map(|(key, value)| used_of(key, value))
            .collect::<Result<_>>()?;
        Ok(Ok(Reply::Used(PageResponse {
            height: self.height,
            items,
            next: rows.next,
        })))
    }

    fn rows(&self, scope: Vec<u8>, page: &PageRequest) -> Answer<Rows> {
        let after = match resumed(page, &scope) {
            Ok(after) => after,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let lo = match &after {
            Some(after) => [after.as_slice(), &[0]].concat().max(scope.clone()),
            None => scope.clone(),
        };
        let hi = abi::prefix_end(&scope);
        let most = u64::from(MOST_LISTED);
        let kept = page.limit.unwrap_or(most).clamp(1, most) as usize;
        let mut items = self
            .db
            .iter_at(Some(&lo), hi.as_deref(), false, self.snapshot)?
            .take(kept + 1)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let more = items.len() > kept;
        items.truncate(kept);
        let last = items.last().map(|(key, _)| key.clone());
        let next = last.filter(|_| more).map(|after| {
            abi::encode(&Cursor {
                height: self.height,
                scope,
                after,
            })
        });
        Ok(Ok(Rows { items, next }))
    }
}

fn resumed(page: &PageRequest, scope: &[u8]) -> std::result::Result<Option<Vec<u8>>, Refusal> {
    let Some(bytes) = &page.after else {
        return Ok(None);
    };
    let cursor: Cursor = abi::decode(bytes)
        .map_err(|_| Refusal::new(reason::INVALID_INPUT, "a page cursor does not decode"))?;
    let elsewhere = cursor.scope != scope;
    if elsewhere {
        return Err(Refusal::new(
            reason::STALE,
            "the cursor belongs to another listing",
        ));
    }
    Ok(Some(cursor.after))
}

fn used_of(key: &[u8], value: &[u8]) -> Result<Used> {
    let unread = || {
        Error::Corrupt(format!(
            "an activity count's key does not decode: {}",
            hex::encode(key)
        ))
    };
    let counted = key.strip_prefix(USED).ok_or_else(unread)?;
    let (account, program) = counted
        .split_at_checked(size_of::<AccountNumber>())
        .ok_or_else(unread)?;
    let account = AccountNumber::from_be_bytes(account.try_into().map_err(|_| unread())?);
    let program = unescaped(program)
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(unread)?;
    Ok(Used {
        account,
        program,
        frames: decoded(value)?,
    })
}

#[cfg(test)]
mod tests;
