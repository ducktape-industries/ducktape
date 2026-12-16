//! The files a placed program reads and writes through `workdir`: each path taken inside its
//! placement's folder, secrets left out, anywhere once it is granted Shell, or by a child of this
//! program a shell's scope confines; a write landed by a file renamed over it, a walk as ripgrep's.
#[cfg(test)]
mod tests;

use std::fs;
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::UNIX_EPOCH;

use abi::role::halo::{Capability, Contents, Found, Scope, Walked, WorkdirAsk};
use abi::{Refusal, reason};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::compute::keep;
use super::scope::scoped;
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

pub const FILE_CHILD: &str = "workdir";

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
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

fn contents(path: PathBuf) -> Result<Vec<u8>, Refusal> {
    let bytes = read(&path)?;
    let path = path.display().to_string();
    Ok(abi::encode(&Contents { path, bytes }))
}

fn written(path: PathBuf, bytes: &[u8], id: u64) -> Result<Vec<u8>, Refusal> {
    landed(&path, bytes, id)?;
    Ok(abi::encode(&path.display().to_string()))
}

fn listed(walk: Walk<'_>) -> Result<Vec<u8>, Refusal> {
    Ok(abi::encode(&walked(walk)?))
}

fn answered(dir: &Path, reach: Reach, id: u64, ask: WorkdirAsk) -> Result<Vec<u8>, Refusal> {
    match ask {
        WorkdirAsk::Read { path } => contents(reached(dir, reach, &path)?),
        WorkdirAsk::Write { path, bytes } => written(reached(dir, reach, &path)?, &bytes, id),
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
            listed(Walk {
                root,
                skipped,
                glob: glob.as_deref(),
                after: after.unwrap_or(0),
                limit,
            })
        }
        WorkdirAsk::ReadWithin { .. }
        | WorkdirAsk::WriteWithin { .. }
        | WorkdirAsk::WalkWithin { .. } => Err(invalid(
            "a scoped file ask is answered by the child its scope confines".into(),
        )),
    }
}

fn unscoped(ask: WorkdirAsk) -> (Option<Scope>, WorkdirAsk) {
    match ask {
        WorkdirAsk::ReadWithin { scope, path } => (Some(scope), WorkdirAsk::Read { path }),
        WorkdirAsk::WriteWithin { scope, path, bytes } => {
            (Some(scope), WorkdirAsk::Write { path, bytes })
        }
        WorkdirAsk::WalkWithin {
            scope,
            path,
            glob,
            after,
            limit,
        } => (
            Some(scope),
            WorkdirAsk::Walk {
                path,
                glob,
                after,
                limit,
            },
        ),
        ask => (None, ask),
    }
}

fn child_answer(folder: &Path, asked: &[u8]) -> Vec<u8> {
    let answer = abi::decode::<(u64, WorkdirAsk)>(asked)
        .and_then(|(id, ask)| answered(folder, Reach::Anywhere, id, ask));
    abi::encode(&answer)
}

pub fn answer_confined() -> Result<(), String> {
    let mut asked = Vec::new();
    std::io::stdin()
        .read_to_end(&mut asked)
        .map_err(|error| format!("the file ask was not read: {error}"))?;
    let folder = std::env::current_dir()
        .map_err(|error| format!("the shell's folder is not found: {error}"))?;
    std::io::stdout()
        .write_all(&child_answer(&folder, &asked))
        .map_err(|error| format!("the file answer was not sent: {error}"))
}

fn file_child(dir: &Path, logs: &Path, scope: &Scope, verb: &str) -> Result<Command, Refusal> {
    let scoped = scoped(dir, logs, scope)?;
    let image = keep::image_shown(dir).map_err(failed)?;
    scoped.answering(&image, verb)
}

async fn confined_asked(
    dir: PathBuf,
    logs: PathBuf,
    scope: Scope,
    id: u64,
    ask: WorkdirAsk,
) -> Result<Vec<u8>, Refusal> {
    let made =
        tokio::task::spawn_blocking(move || file_child(&dir, &logs, &scope, FILE_CHILD)).await;
    let mut command = made.map_err(|error| failed(error.to_string()))??;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| failed(format!("the file child did not start: {error}")))?;
    if let Some(mut sent) = child.stdin.take() {
        sent.write_all(&abi::encode(&(id, ask)))
            .await
            .map_err(|error| failed(format!("the file ask was not sent: {error}")))?;
    }
    let ended = child
        .wait_with_output()
        .await
        .map_err(|error| failed(format!("the file child was lost: {error}")))?;
    let said = String::from_utf8_lossy(&ended.stderr);
    abi::decode::<Result<Vec<u8>, Refusal>>(&ended.stdout)
        .map_err(|_| failed(format!("the file child answered nothing: {}", said.trim())))?
}

pub async fn asked(
    dir: PathBuf,
    logs: PathBuf,
    reach: Reach,
    id: u64,
    ask: WorkdirAsk,
) -> Result<Vec<u8>, Refusal> {
    match unscoped(ask) {
        (Some(scope), ask) => confined_asked(dir, logs, scope, id, ask).await,
        (None, ask) => {
            let done = tokio::task::spawn_blocking(move || answered(&dir, reach, id, ask)).await;
            done.map_err(|error| failed(error.to_string()))?
        }
    }
}
