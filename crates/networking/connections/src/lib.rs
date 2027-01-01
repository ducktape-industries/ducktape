//! What the connections open to this computer have it hold, memory and files: together no more than it
//! has left. Past that, whoever holds the most loses the connection of theirs that moved longest ago,
//! so it is never a newcomer who pays, nor anybody for being slow.

#[cfg(feature = "http")]
pub mod http;
mod machine;
mod stream;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use tokio::sync::watch;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

pub use machine::Left;
pub use stream::Moving;

/// Whose a connection is, as far as it has proved.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    Account(u64),
    /// A halo this computer keeps a link to, by its key.
    Node(Vec<u8>),
    /// The runs here of a program that ask servers outside or a lane, each a connection of its own.
    Program(String),
    /// Everyone who has proved nothing yet, together.
    Stranger,
}

/// The two sizes connections are counted by, both of the wire they speak.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sizes {
    /// What one is counted for that has said nothing yet.
    pub idle: u64,
    /// The largest thing one may ask. There is always room for one, and the computer is measured again
    /// each time connections took in that much.
    pub largest: u64,
}

/// Every connection open to this computer, whichever door it came through.
pub struct Connections {
    sizes: Sizes,
    moves: AtomicU64,
    open: Mutex<Open>,
}

struct Open {
    measuring: Box<dyn FnMut() -> Left + Send>,
    next: u64,
    of: BTreeMap<u64, Entry>,
    owners: BTreeMap<Owner, Owned>,
    by_bytes: BTreeSet<(u64, Owner)>,
    by_files: BTreeSet<(u64, Owner)>,
    held: Weight,
    room: Room,
    taken_in: u64,
    /// Those let go that have not heard it yet, and how many were since the computer was measured.
    leaving: Vec<Arc<Connection>>,
    let_go: u64,
}

struct Entry {
    connection: Arc<Connection>,
    owner: Owner,
    weight: Weight,
    /// Its place among its owner's: the move it was last put there for.
    queued: u64,
}

struct Connection {
    introduced: bool,
    moved: AtomicU64,
    owner: watch::Sender<Owner>,
    over: CancellationToken,
}

#[derive(Default)]
struct Owned {
    weight: Weight,
    /// Its connections, the one that moved longest ago first.
    by_move: BTreeMap<u64, u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Weight {
    promised: u64,
    promised_to_streams: u64,
    kept: u64,
    files: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Room {
    bytes: u64,
    files: u64,
}

/// A connection's place among all of them, given up with the last of its clones and of what it keeps.
#[derive(Clone)]
pub struct Held(Arc<Place>);

struct Place {
    connections: Arc<Connections>,
    number: u64,
    connection: Arc<Connection>,
}

/// Bytes and files a connection has this computer hold, for as long as this lives.
pub struct Kept {
    held: Held,
    bytes: u64,
    files: u64,
}

/// What one stream of a connection's may have this computer hold unseen, for as long as this lives.
pub struct Promised {
    held: Held,
    bytes: u64,
}

struct Counted {
    bytes: Bytes,
    _kept: Kept,
}

impl Connections {
    /// The connections to this computer, held to what it says it has left.
    pub fn here(sizes: Sizes) -> Arc<Connections> {
        Connections::measured(sizes, machine::measuring())
    }

    /// Connections held to what `measuring` says is left.
    pub fn measured(
        sizes: Sizes,
        mut measuring: impl FnMut() -> Left + Send + 'static,
    ) -> Arc<Connections> {
        let room = Room::of(measuring(), Weight::default(), sizes.largest);
        Arc::new(Connections {
            sizes,
            moves: AtomicU64::new(0),
            open: Mutex::new(Open {
                measuring: Box::new(measuring),
                next: 0,
                of: BTreeMap::new(),
                owners: BTreeMap::new(),
                by_bytes: BTreeSet::new(),
                by_files: BTreeSet::new(),
                held: Weight::default(),
                room,
                taken_in: 0,
                leaving: Vec::new(),
                let_go: 0,
            }),
        })
    }

    /// A stranger's, until it proves whose it is, and `files` of this process's.
    pub fn open(self: &Arc<Self>, files: u64) -> Held {
        self.opened(files, false)
    }

    /// One whose far end came by a link alone, whatever key it shows: a link an introducer carries, or
    /// that of a browser one brought here.
    pub fn open_introduced(self: &Arc<Self>) -> Held {
        self.opened(0, true)
    }

    fn opened(self: &Arc<Self>, files: u64, introduced: bool) -> Held {
        let moved = self.moves.fetch_add(1, Ordering::Relaxed);
        let connection = Arc::new(Connection {
            introduced,
            moved: AtomicU64::new(moved),
            owner: watch::channel(Owner::Stranger).0,
            over: CancellationToken::new(),
        });
        let entry = Entry {
            connection: connection.clone(),
            owner: Owner::Stranger,
            weight: Weight {
                promised: self.sizes.idle,
                promised_to_streams: 0,
                kept: 0,
                files,
            },
            queued: moved,
        };
        let number = self.change(|open| {
            let number = open.next;
            open.next += 1;
            open.put(number, entry);
            open.took_in(self.sizes.idle, self.sizes.largest);
            number
        });
        Held(Arc::new(Place {
            connections: self.clone(),
            number,
            connection,
        }))
    }

    /// Asks the computer again what it has left. Its own work takes from that too, and no connection
    /// tells of it.
    pub fn measure(&self) {
        self.change(|open| {
            open.measure(self.sizes.largest);
            open.make_room();
        });
    }

    /// The bytes and the files all of them hold now.
    pub fn held(&self) -> (u64, u64) {
        self.change(|open| (open.held.bytes(), open.held.files))
    }

    fn change<T>(&self, change: impl FnOnce(&mut Open) -> T) -> T {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = change(&mut open);
        let leaving = std::mem::take(&mut open.leaving);
        drop(open);
        for connection in leaving {
            connection.over.cancel();
        }
        changed
    }
}

impl Default for Connections {
    /// Connections nothing bounds, for a computer that says nothing.
    fn default() -> Connections {
        let unbounded = Connections::measured(Sizes::default(), Left::default);
        Arc::into_inner(unbounded).expect("nobody else has it yet")
    }
}

impl Held {
    /// It sent something or took something just now.
    pub fn moved(&self) {
        let now = self.0.connections.moves.fetch_add(1, Ordering::Relaxed);
        self.0.connection.moved.store(now, Ordering::Relaxed);
    }

    /// Counts `bytes` more for it, until what this answers is dropped.
    pub fn keeps(&self, bytes: u64) -> Kept {
        self.counted(bytes, 0)
    }

    /// Counts this many more files of this process's for it, until what this answers is dropped.
    pub fn keeps_files(&self, files: u64) -> Kept {
        self.counted(0, files)
    }

    fn counted(&self, bytes: u64, files: u64) -> Kept {
        let mut kept = Kept {
            held: self.clone(),
            bytes: 0,
            files: 0,
        };
        kept.counts(bytes, files);
        kept
    }

    /// What it is counted for as long as it says nothing.
    pub fn idle(&self) -> u64 {
        self.0.connections.sizes.idle
    }

    /// The largest thing it may ask.
    pub fn largest(&self) -> u64 {
        self.0.connections.sizes.largest
    }

    /// Counts one more thing it opened that has said nothing yet.
    pub fn opens(&self) -> Kept {
        self.keeps(self.idle())
    }

    /// What more it may have this computer hold unseen from now on, counted whole.
    pub fn promises(&self, bytes: u64) {
        let promised = self.idle() + bytes;
        self.weighs(bytes, |weight| weight.promised = promised);
    }

    pub fn promises_a_stream(&self, bytes: u64) -> Promised {
        self.weighs(bytes, |weight| weight.promised_to_streams += bytes);
        Promised {
            held: self.clone(),
            bytes,
        }
    }

    /// Whose it is, proved. The first proof stands: a link that carries what others ask stays its own.
    pub fn belongs(&self, owner: Owner) {
        let known = *self.0.connection.owner.borrow() != Owner::Stranger;
        if known {
            return;
        }
        let number = self.0.number;
        let proved = self.0.connections.change(|open| {
            let mut entry = open.take(number)?;
            let first = entry.owner == Owner::Stranger;
            if first {
                entry.owner = owner.clone();
            }
            open.put(number, entry);
            first.then_some(owner)
        });
        if let Some(owner) = proved {
            self.0.connection.owner.send_replace(owner);
        }
    }

    /// It is this computer's own work from now on: nobody lets it go, and what it holds counts no more.
    pub fn ours(&self) {
        let number = self.0.number;
        let left = self.0.connections.change(|open| open.take(number));
        drop(left);
    }

    /// Whether its far end came by a link alone ([`Connections::open_introduced`]).
    pub fn introduced(&self) -> bool {
        self.0.connection.introduced
    }

    /// Whose it is, once it has proved it.
    pub fn known(&self) -> impl Future<Output = Owner> + Send + 'static {
        let mut owner = self.0.connection.owner.subscribe();
        let connection = self.0.connection.clone();
        async move {
            let known = owner.wait_for(|owner| *owner != Owner::Stranger).await;
            let owner = known.expect("the connection keeps its owner told").clone();
            drop(connection);
            owner
        }
    }

    /// When it was let go, so whoever serves it drops it.
    pub fn over(&self) -> WaitForCancellationFutureOwned {
        self.0.connection.over.clone().cancelled_owned()
    }

    pub fn is_over(&self) -> bool {
        self.0.connection.over.is_cancelled()
    }

    fn weighs(&self, taken_in: u64, change: impl FnOnce(&mut Weight)) {
        let Place {
            connections,
            number,
            ..
        } = &*self.0;
        connections.change(|open| {
            let Some(mut entry) = open.take(*number) else {
                return;
            };
            change(&mut entry.weight);
            open.put(*number, entry);
            open.took_in(taken_in, connections.sizes.largest);
        });
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let gone = self.connections.change(|open| open.take(self.number));
        drop(gone);
    }
}

impl Kept {
    /// Counts this many bytes in place of what it counted.
    pub fn set(&mut self, bytes: u64) {
        self.counts(bytes, self.files);
    }

    fn counts(&mut self, bytes: u64, files: u64) {
        let before = (self.bytes, self.files);
        if before == (bytes, files) {
            return;
        }
        (self.bytes, self.files) = (bytes, files);
        let more = bytes.saturating_sub(before.0);
        self.held.weighs(more, |weight| {
            weight.kept = weight.kept - before.0 + bytes;
            weight.files = weight.files - before.1 + files;
        });
    }

    pub fn more(&mut self, bytes: u64) {
        self.set(self.bytes + bytes);
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// The same bytes, counted until the last of their readers lets go of them.
    pub fn with(self, bytes: Bytes) -> Bytes {
        Bytes::from_owner(Counted { bytes, _kept: self })
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        self.counts(0, 0);
    }
}

impl Drop for Promised {
    fn drop(&mut self) {
        let bytes = self.bytes;
        let ended = |weight: &mut Weight| weight.promised_to_streams -= bytes;
        self.held.weighs(0, ended);
    }
}

impl AsRef<[u8]> for Counted {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Open {
    fn put(&mut self, number: u64, entry: Entry) {
        self.reweighed(&entry.owner, |owned| {
            owned.weight.add(entry.weight);
            owned.by_move.insert(entry.queued, number);
        });
        self.held.add(entry.weight);
        self.of.insert(number, entry);
    }

    fn take(&mut self, number: u64) -> Option<Entry> {
        let entry = self.of.remove(&number)?;
        self.held.sub(entry.weight);
        self.reweighed(&entry.owner, |owned| {
            owned.weight.sub(entry.weight);
            owned.by_move.remove(&entry.queued);
        });
        Some(entry)
    }

    fn reweighed(&mut self, owner: &Owner, change: impl FnOnce(&mut Owned)) {
        let mut owned = self.owners.remove(owner).unwrap_or_default();
        self.by_bytes.remove(&(owned.weight.bytes(), owner.clone()));
        self.by_files.remove(&(owned.weight.files, owner.clone()));
        change(&mut owned);
        if owned.by_move.is_empty() {
            return;
        }
        self.by_bytes.insert((owned.weight.bytes(), owner.clone()));
        self.by_files.insert((owned.weight.files, owner.clone()));
        self.owners.insert(owner.clone(), owned);
    }

    fn took_in(&mut self, bytes: u64, largest: u64) {
        self.taken_in = self.taken_in.saturating_add(bytes);
        if self.taken_in >= largest {
            self.measure(largest);
        }
        self.make_room();
    }

    fn make_room(&mut self) {
        while let Some(owner) = self.crowding() {
            let Some(entry) = self.stalest(&owner).and_then(|number| self.take(number)) else {
                return;
            };
            self.leaving.push(entry.connection);
            self.let_go += 1;
        }
    }

    fn measure(&mut self, largest: u64) {
        self.taken_in = 0;
        self.room = Room::of((self.measuring)(), self.held, largest);
        let let_go = std::mem::take(&mut self.let_go);
        if let_go > 0 {
            tracing::warn!(
                target: "ducktape::connections",
                let_go,
                held = self.held.bytes(),
                files = self.held.files,
                room = self.room.bytes,
                room_files = self.room.files,
                "connections were let go: together they held more than this computer has left for them"
            );
        }
    }

    /// Whoever holds the most of what there is no room for.
    fn crowding(&self) -> Option<Owner> {
        let crowded = if self.held.bytes() > self.room.bytes {
            &self.by_bytes
        } else if self.held.files > self.room.files {
            &self.by_files
        } else {
            return None;
        };
        crowded.last().map(|(_, owner)| owner.clone())
    }

    /// The connection of theirs that moved longest ago. One that moved since it was put in its place is
    /// put in its new one first.
    fn stalest(&mut self, owner: &Owner) -> Option<u64> {
        let owned = self.owners.get_mut(owner)?;
        loop {
            let (&queued, &number) = owned.by_move.first_key_value()?;
            let entry = self.of.get_mut(&number)?;
            let moved = entry.connection.moved.load(Ordering::Relaxed);
            if moved == queued {
                return Some(number);
            }
            owned.by_move.remove(&queued);
            owned.by_move.insert(moved, number);
            entry.queued = moved;
        }
    }
}

impl Room {
    /// They may hold as much as the computer then has left, with room for one at least. What they only
    /// promised is not in use yet, so it is not added to what is left.
    fn of(left: Left, held: Weight, largest: u64) -> Room {
        let shared = |left: Option<u64>, held: u64, one: u64| {
            left.map_or(u64::MAX, |left| (left.saturating_add(held) / 2).max(one))
        };
        Room {
            bytes: shared(left.bytes, held.kept, largest),
            files: shared(left.files, held.files, 1),
        }
    }
}

impl Weight {
    fn bytes(&self) -> u64 {
        let promised = self.promised.saturating_add(self.promised_to_streams);
        promised.saturating_add(self.kept)
    }

    fn add(&mut self, other: Weight) {
        self.promised += other.promised;
        self.promised_to_streams += other.promised_to_streams;
        self.kept += other.kept;
        self.files += other.files;
    }

    fn sub(&mut self, other: Weight) {
        self.promised -= other.promised;
        self.promised_to_streams -= other.promised_to_streams;
        self.kept -= other.kept;
        self.files -= other.files;
    }
}
