//! A machine's build cache in lines: each keeps one layer, a passed run's folder, that a run starts
//! from as a copy-on-write clone (Linux FICLONE, macOS clonefile) seen at one path whatever the run,
//! on macOS in the seat its line lends one run at a time, where that run's whole tree lies.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const RUNS: &str = "runs";
const LINES: &str = "lines";
const LAYERS: &str = "layers";
const MANIFEST: &str = "manifest";
const MANIFEST_WRITING: &str = "manifest.new";
const UPPER: &str = "upper";
const SEAT: &str = "seat";
const SEAT_CACHE: &str = "cache";
const PROBE: &str = "probe";

type Cloner = fn(&Path, &Path) -> io::Result<()>;

pub struct Cache {
    root: PathBuf,
    lending: Lending,
    cloner: Cloner,
    lines: Mutex<BTreeMap<LineKey, Arc<Mutex<Line>>>>,
    runs_leased: AtomicU64,
}

struct Line {
    dir: PathBuf,
    manifest: Manifest,
    leases: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LineKey {
    requester: u64,
    line: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lending {
    Bound,
    Lent,
}

impl Lending {
    const THIS: Lending = match cfg!(target_os = "macos") {
        true => Lending::Lent,
        false => Lending::Bound,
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
    #[serde(default)]
    layer: Option<Layer>,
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
    #[serde(default)]
    seated: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Lease {
    line: LineKey,
    writes: bool,
    generation: u64,
    layer: Option<u64>,
    run: PathBuf,
    laid_free: Result<u64, String>,
    lent: Lent,
    pub cache: PathBuf,
    pub seat: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Lent {
    Own,
    Line,
    Beside,
}

/// What a run's end left in its requester's line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Released {
    /// The run's folder is the line's layer, by this number.
    Added(u64),
    /// The run's folder is gone, for this reason.
    Unadded(Unadded),
}

/// Why a run's folder was not added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unadded {
    /// The run did not pass.
    Failed,
    /// The line emptied after the run leased it.
    Reset,
    /// The run only read its line.
    Read,
    Beside,
    Uncloneable,
}

pub struct Ended {
    pub released: Released,
    /// How many other lines emptied so the disk keeps room for the run to run again.
    pub emptied: usize,
}

enum Take {
    Add(u64),
    Skip(Unadded),
}

enum Upper {
    Failed,
    Read,
    Beside,
    Uncloneable,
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

fn taken(line: &Line, lease: &Lease, upper: Upper) -> Take {
    let reset_since_leased = lease.generation != line.manifest.generation;
    match (upper, reset_since_leased) {
        (Upper::Failed, _) => Take::Skip(Unadded::Failed),
        (Upper::Read, _) => Take::Skip(Unadded::Read),
        (Upper::Beside, _) => Take::Skip(Unadded::Beside),
        (Upper::Uncloneable, _) => Take::Skip(Unadded::Uncloneable),
        (Upper::Measured(_), true) => Take::Skip(Unadded::Reset),
        (Upper::Measured(bytes), false) => Take::Add(bytes),
    }
}

fn kept_line(held: &mut Line, room: u64, to_remove: &mut Vec<PathBuf>) -> Result<(), String> {
    match held.layered_bytes() > room {
        true => emptied(held, to_remove),
        false => Ok(()),
    }
}

fn emptied(held: &mut Line, to_remove: &mut Vec<PathBuf>) -> Result<(), String> {
    let layer = held.manifest.layer.take();
    held.manifest.generation += 1;
    to_remove.extend(layer.map(|layer| held.layer(layer.number)));
    held.written(&held.manifest)
}

impl Line {
    fn empty(dir: PathBuf) -> Self {
        Line {
            dir,
            manifest: Manifest::default(),
            leases: 0,
        }
    }

    fn layer(&self, number: u64) -> PathBuf {
        self.dir.join(LAYERS).join(named(number))
    }

    fn top(&self) -> Option<PathBuf> {
        (self.manifest.layer).map(|layer| self.layer(layer.number))
    }

    fn seat(&self) -> PathBuf {
        self.dir.join(SEAT)
    }

    fn layered_bytes(&self) -> u64 {
        self.manifest.layer.map_or(0, |layer| layer.bytes)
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
        Ok(())
    }

    fn unleased(&mut self) {
        self.leases -= 1;
    }

    fn written(&self, manifest: &Manifest) -> Result<(), String> {
        let writing = self.dir.join(MANIFEST_WRITING);
        let at = self.dir.join(MANIFEST);
        let text = serde_json::to_vec(manifest).map_err(|error| error.to_string())?;
        fs::write(&writing, text).map_err(said(&writing))?;
        fs::rename(&writing, &at).map_err(said(&at))
    }

    fn read(dir: PathBuf, lending: Lending, held: &[Lease]) -> Result<Option<Line>, String> {
        let at = dir.join(MANIFEST);
        let manifest = match fs::read(&at) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(said(&at)(error)),
            Ok(bytes) => serde_json::from_slice::<Manifest>(&bytes),
        };
        let Ok(mut manifest) = manifest else {
            return Ok(None);
        };
        let seated = lending == Lending::Lent;
        manifest.layer = manifest.layer.filter(|layer| layer.seated == seated);
        let line = Line {
            manifest,
            ..Line::empty(dir)
        };
        let seat = line.seat();
        let seat_held = (held.iter()).any(|lease| lease.seat.as_deref() == Some(seat.as_path()));
        for entry in fs::read_dir(&line.dir).map_err(said(&line.dir))? {
            let entry = entry.map_err(said(&line.dir))?;
            let is_kept_part = [LAYERS, MANIFEST]
                .iter()
                .any(|name| entry.file_name() == *name);
            let is_held_seat = seat_held & (entry.file_name() == SEAT);
            let kept = is_kept_part | is_held_seat;
            if !kept {
                removed(&entry.path())?;
            }
        }
        let listed = (line.manifest.layer).map(|layer| named(layer.number));
        let layers = line.dir.join(LAYERS);
        fs::create_dir_all(&layers).map_err(said(&layers))?;
        for entry in fs::read_dir(&layers).map_err(said(&layers))? {
            let entry = entry.map_err(said(&layers))?;
            let in_manifest = entry.file_name().to_str() == listed.as_deref();
            if !in_manifest {
                removed(&entry.path())?;
            }
        }
        let whole = line.top().is_none_or(|layer| layer.is_dir());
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
    pub fn open(root: &Path, held: &[Lease]) -> Result<Self, String> {
        Cache::opened(root, Lending::THIS, clonefile, held)
    }

    #[cfg(test)]
    pub(crate) fn copying(root: &Path, held: &[Lease]) -> Result<Self, String> {
        Cache::opened(root, Lending::THIS, tests::copied, held)
    }

    fn opened(
        root: &Path,
        lending: Lending,
        cloner: Cloner,
        held: &[Lease],
    ) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(said(root))?;
        for entry in fs::read_dir(root).map_err(said(root))? {
            let entry = entry.map_err(said(root))?;
            let kept = [LINES, RUNS].iter().any(|name| entry.file_name() == *name);
            if !kept {
                removed(&entry.path())?;
            }
        }
        cloning(root, cloner)?;
        let runs = root.join(RUNS);
        fs::create_dir_all(&runs).map_err(said(root))?;
        for entry in fs::read_dir(&runs).map_err(said(&runs))? {
            let run = entry.map_err(said(&runs))?.path();
            let leased = held.iter().any(|lease| lease.run == run);
            if !leased {
                removed(&run)?;
            }
        }
        let lines_at = root.join(LINES);
        fs::create_dir_all(&lines_at).map_err(said(&lines_at))?;
        let mut lines = BTreeMap::new();
        let mut leased_before = 0;
        for entry in fs::read_dir(&lines_at).map_err(said(&lines_at))? {
            let entry = entry.map_err(said(&lines_at))?;
            let is_dir = entry.file_type().is_ok_and(|kind| kind.is_dir());
            let line = match is_dir {
                true => Line::read(entry.path(), lending, held)?,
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
        for lease in held {
            let line = lines.entry(lease.line.clone()).or_insert_with(|| {
                let mut line = Line::empty(lines_at.join(lease.line.dir_name()));
                line.manifest.line = lease.line.line.clone();
                Arc::new(Mutex::new(line))
            });
            line.lock().map_err(poisoned)?.leases += 1;
        }
        Ok(Cache {
            root: root.to_path_buf(),
            lending,
            cloner,
            lines: Mutex::new(lines),
            runs_leased: AtomicU64::new(leased_before),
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
        fs::create_dir_all(&run).map_err(said(&run))?;
        let mut held = line.lock().map_err(poisoned)?;
        if let Err(error) = held.leased(number + 1) {
            drop(held);
            removed(&run)?;
            return Err(error);
        }
        let layer = held.manifest.layer.map(|layer| layer.number);
        let generation = held.manifest.generation;
        let seat = held.seat();
        let laid = laid(
            self.lending,
            self.cloner,
            held.top().as_deref(),
            &seat,
            run.join(UPPER),
        );
        drop(held);
        let (cache, lent) = match laid {
            Ok(laid) => laid,
            Err(error) => return given_up(&line, &run, None, error),
        };
        let seat = (lent == Lent::Line).then_some(seat);
        let first_run = match layer.is_none() || lent == Lent::Beside {
            true => self.room_for_a_first_run(&key, free),
            false => Ok(()),
        };
        if let Err(error) = first_run {
            return given_up(&line, &run, seat.as_deref(), error);
        }
        Ok(Lease {
            line: key,
            writes,
            generation,
            layer,
            run,
            laid_free: free_on_disk(&self.root),
            lent,
            cache,
            seat,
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
        let cache = &lease.cache;
        let kept = match (passed, lease.lent, lease.writes) {
            (false, _, _) => Ok(Upper::Failed),
            (true, Lent::Beside, _) => Ok(Upper::Beside),
            (true, _, false) => Ok(Upper::Read),
            (true, _, true) => match measured(cache, &mut BTreeSet::new()) {
                Ok(Some(bytes)) => Ok(Upper::Measured(bytes)),
                Ok(None) => Ok(Upper::Uncloneable),
                Err(error) => Err(said(cache)(error)),
            },
        };
        let mut held = line.lock().map_err(poisoned)?;
        let mut to_remove = Vec::new();
        let released = match kept {
            Err(error) => Err(error),
            Ok(kept) => match taken(&held, &lease, kept) {
                Take::Skip(why) => Ok((Released::Unadded(why), Ok(0))),
                Take::Add(bytes) => {
                    let room = room_to_run_again(&lease.laid_free, bytes, &free);
                    let recorded = room
                        .as_ref()
                        .ok()
                        .copied()
                        .filter(|_| lease.layer.is_none());
                    let seated = lease.lent == Lent::Line;
                    added(&mut held, cache, bytes, seated, recorded, &mut to_remove)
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
            (Lent::Line, _) => returned(cache, &lease.run),
            (Lent::Own | Lent::Beside, _) => Ok(()),
        };
        held.unleased();
        drop(held);
        to_remove.push(lease.run);
        let room = self.room_beside(&lease.line, room_to_run_again, free, &mut to_remove);
        let settled = match &room {
            Ok(room) => {
                let mut held = line.lock().map_err(poisoned)?;
                kept_line(&mut held, room.bytes, &mut to_remove)
            }
            Err(_) => Ok(()),
        };
        all_removed(&to_remove)?;
        returned?;
        let emptied = room?.emptied;
        settled?;
        released.map(|(released, _)| Ended { released, emptied })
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
            let emptiable = held.leases == 0 && held.manifest.layer.is_some();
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

fn room_to_run_again(
    laid: &Result<u64, String>,
    added: u64,
    free: &Result<u64, String>,
) -> Result<u64, String> {
    match added {
        0 => Ok(0),
        _ => taken_since(laid, free),
    }
}

fn added(
    held: &mut Line,
    cache: &Path,
    bytes: u64,
    seated: bool,
    room_a_first_run_took: Option<u64>,
    to_remove: &mut Vec<PathBuf>,
) -> Result<u64, String> {
    let number = held.manifest.next;
    let layer = held.layer(number);
    fs::rename(cache, &layer).map_err(said(&layer))?;
    let mut manifest = held.manifest.clone();
    manifest.next = number + 1;
    if let Some(room) = room_a_first_run_took {
        manifest.room_a_first_run_took = room;
    }
    let laid = Layer {
        number,
        bytes,
        seated,
    };
    let replaced = manifest.layer.replace(laid);
    if let Err(error) = held.written(&manifest) {
        fs::rename(&layer, cache).map_err(said(&layer))?;
        return Err(error);
    }
    held.manifest = manifest;
    to_remove.extend(replaced.map(|layer| held.layer(layer.number)));
    Ok(number)
}

fn laid(
    lending: Lending,
    cloner: Cloner,
    top: Option<&Path>,
    seat: &Path,
    own: PathBuf,
) -> Result<(PathBuf, Lent), String> {
    match lending {
        Lending::Bound => match cloned(cloner, top, &own) {
            Ok(()) => Ok((own, Lent::Own)),
            Err(error) => Err(said(&own)(error)),
        },
        Lending::Lent => seated_or_beside(cloner, top, seat, own),
    }
}

fn seated_or_beside(
    cloner: Cloner,
    top: Option<&Path>,
    seat: &Path,
    own: PathBuf,
) -> Result<(PathBuf, Lent), String> {
    match fs::create_dir(seat) {
        Ok(()) => seated(cloner, top, seat),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => match fs::create_dir(&own) {
            Ok(()) => Ok((own, Lent::Beside)),
            Err(error) => Err(said(&own)(error)),
        },
        Err(error) => Err(said(seat)(error)),
    }
}

fn seated(cloner: Cloner, top: Option<&Path>, seat: &Path) -> Result<(PathBuf, Lent), String> {
    let cache = seat.join(SEAT_CACHE);
    match cloned(cloner, top, &cache) {
        Ok(()) => Ok((cache, Lent::Line)),
        Err(error) => {
            removed(seat)?;
            Err(said(&cache)(error))
        }
    }
}

fn cloned(cloner: Cloner, top: Option<&Path>, into: &Path) -> io::Result<()> {
    match top {
        Some(top) => cloner(top, into),
        None => fs::create_dir(into),
    }
}

fn cloning(root: &Path, cloner: Cloner) -> Result<(), String> {
    let probe = root.join(PROBE);
    let from = probe.join("from");
    fs::create_dir_all(&from).map_err(said(&from))?;
    fs::write(from.join(PROBE), PROBE).map_err(said(&from))?;
    let cloned = cloner(&from, &probe.join("into"));
    removed(&probe)?;
    cloned.map_err(|error| {
        let root = root.display();
        format!(
            "{root} holds no build cache: its filesystem makes no copy-on-write clone ({error})"
        )
    })
}

fn returned(lent: &Path, run: &Path) -> Result<(), String> {
    fs::rename(lent, run.join(UPPER)).map_err(said(lent))
}

fn given_up(
    line: &Mutex<Line>,
    run: &Path,
    seat: Option<&Path>,
    error: String,
) -> Result<Lease, String> {
    let mut held = line.lock().map_err(poisoned)?;
    let given_back = seat.map_or(Ok(()), removed);
    held.unleased();
    drop(held);
    given_back?;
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
type FileClone = dyn Fn(&fs::File, &fs::File) -> io::Result<()>;

#[cfg(not(target_os = "macos"))]
fn clonefile(from: &Path, into: &Path) -> io::Result<()> {
    walked(from, into, &|target, source| {
        rustix::fs::ioctl_ficlone(target, source).map_err(io::Error::from)
    })
}

#[cfg(not(target_os = "macos"))]
fn walked(from: &Path, into: &Path, file: &FileClone) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    fs::create_dir(into)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (source, target) = (entry.path(), into.join(entry.file_name()));
        let kind = entry.file_type()?;
        match (kind.is_dir(), kind.is_symlink(), kind.is_file()) {
            (true, _, _) => walked(&source, &target, file)?,
            (_, true, _) => std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?,
            (_, _, true) => carried(&source, &target, file)?,
            _ => {
                let what = format!("{} is no file, folder or link", source.display());
                return Err(io::Error::other(what));
            }
        }
    }
    let dir = fs::File::open(into)?;
    dir.set_times(times_of(&meta)?)?;
    dir.set_permissions(meta.permissions())
}

#[cfg(not(target_os = "macos"))]
fn carried(from: &Path, into: &Path, file: &FileClone) -> io::Result<()> {
    let source = fs::File::open(from)?;
    let meta = source.metadata()?;
    let target = fs::File::create_new(into)?;
    file(&target, &source)?;
    target.set_times(times_of(&meta)?)?;
    target.set_permissions(meta.permissions())
}

#[cfg(not(target_os = "macos"))]
fn times_of(meta: &fs::Metadata) -> io::Result<fs::FileTimes> {
    let times = fs::FileTimes::new().set_accessed(meta.accessed()?);
    Ok(times.set_modified(meta.modified()?))
}

fn measured(dir: &Path, seen: &mut BTreeSet<(u64, u64)>) -> io::Result<Option<u64>> {
    let mut bytes = 0;
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if !cloneable(&meta) {
            return Ok(None);
        }
        bytes += match meta.is_dir() {
            true => match measured(&path, seen)? {
                Some(bytes) => bytes,
                None => return Ok(None),
            },
            false if seen.insert((meta.dev(), meta.ino())) => meta.blocks() * 512,
            false => 0,
        };
    }
    Ok(Some(bytes))
}

fn cloneable(meta: &fs::Metadata) -> bool {
    let kind = meta.file_type();
    let owner = meta.mode() & 0o700;
    match (kind.is_symlink(), kind.is_dir(), kind.is_file()) {
        (true, _, _) => true,
        (_, true, _) => owner & 0o500 == 0o500,
        (_, _, true) => owner & 0o400 == 0o400,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
