//! A machine's build cache, one line per requester: a manifest names the line's layers, each a
//! passed run's upper renamed in place and never changed after. A run stacks the layers it leased;
//! a full line folds them into one by hard links apart from any run, and one past its bound empties.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt as _, MetadataExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use super::wrap::{self, Limit, Overlay};

const RUNS: &str = "runs";
const LINES: &str = "lines";
const LAYERS: &str = "layers";
const MANIFEST: &str = "manifest";
const MANIFEST_WRITING: &str = "manifest.new";
const FOLDING: &str = "folding";
const UPPER: &str = "upper";
const WORK: &str = "work";
const MARKS: [&str; 2] = ["user.overlay.", "trusted.overlay."];

pub struct Cache {
    root: PathBuf,
    lines: Mutex<BTreeMap<u64, Arc<Mutex<Line>>>>,
    runs_leased: AtomicU64,
    bound: Option<u64>,
    limit: Limit,
}

struct Line {
    dir: PathBuf,
    manifest: Manifest,
    folding: bool,
    leases_of_layer: BTreeMap<u64, usize>,
    retired_but_leased: BTreeSet<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Manifest {
    generation: u64,
    next: u64,
    layers: Vec<Layer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Layer {
    number: u64,
    bytes: u64,
}

pub struct Lease {
    requester: u64,
    generation: u64,
    layers: Vec<u64>,
    run: PathBuf,
    pub overlay: Overlay,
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
    /// The line emptied past its bound after the run leased it.
    Reset,
    /// The line holds as many layers as a mount takes, or is folding.
    Full,
}

/// What a fold left in its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Folded {
    /// The folded layer, by this number, replaced every layer it was made from.
    Replaced(u64),
    /// Folded, the line was still past its bound, so it emptied.
    Reset,
    /// The fold failed for this reason, so the line emptied.
    Failed(String),
}

pub struct Ended {
    pub released: Released,
    pub fold: Option<Fold>,
}

pub struct Fold {
    line: Arc<Mutex<Line>>,
    layers: Vec<PathBuf>,
    number: u64,
    into: PathBuf,
    bound: Option<u64>,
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

fn said(path: &Path) -> impl Fn(io::Error) -> String + '_ {
    move |error| format!("{}: {error}", path.display())
}

fn poisoned<T>(_: T) -> String {
    "the machine's cache is poisoned".into()
}

fn named(number: u64) -> String {
    format!("{number:016x}")
}

fn removed(path: &Path) -> Result<(), String> {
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

fn taken(line: &Line, lease: &Lease, measured: Option<u64>, open: bool) -> Take {
    let reset_since_leased = lease.generation != line.manifest.generation;
    match (measured, reset_since_leased, open) {
        (None, _, _) => Take::Skip(Unadded::Failed),
        (Some(_), true, _) => Take::Skip(Unadded::Reset),
        (Some(_), false, false) => Take::Skip(Unadded::Full),
        (Some(bytes), false, true) => Take::Add(bytes),
    }
}

fn settled(bytes: u64, bound: Option<u64>) -> Settle {
    let still_over = bound.is_some_and(|bound| bytes > bound);
    match still_over {
        true => Settle::Reset,
        false => Settle::Replace,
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
            leases_of_layer: BTreeMap::new(),
            retired_but_leased: BTreeSet::new(),
        }
    }

    fn layer(&self, number: u64) -> PathBuf {
        self.dir.join(LAYERS).join(named(number))
    }

    fn lowers(&self) -> Vec<PathBuf> {
        let layers = self.manifest.layers.iter();
        layers.map(|layer| self.layer(layer.number)).collect()
    }

    fn bytes(&self) -> u64 {
        self.manifest.layers.iter().map(|layer| layer.bytes).sum()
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
        for entry in fs::read_dir(&lines_at).map_err(said(&lines_at))? {
            let entry = entry.map_err(said(&lines_at))?;
            let requester: Option<u64> = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse().ok());
            let line = match requester {
                Some(_) => Line::read(entry.path())?,
                None => None,
            };
            match requester.zip(line) {
                Some((requester, line)) => {
                    lines.insert(requester, Arc::new(Mutex::new(line)));
                }
                None => removed(&entry.path())?,
            }
        }
        Ok(Cache {
            root: root.to_path_buf(),
            lines: Mutex::new(lines),
            runs_leased: AtomicU64::new(0),
            bound: None,
            limit: Limit::of_machine(),
        })
    }

    pub fn bounded(self, bound: Option<u64>) -> Self {
        Cache { bound, ..self }
    }

    fn line(&self, requester: u64) -> Result<Arc<Mutex<Line>>, String> {
        let mut lines = self.lines.lock().map_err(poisoned)?;
        let dir = self.root.join(LINES).join(requester.to_string());
        let line = lines
            .entry(requester)
            .or_insert_with(|| Arc::new(Mutex::new(Line::empty(dir))));
        Ok(line.clone())
    }

    fn run_dir(&self, number: u64) -> PathBuf {
        self.root.join(RUNS).join(named(number))
    }

    fn takes_one_more(&self, line: &Line) -> bool {
        let mut lowers = line.lowers();
        lowers.push(line.layer(line.manifest.next));
        let run = self.run_dir(0);
        wrap::mountable(&self.limit, &lowers, &run.join(UPPER), &run.join(WORK))
    }

    fn folds(&self, line: &Line) -> bool {
        let over_bound = self.bound.is_some_and(|bound| line.bytes() > bound);
        let layered = !line.manifest.layers.is_empty();
        let stack_full = !self.takes_one_more(line);
        !line.folding && layered && (over_bound || stack_full)
    }

    fn fold_of(&self, line: &Arc<Mutex<Line>>, held: &mut Line) -> Option<Fold> {
        if !self.folds(held) {
            return None;
        }
        held.folding = true;
        let number = held.manifest.next;
        held.manifest.next += 1;
        Some(Fold {
            line: line.clone(),
            layers: held.lowers(),
            number,
            into: held.dir.join(FOLDING).join(named(number)),
            bound: self.bound,
        })
    }

    pub fn lease(&self, requester: u64) -> Result<Lease, String> {
        let line = self.line(requester)?;
        let run = self.run_dir(self.runs_leased.fetch_add(1, Ordering::Relaxed));
        removed(&run)?;
        for part in [UPPER, WORK] {
            fs::create_dir_all(run.join(part)).map_err(said(&run))?;
        }
        let mut held = line.lock().map_err(poisoned)?;
        let layers_at = held.dir.join(LAYERS);
        if let Err(error) = fs::create_dir_all(&layers_at) {
            drop(held);
            removed(&run)?;
            return Err(said(&layers_at)(error));
        }
        let layers: Vec<u64> = held
            .manifest
            .layers
            .iter()
            .map(|layer| layer.number)
            .collect();
        for number in &layers {
            *held.leases_of_layer.entry(*number).or_default() += 1;
        }
        let generation = held.manifest.generation;
        let lowers = held.lowers();
        drop(held);
        let overlay = Overlay {
            lowers,
            upper: run.join(UPPER),
            work: run.join(WORK),
        };
        Ok(Lease {
            requester,
            generation,
            layers,
            run,
            overlay,
        })
    }

    pub fn release(&self, lease: Lease, passed: bool) -> Result<Ended, String> {
        let line = self.line(lease.requester)?;
        let upper = &lease.overlay.upper;
        let measured = match passed {
            true => size(upper, &mut BTreeSet::new())
                .map(Some)
                .map_err(said(upper)),
            false => Ok(None),
        };
        let mut held = line.lock().map_err(poisoned)?;
        let open = !held.folding && self.takes_one_more(&held);
        let mut to_remove = Vec::new();
        let released = match measured {
            Err(error) => Err(error),
            Ok(measured) => match taken(&held, &lease, measured, open) {
                Take::Skip(why) => Ok(Released::Unadded(why)),
                Take::Add(bytes) => added(&mut held, upper, bytes, &mut to_remove),
            },
        };
        to_remove.extend(held.unleased(&lease.layers));
        let fold = self.fold_of(&line, &mut held);
        drop(held);
        to_remove.push(lease.run);
        all_removed(&to_remove)?;
        released.map(|released| Ended { released, fold })
    }
}

fn added(
    held: &mut Line,
    upper: &Path,
    bytes: u64,
    to_remove: &mut Vec<PathBuf>,
) -> Result<Released, String> {
    let number = held.manifest.next;
    let layer = held.layer(number);
    fs::rename(upper, &layer).map_err(said(&layer))?;
    let mut manifest = held.manifest.clone();
    manifest.next = number + 1;
    manifest.layers.push(Layer { number, bytes });
    if let Err(error) = held.written(&manifest) {
        to_remove.push(layer);
        return Err(error);
    }
    held.manifest = manifest;
    Ok(Released::Added(number))
}

impl Fold {
    pub fn run(self) -> Result<Folded, String> {
        let built = self.built();
        let mut held = self.line.lock().map_err(poisoned)?;
        held.folding = false;
        let mut to_remove = vec![self.into.clone()];
        let replaced = built.and_then(|bytes| match settled(bytes, self.bound) {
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
        drop(held);
        all_removed(&to_remove)?;
        Ok(folded)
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
        let folded_from = std::mem::replace(&mut manifest.layers, vec![folded]);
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
