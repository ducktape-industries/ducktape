//! The files a service's endpoint reads and writes through `workdir`: each path taken from the
//! folder its settings name as a shell's working directory takes it, a write landed whole through a
//! file beside it renamed over it, and a walk listing files as ripgrep walks them.
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use abi::role::egress::{Contents, Found, Walked, WorkdirAsk};
use abi::{Refusal, reason};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

fn invalid(why: String) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, why)
}

fn io_refused(path: &Path, error: std::io::Error) -> Refusal {
    match error.kind() {
        ErrorKind::NotFound => {
            Refusal::new(reason::NOT_FOUND, format!("no file {}", path.display()))
        }
        _ => invalid(format!("{}: {error}", path.display())),
    }
}

fn a_directory(path: &Path) -> Refusal {
    invalid(format!("{} is a directory", path.display()))
}

fn read(path: &Path) -> Result<Vec<u8>, Refusal> {
    let meta = fs::metadata(path).map_err(|error| io_refused(path, error))?;
    if meta.is_dir() {
        return Err(a_directory(path));
    }
    fs::read(path).map_err(|error| io_refused(path, error))
}

fn landed(path: &Path, bytes: &[u8], id: u64) -> Result<(), Refusal> {
    if path.is_dir() {
        return Err(a_directory(path));
    }
    let names_none = || invalid(format!("{} names no file", path.display()));
    let parent = path.parent().ok_or_else(names_none)?;
    fs::create_dir_all(parent).map_err(|error| io_refused(parent, error))?;
    let name = path.file_name().ok_or_else(names_none)?;
    let beside = parent.join(format!(
        ".{}.written-{}-{id}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let kept = fs::metadata(path)
        .ok()
        .map(|meta| meta.permissions().mode());
    let wrote = fs::write(&beside, bytes).and_then(|()| match kept {
        Some(mode) => fs::set_permissions(&beside, fs::Permissions::from_mode(mode)),
        None => Ok(()),
    });
    let landed = wrote.and_then(|()| fs::rename(&beside, path));
    landed.map_err(|error| {
        let _ = fs::remove_file(&beside);
        io_refused(path, error)
    })
}

fn modified_ms(entry: &ignore::DirEntry) -> u64 {
    let modified = entry.metadata().ok().and_then(|meta| meta.modified().ok());
    let since = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    since.map_or(0, |since| since.as_millis() as u64)
}

fn walked(root: &Path, glob: Option<&str>, after: u64, limit: u64) -> Result<Walked, Refusal> {
    if !root.exists() {
        return Err(Refusal::new(
            reason::NOT_FOUND,
            format!("no file {}", root.display()),
        ));
    }
    let mut walk = WalkBuilder::new(root);
    walk.sort_by_file_name(|a, b| a.cmp(b));
    if let Some(glob) = glob {
        let unread = |error: ignore::Error| invalid(format!("glob {glob:?}: {error}"));
        let mut over = OverrideBuilder::new(root);
        over.add(glob).map_err(unread)?;
        walk.overrides(over.build().map_err(unread)?);
    }
    let mut files = walk
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .skip(usize::try_from(after).unwrap_or(usize::MAX));
    let page: Vec<Found> = files
        .by_ref()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
        .map(|entry| Found {
            modified_ms: modified_ms(&entry),
            path: entry.into_path().display().to_string(),
        })
        .collect();
    let more = files.next().is_some();
    let next = more.then(|| after.saturating_add(page.len() as u64));
    Ok(Walked { files: page, next })
}

fn answered(dir: &Path, id: u64, ask: WorkdirAsk) -> Result<Vec<u8>, Refusal> {
    match ask {
        WorkdirAsk::Read { path } => {
            let path = dir.join(path);
            let bytes = read(&path)?;
            let path = path.display().to_string();
            Ok(abi::encode(&Contents { path, bytes }))
        }
        WorkdirAsk::Write { path, bytes } => {
            let path = dir.join(path);
            landed(&path, &bytes, id)?;
            Ok(abi::encode(&path.display().to_string()))
        }
        WorkdirAsk::Walk {
            path,
            glob,
            after,
            limit,
        } => {
            let root: PathBuf = path.map_or_else(|| dir.to_owned(), |path| dir.join(path));
            let walked = walked(&root, glob.as_deref(), after.unwrap_or(0), limit)?;
            Ok(abi::encode(&walked))
        }
    }
}

pub async fn asked(dir: PathBuf, id: u64, ask: WorkdirAsk) -> Result<Vec<u8>, Refusal> {
    let done = tokio::task::spawn_blocking(move || answered(&dir, id, ask)).await;
    done.map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?
}
