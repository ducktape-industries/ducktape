//! The files a placed program reads and writes through `workdir`: each path taken inside its
//! placement's folder, secrets left out, or in what the computer's operator set outside for its first
//! name; anywhere once it is granted Shell, or by a child of this program a shell's scope confines, the one
//! way a program has whose commands are confined and could put a link in the way of a path the halo takes.
#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::fs;
use std::io::{ErrorKind, Read as _, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use abi::role::halo::{Capability, Contents, Found, Given, Scope, Walked, WorkdirAsk};
use abi::{Refusal, reason};
use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::compute::keep;
use super::opening::{Opening, PlaceNow};
use super::secrets::SECRETS;
use super::{env, process};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The placement's folder, and each name the computer's operator set outside it, in `outside`.
    Folder {
        outside: PathBuf,
        kept: Kept,
    },
    /// Nothing outside the env a file ask names.
    Envs,
    Anywhere,
}

/// What the halo keeps in the placement's folder, by its first name there, which the program may not touch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kept {
    Secrets,
    /// For a program that runs commands, what the halo keeps of them beside its secrets.
    Commands,
}

impl Kept {
    fn holds(self, name: &OsStr) -> bool {
        match self {
            Kept::Secrets => name == SECRETS,
            Kept::Commands => process::is_the_halos(name),
        }
    }
}

impl Reach {
    pub(crate) fn of(given: &Given, outside: PathBuf) -> Reach {
        let has = |power| given.has(power);
        if has(Capability::Shell) {
            return Reach::Anywhere;
        }
        if has(Capability::Confined) {
            return Reach::Envs;
        }
        let runs_commands = has(Capability::Process) || has(Capability::Command);
        let kept = match runs_commands {
            true => Kept::Commands,
            false => Kept::Secrets,
        };
        Reach::Folder { outside, kept }
    }
}

/// A file an ask names, and the folder its path was taken in.
struct At {
    root: PathBuf,
    path: PathBuf,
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

fn refused(path: &str) -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        format!("{path} is outside the placement's folder, and the placement grants no shell"),
    )
}

fn unnamed_env() -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        "a program whose commands are confined reads and writes its files within an env: name its scope",
    )
}

fn a_directory(path: &Path) -> Refusal {
    invalid(format!("{} is a directory", path.display()))
}

fn existing(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|ancestor| fs::symlink_metadata(ancestor).is_ok())
}

/// The folder a path's first name is taken in: one the computer's operator set under it, where no
/// code of a placement writes, or else the placement's own, by none.
fn set(outside: &Path, first: Option<&OsStr>) -> Result<Option<PathBuf>, Refusal> {
    let Some(set) = first.map(|name| outside.join(name)) else {
        return Ok(None);
    };
    let found = fs::symlink_metadata(&set).map(|_| set.is_dir());
    match found {
        Ok(true) => Ok(Some(set)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_refused(&set, error)),
        Ok(false) => Err(failed(format!(
            "{} leads to no folder now: the disk it is on may not be there",
            set.display()
        ))),
    }
}

fn confined(dir: &Path, outside: &Path, kept: Kept, path: &str) -> Result<At, Refusal> {
    let asked = Path::new(path);
    let plain = asked
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
    let mut names = asked.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name),
        _ => None,
    });
    let first = names.next();
    let into_the_halos = first.is_some_and(|name| kept.holds(name));
    if !plain || into_the_halos {
        return Err(refused(path));
    }
    let (root, first) = match set(outside, first)? {
        Some(set) => (set, None),
        None => (dir.to_path_buf(), first),
    };
    let joined = first
        .into_iter()
        .chain(names)
        .fold(root.clone(), |joined, name| joined.join(name));
    let real = |path: &Path| fs::canonicalize(path).map_err(|error| io_refused(path, error));
    let found = real(existing(&joined).unwrap_or(&root))?;
    let own = real(dir)?;
    let mut names = (found.strip_prefix(&own).into_iter()).flat_map(Path::components);
    let is_the_halos = (names.next()).is_some_and(|first| kept.holds(first.as_os_str()));
    let inside = found.starts_with(real(&root)?);
    match inside && !is_the_halos {
        true => Ok(At { root, path: joined }),
        false => Err(refused(path)),
    }
}

fn reached(dir: &Path, reach: &Reach, path: &str) -> Result<At, Refusal> {
    match reach {
        Reach::Folder { outside, kept } => confined(dir, outside, *kept, path),
        Reach::Envs => Err(unnamed_env()),
        Reach::Anywhere => Ok(At {
            root: dir.to_path_buf(),
            path: dir.join(path),
        }),
    }
}

fn read(path: &Path) -> Result<Vec<u8>, Refusal> {
    let meta = fs::metadata(path).map_err(|error| io_refused(path, error))?;
    if meta.is_dir() {
        return Err(a_directory(path));
    }
    fs::read(path).map_err(|error| io_refused(path, error))
}

fn beside_for_one_write(path: &Path) -> Result<PathBuf, Refusal> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let names_none = || invalid(format!("{} names no file", path.display()));
    let name = path.file_name().ok_or_else(names_none)?;
    Ok(path.with_file_name(format!(
        ".{}.written-{}-{}",
        name.to_string_lossy(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )))
}

fn landed(path: &Path, bytes: &[u8]) -> Result<(), Refusal> {
    if path.is_dir() {
        return Err(a_directory(path));
    }
    let beside = beside_for_one_write(path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| io_refused(parent, error))?;
    }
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

fn synced(path: &Path) -> Result<(), Refusal> {
    let sync = |at: &Path| fs::File::open(at).and_then(|file| file.sync_all());
    sync(path).map_err(|error| io_refused(path, error))
}

/// Syncs a file and each folder down to it, so none of them is lost with the power.
fn kept(At { root, path }: At, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    let answer = written(path.clone(), bytes)?;
    synced(&path)?;
    for folder in path.ancestors().skip(1) {
        synced(folder)?;
        if folder == root {
            break;
        }
    }
    Ok(answer)
}

fn deleted(path: &Path) -> Result<Vec<u8>, Refusal> {
    let was = match fs::remove_file(path) {
        Ok(()) => true,
        Err(error) if error.kind() == ErrorKind::NotFound => false,
        Err(error) => return Err(io_refused(path, error)),
    };
    Ok(abi::encode(&was))
}

fn modified_ms(entry: &ignore::DirEntry) -> u64 {
    let modified = entry.metadata().ok().and_then(|meta| meta.modified().ok());
    let since = modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    since.map_or(0, |since| since.as_millis() as u64)
}

struct Walk<'a> {
    root: PathBuf,
    /// The placement's folder and what the halo keeps in it, which is not told.
    beside: Option<(PathBuf, Kept)>,
    glob: Option<&'a str>,
    after: u64,
    limit: u64,
}

fn walked(walk: Walk<'_>) -> Result<Walked, Refusal> {
    let Walk {
        root,
        beside,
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
    builder.filter_entry(move |entry| {
        beside.as_ref().is_none_or(|(dir, kept)| {
            let is_the_halos =
                entry.path().parent() == Some(dir.as_path()) && kept.holds(entry.file_name());
            !is_the_halos
        })
    });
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

fn written(path: PathBuf, bytes: &[u8]) -> Result<Vec<u8>, Refusal> {
    landed(&path, bytes)?;
    Ok(abi::encode(&path.display().to_string()))
}

fn listed(walk: Walk<'_>) -> Result<Vec<u8>, Refusal> {
    Ok(abi::encode(&walked(walk)?))
}

fn answered(dir: &Path, reach: &Reach, ask: WorkdirAsk) -> Result<Vec<u8>, Refusal> {
    match ask {
        WorkdirAsk::Read { path } => contents(reached(dir, reach, &path)?.path),
        WorkdirAsk::Write { path, bytes } => written(reached(dir, reach, &path)?.path, &bytes),
        WorkdirAsk::Keep { path, bytes } => kept(reached(dir, reach, &path)?, &bytes),
        WorkdirAsk::Delete { path } => deleted(&reached(dir, reach, &path)?.path),
        WorkdirAsk::Walk {
            path,
            glob,
            after,
            limit,
        } => {
            let beside = match reach {
                Reach::Folder { kept, .. } => Some((dir.to_owned(), *kept)),
                Reach::Envs => return Err(unnamed_env()),
                Reach::Anywhere => None,
            };
            let root = match path {
                Some(path) => reached(dir, reach, &path)?.path,
                None => dir.to_owned(),
            };
            listed(Walk {
                root,
                beside,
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
    let answer =
        abi::decode::<WorkdirAsk>(asked).and_then(|ask| answered(folder, &Reach::Anywhere, ask));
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

fn file_child(
    place: &PlaceNow,
    logs: &Path,
    scope: &Scope,
    verb: &str,
) -> Result<Command, Refusal> {
    let dir = &place.dir;
    let image = keep::image_shown(dir).map_err(failed)?;
    let opening = place.now(|place| Opening::of(&place))?;
    env::file_child(dir, logs, scope, &opening, &image, verb)
}

async fn confined_asked(
    place: PlaceNow,
    logs: PathBuf,
    scope: Scope,
    ask: WorkdirAsk,
) -> Result<Vec<u8>, Refusal> {
    let made =
        tokio::task::spawn_blocking(move || file_child(&place, &logs, &scope, FILE_CHILD)).await;
    let mut command = made.map_err(|error| failed(error.to_string()))??;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| failed(format!("the file child did not start: {error}")))?;
    if let Some(mut sent) = child.stdin.take() {
        sent.write_all(&abi::encode(&ask))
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

pub(crate) async fn asked(
    place: PlaceNow,
    logs: PathBuf,
    outside: PathBuf,
    ask: WorkdirAsk,
) -> Result<Vec<u8>, Refusal> {
    match unscoped(ask) {
        (Some(scope), ask) => confined_asked(place, logs, scope, ask).await,
        (None, ask) => {
            let reach = place.now(|place| Reach::of(place.given, outside));
            let dir = place.dir;
            let done = tokio::task::spawn_blocking(move || answered(&dir, &reach, ask)).await;
            done.map_err(|error| failed(error.to_string()))?
        }
    }
}
