//! A cargo target dir swept to exactly the units a run's kept calls used, each named by the inodes its
//! files had when cargo reported them: an entry no kept message names leaves, with its hard links. Of a
//! unit's incremental sessions the last stays, the only one rustc reads again.
mod checkouts;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{Error, Result, at};

const FINGERPRINTS: &str = ".fingerprint";
const DEPS: &str = "deps";
const EXAMPLES: &str = "examples";
const BUILD: &str = "build";
const INCREMENTAL: &str = "incremental";
const UNIT_HASH_DIGITS: usize = 16;
const KINDS_WITHOUT_FLAVOR: [&str; 2] = ["lib", "bin"];

/// A kept message, as the sweep reads it.
#[derive(Debug, Deserialize)]
#[serde(tag = "reason", rename_all = "kebab-case")]
pub enum Kept {
    /// A unit's outputs: the files it made, the target it built and its package's manifest.
    CompilerArtifact {
        filenames: Vec<PathBuf>,
        executable: Option<PathBuf>,
        target: Target,
        inodes: Vec<(u64, u64)>,
        manifest_path: PathBuf,
    },
    /// A build script's run, by the folder it wrote.
    BuildScriptExecuted { out_dir: PathBuf },
}

/// The target a unit built.
#[derive(Debug, Deserialize)]
pub struct Target {
    pub name: String,
}

/// One profile dir of a target dir: the folder its units are named under.
pub struct ProfileDir {
    pub at: PathBuf,
    pub entries: Vec<Entry>,
}

/// One named entry of a profile dir.
pub struct Entry {
    pub place: Place,
    pub name: String,
    pub inode: (u64, u64),
    pub holds: Vec<String>,
}

/// Where in its profile dir an entry lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Place {
    /// The profile dir itself, where cargo uplifts a root unit's outputs.
    Root,
    /// deps/, a unit's files.
    Deps,
    /// examples/, an example's files.
    Examples,
    /// build/, a build script's folders.
    Build,
    /// .fingerprint/, a unit's fingerprint folder.
    Fingerprint,
    /// incremental/, a unit's sessions, in the folder unit-session names.
    Incremental,
}

impl Place {
    const ALL: [Place; 6] = [
        Place::Root,
        Place::Deps,
        Place::Examples,
        Place::Build,
        Place::Fingerprint,
        Place::Incremental,
    ];

    fn folder(self, profile: &Path) -> PathBuf {
        match self {
            Place::Root => profile.to_path_buf(),
            Place::Deps => profile.join(DEPS),
            Place::Examples => profile.join(EXAMPLES),
            Place::Build => profile.join(BUILD),
            Place::Fingerprint => profile.join(FINGERPRINTS),
            Place::Incremental => profile.join(INCREMENTAL),
        }
    }

    fn holds_unit_files(self) -> bool {
        match self {
            Place::Deps | Place::Examples => true,
            Place::Root | Place::Build | Place::Fingerprint | Place::Incremental => false,
        }
    }

    fn carries_unit_hashes(self) -> bool {
        match self {
            Place::Deps | Place::Examples | Place::Build | Place::Incremental => true,
            Place::Root | Place::Fingerprint => false,
        }
    }
}

/// What the kept messages say one profile dir's build used.
#[derive(Default)]
struct Used {
    hashes: BTreeSet<String>,
    hashless_stems: BTreeSet<String>,
    hashless_targets: BTreeSet<String>,
}

/// A profile dir's build folders by name and its unit files by inode.
struct Index<'a> {
    build_folders: BTreeMap<&'a str, &'a Entry>,
    unit_files_of_inode: BTreeMap<(u64, u64), Vec<&'a Entry>>,
}

fn stem(name: &str) -> &str {
    name.split_once('.').map_or(name, |(stem, _)| stem)
}

fn hash_of(name: &str) -> Option<&str> {
    let (_, hash) = stem(name).rsplit_once('-')?;
    let is_a_unit_hash = hash.len() == UNIT_HASH_DIGITS
        && hash
            .bytes()
            .all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f'));
    is_a_unit_hash.then_some(hash)
}

fn indexed(dir: &ProfileDir) -> Index<'_> {
    let build_folders = (dir.entries.iter())
        .filter(|entry| entry.place == Place::Build)
        .map(|entry| (entry.name.as_str(), entry))
        .collect();
    let mut unit_files_of_inode: BTreeMap<(u64, u64), Vec<&Entry>> = BTreeMap::new();
    let unit_files = (dir.entries.iter()).filter(|entry| entry.place.holds_unit_files());
    for entry in unit_files {
        unit_files_of_inode
            .entry(entry.inode)
            .or_default()
            .push(entry);
    }
    Index {
        build_folders,
        unit_files_of_inode,
    }
}

fn build_folder_of<'a>(dir: &ProfileDir, index: &Index<'a>, file: &Path) -> Option<&'a Entry> {
    let rest = file.strip_prefix(&dir.at).ok()?;
    let mut names = rest.components().map(|part| part.as_os_str().to_str());
    let under_build = names.next()?? == BUILD;
    let folder = names.next()??;
    under_build
        .then(|| index.build_folders.get(folder).copied())
        .flatten()
}

fn noted(used: &mut Used, named: &[&Entry], target: Option<&str>) {
    let hashless_target = target.filter(|_| {
        let names_a_unit = !named.is_empty();
        let carries_no_hash = named.iter().all(|entry| hash_of(&entry.name).is_none());
        names_a_unit && carries_no_hash
    });
    for entry in named {
        match hash_of(&entry.name) {
            Some(hash) => used.hashes.insert(hash.to_owned()),
            None => used.hashless_stems.insert(stem(&entry.name).to_owned()),
        };
    }
    if let Some(target) = hashless_target {
        used.hashless_stems.insert(target.to_owned());
        used.hashless_targets.insert(target.to_owned());
    }
}

fn artifact_named<'a, 'f>(
    dir: &ProfileDir,
    index: &Index<'a>,
    files: impl Iterator<Item = &'f PathBuf>,
    inodes: &[(u64, u64)],
) -> Vec<&'a Entry> {
    let unit_files = (inodes.iter())
        .filter_map(|inode| index.unit_files_of_inode.get(inode))
        .flatten()
        .copied();
    let build_folders = files.filter_map(|file| build_folder_of(dir, index, file));
    unit_files.chain(build_folders).collect()
}

fn used_in(dir: &ProfileDir, index: &Index<'_>, kept: &[Kept]) -> Used {
    let mut used = Used::default();
    for message in kept {
        match message {
            Kept::CompilerArtifact {
                filenames,
                executable,
                target,
                inodes,
                ..
            } => {
                let files = filenames.iter().chain(executable);
                let named = artifact_named(dir, index, files, inodes);
                noted(&mut used, &named, Some(&target.name));
            }
            Kept::BuildScriptExecuted { out_dir } => {
                let named: Vec<&Entry> = build_folder_of(dir, index, out_dir).into_iter().collect();
                noted(&mut used, &named, None);
            }
        }
    }
    used
}

fn unit_file_stays(name: &str, used: &Used) -> bool {
    match hash_of(name) {
        Some(hash) => used.hashes.contains(hash),
        None => used.hashless_stems.contains(stem(name)),
    }
}

fn build_folder_stays(name: &str, used: &Used) -> bool {
    hash_of(name).is_none_or(|hash| used.hashes.contains(hash))
}

fn fingerprints_a_hashless_target(held: &str, used: &Used) -> bool {
    let Some((kind, target)) = held.split_once('-') else {
        return false;
    };
    let is_a_kind_without_flavor = KINDS_WITHOUT_FLAVOR.contains(&kind);
    is_a_kind_without_flavor && used.hashless_targets.contains(target)
}

fn fingerprint_stays(entry: &Entry, used: &Used, carried: &BTreeSet<&str>) -> bool {
    let Some(hash) = hash_of(&entry.name) else {
        return true;
    };
    let used_by_its_hash = used.hashes.contains(hash);
    let named_by_its_package_alone = !carried.contains(hash);
    let of_a_hashless_target =
        (entry.holds.iter()).any(|held| fingerprints_a_hashless_target(held, used));
    used_by_its_hash || (named_by_its_package_alone && of_a_hashless_target)
}

fn sessions_stay(name: &str, used: &Used) -> bool {
    match hash_of(name) {
        Some(hash) => used.hashes.contains(hash),
        None => (used.hashless_targets.iter()).any(|target| target.replace('-', "_") == name),
    }
}

fn stays(entry: &Entry, used: &Used, carried: &BTreeSet<&str>) -> bool {
    match entry.place {
        Place::Root => true,
        Place::Deps | Place::Examples => unit_file_stays(&entry.name, used),
        Place::Build => build_folder_stays(&entry.name, used),
        Place::Fingerprint => fingerprint_stays(entry, used, carried),
        Place::Incremental => sessions_stay(&entry.name, used),
    }
}

fn began(session: &str) -> Option<(&str, &str)> {
    let mut parts = stem(session).split('-').skip(1);
    parts.next().zip(parts.next())
}

fn earlier_sessions(entry: &Entry) -> BTreeSet<PathBuf> {
    let held: Vec<(&str, &str)> = (entry.holds.iter())
        .filter_map(|held| held.split_once('/'))
        .collect();
    let last = held.iter().max_by_key(|(_, session)| began(session));
    let Some((lasts_folder, last)) = last else {
        return BTreeSet::new();
    };
    (held.iter())
        .filter(|(_, session)| began(session) != began(last))
        .map(|(folder, session)| match folder == lasts_folder {
            true => Path::new(folder).join(session),
            false => PathBuf::from(folder),
        })
        .collect()
}

pub fn removed(dir: &ProfileDir, kept: &[Kept]) -> Vec<PathBuf> {
    let index = indexed(dir);
    let used = used_in(dir, &index, kept);
    let carried: BTreeSet<&str> = (dir.entries.iter())
        .filter(|entry| entry.place.carries_unit_hashes())
        .filter_map(|entry| hash_of(&entry.name))
        .collect();
    let leaving: Vec<&Entry> = (dir.entries.iter())
        .filter(|entry| !stays(entry, &used, &carried))
        .collect();
    let inodes_leaving: BTreeSet<(u64, u64)> = (leaving.iter())
        .filter(|entry| entry.place.holds_unit_files())
        .map(|entry| entry.inode)
        .collect();
    let uplifted_leaving = (dir.entries.iter())
        .filter(|entry| entry.place == Place::Root)
        .filter(|entry| inodes_leaving.contains(&entry.inode));
    let earlier = (dir.entries.iter())
        .filter(|entry| entry.place == Place::Incremental)
        .flat_map(|entry| {
            let sessions = entry.place.folder(&dir.at).join(&entry.name);
            (earlier_sessions(entry).into_iter()).map(move |held| sessions.join(held))
        });
    (leaving.iter().copied().chain(uplifted_leaving))
        .map(|entry| entry.place.folder(&dir.at).join(&entry.name))
        .chain(earlier)
        .collect()
}

fn listed_if_there(folder: &Path) -> Result<Option<fs::ReadDir>> {
    let listed = fs::read_dir(folder);
    let not_there = (listed.as_ref()).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    match not_there {
        true => Ok(None),
        false => listed.map(Some).map_err(at(folder)),
    }
}

pub fn names_in(folder: &Path) -> Result<Vec<String>> {
    let Some(listed) = listed_if_there(folder)? else {
        return Ok(Vec::new());
    };
    let mut names = Vec::new();
    for entry in listed {
        let entry = entry.map_err(at(folder))?;
        names.extend(entry.file_name().to_str().map(str::to_owned));
    }
    Ok(names)
}

fn sessions_in(unit: &Path) -> Result<Vec<String>> {
    let mut sessions = Vec::new();
    for folder in folders_in(unit)? {
        let of = folder.strip_prefix(unit).unwrap_or(&folder).display();
        let named = names_in(&folder)?;
        sessions.extend(named.iter().map(|session| format!("{of}/{session}")));
    }
    Ok(sessions)
}

fn read_entry(place: Place, folder: &Path, name: String) -> Result<Option<Entry>> {
    let path = folder.join(&name);
    let meta = fs::symlink_metadata(&path).map_err(at(&path))?;
    let is_a_root_folder = place == Place::Root && meta.is_dir();
    if is_a_root_folder {
        return Ok(None);
    }
    let holds = match place {
        Place::Fingerprint => names_in(&path)?,
        Place::Incremental => sessions_in(&path)?,
        Place::Root | Place::Deps | Place::Examples | Place::Build => Vec::new(),
    };
    Ok(Some(Entry {
        place,
        name,
        inode: (meta.dev(), meta.ino()),
        holds,
    }))
}

fn read_profile_dir(at_dir: PathBuf) -> Result<ProfileDir> {
    let mut entries = Vec::new();
    for place in Place::ALL {
        let folder = place.folder(&at_dir);
        for name in names_in(&folder)? {
            entries.extend(read_entry(place, &folder, name)?);
        }
    }
    Ok(ProfileDir {
        at: at_dir,
        entries,
    })
}

pub fn folders_in(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut folders = Vec::new();
    for name in names_in(folder)? {
        let path = folder.join(name);
        let is_a_folder = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
        if is_a_folder {
            folders.push(path);
        }
    }
    Ok(folders)
}

fn is_a_profile_dir(folder: &Path) -> bool {
    folder.join(FINGERPRINTS).is_dir()
}

fn profile_folders(target: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for first in folders_in(target)? {
        let candidates = match is_a_profile_dir(&first) {
            true => vec![first],
            false => folders_in(&first)?,
        };
        found.extend(
            candidates
                .into_iter()
                .filter(|folder| is_a_profile_dir(folder)),
        );
    }
    Ok(found)
}

fn kept_in(record: &Path) -> Result<Vec<Kept>> {
    let Some(listed) = listed_if_there(record)? else {
        return Err(Error::NothingKept(record.to_path_buf()));
    };
    let mut kept = Vec::new();
    for file in listed {
        let file = file.map_err(at(record))?.path();
        let text = fs::read(&file).map_err(at(&file))?;
        for line in text
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
        {
            let message = serde_json::from_slice(line).map_err(|source| Error::Unread {
                path: file.clone(),
                source,
            })?;
            kept.push(message);
        }
    }
    Ok(kept)
}

fn gone(path: &Path) -> Result<()> {
    let meta = fs::symlink_metadata(path);
    let already_gone = (meta.as_ref()).is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
    if already_gone {
        return Ok(());
    }
    let removed = match meta.map_err(at(path))?.is_dir() {
        true => fs::remove_dir_all(path),
        false => fs::remove_file(path),
    };
    removed.map_err(at(path))
}

pub fn holds_units(target: &Path) -> Result<bool> {
    Ok(!profile_folders(target)?.is_empty())
}

fn is_a_version_of(crate_name: &str, package: &str) -> bool {
    (crate_name.strip_prefix(package))
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|version| version.starts_with(|first: char| first.is_ascii_digit()))
}

/// Every unit of the packages whose crates lie in these folders, each named as cargo names it in registry/src, leaves
/// cargo's knowledge: it builds them again, whatever their version, and after them what was built with them.
pub fn forgotten(target: &Path, crates: &[PathBuf]) -> Result<()> {
    if crates.is_empty() {
        return Ok(());
    }
    let crate_names: Vec<&str> = (crates.iter())
        .filter_map(|at| at.file_name()?.to_str())
        .collect();
    for profile in profile_folders(target)? {
        let fingerprints = Place::Fingerprint.folder(&profile);
        for unit in names_in(&fingerprints)? {
            let package = (unit.rsplit_once('-')).map_or(unit.as_str(), |(package, _)| package);
            let is_of_these = (crate_names.iter()).any(|name| is_a_version_of(name, package));
            if is_of_these {
                gone(&fingerprints.join(&unit))?;
            }
        }
    }
    Ok(())
}

pub fn swept(target: &Path, cargo_home: &Path, record: &Path) -> Result<()> {
    let kept = kept_in(record)?;
    for profile in profile_folders(target)? {
        for path in removed(&read_profile_dir(profile)?, &kept) {
            gone(&path)?;
        }
    }
    for checkout in checkouts::unused(cargo_home, &kept)? {
        gone(&checkout)?;
    }
    fs::remove_dir_all(record).map_err(at(record))
}

#[cfg(test)]
mod tests;
