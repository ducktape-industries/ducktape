//! A machine's build cache in lines: a run starts from a private copy of its line's layer, the folder of the
//! last passed run at the line's stable path. Lines are emptied where the disk lacks the room that runs have yet
//! to take, or where they keep more than the computer's owner lends. How each is laid and goes: docs/reference.md.
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::backend::TREE;
use super::seats::{Place, Seats, Turn};

mod allowance;

pub use allowance::Allowance;
use allowance::Under;

const RUNS: &str = "runs";
const LINES: &str = "lines";
const LAYERS: &str = "layers";
const MANIFEST: &str = "manifest";
const MANIFEST_WRITING: &str = "manifest.new";
const UPPER: &str = "upper";
const SEAT: &str = "seat";
const SEAT_CACHE: &str = "cache";
const PROBE: &str = "probe";
const FILES_AT_ONCE: usize = 8;

pub(crate) fn tree_in(seat: Option<&Path>, folder: &Path) -> PathBuf {
    seat.unwrap_or(folder).join(TREE)
}

/// Lays a folder as a copy of another: anew, or in the one that other was itself laid from.
type Cloner = fn(&Path, &Path, Option<&Laid>) -> io::Result<Option<Laid>>;

type SharedLine = Arc<Mutex<Line>>;

type Lines = Mutex<BTreeMap<LineKey, SharedLine>>;

pub struct Cache {
    root: PathBuf,
    lending: Lending,
    cloner: Cloner,
    copies: bool,
    lines: Arc<Lines>,
    seats: Arc<Seats>,
    building: Mutex<Building>,
    making_room: Mutex<()>,
    leaving: Mutex<Leaving>,
    removing: Mutex<()>,
    allowance: Arc<Allowance>,
}

/// What ended runs left for `settle`: folders no line and no run holds any more, and the lines whose run ended.
#[derive(Default)]
struct Leaving {
    folders: VecDeque<PathBuf>,
    lines: BTreeSet<LineKey>,
}

/// The runs that build now, each by the folder it builds in.
type Building = BTreeMap<PathBuf, Build>;

#[derive(Clone)]
struct Build {
    line: LineKey,
    own: Option<Own>,
}

impl Build {
    fn takes(&self, lines: &[Weighed]) -> u64 {
        let line = lines.iter().find(|line| line.key == self.line);
        let record = line.and_then(|line| line.manifest.own_record());
        record.unwrap_or_else(|| largest(lines, Manifest::record))
    }

    fn left(&self, cache: &Path, lines: &[Weighed]) -> u64 {
        let written = self.own.as_ref().map_or(0, |own| own.written(cache));
        self.takes(lines).saturating_sub(written)
    }
}

/// What a run wrote itself: in its copy of the line since that was laid, all of it where it began with nothing, and
/// in the tree it works in.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Own {
    since: Option<Stamp>,
    tree: PathBuf,
}

impl Own {
    fn written(&self, cache: &Path) -> u64 {
        let Ok(disk) = fs::metadata(cache).map(|cache| cache.dev()) else {
            return 0;
        };
        let on_the_disk = |meta: &fs::Metadata| meta.dev() == disk;
        let since_it_was_laid = |meta: &fs::Metadata| self.since < Some(touched_at(meta));
        let mut seen = BTreeSet::new();
        let in_its_cache = bytes_where(cache, &since_it_was_laid, &mut seen);
        in_its_cache.saturating_add(bytes_where(&self.tree, &on_the_disk, &mut seen))
    }
}

struct Line {
    dir: PathBuf,
    manifest: Manifest,
    before: Option<Before>,
    leases: usize,
}

/// The layer the present one replaced, and how the run that left the present one was laid from it.
struct Before {
    layer: Layer,
    laid: Laid,
}

/// When a copy was laid, by the clock of its disk, and the inode of each folder in it.
#[derive(Debug)]
struct Laid {
    at: Stamp,
    folders: HashMap<PathBuf, u64>,
}

type Stamp = (i64, i64);

/// What a run starts from: its line's layer, and the folder of the one before to bring up to date.
#[derive(Default)]
struct Start {
    top: Option<PathBuf>,
    before: Option<(PathBuf, Laid)>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct LineKey {
    line: String,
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

/// The line a run leases by its name: the run writes its own copy and the line keeps it only where `writes`; a run
/// that builds in it names its own folder, where its tree lies unless the line lends it a seat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leasing {
    pub line: String,
    pub writes: bool,
    pub builds_from: Option<PathBuf>,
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
    build_from_nothing: Option<u64>,
    #[serde(default)]
    most_a_run_wrote: Option<u64>,
    #[serde(default)]
    room_a_first_run_took: u64,
}

impl Manifest {
    fn record(&self) -> Option<u64> {
        self.most_a_run_wrote.or(self.build_from_nothing)
    }

    fn own_record(&self) -> Option<u64> {
        self.record().or_else(|| self.earlier_record())
    }

    fn record_with(&self, wrote: Option<u64>) -> Option<u64> {
        let wrote = wrote.unwrap_or_default();
        self.record().map(|most| most.max(wrote))
    }

    fn earlier_record(&self) -> Option<u64> {
        let bytes = self.layer?.bytes;
        Some(match self.room_a_first_run_took {
            0 => bytes,
            room => room.min(bytes),
        })
    }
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
    #[serde(default = "every_line_did")]
    builds: bool,
    #[serde(default)]
    own: Option<Own>,
    layer: Option<u64>,
    run: PathBuf,
    lent: Lent,
    pub cache: PathBuf,
    pub seat: Option<PathBuf>,
    #[serde(skip)]
    pub emptied: usize,
    #[serde(skip)]
    laid: Option<Laid>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Lent {
    Own,
    Line,
    Beside,
}

fn every_line_did() -> bool {
    true
}

/// What a run's end left in its line.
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
    /// The run only read its line.
    Read,
    Beside,
    Uncloneable,
}

enum Take {
    Add(u64),
    Skip(Unadded),
}

/// The disk at one moment: the room asked of it, the room free, and how much of that other runs have still to write.
struct Weight {
    need: u64,
    free: u64,
    left_to_build: u64,
}

struct Room {
    free: u64,
    emptied: usize,
}

struct Weighed {
    key: LineKey,
    line: SharedLine,
    manifest: Manifest,
}

impl Weighed {
    fn builds(&self, largest: u64) -> u64 {
        let bytes = self.manifest.layer.map_or(0, |layer| layer.bytes);
        bytes.checked_div(largest).unwrap_or_default().max(1)
    }
}

fn largest(lines: &[Weighed], recorded: fn(&Manifest) -> Option<u64>) -> u64 {
    let recorded = (lines.iter()).filter_map(|line| recorded(&line.manifest));
    recorded.max().unwrap_or_default()
}

fn every_line(lines: &Lines) -> Result<Vec<(LineKey, SharedLine)>, String> {
    let lines = lines.lock().map_err(poisoned)?;
    Ok((lines.iter())
        .map(|(key, line)| (key.clone(), line.clone()))
        .collect())
}

fn summed(lines: &Lines, bytes: fn(&Line) -> u64) -> Result<u64, String> {
    let mut sum = 0;
    for (_, line) in every_line(lines)? {
        let held = line.lock().map_err(poisoned)?;
        sum += bytes(&held);
    }
    Ok(sum)
}

fn weighed(lines: &Lines) -> Result<Vec<Weighed>, String> {
    let mut weighed = Vec::new();
    for (key, line) in every_line(lines)? {
        let read = unbusy(&line)?.map(|held| held.manifest.clone());
        if let Some(manifest) = read {
            weighed.push(Weighed {
                key,
                line,
                manifest,
            });
        }
    }
    Ok(weighed)
}

/// The order in which lines give way: those that gathered many builds, then the stalest.
fn in_turn(mut lines: Vec<Weighed>) -> Vec<Weighed> {
    let largest_build = largest(&lines, |manifest| manifest.build_from_nothing);
    lines.sort_by_key(|line| {
        let builds = line.builds(largest_build);
        (Reverse(builds), line.manifest.last_leased)
    });
    lines
}

/// Empties a line, and answers the bytes that gives; none where a run holds it or it keeps nothing.
fn given_way(line: &Mutex<Line>, to_remove: &mut Vec<PathBuf>) -> Result<Option<u64>, String> {
    let Some(mut held) = unbusy(line)? else {
        return Ok(None);
    };
    let emptiable = held.leases == 0 && held.manifest.layer.is_some();
    if !emptiable {
        return Ok(None);
    }
    let bytes = held.layered_bytes();
    emptied(&mut held, to_remove)?;
    Ok(Some(bytes))
}

fn before_given_way(line: &Mutex<Line>) -> Result<Option<PathBuf>, String> {
    Ok(unbusy(line)?.and_then(|mut held| held.before_let_go()))
}

fn said(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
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
    let space = disk::space(root).map_err(said(root))?;
    Ok(space.map_or(u64::MAX, |space| space.available))
}

fn under(root: &Path) -> Result<Under, String> {
    let space = disk::space(root).map_err(said(root))?;
    Ok(Under {
        disk: fs::metadata(root).map_err(said(root))?.dev(),
        taken: space.map_or(u64::MAX, |space| space.taken()),
    })
}

fn emptied(held: &mut Line, to_remove: &mut Vec<PathBuf>) -> Result<(), String> {
    let layer = held.manifest.layer.take();
    held.manifest.generation += 1;
    to_remove.extend(layer.map(|layer| held.layer(layer.number)));
    to_remove.extend(held.before_let_go());
    held.written(&held.manifest)
}

impl Line {
    fn empty(dir: PathBuf) -> Self {
        Line {
            dir,
            manifest: Manifest::default(),
            before: None,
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

    fn unheld_bytes(&self) -> u64 {
        match self.leases {
            0 => self.layered_bytes(),
            _ => 0,
        }
    }

    fn held_bytes(&self) -> u64 {
        self.layered_bytes() - self.unheld_bytes()
    }

    fn kept_bytes(&self) -> u64 {
        let before = self.before.as_ref().map_or(0, |before| before.layer.bytes);
        self.layered_bytes().saturating_add(before)
    }

    fn before_let_go(&mut self) -> Option<PathBuf> {
        let before = self.before.take()?;
        Some(self.layer(before.layer.number))
    }

    fn start(&mut self, layer: Option<u64>, writes: bool) -> Start {
        let Some(layer) = layer else {
            return Start::default();
        };
        let before = match writes {
            true => self.before.take(),
            false => None,
        };
        Start {
            top: Some(self.layer(layer)),
            before: before.map(|before| (self.layer(before.layer.number), before.laid)),
        }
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

    fn wrote(&mut self, wrote: Option<u64>) -> Result<(), String> {
        let manifest = Manifest {
            most_a_run_wrote: self.manifest.record_with(wrote),
            ..self.manifest.clone()
        };
        if manifest != self.manifest {
            self.written(&manifest)?;
            self.manifest = manifest;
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
        hex::encode(Sha256::digest(self.line.as_bytes()))
    }

    fn of_dir(dir: &str, manifest: &Manifest) -> Option<LineKey> {
        let key = LineKey {
            line: manifest.line.clone()?,
        };
        (key.dir_name() == dir).then_some(key)
    }
}

impl Cache {
    pub fn open(root: &Path, held: &[Lease]) -> Result<Self, String> {
        Cache::opened(root, Lending::THIS, clonefile, held)
    }

    #[cfg(test)]
    pub(crate) fn copying(root: &Path, held: &[Lease]) -> Result<Self, String> {
        Cache::opened(root, Lending::THIS, copied, held)
    }

    #[cfg(test)]
    pub(crate) fn lending(root: &Path) -> Result<Self, String> {
        Cache::opened(root, Lending::Lent, copied, &[])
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
        let copies = !clones(root, cloner)?;
        let cloner = match copies {
            true => copied,
            false => cloner,
        };
        let runs = root.join(RUNS);
        fs::create_dir_all(&runs).map_err(said(root))?;
        if let Err(why) = kept_whole(&runs) {
            tracing::info!(
                target: super::TARGET,
                event = "cache_compressible",
                runs = %runs.display(),
                %why,
                "this disk takes no mark against compression, so what runs write lies on it as any file does"
            );
        }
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
                line.manifest.line = Some(lease.line.line.clone());
                Arc::new(Mutex::new(line))
            });
            line.lock().map_err(poisoned)?.leases += 1;
        }
        let building = (held.iter())
            .filter(|lease| lease.builds)
            .map(|lease| {
                let build = Build {
                    line: lease.line.clone(),
                    own: lease.own.clone(),
                };
                (lease.cache.clone(), build)
            })
            .collect();
        let lines = Arc::new(Mutex::new(lines));
        let allowance = Allowance::default();
        allowance.joined(root, &lines, leased_before)?;
        Ok(Cache {
            root: root.to_path_buf(),
            lending,
            cloner,
            copies,
            lines,
            seats: Arc::default(),
            building: Mutex::new(building),
            making_room: Mutex::default(),
            leaving: Mutex::default(),
            removing: Mutex::default(),
            allowance: Arc::new(allowance),
        })
    }

    pub fn within(self, allowance: Arc<Allowance>) -> Result<Self, String> {
        allowance.joined(&self.root, &self.lines, self.allowance.leased_so_far())?;
        Ok(Cache { allowance, ..self })
    }

    /// The bytes a run could still write: what is free and what the lines no run holds would leave for
    /// it, or what is left of what the owner lends once every such line gave way, where that is less.
    pub fn room(&self) -> Result<u64, String> {
        self.room_within(disk::space(&self.root).map_err(said(&self.root))?)
    }

    fn room_within(&self, space: Option<disk::Space>) -> Result<u64, String> {
        let unheld = summed(&self.lines, Line::unheld_bytes)?;
        let on_the_disk = space.map_or(u64::MAX, |space| {
            space.available.saturating_add(unheld.min(space.taken()))
        });
        let lent = self.allowance.room()?;
        Ok(lent.map_or(on_the_disk, |lent| lent.min(on_the_disk)))
    }

    fn line(&self, key: &LineKey) -> Result<SharedLine, String> {
        let mut lines = self.lines.lock().map_err(poisoned)?;
        let dir = self.root.join(LINES).join(key.dir_name());
        let line = lines.entry(key.clone()).or_insert_with(|| {
            let mut line = Line::empty(dir);
            line.manifest.line = Some(key.line.clone());
            Arc::new(Mutex::new(line))
        });
        Ok(line.clone())
    }

    fn building(&self) -> Result<MutexGuard<'_, Building>, String> {
        self.building.lock().map_err(poisoned)
    }

    fn run_dir(&self, number: u64) -> PathBuf {
        self.root.join(RUNS).join(named(number))
    }

    pub(crate) fn turn(&self, leasing: &Leasing) -> Place {
        match self.lending {
            Lending::Bound => Place::Unshared,
            Lending::Lent => self.seats.asked(&leasing.line, leasing.writes),
        }
    }

    pub(crate) fn turn_of_a_found_run(&self, lease: &Lease) -> Option<Turn> {
        lease.seat.as_ref()?;
        match self.seats.asked(&lease.line.line, lease.writes) {
            Place::Seated(turn) => Some(turn),
            Place::Unshared | Place::Queued(_) => None,
        }
    }

    pub fn lease(&self, leasing: &Leasing) -> Result<Lease, String> {
        self.leased_with(leasing, || free_on_disk(&self.root))
    }

    fn leased_with(
        &self,
        leasing: &Leasing,
        free: impl Fn() -> Result<u64, String>,
    ) -> Result<Lease, String> {
        let key = LineKey {
            line: leasing.line.clone(),
        };
        let writes = leasing.writes;
        let line = self.line(&key)?;
        let number = self.allowance.leased();
        let run = self.run_dir(number);
        removed(&run)?;
        fs::create_dir_all(&run).map_err(said(&run))?;
        let leased = line.lock().map_err(poisoned)?.leased(number + 1);
        if let Err(error) = leased {
            removed(&run)?;
            return Err(error);
        }
        let making_room = match self.copies {
            true => Some(self.making_room.lock().map_err(poisoned)?),
            false => None,
        };
        let to_copy = match &making_room {
            Some(_) => self.room_for_a_copy(&line, &free),
            None => Ok(Room {
                free: u64::MAX,
                emptied: 0,
            }),
        };
        let to_copy = match to_copy {
            Ok(to_copy) => to_copy,
            Err(error) => return given_up(&line, &run, None, error),
        };
        let mut held = line.lock().map_err(poisoned)?;
        let layer = (held.manifest.layer).filter(|layer| layer.bytes <= to_copy.free);
        let layer = layer.map(|layer| layer.number);
        let start = held.start(layer, writes);
        let seat = held.seat();
        let laid = laid(self.lending, self.cloner, start, &seat, run.join(UPPER));
        drop(held);
        drop(making_room);
        let (cache, lent, laid) = match laid {
            Ok(laid) => laid,
            Err(error) => return given_up(&line, &run, None, error),
        };
        let seat = (lent == Lent::Line).then_some(seat);
        let since = match laid_at(layer, laid.as_ref(), &cache) {
            Ok(since) => since,
            Err(error) => return given_up(&line, &run, seat.as_deref(), said(&cache)(error)),
        };
        let own = leasing.builds_from.as_deref().map(|dir| Own {
            since,
            tree: tree_in(seat.as_deref(), dir),
        });
        let room = match &own {
            None => Ok(0),
            Some(own) => {
                let build = Build {
                    line: key.clone(),
                    own: Some(own.clone()),
                };
                self.building()?.insert(cache.clone(), build);
                self.room_made(|| self.left_to_build(&free), &free)
            }
        };
        let emptied = match room {
            Ok(emptied) => to_copy.emptied + emptied,
            Err(error) => {
                self.building()?.remove(&cache);
                return given_up(&line, &run, seat.as_deref(), error);
            }
        };
        Ok(Lease {
            line: key,
            writes,
            builds: own.is_some(),
            own,
            layer,
            run,
            lent,
            cache,
            seat,
            emptied,
            laid,
        })
    }

    pub fn release(&self, mut lease: Lease, passed: bool) -> Result<Released, String> {
        let line = self.line(&lease.line)?;
        let cache = lease.cache.clone();
        self.building()?.remove(&cache);
        let take = match (passed, lease.lent, lease.writes) {
            (false, _, _) => Ok(Take::Skip(Unadded::Failed)),
            (true, Lent::Beside, _) => Ok(Take::Skip(Unadded::Beside)),
            (true, _, false) => Ok(Take::Skip(Unadded::Read)),
            (true, _, true) => match measured(&cache, &mut BTreeSet::new()) {
                Ok(Some(bytes)) => Ok(Take::Add(bytes)),
                Ok(None) => Ok(Take::Skip(Unadded::Uncloneable)),
                Err(error) => Err(said(&cache)(error)),
            },
        };
        let own = lease.own.as_ref().filter(|_| passed);
        let wrote = own.map(|own| own.written(&cache));
        let mut held = line.lock().map_err(poisoned)?;
        let mut to_remove = Vec::new();
        let released = match take {
            Err(error) => Err(error),
            Ok(Take::Skip(why)) => held.wrote(wrote).map(|()| Released::Unadded(why)),
            Ok(Take::Add(bytes)) => {
                added(&mut held, &mut lease, (bytes, wrote), &mut to_remove).map(Released::Added)
            }
        };
        let returned = match (lease.lent, &released) {
            (Lent::Line, Ok(Released::Added(_))) => Ok(()),
            (Lent::Line, _) => returned(&cache, &lease.run),
            (Lent::Own | Lent::Beside, _) => Ok(()),
        };
        held.unleased();
        drop(held);
        to_remove.push(lease.run);
        let mut leaving = self.leaving()?;
        leaving.folders.extend(to_remove);
        if lease.builds {
            leaving.lines.insert(lease.line);
        }
        drop(leaving);
        returned?;
        released
    }

    pub fn settle(&self) -> Result<usize, String> {
        self.settled(|| free_on_disk(&self.root))
    }

    fn settled(&self, free: impl Fn() -> Result<u64, String>) -> Result<usize, String> {
        self.left_removed()?;
        let ended = std::mem::take(&mut self.leaving()?.lines);
        let past_what_is_lent = self.allowance.settle();
        let short_of_room = self.room_made(|| self.most_to_build_again(&ended), free)?;
        Ok(past_what_is_lent? + short_of_room)
    }

    fn most_to_build_again(&self, ended: &BTreeSet<LineKey>) -> Result<u64, String> {
        let mut most = 0;
        for key in ended {
            let line = self.line(key)?;
            let held = line.lock().map_err(poisoned)?;
            let record = (held.manifest.own_record()).filter(|_| held.leases == 0);
            let need = record.map(|record| record.saturating_add(self.copied_first(&held)));
            most = u64::max(most, need.unwrap_or_default());
        }
        Ok(most)
    }

    fn leaving(&self) -> Result<MutexGuard<'_, Leaving>, String> {
        self.leaving.lock().map_err(poisoned)
    }

    fn left_removed(&self) -> Result<(), String> {
        while self.one_removed(|| self.left_by_an_ended_run())? {}
        Ok(())
    }

    fn one_given_back(&self) -> Result<bool, String> {
        self.one_removed(|| match self.left_by_an_ended_run()? {
            Some(folder) => Ok(Some(folder)),
            None => self.layer_before_the_stalest(),
        })
    }

    fn one_removed(
        &self,
        next: impl FnOnce() -> Result<Option<PathBuf>, String>,
    ) -> Result<bool, String> {
        let _one_at_a_time = self.removing.lock().map_err(poisoned)?;
        let Some(folder) = next()? else {
            return Ok(false);
        };
        if let Err(error) = removed(&folder) {
            tracing::warn!(
                target: super::TARGET,
                event = "cache_folder_unremoved",
                %error,
                "what an ended run left stays on the disk until this halo starts again"
            );
        }
        Ok(true)
    }

    fn left_by_an_ended_run(&self) -> Result<Option<PathBuf>, String> {
        Ok(self.leaving()?.folders.pop_front())
    }

    fn layer_before_the_stalest(&self) -> Result<Option<PathBuf>, String> {
        let mut lines = weighed(&self.lines)?;
        lines.sort_by_key(|line| line.manifest.last_leased);
        for Weighed { line, .. } in lines {
            let given = before_given_way(&line)?;
            if given.is_some() {
                return Ok(given);
            }
        }
        Ok(None)
    }

    fn left_to_build(&self, room: impl Fn() -> Result<u64, String>) -> Result<u64, String> {
        let going = self.building()?.clone();
        let lines = weighed(&self.lines)?;
        let all = going.values().map(|build| build.takes(&lines));
        let all = all.fold(0, u64::saturating_add);
        let has_room_for_all = room()? >= all;
        if has_room_for_all {
            return Ok(all);
        }
        let left = (going.iter()).map(|(cache, build)| build.left(cache, &lines));
        Ok(left.fold(0, u64::saturating_add))
    }

    fn copied_first(&self, line: &Line) -> u64 {
        match self.copies {
            true => line.layered_bytes(),
            false => 0,
        }
    }

    fn room_for_a_copy(
        &self,
        line: &Mutex<Line>,
        free: impl Fn() -> Result<u64, String>,
    ) -> Result<Room, String> {
        self.lines_emptied_for(|| {
            let layer = line.lock().map_err(poisoned)?.layered_bytes();
            let left_to_build = self.left_to_build(|| Ok(free()?.saturating_sub(layer)))?;
            let need = match layer {
                0 => 0,
                layer => layer.saturating_add(left_to_build),
            };
            Ok(Weight {
                need,
                free: free()?,
                left_to_build,
            })
        })
    }

    fn room_made(
        &self,
        need: impl Fn() -> Result<u64, String>,
        free: impl Fn() -> Result<u64, String>,
    ) -> Result<usize, String> {
        let _one_at_a_time = self.making_room.lock().map_err(poisoned)?;
        let room = self.lines_emptied_for(|| {
            Ok(Weight {
                need: need()?,
                free: free()?,
                left_to_build: 0,
            })
        })?;
        Ok(room.emptied)
    }

    fn lines_emptied_for(
        &self,
        weigh: impl Fn() -> Result<Weight, String>,
    ) -> Result<Room, String> {
        let mut weight = weigh()?;
        while weight.free < weight.need {
            let went = self.one_given_back()?;
            weight = weigh()?;
            if !went {
                break;
            }
        }
        let mut to_remove = Vec::new();
        let room = self.lines_emptied(weight, &mut to_remove);
        all_removed(&to_remove)?;
        room
    }

    fn lines_emptied(&self, weight: Weight, to_remove: &mut Vec<PathBuf>) -> Result<Room, String> {
        let Weight { need, mut free, .. } = weight;
        let mut lines_emptied = 0;
        for Weighed { line, .. } in in_turn(weighed(&self.lines)?) {
            let has_room = free >= need;
            if has_room {
                break;
            }
            let Some(bytes) = given_way(&line, to_remove)? else {
                continue;
            };
            free = free.saturating_add(bytes);
            lines_emptied += 1;
        }
        Ok(Room {
            free: free.saturating_sub(weight.left_to_build),
            emptied: lines_emptied,
        })
    }
}

fn added(
    held: &mut Line,
    lease: &mut Lease,
    (bytes, wrote): (u64, Option<u64>),
    to_remove: &mut Vec<PathBuf>,
) -> Result<u64, String> {
    let number = held.manifest.next;
    let layer = held.layer(number);
    fs::rename(&lease.cache, &layer).map_err(said(&layer))?;
    let mut manifest = held.manifest.clone();
    manifest.next = number + 1;
    match lease.layer {
        None => {
            manifest.build_from_nothing = Some(bytes);
            manifest.most_a_run_wrote = wrote.or(Some(bytes));
        }
        Some(_) => manifest.most_a_run_wrote = manifest.record_with(wrote),
    }
    let replaced = manifest.layer.replace(Layer {
        number,
        bytes,
        seated: lease.lent == Lent::Line,
    });
    if let Err(error) = held.written(&manifest) {
        fs::rename(&layer, &lease.cache).map_err(said(&layer))?;
        return Err(error);
    }
    held.manifest = manifest;
    to_remove.extend(held.before_let_go());
    let started_from = replaced.filter(|layer| lease.layer == Some(layer.number));
    let before = started_from.zip(lease.laid.take());
    held.before = before.map(|(layer, laid)| Before { layer, laid });
    let goes = replaced.filter(|_| held.before.is_none());
    to_remove.extend(goes.map(|layer| held.layer(layer.number)));
    Ok(number)
}

fn laid(
    lending: Lending,
    cloner: Cloner,
    start: Start,
    seat: &Path,
    own: PathBuf,
) -> Result<(PathBuf, Lent, Option<Laid>), String> {
    let lent = match lending {
        Lending::Bound => Lent::Own,
        Lending::Lent => match fs::create_dir(seat) {
            Ok(()) => return seated(cloner, start, seat),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Lent::Beside,
            Err(error) => return Err(said(seat)(error)),
        },
    };
    let laid = cloned(cloner, start, &own).map_err(said(&own))?;
    Ok((own, lent, laid))
}

fn seated(
    cloner: Cloner,
    start: Start,
    seat: &Path,
) -> Result<(PathBuf, Lent, Option<Laid>), String> {
    let cache = seat.join(SEAT_CACHE);
    match cloned(cloner, start, &cache) {
        Ok(laid) => Ok((cache, Lent::Line, laid)),
        Err(error) => {
            removed(seat)?;
            Err(said(&cache)(error))
        }
    }
}

fn cloned(cloner: Cloner, start: Start, into: &Path) -> io::Result<Option<Laid>> {
    let Some(top) = start.top else {
        fs::create_dir(into)?;
        return Ok(None);
    };
    let Some((before, laid)) = start.before else {
        return cloner(&top, into, None);
    };
    fs::rename(&before, into)?;
    cloner(&top, into, Some(&laid))
}

#[cfg(target_os = "linux")]
const UNCOMPRESSED: rustix::fs::IFlags = rustix::fs::IFlags::from_bits_retain(0x0400);

/// Has the disk keep what is written in a folder from now on as it is (FS_NOCOMP_FL). Compressed, btrfs
/// keeps a file in pieces of 128 KB at most, and each clone and each removal goes through every piece.
#[cfg(target_os = "linux")]
fn kept_whole(folder: &Path) -> io::Result<()> {
    use rustix::fs::{IFlags, ioctl_getflags, ioctl_setflags};
    let folder = fs::File::open(folder)?;
    let marks = ioctl_getflags(&folder)?;
    ioctl_setflags(&folder, (marks - IFlags::COMPRESSED) | UNCOMPRESSED)?;
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn kept_whole(_: &Path) -> io::Result<()> {
    Ok(())
}

fn clones(root: &Path, cloner: Cloner) -> Result<bool, String> {
    let probe = root.join(PROBE);
    let from = probe.join("from");
    fs::create_dir_all(&from).map_err(said(&from))?;
    fs::write(from.join(PROBE), PROBE).map_err(said(&from))?;
    let cloned = cloner(&from, &probe.join("into"), None);
    removed(&probe)?;
    if let Err(why) = &cloned {
        tracing::info!(
            target: super::TARGET,
            event = "cache_copied",
            root = %root.display(),
            %why,
            "this disk makes no copy-on-write clone, so each run's build cache is copied whole"
        );
    }
    Ok(cloned.is_ok())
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
fn clonefile(from: &Path, into: &Path, _: Option<&Laid>) -> io::Result<Option<Laid>> {
    use std::os::unix::ffi::OsStrExt as _;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let into = std::ffi::CString::new(into.as_os_str().as_bytes())?;
    let made = unsafe { libc::clonefile(from.as_ptr(), into.as_ptr(), 0) };
    match made {
        0 => Ok(None),
        _ => Err(io::Error::last_os_error()),
    }
}

type FileClone = dyn Fn(&fs::File, &fs::File) -> io::Result<()> + Sync;

#[cfg(not(target_os = "macos"))]
fn clonefile(from: &Path, into: &Path, before: Option<&Laid>) -> io::Result<Option<Laid>> {
    let laid = walked(from, into, before, &|target, source| {
        rustix::fs::ioctl_ficlone(target, source).map_err(io::Error::from)
    });
    laid.map(Some)
}

fn copied(from: &Path, into: &Path, before: Option<&Laid>) -> io::Result<Option<Laid>> {
    let laid = walked(from, into, before, &|mut target, mut source| {
        io::copy(&mut source, &mut target).map(drop)
    });
    laid.map(Some)
}

/// A folder being laid as a copy of another; `before` is how that other was laid from this one.
struct Walk<'a> {
    before: Option<&'a Laid>,
    folders: Vec<(PathBuf, fs::Metadata)>,
    files: Vec<(PathBuf, PathBuf)>,
}

fn walked(from: &Path, into: &Path, before: Option<&Laid>, file: &FileClone) -> io::Result<Laid> {
    let mut walk = Walk {
        before,
        folders: Vec::new(),
        files: Vec::new(),
    };
    walk.folder(from, into, PathBuf::new())?;
    let laid_at = before.map(|laid| laid.at);
    let next = AtomicUsize::new(0);
    let carry = || -> io::Result<()> {
        while let Some((source, target)) = walk.files.get(next.fetch_add(1, Ordering::Relaxed)) {
            carried(source, target, laid_at, file)?;
        }
        Ok(())
    };
    std::thread::scope(|threads| {
        let going: Vec<_> = (0..FILES_AT_ONCE).map(|_| threads.spawn(carry)).collect();
        let ended = going.into_iter().map(|thread| {
            (thread.join()).unwrap_or_else(|_| Err(io::Error::other("a clone of a file panicked")))
        });
        ended.collect::<io::Result<()>>()
    })?;
    let mut folders = HashMap::with_capacity(walk.folders.len());
    for (at, meta) in walk.folders {
        let folder = into.join(&at);
        let there = fs::symlink_metadata(&folder)?;
        let is_alike = (there.mode(), written_at(&there)) == (meta.mode(), written_at(&meta));
        if !is_alike {
            let dir = fs::File::open(&folder)?;
            dir.set_times(times_of(&meta)?)?;
            dir.set_permissions(meta.permissions())?;
        }
        folders.insert(at, there.ino());
    }
    let at = now_on_the_disk_of(into)?;
    Ok(Laid { at, folders })
}

fn laid_at(layer: Option<u64>, laid: Option<&Laid>, copy: &Path) -> io::Result<Option<Stamp>> {
    match (layer, laid) {
        (None, _) => Ok(None),
        (Some(_), Some(laid)) => Ok(Some(laid.at)),
        (Some(_), None) => now_on_the_disk_of(copy).map(Some),
    }
}

fn now_on_the_disk_of(folder: &Path) -> io::Result<Stamp> {
    let mark = folder.with_extension("laid");
    let made = fs::File::create(&mark)?.metadata()?;
    fs::remove_file(&mark)?;
    Ok(touched_at(&made))
}

fn touched_at(meta: &fs::Metadata) -> Stamp {
    (meta.ctime(), meta.ctime_nsec())
}

fn written_at(meta: &fs::Metadata) -> Stamp {
    (meta.mtime(), meta.mtime_nsec())
}

impl Walk<'_> {
    fn folder(&mut self, from: &Path, into: &Path, at: PathBuf) -> io::Result<()> {
        let meta = fs::symlink_metadata(from)?;
        let mut there = self.folder_with_what_it_holds(into, &at, &meta)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let (source, name) = (entry.path(), entry.file_name());
            let target = into.join(&name);
            let kind = entry.file_type()?;
            let is_another_kind = there.remove(&name).is_some_and(|stood| stood != kind);
            if is_another_kind {
                taken_away(&target)?;
            }
            match (kind.is_dir(), kind.is_symlink(), kind.is_file()) {
                (true, _, _) => self.folder(&source, &target, at.join(&name))?,
                (_, true, _) => linked(&source, &target)?,
                (_, _, true) => self.files.push((source, target)),
                _ => {
                    let what = format!("{} is no file, folder or link", source.display());
                    return Err(io::Error::other(what));
                }
            }
        }
        for name in there.into_keys() {
            taken_away(&into.join(name))?;
        }
        self.folders.push((at, meta));
        Ok(())
    }

    fn folder_with_what_it_holds(
        &self,
        into: &Path,
        at: &Path,
        source: &fs::Metadata,
    ) -> io::Result<HashMap<OsString, fs::FileType>> {
        let Some(laid) = self.before else {
            fs::create_dir(into)?;
            return Ok(HashMap::new());
        };
        let is_the_one_laid = laid.folders.get(at) == Some(&source.ino());
        let stands = fs::symlink_metadata(into).ok().filter(fs::Metadata::is_dir);
        let Some(meta) = stands.filter(|_| is_the_one_laid) else {
            taken_away(into)?;
            fs::create_dir(into)?;
            return Ok(HashMap::new());
        };
        let is_open_to_its_owner = meta.mode() & 0o700 == 0o700;
        if !is_open_to_its_owner {
            fs::set_permissions(into, fs::Permissions::from_mode(0o700))?;
        }
        (fs::read_dir(into)?)
            .map(|entry| {
                let entry = entry?;
                Ok((entry.file_name(), entry.file_type()?))
            })
            .collect()
    }
}

fn taken_away(path: &Path) -> io::Result<()> {
    removed(path).map_err(io::Error::other)
}

fn linked(from: &Path, into: &Path) -> io::Result<()> {
    let leads_to = fs::read_link(from)?;
    let stands = fs::read_link(into).is_ok_and(|there| there == leads_to);
    if stands {
        return Ok(());
    }
    taken_away(into)?;
    std::os::unix::fs::symlink(leads_to, into)
}

fn stands_as_laid(from: &Path, into: &Path, laid_at: Stamp) -> io::Result<bool> {
    let there = match fs::symlink_metadata(into) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        there => there?,
    };
    let source = fs::symlink_metadata(from)?;
    let is_untouched = touched_at(&source).max(touched_at(&there)) < laid_at;
    let looks_alike = (source.len(), written_at(&source)) == (there.len(), written_at(&there));
    Ok(is_untouched && looks_alike)
}

fn carried(from: &Path, into: &Path, laid_at: Option<Stamp>, file: &FileClone) -> io::Result<()> {
    if let Some(laid_at) = laid_at {
        let stands = stands_as_laid(from, into, laid_at)?;
        if stands {
            return Ok(());
        }
        taken_away(into)?;
    }
    let source = fs::File::open(from)?;
    let meta = source.metadata()?;
    let target = fs::File::create_new(into)?;
    file(&target, &source)?;
    target.set_times(times_of(&meta)?)?;
    target.set_permissions(meta.permissions())
}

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
            false => bytes_of(&meta, seen),
        };
    }
    Ok(Some(bytes))
}

fn bytes_where(
    dir: &Path,
    counts: &dyn Fn(&fs::Metadata) -> bool,
    seen: &mut BTreeSet<(u64, u64)>,
) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    let mut bytes = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        bytes += match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => bytes_where(&path, counts, seen),
            Ok(meta) if counts(&meta) => bytes_of(&meta, seen),
            Ok(_) | Err(_) => 0,
        };
    }
    bytes
}

fn bytes_of(meta: &fs::Metadata, seen: &mut BTreeSet<(u64, u64)>) -> u64 {
    match seen.insert((meta.dev(), meta.ino())) {
        true => meta.blocks() * 512,
        false => 0,
    }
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
