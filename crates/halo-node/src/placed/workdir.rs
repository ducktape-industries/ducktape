//! The files a placed program reads and writes through `workdir`: each path taken inside its
//! placement's folder, secrets left out, or anywhere when it is granted Shell; a write landed whole
//! through a file beside it renamed over it, and a walk listing files as ripgrep walks them.
#[cfg(test)]
mod tests;

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use abi::role::halo::{Capability, Contents, Found, Walked, WorkdirAsk};
use abi::{Refusal, reason};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

use super::secrets::SECRETS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    Folder,
    Anywhere,
}

impl Reach {
    pub(crate) fn of(grants: &[Capability]) -> Reach {
        match grants.contains(&Capability::Shell) {
            true => Reach::Anywhere,
            false => Reach::Folder,
        }
    }
}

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

fn outside(path: &str) -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        format!("{path} is outside the placement's folder, and the placement grants no shell"),
    )
}

fn a_directory(path: &Path) -> Refusal {
    invalid(format!("{} is a directory", path.display()))
}

fn existing(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
}

fn confined(dir: &Path, path: &str) -> Result<PathBuf, Refusal> {
    let asked = Path::new(path);
    let plain = asked
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    let first = asked.components().find_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    });
    let into_secrets = first.is_some_and(|name| name == SECRETS);
    if !plain || into_secrets {
        return Err(outside(path));
    }
    let joined = asked
        .components()
        .fold(dir.to_path_buf(), |joined, part| match part {
            Component::Normal(name) => joined.join(name),
            _ => joined,
        });
    let root = fs::canonicalize(dir).map_err(|error| io_refused(dir, error))?;
    let found = existing(&joined).unwrap_or(dir);
    let found = fs::canonicalize(found).map_err(|error| io_refused(found, error))?;
    let inside = found.starts_with(&root) && !found.starts_with(root.join(SECRETS));
    match inside {
        true => Ok(joined),
        false => Err(outside(path)),
    }
}

fn reached(dir: &Path, reach: Reach, path: &str) -> Result<PathBuf, Refusal> {
    match reach {
        Reach::Folder => confined(dir, path),
        Reach::Anywhere => Ok(dir.join(path)),
    }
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

struct Walk<'a> {
    root: PathBuf,
    skipped: Option<PathBuf>,
    glob: Option<&'a str>,
    after: u64,
    limit: u64,
}

fn walked(walk: Walk<'_>) -> Result<Walked, Refusal> {
    let Walk {
        root,
        skipped,
        glob,
        after,
        limit,
    } = walk;
    if !root.exists() {
        return Err(Refusal::new(
            reason::NOT_FOUND,
            format!("no file {}", root.display()),
        ));
    }
    let mut builder = WalkBuilder::new(&root);
    builder.sort_by_file_name(|a, b| a.cmp(b));
    builder.filter_entry(move |entry| skipped.as_deref() != Some(entry.path()));
    if let Some(glob) = glob {
        let unread = |error: ignore::Error| invalid(format!("glob {glob:?}: {error}"));
        let mut over = OverrideBuilder::new(&root);
        over.add(glob).map_err(unread)?;
        builder.overrides(over.build().map_err(unread)?);
    }
    let mut files = builder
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

fn answered(dir: &Path, reach: Reach, id: u64, ask: WorkdirAsk) -> Result<Vec<u8>, Refusal> {
    match ask {
        WorkdirAsk::Read { path } => {
            let path = reached(dir, reach, &path)?;
            let bytes = read(&path)?;
            let path = path.display().to_string();
            Ok(abi::encode(&Contents { path, bytes }))
        }
        WorkdirAsk::Write { path, bytes } => {
            let path = reached(dir, reach, &path)?;
            landed(&path, &bytes, id)?;
            Ok(abi::encode(&path.display().to_string()))
        }
        WorkdirAsk::Walk {
            path,
            glob,
            after,
            limit,
        } => {
            let root = match path {
                Some(path) => reached(dir, reach, &path)?,
                None => dir.to_owned(),
            };
            let skipped = match reach {
                Reach::Folder => Some(dir.join(SECRETS)),
                Reach::Anywhere => None,
            };
            let walk = Walk {
                root,
                skipped,
                glob: glob.as_deref(),
                after: after.unwrap_or(0),
                limit,
            };
            Ok(abi::encode(&walked(walk)?))
        }
    }
}

pub async fn asked(
    dir: PathBuf,
    reach: Reach,
    id: u64,
    ask: WorkdirAsk,
) -> Result<Vec<u8>, Refusal> {
    let done = tokio::task::spawn_blocking(move || answered(&dir, reach, id, ask)).await;
    done.map_err(|error| Refusal::new(reason::WRONG_STATE, error.to_string()))?
}
