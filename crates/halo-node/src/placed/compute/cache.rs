//! A machine's build cache in lines: a manifest names a line's layers, each a passed run's upper,
//! never changed (on macOS one layer, cloned for one run at a time at the line's one lent path), folded
//! by hard links into one as soon as another stacks on it; a run leaves room to run again, a first run the most any run took.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::wrap::{self, Limit, Overlay};

const RUNS: &str = "runs";
const LINES: &str = "lines";
const LAYERS: &str = "layers";
const MANIFEST: &str = "manifest";
const MANIFEST_WRITING: &str = "manifest.new";
const FOLDING: &str = "folding";
const UPPER: &str = "upper";
const WORK: &str = "work";
const LENT: &str = "lent";
const MARKS: [&str; 2] = ["user.overlay.", "trusted.overlay."];

pub struct Cache {
    root: PathBuf,
    stacking: Stacking,
    lines: Mutex<BTreeMap<LineKey, Arc<Mutex<Line>>>>,
    runs_leased: AtomicU64,
    limit: Limit,
}

struct Line {
    dir: PathBuf,
    manifest: Manifest,
    folding: bool,
    leases: usize,
    leases_of_layer: BTreeMap<u64, usize>,
    retired_but_leased: BTreeSet<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LineKey {
    requester: u64,
    line: Option<String>,
}

/// How a run sees its line's layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stacking {
    /// Under an overlay of every layer, its changes kept in an upper of its own (Linux).
    Overlay,
    /// In an upper cloned copy-on-write from the line's one layer, which a passed run replaces (macOS).
    Clone,
}

impl Stacking {
    const THIS: Stacking = match cfg!(target_os = "macos") {
        true => Stacking::Clone,
        false => Stacking::Overlay,
    };
}

/// Which line a run leases: its requester's own, or one its requester names, which the run only
/// reads when `writes` is false.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caching {
    Requesters,
    Line { name: String, writes: bool },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
    generation: u64,
    next: u64,
    layers: Vec<Layer>,
    #[serde(default)]
    last_leased: u64,
    #[serde(default)]
    line: Option<String>,
    #[serde(default)]
    room_a_first_run_took: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Layer {
    number: u64,
    bytes: u64,
}

pub struct Lease {
    line: LineKey,
    writes: bool,
    generation: u64,
    layers: Vec<u64>,
    run: PathBuf,
    need: Need,
    lent: Lent,
    pub overlay: Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lent {
    Own,
    Line,
    Beside,
}

enum Need {
    Upper,
    FreeSince(Result<u64, String>),
}

/// What a run's end left in its requester's line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    /// The run's upper is the line's new top layer, by this number.
    Added(u64),
    /// The run's upper is gone, for this reason.
    Unadded(Unadded),
}

/// Why a run's upper was not added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unadded {
    /// The run did not pass.
    Failed,
    /// The line emptied after the run leased it.
    Reset,
    /// The line holds as many layers as a mount takes.
    Full,
    /// The run only read its line.
    Read,
    Beside,
}

/// What a fold left in its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Folded {
    /// The folded layer, by this number, replaced every layer it was made from.
    Replaced(u64),
    /// Folded, the line still left the disk too little room, so it emptied.
    Reset,
    /// The fold failed for this reason, so the line emptied.
    Failed(String),
}

pub struct Ended {
    pub released: Released,
    pub fold: Option<Fold>,
    /// How many other lines emptied so the disk keeps room for the run to run again.
    pub emptied: usize,
}

pub struct Fold {
    line: Arc<Mutex<Line>>,
    layers: Vec<PathBuf>,
    number: u64,
    into: PathBuf,
    room: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Whiteout,
    Opaque,
    Dir,
    Plain,
}

enum Take {
    Add(u64),
    Skip(Unadded),
}

enum Settle {
    Replace,
    Reset,
}

enum Keep {
    /// A layer lies under another, so the line folds them into one.
    Fold,
    /// The line's one layer leaves the disk too little room, so the line empties.
    Empty,
    /// The line holds only what its next run starts from, or a fold of it is under way.
    Stay,
}

enum Upper {
    Failed,
    Read,
    Beside,
    Measured(u64),
}

struct Room {
    emptied: usize,
    bytes: u64,
}

fn said(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn taken_since(laid: &Result<u64, String>, now: &Result<u64, String>) -> Result<u64, String> {
    Ok(laid.clone()?.saturating_sub(now.clone()?))
}

fn poisoned<T>(_: T) -> String {
    "the machine's cache is poisoned".into()
}

fn unbusy(line: &Mutex<Line>) -> Result<Option<MutexGuard<'_, Line>>, String> {
    match line.try_lock() {
        Ok(held) => Ok(Some(held)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Poisoned(error)) => Err(poisoned(error)),
    }
}

fn named(number: u64) -> String {
    format!("{number:016x}")
}

pub(crate) fn removed(path: &Path) -> Result<(), String> {
    let gone = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path).or_else(|_| {
            opened(path);
            fs::remove_dir_all(path)
        }),
        Ok(_) => fs::remove_file(path),
    };
    gone.map_err(said(path))
}

fn opened(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            opened(&entry.path());
        }
    }
}

fn all_removed(paths: &[PathBuf]) -> Result<(), String> {
    paths.iter().try_for_each(|path| removed(path))
}

fn free_on_disk(root: &Path) -> Result<u64, String> {
    let disk = rustix::fs::statvfs(root).map_err(|errno| said(root)(errno.into()))?;
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

fn taken(line: &Line, lease: &Lease, upper: Upper, open: bool) -> Take {
    let reset_since_leased = lease.generation != line.manifest.generation;
    match (upper, reset_since_leased, open) {
        (Upper::Failed, _, _) => Take::Skip(Unadded::Failed),
        (Upper::Read, _, _) => Take::Skip(Unadded::Read),
        (Upper::Beside, _, _) => Take::Skip(Unadded::Beside),
        (Upper::Measured(_), true, _) => Take::Skip(Unadded::Reset),
        (Upper::Measured(_), false, false) => Take::Skip(Unadded::Full),
        (Upper::Measured(bytes), false, true) => Take::Add(bytes),
    }
}

fn settled(bytes: u64, room: u64) -> Settle {
    let still_over = bytes > room;
    match still_over {
        true => Settle::Reset,
        false => Settle::Replace,
    }
}

fn keeping(line: &Line, room: u64) -> Keep {
    let superseded = line.manifest.layers.len() > 1;
    let short_of_room = line.layered_bytes() > room;
    match (line.folding, superseded, short_of_room) {
        (true, _, _) => Keep::Stay,
        (false, true, _) => Keep::Fold,
        (false, false, true) => Keep::Empty,
        (false, false, false) => Keep::Stay,
    }
}

fn kept_line(
    line: &Arc<Mutex<Line>>,
    held: &mut Line,
    room: u64,
    to_remove: &mut Vec<PathBuf>,
) -> Result<Option<Fold>, String> {
    match keeping(held, room) {
        Keep::Fold => Ok(Some(fold_of(line, held, room))),
        Keep::Empty => emptied(held, to_remove).map(|()| None),
        Keep::Stay => Ok(None),
    }
}

fn fold_of(line: &Arc<Mutex<Line>>, held: &mut Line, room: u64) -> Fold {
    held.folding = true;
    let number = held.manifest.next;
    held.manifest.next += 1;
    Fold {
        line: line.clone(),
        layers: held.lowers(),
        number,
        into: held.dir.join(FOLDING).join(named(number)),
        room,
    }
}

fn emptied(held: &mut Line, to_remove: &mut Vec<PathBuf>) -> Result<(), String> {
    let layers = std::mem::take(&mut held.manifest.layers);
    held.manifest.generation += 1;
    to_remove.extend(held.retired(&layers));
    held.written(&held.manifest)
}

impl Line {
    fn empty(dir: PathBuf) -> Self {
        Line {
            dir,
            manifest: Manifest::default(),
            folding: false,
            leases: 0,
            leases_of_layer: BTreeMap::new(),
            retired_but_leased: BTreeSet::new(),
        }
    }

    fn layer(&self, number: u64) -> PathBuf {
        self.dir.join(LAYERS).join(named(number))
    }

    fn lent(&self) -> PathBuf {
        self.dir.join(LENT)
    }

    fn lowers(&self) -> Vec<PathBuf> {
        let layers = self.manifest.layers.iter();
        layers.map(|layer| self.layer(layer.number)).collect()
    }

    fn layered_bytes(&self) -> u64 {
        self.manifest.layers.iter().map(|layer| layer.bytes).sum()
    }

    fn leased(&mut self, order: u64) -> Result<(), String> {
        let layers_at = self.dir.join(LAYERS);
        fs::create_dir_all(&layers_at).map_err(said(&layers_at))?;
        let manifest = Manifest {
            last_leased: order,
            ..self.manifest.clone()
        };
        self.written(&manifest)?;
        self.manifest = manifest;
        self.leases += 1;
        for layer in &self.manifest.layers {
            *self.leases_of_layer.entry(layer.number).or_default() += 1;
        }
        Ok(())
    }

    fn written(&self, manifest: &Manifest) -> Result<(), String> {
        let writing = self.dir.join(MANIFEST_WRITING);
        let at = self.dir.join(MANIFEST);
        let text = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
        fs::write(&writing, text).map_err(said(&writing))?;
        fs::rename(&writing, &at).map_err(said(&at))
    }

    fn retired(&mut self, layers: &[Layer]) -> Vec<PathBuf> {
        let mut unleased = Vec::new();
        for layer in layers {
            match self.leases_of_layer.contains_key(&layer.number) {
                true => {
                    self.retired_but_leased.insert(layer.number);
                }
                false => unleased.push(self.layer(layer.number)),
            }
        }
        unleased
    }

    fn unleased(&mut self, layers: &[u64]) -> Vec<PathBuf> {
        self.leases -= 1;
        let mut retired = Vec::new();
        for number in layers {
            let Some(count) = self.leases_of_layer.get_mut(number) else {
                continue;
            };
            *count -= 1;
            let last_lease = *count == 0;
            if !last_lease {
                continue;
            }
            self.leases_of_layer.remove(number);
            if self.retired_but_leased.remove(number) {
                retired.push(self.layer(*number));
            }
        }
        retired
    }

    fn read(dir: PathBuf) -> Result<Option<Line>, String> {
        let at = dir.join(MANIFEST);
        let manifest = match fs::read(&at) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(said(&at)(error)),
            Ok(bytes) => serde_json::from_slice::<Manifest>(&bytes),
        };
        let Ok(manifest) = manifest else {
            return Ok(None);
        };
        let line = Line {
            manifest,
            ..Line::empty(dir)
        };
        for entry in fs::read_dir(&line.dir).map_err(said(&line.dir))? {
            let entry = entry.map_err(said(&line.dir))?;
            let kept = [LAYERS, MANIFEST]
                .iter()
                .any(|name| entry.file_name() == *name);
            if !kept {
                removed(&entry.path())?;
            }
        }
        let listed: BTreeSet<String> = (line.manifest.layers.iter())
            .map(|layer| named(layer.number))
            .collect();
        let layers = line.dir.join(LAYERS);
        fs::create_dir_all(&layers).map_err(said(&layers))?;
        for entry in fs::read_dir(&layers).map_err(said(&layers))? {
            let entry = entry.map_err(said(&layers))?;
            let name = entry.file_name();
            let in_manifest = name.to_str().is_some_and(|name| listed.contains(name));
            if !in_manifest {
                removed(&entry.path())?;
            }
        }
        let whole = line.lowers().iter().all(|layer| layer.is_dir());
        Ok(whole.then_some(line))
    }
}

impl LineKey {
    fn dir_name(&self) -> String {
        match &self.line {
            None => self.requester.to_string(),
            Some(name) => {
                let digest = hex::encode(Sha256::digest(name.as_bytes()));
                format!("{}-{digest}", self.requester)
            }
        }
    }

    fn of_dir(dir: &str, manifest: &Manifest) -> Option<LineKey> {
        let requester = dir.split_once('-').map_or(dir, |(requester, _)| requester);
        let key = LineKey {
            requester: requester.parse().ok()?,
            line: manifest.line.clone(),
        };
        (key.dir_name() == dir).then_some(key)
    }
}

impl Caching {
    fn leased_as(&self, requester: u64) -> (LineKey, bool) {
        match self {
            Caching::Requesters => (
                LineKey {
                    requester,
                    line: None,
                },
                true,
            ),
            Caching::Line { name, writes } => {
                let line = Some(name.clone());
                (LineKey { requester, line }, *writes)
            }
        }
    }
}

impl Cache {
    pub fn open(root: &Path) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(said(root))?;
        for entry in fs::read_dir(root).map_err(said(root))? {
            let entry = entry.map_err(said(root))?;
            if entry.file_name() != LINES {
                removed(&entry.path())?;
            }
        }
        fs::create_dir_all(root.join(RUNS)).map_err(said(root))?;
        let lines_at = root.join(LINES);
        fs::create_dir_all(&lines_at).map_err(said(&lines_at))?;
        let mut lines = BTreeMap::new();
        let mut leased_before = 0;
        for entry in fs::read_dir(&lines_at).map_err(said(&lines_at))? {
            let entry = entry.map_err(said(&lines_at))?;
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let line = match is_dir {
                true => Line::read(entry.path())?,
                false => None,
            };
            let dir = entry.file_name();
            let key = (line.as_ref().zip(dir.to_str()))
                .and_then(|(line, dir)| LineKey::of_dir(dir, &line.manifest));
            match key.zip(line) {
                Some((key, line)) => {
                    leased_before = u64::max(leased_before, line.manifest.last_leased);
                    lines.insert(key, Arc::new(Mutex::new(line)));
                }
                None => removed(&entry.path())?,
            }
        }
        Ok(Cache {
            root: root.to_path_buf(),
            stacking: Stacking::THIS,
            lines: Mutex::new(lines),
            runs_leased: AtomicU64::new(leased_before),
            limit: Limit::of_machine(),
        })
    }

    fn line(&self, key: &LineKey) -> Result<Arc<Mutex<Line>>, String> {
        let mut lines = self.lines.lock().map_err(poisoned)?;
        let dir = self.root.join(LINES).join(key.dir_name());
        let line = lines.entry(key.clone()).or_insert_with(|| {
            let mut line = Line::empty(dir);
            line.manifest.line = key.line.clone();
            Arc::new(Mutex::new(line))
        });
        Ok(line.clone())
    }

    fn run_dir(&self, number: u64) -> PathBuf {
        self.root.join(RUNS).join(named(number))
    }

    fn takes_one_more(&self, line: &Line) -> bool {
        if self.stacking == Stacking::Clone {
            return true;
        }
        let mut lowers = line.lowers();
        lowers.push(line.layer(line.manifest.next));
        let run = self.run_dir(0);
        wrap::mountable(&self.limit, &lowers, &run.join(UPPER), &run.join(WORK))
    }

    pub fn lease(&self, requester: u64, caching: &Caching) -> Result<Lease, String> {
        self.leased_with(requester, caching, || free_on_disk(&self.root))
    }

    fn leased_with(
        &self,
        requester: u64,
        caching: &Caching,
        free: impl FnOnce() -> Result<u64, String>,
    ) -> Result<Lease, String> {
        let (key, writes) = caching.leased_as(requester);
        let line = self.line(&key)?;
        let number = self.runs_leased.fetch_add(1, Ordering::Relaxed);
        let run = self.run_dir(number);
        removed(&run)?;
        fs::create_dir_all(run.join(WORK)).map_err(said(&run))?;
        let mut held = line.lock().map_err(poisoned)?;
        if let Err(error) = held.leased(number + 1) {
            drop(held);
            removed(&run)?;
            return Err(error);
        }
        let layers: Vec<u64> = held
            .manifest
            .layers
            .iter()
            .map(|layer| layer.number)
            .collect();
        let generation = held.manifest.generation;
        let lowers = held.lowers();
        drop(held);
        let own = run.join(UPPER);
        let laid = match self.stacking {
            Stacking::Overlay => match fs::create_dir(&own) {
                Ok(()) => Ok((lowers, own, Lent::Own)),
                Err(error) => Err(said(&own)(error)),
            },
            Stacking::Clone => {
                let held = line.lock().map_err(poisoned)?;
                let laid = lent_or_beside(lowers.last(), held.lent(), own);
                drop(held);
                laid.map(|(upper, lent)| (Vec::new(), upper, lent))
            }
        };
        let (lowers, upper, lent) = match laid {
            Ok(laid) => laid,
            Err(error) => return given_up(&line, &layers, &run, None, error),
        };
        let first_run = match layers.is_empty() || lent == Lent::Beside {
            true => self.room_for_a_first_run(&key, free),
            false => Ok(()),
        };
        if let Err(error) = first_run {
            let lent_at = (lent == Lent::Line).then_some(upper.as_path());
            return given_up(&line, &layers, &run, lent_at, error);
        }
        let need = match self.stacking {
            Stacking::Overlay => Need::Upper,
            Stacking::Clone => Need::FreeSince(free_on_disk(&self.root)),
        };
        let overlay = Overlay {
            lowers,
            upper,
            work: run.join(WORK),
        };
        Ok(Lease {
            line: key,
            writes,
            generation,
            layers,
            run,
            need,
            lent,
            overlay,
        })
    }

    pub fn release(&self, lease: Lease, passed: bool) -> Result<Ended, String> {
        let free = free_on_disk(&self.root);
        self.released(lease, passed, free)
    }

    fn released(
        &self,
        lease: Lease,
        passed: bool,
        free: Result<u64, String>,
    ) -> Result<Ended, String> {
        let line = self.line(&lease.line)?;
        let upper = &lease.overlay.upper;
        let kept = match (passed, lease.lent, lease.writes) {
            (false, _, _) => Ok(Upper::Failed),
            (true, Lent::Beside, _) => Ok(Upper::Beside),
            (true, _, false) => Ok(Upper::Read),
            (true, _, true) => (size(upper, &mut BTreeSet::new()))
                .map(Upper::Measured)
                .map_err(said(upper)),
        };
        let mut held = line.lock().map_err(poisoned)?;
        let open = self.takes_one_more(&held);
        let mut to_remove = Vec::new();
        let released = match kept {
            Err(error) => Err(error),
            Ok(kept) => match taken(&held, &lease, kept, open) {
                Take::Skip(why) => Ok((Released::Unadded(why), Ok(0))),
                Take::Add(bytes) => {
                    let room = room_to_run_again(&lease.need, bytes, &free);
                    let recorded = room
                        .as_ref()
                        .ok()
                        .copied()
                        .filter(|_| lease.layers.is_empty());
                    added(
                        &mut held,
                        upper,
                        bytes,
                        recorded,
                        self.stacking,
                        &mut to_remove,
                    )
                    .map(|number| (Released::Added(number), room))
                }
            },
        };
        let room_to_run_again = match &released {
            Ok((_, room)) => room.clone(),
            Err(_) => Ok(0),
        };
        let returned = match (lease.lent, &released) {
            (Lent::Line, Ok((Released::Added(_), _))) => Ok(()),
            (Lent::Line, _) => returned(upper, &lease.run),
            (Lent::Own | Lent::Beside, _) => Ok(()),
        };
        to_remove.extend(held.unleased(&lease.layers));
        drop(held);
        to_remove.push(lease.run);
        let room = self.room_beside(&lease.line, room_to_run_again, free, &mut to_remove);
        let fold = match &room {
            Ok(room) => {
                let mut held = line.lock().map_err(poisoned)?;
                kept_line(&line, &mut held, room.bytes, &mut to_remove)
            }
            Err(_) => Ok(None),
        };
        all_removed(&to_remove)?;
        returned?;
        let emptied = room?.emptied;
        let fold = fold?;
        released.map(|(released, _)| Ended {
            released,
            fold,
            emptied,
        })
    }

    fn room_for_a_first_run(
        &self,
        key: &LineKey,
        free: impl FnOnce() -> Result<u64, String>,
    ) -> Result<(), String> {
        let mut to_remove = Vec::new();
        let need = self.most_room_a_first_run_took();
        let room = self.room_beside(key, need, free(), &mut to_remove);
        all_removed(&to_remove)?;
        room.map(drop)
    }

    fn most_room_a_first_run_took(&self) -> Result<u64, String> {
        let every_line: Vec<Arc<Mutex<Line>>> = (self.lines.lock().map_err(poisoned)?)
            .values()
            .cloned()
            .collect();
        let mut most = 0;
        for line in every_line {
            if let Some(held) = unbusy(&line)? {
                most = most.max(held.manifest.room_a_first_run_took);
            }
        }
        Ok(most)
    }

    fn room_beside(
        &self,
        key: &LineKey,
        need: Result<u64, String>,
        free: Result<u64, String>,
        to_remove: &mut Vec<PathBuf>,
    ) -> Result<Room, String> {
        let mut free = free?;
        let need = need?;
        let every_line: Vec<(LineKey, Arc<Mutex<Line>>)> = (self.lines.lock().map_err(poisoned)?)
            .iter()
            .map(|(key, line)| (key.clone(), line.clone()))
            .collect();
        let mut own = 0;
        let mut stalest_first = Vec::new();
        for (other, line) in every_line {
            let weighed = {
                let held = match other == *key {
                    true => Some(line.lock().map_err(poisoned)?),
                    false => unbusy(&line)?,
                };
                held.map(|held| (held.layered_bytes(), held.manifest.last_leased))
            };
            let Some((layered, last_leased)) = weighed else {
                continue;
            };
            match other == *key {
                true => own = layered,
                false => stalest_first.push((last_leased, line)),
            }
        }
        stalest_first.sort_by_key(|(last_leased, _)| *last_leased);
        let mut lines_emptied = 0;
        for (_, line) in stalest_first {
            let runs_again = free >= need;
            if runs_again {
                break;
            }
            let Some(mut held) = unbusy(&line)? else {
                continue;
            };
            let unheld = held.leases == 0;
            let emptiable = unheld && !held.folding && !held.manifest.layers.is_empty();
            if !emptiable {
                continue;
            }
            free = free.saturating_add(held.layered_bytes());
            emptied(&mut held, to_remove)?;
            lines_emptied += 1;
        }
        Ok(Room {
            emptied: lines_emptied,
            bytes: own.saturating_add(free).saturating_sub(need),
        })
    }
}

fn room_to_run_again(need: &Need, added: u64, free: &Result<u64, String>) -> Result<u64, String> {
    match (need, added) {
        (_, 0) => Ok(0),
        (Need::Upper, bytes) => Ok(bytes),
        (Need::FreeSince(laid), _) => taken_since(laid, free),
    }
}

fn added(
    held: &mut Line,
    upper: &Path,
    bytes: u64,
    room_a_first_run_took: Option<u64>,
    stacking: Stacking,
    to_remove: &mut Vec<PathBuf>,
) -> Result<u64, String> {
    let number = held.manifest.next;
    let layer = held.layer(number);
    fs::rename(upper, &layer).map_err(said(&layer))?;
    let mut manifest = held.manifest.clone();
    manifest.next = number + 1;
    if let Some(room) = room_a_first_run_took {
        manifest.room_a_first_run_took = room;
    }
    let added = Layer { number, bytes };
    let replaced = match stacking {
        Stacking::Overlay => {
            manifest.layers.push(added);
            Vec::new()
        }
        Stacking::Clone => std::mem::replace(&mut manifest.layers, vec![added]),
    };
    if let Err(error) = held.written(&manifest) {
        fs::rename(&layer, upper).map_err(said(&layer))?;
        return Err(error);
    }
    held.manifest = manifest;
    to_remove.extend(held.retired(&replaced));
    Ok(number)
}

fn lent_or_beside(
    top: Option<&PathBuf>,
    lent: PathBuf,
    own: PathBuf,
) -> Result<(PathBuf, Lent), String> {
    let laid = match top {
        Some(top) => clonefile(top, &lent),
        None => fs::create_dir(&lent),
    };
    match laid {
        Ok(()) => Ok((lent, Lent::Line)),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => match fs::create_dir(&own) {
            Ok(()) => Ok((own, Lent::Beside)),
            Err(error) => Err(said(&own)(error)),
        },
        Err(error) => {
            removed(&lent)?;
            Err(said(&lent)(error))
        }
    }
}

fn returned(lent: &Path, run: &Path) -> Result<(), String> {
    fs::rename(lent, run.join(UPPER)).map_err(said(lent))
}

fn given_up(
    line: &Mutex<Line>,
    layers: &[u64],
    run: &Path,
    lent: Option<&Path>,
    error: String,
) -> Result<Lease, String> {
    let mut held = line.lock().map_err(poisoned)?;
    let given_back = lent.map_or(Ok(()), removed);
    let retired = held.unleased(layers);
    drop(held);
    given_back?;
    all_removed(&retired)?;
    removed(run)?;
    Err(error)
}

#[cfg(target_os = "macos")]
fn clonefile(from: &Path, into: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let into = std::ffi::CString::new(into.as_os_str().as_bytes())?;
    let made = unsafe { libc::clonefile(from.as_ptr(), into.as_ptr(), 0) };
    match made {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "macos"))]
fn clonefile(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "only macOS clones a folder copy-on-write",
    ))
}

impl Fold {
    pub fn run(self) -> Result<(Folded, Option<Fold>), String> {
        let built = self.built();
        let mut held = self.line.lock().map_err(poisoned)?;
        held.folding = false;
        let mut to_remove = vec![self.into.clone()];
        let replaced = built.and_then(|bytes| match settled(bytes, self.room) {
            Settle::Replace => self.replaced(&mut held, bytes, &mut to_remove).map(Some),
            Settle::Reset => Ok(None),
        });
        let folded = match replaced {
            Ok(Some(number)) => Folded::Replaced(number),
            Ok(None) => match emptied(&mut held, &mut to_remove) {
                Ok(()) => Folded::Reset,
                Err(why) => Folded::Failed(why),
            },
            Err(why) => match emptied(&mut held, &mut to_remove) {
                Ok(()) => Folded::Failed(why),
                Err(also) => Folded::Failed(format!("{why}; {also}")),
            },
        };
        let next = match &folded {
            Folded::Replaced(_) => kept_line(&self.line, &mut held, self.room, &mut to_remove),
            Folded::Reset | Folded::Failed(_) => Ok(None),
        };
        drop(held);
        all_removed(&to_remove)?;
        Ok((folded, next?))
    }

    fn built(&self) -> Result<u64, String> {
        removed(&self.into)?;
        let folding = self.into.parent().unwrap_or(&self.into);
        fs::create_dir_all(folding).map_err(said(folding))?;
        folded(&self.layers, &self.into, &mark).map_err(said(&self.into))?;
        size(&self.into, &mut BTreeSet::new()).map_err(said(&self.into))
    }

    fn replaced(
        &self,
        held: &mut Line,
        bytes: u64,
        to_remove: &mut Vec<PathBuf>,
    ) -> Result<u64, String> {
        let layer = held.layer(self.number);
        fs::rename(&self.into, &layer).map_err(said(&layer))?;
        let mut manifest = held.manifest.clone();
        let folded = Layer {
            number: self.number,
            bytes,
        };
        let stacked_since = manifest.layers.split_off(self.layers.len());
        let folded_from = std::mem::replace(&mut manifest.layers, vec![folded]);
        manifest.layers.extend(stacked_since);
        if let Err(error) = held.written(&manifest) {
            to_remove.push(layer);
            return Err(error);
        }
        held.manifest = manifest;
        to_remove.extend(held.retired(&folded_from));
        Ok(self.number)
    }
}

fn folded(
    layers: &[PathBuf],
    into: &Path,
    mark: &dyn Fn(&Path, &fs::Metadata) -> Mark,
) -> io::Result<()> {
    fs::create_dir(into)?;
    let mut modes = BTreeMap::new();
    for layer in layers {
        laid(layer, into, mark, &mut modes)?;
    }
    for (dir, mode) in modes.into_iter().rev() {
        let still_a_dir = fs::symlink_metadata(&dir).is_ok_and(|meta| meta.is_dir());
        if still_a_dir {
            fs::set_permissions(&dir, mode)?;
        }
    }
    Ok(())
}

fn laid(
    from: &Path,
    into: &Path,
    mark: &dyn Fn(&Path, &fs::Metadata) -> Mark,
    modes: &mut BTreeMap<PathBuf, fs::Permissions>,
) -> io::Result<()> {
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), into.join(entry.file_name()));
        let meta = fs::symlink_metadata(&source)?;
        let onto_dir = fs::symlink_metadata(&target).is_ok_and(|meta| meta.is_dir());
        match mark(&source, &meta) {
            Mark::Whiteout => cleared(&target)?,
            Mark::Dir if onto_dir => {
                modes.insert(target.clone(), meta.permissions());
                laid(&source, &target, mark, modes)?;
            }
            Mark::Dir | Mark::Opaque => {
                cleared(&target)?;
                fs::create_dir(&target)?;
                modes.insert(target.clone(), meta.permissions());
                laid(&source, &target, mark, modes)?;
            }
            Mark::Plain => {
                cleared(&target)?;
                linked(&source, &target, &meta)?;
            }
        }
    }
    Ok(())
}

fn linked(source: &Path, target: &Path, meta: &fs::Metadata) -> io::Result<()> {
    match meta.file_type().is_symlink() {
        true => std::os::unix::fs::symlink(fs::read_link(source)?, target),
        false => fs::hard_link(source, target),
    }
}

fn size(dir: &Path, seen: &mut BTreeSet<(u64, u64)>) -> io::Result<u64> {
    let mut bytes = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        bytes += match meta.is_dir() {
            true => size(&path, seen)?,
            false if seen.insert((meta.dev(), meta.ino())) => meta.blocks() * 512,
            false => 0,
        };
    }
    Ok(bytes)
}

fn marked(path: &Path, what: &str) -> bool {
    MARKS.iter().any(|prefix| {
        let mut value = [0u8; 8];
        let name = format!("{prefix}{what}");
        let read = rustix::fs::lgetxattr(path, name.as_str(), &mut value[..]);
        read.is_ok_and(|len| what == "whiteout" || value[..len].starts_with(b"y"))
    })
}

pub fn mark(path: &Path, meta: &fs::Metadata) -> Mark {
    let kind = meta.file_type();
    let whiteout = kind.is_char_device() && meta.rdev() == 0;
    if whiteout || marked(path, "whiteout") {
        return Mark::Whiteout;
    }
    match kind.is_dir() {
        true if marked(path, "opaque") => Mark::Opaque,
        true => Mark::Dir,
        false => Mark::Plain,
    }
}

fn cleared(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
    }
}

#[cfg(test)]
mod tests;
