//! Where a run's work happens: its tree (`work` with its inputs, `out`, `tmp`, `cache`) and the
//! process that runs it: a shell command in its own process group, confined by `sandbox` (inside
//! bubblewrap on Linux), with the toolchain folder it names and the Xcode its halo found first on its
//! PATH, and how it is stopped.
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use abi::BlobId;
use node_client::endpoint::{Endpoint, Scheme};
use serde_json::Value;
use tokio::io::AsyncWriteExt as _;
use tokio::process::{Child, Command};
use tokio::sync::oneshot;

use super::cache::Caching;
use super::decide::{End, Ending};
use super::log::Log;
use super::out::Packed;
use super::wrap;
use super::{Machine, Sentence as _, Talk};

pub const COMMITS: &str = "commits";

pub const OUTPUT: &str = "output";

const READ_DEVICES: [&str; 2] = ["/dev/random", "/dev/urandom"];

const WRITE_DEVICES: [&str; 3] = ["/dev/full", "/dev/null", "/dev/zero"];

const SEEN: &str = "/compute";

const GIT_REMOTE: &str = "git-remote-duck";

const LAST_FETCHED: &str = "refs/fetched/last";

const MIRRORS: &str = "forge";

const CUT_FIRST: std::time::Duration = std::time::Duration::from_secs(1);

const CUT_LAST: std::time::Duration = std::time::Duration::from_secs(30);

const CUT_SIGNS: [&str; 12] = [
    "early EOF",
    "unexpected EOF",
    "error sending request",
    "connection reset",
    "Connection refused",
    "connection closed",
    "502 Bad Gateway",
    "503 Service Unavailable",
    "504 Gateway Timeout",
    "the node failed (502)",
    "the node failed (503)",
    "the node failed (504)",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workload {
    pub toolchain: Option<String>,
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
    pub workdir: Option<String>,
    pub inputs: Vec<Input>,
    pub keep: String,
    pub outputs: Outputs,
    pub hold: bool,
    pub label: Option<String>,
    pub caching: Caching,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outputs {
    Files,
    Blobs { kind: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Forge {
        path: String,
        repo: String,
        commit: String,
        pack: Vec<BlobId>,
        depth: Option<u32>,
        target: Option<Target>,
    },
    Chunks {
        path: String,
        chunks: Vec<BlobId>,
    },
    Blob {
        path: String,
        blob: BlobId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub branch: String,
    pub commit: String,
    pub depth: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    pub repo: String,
    pub commit: String,
    pub path: String,
}

impl Input {
    fn path(&self) -> &str {
        match self {
            Input::Forge { path, .. } | Input::Chunks { path, .. } | Input::Blob { path, .. } => {
                path
            }
        }
    }
}

pub struct Forge {
    pub chain: String,
    pub node: String,
    pub members: Vec<String>,
}

#[derive(Debug)]
pub enum Kill {
    Group(Option<u32>),
    Stdin(tokio::process::ChildStdin),
}

impl Kill {
    fn group(&self) -> Option<u32> {
        match self {
            Kill::Group(pid) => *pid,
            Kill::Stdin(_) => None,
        }
    }
}

impl Workload {
    pub fn read(asked: &Value) -> Result<Workload, String> {
        let env = match &asked["env"] {
            Value::Null => Vec::new(),
            Value::Object(named) => named
                .iter()
                .map(|(name, value)| {
                    let value = value
                        .as_str()
                        .ok_or_else(|| format!("env {name} is no text"))?;
                    let named = !name.is_empty() && !name.contains(['=', '\0']);
                    let valued = !value.contains('\0');
                    match named && valued {
                        true => Ok((name.clone(), value.to_owned())),
                        false => Err(format!(
                            "env {name:?} is no NAME=VALUE: a name is not empty and holds no = \
                             or NUL, and a value holds no NUL"
                        )),
                    }
                })
                .collect::<Result<_, String>>()?,
            other => return Err(format!("env {other} is no object of texts")),
        };
        let inputs = match &asked["inputs"] {
            Value::Null => Vec::new(),
            Value::Array(inputs) => inputs.iter().map(input).collect::<Result<_, String>>()?,
            other => return Err(format!("inputs {other} is no list")),
        };
        apart(&inputs)?;
        let command = texts(&asked["command"]);
        if command.is_empty() {
            return Err("the run names no command".into());
        }
        let keep = optional(&asked["keep"]["to"]).ok_or(
            "the run names no keep.to, the files folder its log and out are written under",
        )?;
        let outputs = outputs(&asked["keep"])?;
        Ok(Workload {
            toolchain: optional(&asked["toolchain"]),
            command,
            env,
            workdir: optional(&asked["workdir"]),
            inputs,
            keep,
            outputs,
            hold: asked["hold"].as_bool().unwrap_or(false),
            label: optional(&asked["label"]),
            caching: caching(&asked["cache"])?,
        })
    }
}

fn caching(asked: &Value) -> Result<Caching, String> {
    let named = (asked["line"].as_str()).zip(asked["writes"].as_bool());
    match (asked, named) {
        (Value::Null, _) => Ok(Caching::Requesters),
        (_, Some((name, writes))) => Ok(Caching::Line {
            name: name.to_owned(),
            writes,
        }),
        (other, None) => Err(format!(
            "cache {other} is no {{\"line\": text, \"writes\": true or false}}"
        )),
    }
}

fn outputs(keep: &Value) -> Result<Outputs, String> {
    let how = match &keep["outputs"] {
        Value::Null => None,
        Value::String(how) => Some(how.as_str()),
        other => return Err(format!("keep.outputs {other} is neither files nor blobs")),
    };
    let kind = optional(&keep["kind"]);
    let worded = kind.as_deref().is_none_or(blob::is_kind);
    if !worded {
        return Err("keep.kind is a blob kind: one non-empty word without spaces or NUL".into());
    }
    match (how, kind) {
        (None | Some("files"), None) => Ok(Outputs::Files),
        (None | Some("blobs"), Some(kind)) => Ok(Outputs::Blobs { kind }),
        (Some("blobs"), None) => Ok(Outputs::Blobs {
            kind: OUTPUT.to_owned(),
        }),
        (Some("files"), Some(_)) => Err(
            "keep.kind is the kind each file in out is put as a blob, so it does not go with \
             outputs files"
                .into(),
        ),
        (Some(other), _) => Err(format!("keep.outputs {other:?} is neither files nor blobs")),
    }
}

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn texts(value: &Value) -> Vec<String> {
    let items = value.as_array().map(Vec::as_slice).unwrap_or_default();
    items.iter().filter_map(optional).collect()
}

fn text(value: &Value, field: &str) -> Result<String, String> {
    optional(&value[field]).ok_or_else(|| format!("a workload input has no {field}"))
}

fn depth_of(value: &Value) -> Result<Option<u32>, String> {
    if value.is_null() {
        return Ok(None);
    }
    let above_zero = value.as_u64().filter(|commits| *commits > 0);
    above_zero
        .and_then(|commits| u32::try_from(commits).ok())
        .map(Some)
        .ok_or_else(|| format!("a forge input's depth {value} is no count of commits above 0"))
}

fn target_of(value: &Value) -> Result<Option<Target>, String> {
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(Target {
        branch: checked(value, "branch", branch_name, "branch name git takes")?,
        commit: checked(value, "commit", object_id, OBJECT_ID)?,
        depth: depth_of(&value["depth"])?,
    }))
}

const OBJECT_ID: &str = "full object id in lowercase hex";

fn checked(
    value: &Value,
    field: &str,
    valid: fn(&str) -> bool,
    what: &str,
) -> Result<String, String> {
    let read = text(value, field)?;
    if valid(&read) {
        Ok(read)
    } else {
        Err(format!("a forge input's {field} {read:?} is no {what}"))
    }
}

fn branch_name(text: &str) -> bool {
    let forbidden = |byte: u8| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte);
    let component =
        |part: &str| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock");
    !text.starts_with('-')
        && text != "@"
        && !text.ends_with('.')
        && !text.contains("..")
        && !text.contains("@{")
        && !text.bytes().any(forbidden)
        && text.split('/').all(component)
}

pub fn variant(value: &Value) -> Result<(&str, &Value), String> {
    let object = value.as_object().filter(|object| object.len() == 1);
    let named = object.and_then(|object| object.iter().next());
    named
        .map(|(name, body)| (name.as_str(), body))
        .ok_or_else(|| format!("{value} is no variant"))
}

fn input(value: &Value) -> Result<Input, String> {
    let path = text(value, "path")?;
    let named: Vec<&str> = ["forge", "chunks", "blob"]
        .into_iter()
        .filter(|source| !value[*source].is_null())
        .collect();
    match named.as_slice() {
        ["forge"] => Ok(Input::Forge {
            repo: checked(&value["forge"], "repo", repo_name, "repository name")?,
            commit: checked(&value["forge"], "commit", object_id, OBJECT_ID)?,
            pack: blobs_of(&value["forge"]["pack"])?,
            depth: depth_of(&value["forge"]["depth"])?,
            target: target_of(&value["forge"]["target"])?,
            path,
        }),
        ["chunks"] => Ok(Input::Chunks {
            chunks: blobs_of(&value["chunks"])?,
            path,
        }),
        ["blob"] => Ok(Input::Blob {
            blob: blob_of(&value["blob"])?,
            path,
        }),
        _ => Err(format!(
            "input {path} names not exactly one of forge, chunks and blob"
        )),
    }
}

pub fn blob_of(value: &Value) -> Result<BlobId, String> {
    let (kind, digest) = variant(value)?;
    let digest = digest.as_str().ok_or("a blob id's digest is no text")?;
    super::blob_id(&format!("{}:{digest}", kind.to_lowercase()))
}

fn blobs_of(value: &Value) -> Result<Vec<BlobId>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Array(ids) => ids.iter().map(blob_of).collect(),
        other => Err(format!("{other} is no list of blob ids")),
    }
}

pub fn refuses(workload: &Workload, toolchains: &BTreeMap<String, PathBuf>) -> Option<String> {
    let named = workload
        .toolchain
        .as_ref()
        .filter(|named| !toolchains.contains_key(*named))?;
    let held: Vec<&str> = toolchains.keys().map(String::as_str).collect();
    Some(format!(
        "this machine holds no toolchain {named}; it holds [{}]",
        held.join(", ")
    ))
}

fn repo_name(text: &str) -> bool {
    let mut bytes = text.bytes();
    let first = bytes
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    first && bytes.all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn object_id(text: &str) -> bool {
    let sized = text.len() == 40 || text.len() == 64;
    sized
        && text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn commit_line(line: &str) -> Option<Commit> {
    let mut words = line.splitn(3, ' ');
    let (repo, commit, path) = (words.next()?, words.next()?, words.next()?);
    let read = repo_name(repo) && object_id(commit) && path.starts_with('/');
    read.then(|| Commit {
        repo: repo.to_owned(),
        commit: commit.to_owned(),
        path: path.to_owned(),
    })
}

pub fn commits(text: &str) -> (Vec<Commit>, Vec<String>) {
    let mut read = Vec::new();
    let mut refused = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        match commit_line(line) {
            Some(commit) => read.push(commit),
            None => refused.push(format!(
                "out/{COMMITS} line {line:?} is no `<repo> <commit> <path>`"
            )),
        }
    }
    (read, refused)
}

pub fn git_dir(dir: &Path, path: &str) -> Result<PathBuf, String> {
    inside(&dir.join("work"), path)
}

fn repository(dir: &Path, path: &str) -> Result<PathBuf, String> {
    let at = git_dir(dir, path)?;
    let root = std::fs::canonicalize(dir).sentence()?;
    let git = std::fs::canonicalize(at.join(".git"))
        .map_err(|error| format!("{path} holds no git repository: {error}"))?;
    let held = git.starts_with(&root) && git.is_dir();
    if !held {
        return Err(format!("{path}'s repository lies outside the run's folder"));
    }
    let shared = std::fs::symlink_metadata(git.join("commondir")).is_ok();
    if shared {
        return Err(format!(
            "{path}'s repository shares another's objects (commondir)"
        ));
    }
    let objects = std::fs::canonicalize(git.join("objects"))
        .map_err(|error| format!("{path}'s repository holds no objects: {error}"))?;
    let kept = objects.starts_with(&root) && objects.is_dir();
    if !kept {
        return Err(format!("{path}'s objects lie outside the run's folder"));
    }
    let borrowed = std::fs::symlink_metadata(objects.join("info").join("alternates")).is_ok();
    if borrowed {
        return Err(format!(
            "{path}'s repository borrows objects from elsewhere (objects/info/alternates)"
        ));
    }
    if let Some(link) = linked(&objects)? {
        return Err(format!(
            "{path}'s objects hold a link, {}, which the machine never follows",
            link.display()
        ));
    }
    Ok(git)
}

fn linked(dir: &Path) -> Result<Option<PathBuf>, String> {
    for entry in std::fs::read_dir(dir).sentence()? {
        let entry = entry.sentence()?;
        let kind = entry.file_type().sentence()?;
        if kind.is_symlink() {
            return Ok(Some(entry.path()));
        }
        if kind.is_dir() {
            let found = linked(&entry.path())?;
            if found.is_some() {
                return Ok(found);
            }
        }
    }
    Ok(None)
}

pub fn packs(dir: &Path) -> (Vec<Packed>, Vec<String>) {
    let listed = dir.join("out").join(COMMITS);
    let plain = match std::fs::symlink_metadata(&listed) {
        Ok(meta) => meta.file_type().is_file(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), Vec::new());
        }
        Err(error) => {
            return (
                Vec::new(),
                vec![format!("out/{COMMITS} was not read: {error}")],
            );
        }
    };
    if !plain {
        let why = format!("out/{COMMITS} is no plain file, and the machine never follows a link");
        return (Vec::new(), vec![why]);
    }
    let text = match std::fs::read_to_string(&listed) {
        Ok(text) => text,
        Err(error) => {
            return (
                Vec::new(),
                vec![format!("out/{COMMITS} was not read: {error}")],
            );
        }
    };
    let (lines, mut refused) = commits(&text);
    let mut packs = Vec::new();
    for line in lines {
        match repository(dir, &line.path) {
            Ok(git) => packs.push(Packed {
                git,
                repo: line.repo,
                commit: line.commit,
            }),
            Err(why) => refused.push(format!("{} {}: {why}", line.repo, line.commit)),
        }
    }
    (packs, refused)
}

pub fn helper(root: &Path, run: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().sentence()?;
    let folder = root.join("bin");
    std::fs::create_dir_all(&folder).sentence()?;
    let link = folder.join(GIT_REMOTE);
    if std::fs::read_link(&link).is_ok_and(|held| held == exe) {
        return Ok(link);
    }
    let made = folder.join(format!("{GIT_REMOTE}.{run}"));
    std::os::unix::fs::symlink(&exe, &made).sentence()?;
    std::fs::rename(&made, &link).sentence()?;
    Ok(link)
}

pub fn mirrors(root: &Path) -> PathBuf {
    root.join(MIRRORS)
}

fn helped(helper: &Path) -> std::ffi::OsString {
    let held = std::env::var_os("PATH").unwrap_or_default();
    let folders =
        (helper.parent().map(Path::to_path_buf).into_iter()).chain(std::env::split_paths(&held));
    std::env::join_paths(folders).unwrap_or_default()
}

pub fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|found| found.is_file())
}

fn resolved(program: &str, toolchain: Option<&Path>) -> PathBuf {
    let named = program.contains('/');
    if named {
        return PathBuf::from(program);
    }
    let held = toolchain
        .map(|folder| folder.join("bin").join(program))
        .filter(|found| found.is_file());
    held.or_else(|| on_path(program))
        .unwrap_or_else(|| PathBuf::from(program))
}

fn toolchained(
    folder: Option<&Path>,
    dir: &Path,
    cache: &Path,
    remote: Option<&Path>,
    xcode: Option<&Path>,
) -> Result<Vec<(String, std::ffi::OsString)>, String> {
    let Some(folder) = folder else {
        return Ok(Vec::new());
    };
    let mut bins = vec![folder.join("bin")];
    bins.extend(xcode.map(Path::to_path_buf));
    bins.extend(["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from));
    let held = remote.and_then(Path::parent).map(Path::to_path_buf);
    bins.extend(held.filter(|folder| !bins.contains(folder)));
    let path = std::env::join_paths(bins).unwrap_or_default();
    let mut env = vec![
        ("PATH".to_owned(), path),
        ("TOOLCHAIN".to_owned(), folder.as_os_str().to_owned()),
    ];
    let named = folder.join("env");
    let text = match std::fs::read_to_string(&named) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{} is not read: {error}", named.display())),
    };
    let places = [
        ("${TOOLCHAIN}", folder.to_path_buf()),
        ("${WORK}", dir.join("work")),
        ("${OUT}", dir.join("out")),
        ("${TMPDIR}", dir.join("tmp")),
        ("${CACHE}", cache.to_path_buf()),
    ];
    let lines = text.lines().map(str::trim);
    for line in lines.filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| format!("{} line {line:?} is no NAME=VALUE", named.display()))?;
        let mut value = value.to_owned();
        for (mark, path) in &places {
            value = value.replace(mark, &path.to_string_lossy());
        }
        env.push((name.to_owned(), value.into()));
    }
    Ok(env)
}

fn parts(path: &str) -> Result<Vec<&std::ffi::OsStr>, String> {
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(format!("{path} reaches outside the run's work tree"));
            }
        }
    }
    Ok(parts)
}

pub fn inside(root: &Path, path: &str) -> Result<PathBuf, String> {
    Ok(parts(path)?
        .into_iter()
        .fold(root.to_path_buf(), |at, part| at.join(part)))
}

fn apart(inputs: &[Input]) -> Result<(), String> {
    let mut held = inputs
        .iter()
        .map(|input| Ok((parts(input.path())?, input.path())))
        .collect::<Result<Vec<_>, String>>()?;
    held.sort();
    let overlapping = held
        .windows(2)
        .find(|pair| pair[1].0.starts_with(&pair[0].0));
    match overlapping {
        Some([(_, outer), (_, inner)]) => Err(format!(
            "inputs {outer:?} and {inner:?} overlap: each input holds its own part of the work \
             tree, and no other input lies in or above it"
        )),
        _ => Ok(()),
    }
}

pub fn fresh(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    std::fs::create_dir_all(dir).sentence()
}

pub fn made(tree: &Path) -> Result<(), String> {
    for part in ["work", "out", "cache"] {
        std::fs::create_dir_all(tree.join(part)).sentence()?;
    }
    Ok(())
}

fn homed(dir: &Path, forge: &Forge, connect: &[u16]) -> Result<(), String> {
    let home = dir.join("tmp");
    std::fs::create_dir_all(&home).sentence()?;
    let Some(node) = reached(&forge.members, connect) else {
        return Ok(());
    };
    let config = format!("[duck \"{}\"]\n\tnode = {node}\n", forge.chain);
    std::fs::write(home.join(".gitconfig"), config).sentence()
}

fn reached(members: &[String], connect: &[u16]) -> Option<String> {
    let web = |scheme| match scheme {
        Scheme::Wss => Some("https"),
        Scheme::Ws => Some("http"),
        Scheme::Tcp | Scheme::Tls => None,
    };
    members
        .iter()
        .filter_map(|address| address.parse::<Endpoint>().ok())
        .filter(|endpoint| connect.contains(&endpoint.port))
        .find_map(|endpoint| {
            Some(format!(
                "{}://{}",
                web(endpoint.scheme)?,
                endpoint.authority()
            ))
        })
}

pub async fn start(
    machine: &Machine,
    dir: &Path,
    workload: &Workload,
    talk: &Talk,
    forge: &Forge,
    log: &Log,
    wrapping: Wrapping<'_>,
) -> Result<(Child, Kill), String> {
    homed(dir, forge, machine.connect.as_deref().unwrap_or_default())?;
    for input in &workload.inputs {
        let at = inside(&dir.join("work"), input.path())?;
        place(input, &at, talk, (forge, machine), log).await?;
    }
    launch(machine, dir, workload, log, wrapping)
}

pub async fn opened(dir: &Path) -> Result<Log, String> {
    let made = dir.to_path_buf();
    blocking(move || fresh(&made)).await?;
    Log::create(&dir.join("log")).sentence()
}

async fn place(
    input: &Input,
    at: &Path,
    talk: &Talk,
    (forge, machine): (&Forge, &Machine),
    log: &Log,
) -> Result<(), String> {
    match input {
        Input::Forge {
            repo,
            commit,
            pack,
            depth,
            target,
            ..
        } => {
            clone(
                at,
                (repo, commit),
                (*depth, target.as_ref()),
                pack,
                (forge, machine),
                talk,
                log,
            )
            .await
        }
        Input::Chunks { chunks, .. } => fetch_chunks(at, chunks, talk).await,
        Input::Blob { blob, .. } => fetch_blob(at, *blob, talk).await,
    }
}

enum Cloned {
    CheckedOut,
    Missing(String),
}

async fn clone(
    at: &Path,
    (repo, commit): (&str, &str),
    (depth, target): (Option<u32>, Option<&Target>),
    pack: &[BlobId],
    (forge, machine): (&Forge, &Machine),
    talk: &Talk,
    log: &Log,
) -> Result<(), String> {
    let url = format!("duck://{}/forge/{repo}", forge.chain);
    let node = format!("duck.{}.node={}", forge.chain, forge.node);
    let path = helped(&machine.helper);
    let mirror = inside(&machine.mirrors.join(&forge.chain), &format!("{repo}.git"))?;
    let outcome = cloned(
        at,
        (&url, &node, &path),
        (commit, depth),
        target,
        &mirror,
        log,
        repo,
    )
    .await?;
    let Cloned::Missing(missing) = outcome else {
        return Ok(());
    };
    if pack.is_empty() {
        return Err(format!(
            "{missing}, and the run was handed no pack to fill it"
        ));
    }
    let bytes = joined_chunks(pack, talk).await?;
    let held = at.with_extension("pack");
    let kept = held.clone();
    blocking(move || written(&kept, &bytes)).await?;
    let filled = filled(at, &held, log, repo).await;
    let _ = std::fs::remove_file(&held);
    filled?;
    git(checkout(at, commit), log, repo).await
}

async fn cloned(
    at: &Path,
    (url, node, path): (&str, &str, &std::ffi::OsStr),
    (commit, depth): (&str, Option<u32>),
    target: Option<&Target>,
    mirror: &Path,
    log: &Log,
    repo: &str,
) -> Result<Cloned, String> {
    let mut init = Command::new("git");
    init.args(["init", "--quiet"]).arg(at).stdin(Stdio::null());
    git(init, log, repo).await?;
    let mut origin = Command::new("git");
    origin
        .arg("-C")
        .arg(at)
        .args(["remote", "add", "origin", url])
        .stdin(Stdio::null());
    git(origin, log, repo).await?;
    let fetch = (url, node, path);
    let commit_fetched = wanted(at, fetch, (commit, depth), mirror, log, repo).await?;
    if let Some(target) = target {
        targeted(at, fetch, target, mirror, log, repo).await?;
    }
    let checked_out = match commit_fetched {
        Ok(()) => git(checkout(at, commit), log, repo).await,
        Err(missing) => Err(missing),
    };
    Ok(match checked_out {
        Ok(()) => Cloned::CheckedOut,
        Err(missing) => Cloned::Missing(missing),
    })
}

async fn wanted(
    at: &Path,
    (url, node, path): (&str, &str, &std::ffi::OsStr),
    (commit, depth): (&str, Option<u32>),
    mirror: &Path,
    log: &Log,
    repo: &str,
) -> Result<Result<(), String>, String> {
    match depth {
        None => mirrored(at, (url, node, path), commit, mirror, log, repo).await,
        Some(depth) => Ok(fetched(at, (node, path), commit, Some(depth), log, repo).await),
    }
}

async fn targeted(
    at: &Path,
    fetch: (&str, &str, &std::ffi::OsStr),
    target: &Target,
    mirror: &Path,
    log: &Log,
    repo: &str,
) -> Result<(), String> {
    let wants = (target.commit.as_str(), target.depth);
    let target_fetched = wanted(at, fetch, wants, mirror, log, repo).await?;
    target_fetched.map_err(|missing| {
        format!(
            "{missing}: the commit {} its target {} names",
            target.commit, target.branch
        )
    })?;
    git(branch_at_target(at, target), log, repo).await
}

fn branch_at_target(at: &Path, target: &Target) -> Command {
    let mut update = Command::new("git");
    update
        .arg("-C")
        .arg(at)
        .arg("update-ref")
        .arg(format!("refs/remotes/origin/{}", target.branch))
        .arg(&target.commit)
        .stdin(Stdio::null());
    update
}

async fn mirrored(
    at: &Path,
    (url, node, path): (&str, &str, &std::ffi::OsStr),
    commit: &str,
    mirror: &Path,
    log: &Log,
    repo: &str,
) -> Result<Result<(), String>, String> {
    let _lock = locked(mirror.with_extension("lock")).await?;
    mirror_made(mirror, url, log, repo).await?;
    if let Err(missing) = fetched(mirror, (node, path), commit, None, log, repo).await {
        return Ok(Err(missing));
    }
    named_last(mirror, commit, log, repo).await?;
    git(local_fetch(at, mirror.as_os_str(), commit), log, repo).await?;
    Ok(Ok(()))
}

async fn named_last(mirror: &Path, commit: &str, log: &Log, repo: &str) -> Result<(), String> {
    let held = refs_of(mirror, log, repo).await?;
    let others = held.iter().filter(|name| *name != LAST_FETCHED);
    let dropped = others.map(|name| format!("delete {name}\n"));
    let named = format!("update {LAST_FETCHED} {commit}\n");
    let updates: String = std::iter::once(named).chain(dropped).collect();
    let mut update = Command::new("git");
    update
        .arg("-C")
        .arg(mirror)
        .args(["update-ref", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(log.output().sentence()?)
        .stderr(log.output().sentence()?);
    let mut updating = update.spawn().sentence()?;
    let Some(mut input) = updating.stdin.take() else {
        return Err("git update-ref took no input".into());
    };
    input.write_all(updates.as_bytes()).await.sentence()?;
    drop(input);
    let status = updating.wait().await.sentence()?;
    if status.success() {
        return Ok(());
    }
    Err(format!("git failed on forge input {repo}: {status}"))
}

async fn refs_of(mirror: &Path, log: &Log, repo: &str) -> Result<Vec<String>, String> {
    let listed = Command::new("git")
        .arg("-C")
        .arg(mirror)
        .args(["for-each-ref", "--format=%(refname)"])
        .stdin(Stdio::null())
        .output()
        .await
        .sentence()?;
    log.write(&listed.stderr).sentence()?;
    if !listed.status.success() {
        return Err(format!(
            "git failed on forge input {repo}: {}",
            listed.status
        ));
    }
    let names = String::from_utf8_lossy(&listed.stdout);
    Ok(names.lines().map(str::to_owned).collect())
}

async fn locked(lock: PathBuf) -> Result<File, String> {
    blocking(move || {
        if let Some(folder) = lock.parent() {
            std::fs::create_dir_all(folder).sentence()?;
        }
        let file = File::create(&lock).sentence()?;
        file.lock().sentence()?;
        Ok(file)
    })
    .await
}

async fn mirror_made(mirror: &Path, url: &str, log: &Log, repo: &str) -> Result<(), String> {
    let mut init = Command::new("git");
    init.args(["init", "--bare", "--quiet"])
        .arg(mirror)
        .stdin(Stdio::null());
    git(init, log, repo).await?;
    let settings = [
        ("remote.origin.url", url),
        ("uploadpack.allowAnySHA1InWant", "true"),
    ];
    for (key, value) in settings {
        let mut set = Command::new("git");
        set.arg("-C")
            .arg(mirror)
            .args(["config", key, value])
            .stdin(Stdio::null());
        git(set, log, repo).await?;
    }
    Ok(())
}

fn local_fetch(at: &Path, mirror: &std::ffi::OsStr, wanted: &str) -> Command {
    let mut fetch = Command::new("git");
    fetch
        .arg("-C")
        .arg(at)
        .args(["fetch", "--quiet", "--no-tags"])
        .arg(mirror)
        .arg(wanted)
        .stdin(Stdio::null());
    fetch
}

async fn fetched(
    at: &Path,
    (node, path): (&str, &std::ffi::OsStr),
    wanted: &str,
    depth: Option<u32>,
    log: &Log,
    repo: &str,
) -> Result<(), String> {
    let mut pause = CUT_FIRST;
    loop {
        let mut fetch = Command::new("git");
        fetch
            .arg("-C")
            .arg(at)
            .args(["-c", node, "fetch", "--quiet", "--no-tags"])
            .args(depth.map(|depth| format!("--depth={depth}")))
            .args(["origin", wanted])
            .env("PATH", path)
            .stdin(Stdio::null())
            .stdout(log.output().sentence()?)
            .stderr(Stdio::piped());
        let ran = fetch.output().await.sentence()?;
        log.write(&ran.stderr).sentence()?;
        if ran.status.success() {
            return Ok(());
        }
        let failed = format!("git failed on forge input {repo}: {}", ran.status);
        if !cut(&String::from_utf8_lossy(&ran.stderr)) {
            return Err(failed);
        }
        tracing::warn!(
            target: super::TARGET,
            event = "machine_input_cut",
            repo,
            wanted,
            pause_ms = pause.as_millis() as u64,
            "the node cut the fetch of a forge input; the machine fetches it again"
        );
        tokio::time::sleep(pause).await;
        pause = (pause * 2).min(CUT_LAST);
    }
}

fn cut(said: &str) -> bool {
    CUT_SIGNS.iter().any(|sign| said.contains(sign))
}

fn checkout(at: &Path, commit: &str) -> Command {
    let mut checkout = Command::new("git");
    checkout
        .arg("-C")
        .arg(at)
        .args([
            "-c",
            "advice.detachedHead=false",
            "checkout",
            "--quiet",
            commit,
        ])
        .stdin(Stdio::null());
    checkout
}

async fn filled(at: &Path, pack: &Path, log: &Log, repo: &str) -> Result<(), String> {
    let mut index = Command::new("git");
    index
        .arg("-C")
        .arg(at)
        .args(["index-pack", "--stdin", "--fix-thin"])
        .stdin(File::open(pack).sentence()?);
    git(index, log, repo).await
}

async fn git(mut command: Command, log: &Log, repo: &str) -> Result<(), String> {
    command
        .stdout(log.output().sentence()?)
        .stderr(log.output().sentence()?);
    let status = command.status().await.sentence()?;
    if status.success() {
        return Ok(());
    }
    Err(format!("git failed on forge input {repo}: {status}"))
}

async fn fetch_chunks(at: &Path, chunks: &[BlobId], talk: &Talk) -> Result<(), String> {
    let bytes = joined_chunks(chunks, talk).await?;
    let at = at.to_path_buf();
    blocking(move || written(&at, &bytes)).await
}

async fn joined_chunks(chunks: &[BlobId], talk: &Talk) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    for id in chunks {
        let framed = (talk.client.blob(*id).await.sentence()?)
            .ok_or_else(|| format!("the node holds no blob {}", super::blob_text(id)))?;
        let (_, body) = blob::parse(&framed)
            .ok_or_else(|| format!("blob {} is not framed", super::blob_text(id)))?;
        bytes.extend_from_slice(body);
    }
    Ok(bytes)
}

async fn fetch_blob(at: &Path, id: BlobId, talk: &Talk) -> Result<(), String> {
    let framed = talk
        .client
        .blob(id)
        .await
        .sentence()?
        .ok_or_else(|| format!("the node holds no blob {}", super::blob_text(&id)))?;
    let at = at.to_path_buf();
    blocking(move || {
        let (_, body) = blob::parse(&framed)
            .ok_or_else(|| format!("blob {} is not framed", super::blob_text(&id)))?;
        written(&at, body)
    })
    .await
}

pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| format!("the machine's disk work was lost: {error}"))?
}

fn written(at: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent).sentence()?;
    }
    std::fs::write(at, bytes).sentence()
}

pub enum Wrapping<'a> {
    Bubblewrap {
        bwrap: &'a Path,
        cache: Option<&'a Path>,
        net: Option<(&'a Path, &'a str)>,
        cgroup: &'a Path,
    },
    Bare {
        cache: Option<&'a Path>,
    },
}

impl Wrapping<'_> {
    pub(super) fn seen_at(&self, dir: &Path) -> PathBuf {
        match self {
            Wrapping::Bubblewrap { .. } => PathBuf::from(SEEN),
            Wrapping::Bare { .. } => dir.to_path_buf(),
        }
    }

    pub(super) fn cache_at(&self, dir: &Path) -> PathBuf {
        match self {
            Wrapping::Bubblewrap { .. } => self.seen_at(dir).join("cache"),
            Wrapping::Bare { cache: Some(cache) } => cache.to_path_buf(),
            Wrapping::Bare { cache: None } => dir.join("cache"),
        }
    }
}

pub fn log_end(log: &Path) -> std::io::Result<(u64, Vec<u8>)> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = File::open(log)?;
    let size = file.metadata()?.len();
    let from = size.saturating_sub(super::decide::TAIL_BYTES);
    file.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    file.take(super::decide::TAIL_BYTES).read_to_end(&mut end)?;
    Ok((size, end))
}

struct Prepared {
    rules: sandbox::Rules,
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, std::ffi::OsString)>,
    cwd: PathBuf,
}

pub fn launch(
    machine: &Machine,
    dir: &Path,
    workload: &Workload,
    log: &Log,
    wrapping: Wrapping<'_>,
) -> Result<(Child, Kill), String> {
    let at = wrapping.seen_at(dir);
    let cache = wrapping.cache_at(dir);
    let prepared = prepared(machine, dir, &at, &cache, workload)?;
    let Prepared {
        rules,
        program,
        args,
        env,
        cwd,
    } = prepared;
    let command = match wrapping {
        Wrapping::Bubblewrap {
            bwrap,
            cache: lent,
            net,
            cgroup,
        } => {
            let env_file = dir.join("env");
            wrap::env_file(&env_file, &env)?;
            let resolv = dir.join("resolv.conf");
            let net = match net {
                Some((pasta, text)) => {
                    std::fs::write(&resolv, text).sentence()?;
                    let owner = std::fs::metadata(dir).sentence()?;
                    Some(wrap::Net {
                        pasta,
                        resolv: &resolv,
                        uid: std::os::unix::fs::MetadataExt::uid(&owner),
                        gid: std::os::unix::fs::MetadataExt::gid(&owner),
                    })
                }
                None => None,
            };
            let mounts = wrap::Mounts {
                dir,
                at: &at,
                cache: lent,
                net,
            };
            let wrapped = wrap::wrapped(bwrap, &rules, &mounts, &cwd, &env_file, &program, &args)?;
            wrap::entering(cgroup, wrapped)?
        }
        Wrapping::Bare { .. } => {
            let confined = wrap::inner(&rules, &program, &args)?;
            let trees = match cache.starts_with(&at) {
                true => vec![at.as_path()],
                false => vec![at.as_path(), cache.as_path()],
            };
            let mut command = super::group::as_user(confined, env, &trees, machine.runs_as)?;
            command.current_dir(&cwd);
            command
        }
    };
    let started = command.get_program().to_string_lossy().into_owned();
    let mut command = Command::from(command);
    command
        .stdin(Stdio::null())
        .stdout(log.output().sentence()?)
        .stderr(log.output().sentence()?);
    super::group::own_group(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("{started} does not start: {error}"))?;
    let kill = super::group::stopping(&mut child)?;
    Ok((child, kill))
}

fn prepared(
    machine: &Machine,
    dir: &Path,
    at: &Path,
    cache: &Path,
    workload: &Workload,
) -> Result<Prepared, String> {
    let worked = |root: &Path| match &workload.workdir {
        Some(path) => inside(&root.join("work"), path),
        None => Ok(root.join("work")),
    };
    std::fs::create_dir_all(worked(dir)?).sentence()?;
    std::fs::create_dir_all(dir.join("tmp")).sentence()?;
    let cwd = worked(at)?;
    let tmp = at.join("tmp");
    let toolchain = match &workload.toolchain {
        Some(named) => Some(
            machine
                .toolchains
                .get(named)
                .ok_or_else(|| format!("this machine holds no toolchain {named}"))?
                .clone(),
        ),
        None => None,
    };
    let xcode = machine.xcode.as_ref();
    let bin = xcode.map(|xcode| xcode.bin.as_path());
    let mut env = toolchained(toolchain.as_deref(), at, cache, Some(&machine.helper), bin)?;
    let (program, args) = workload
        .command
        .split_first()
        .ok_or("the workload names no command")?;
    env.push(("HOME".into(), tmp.clone().into_os_string()));
    env.push(("TMPDIR".into(), tmp.into_os_string()));
    env.push(("RES_OPTIONS".into(), "use-vc".into()));
    if let Some(xcode) = xcode {
        env.push(("DEVELOPER_DIR".into(), xcode.developer.clone().into()));
        env.push(("SDKROOT".into(), xcode.sdk.clone().into()));
    }
    let asked = workload.env.iter();
    env.extend(asked.map(|(name, value)| (name.clone(), value.into())));
    env.push(("OUT".into(), at.join("out").into_os_string()));
    env.push(("WORK".into(), at.join("work").into_os_string()));
    env.push(("CACHE".into(), cache.as_os_str().to_owned()));
    Ok(Prepared {
        rules: rules(at, cache, machine, toolchain.as_deref()),
        program: resolved(program, toolchain.as_deref()),
        args: args.to_vec(),
        env,
        cwd,
    })
}

const USER_FOLDERS: &str = "/private/var/folders";

fn own_folders(system: super::System) -> Option<PathBuf> {
    (system == super::System::Mac).then(|| PathBuf::from(USER_FOLDERS))
}

fn rules(dir: &Path, cache: &Path, machine: &Machine, toolchain: Option<&Path>) -> sandbox::Rules {
    let mut read = machine.read.clone();
    read.extend(toolchain.map(Path::to_path_buf));
    read.push(machine.helper.clone());
    read.extend(std::fs::canonicalize(&machine.helper).ok());
    read.extend(READ_DEVICES.iter().map(PathBuf::from));
    read.extend(own_folders(super::System::THIS));
    let parts = ["work", "out", "tmp"];
    let mut write: Vec<PathBuf> = parts.iter().map(|part| dir.join(part)).collect();
    write.push(cache.to_path_buf());
    write.extend(own_folders(super::System::THIS));
    let devices = WRITE_DEVICES.iter().map(PathBuf::from);
    write.extend(devices.filter(|device| device.exists()));
    let connect = machine.connect.clone().unwrap_or_default();
    sandbox::Rules {
        read,
        write,
        net: sandbox::Net::Ports {
            connect,
            peers: Vec::new(),
            listen: false,
        },
    }
}

enum Waited {
    Exited(std::io::Result<std::process::ExitStatus>),
    Stopped(Ending),
}

pub async fn wait(mut child: Child, kill: Kill, stop: oneshot::Receiver<Ending>) -> (End, Ending) {
    let group = kill.group();
    let waited = tokio::select! {
        status = child.wait() => Waited::Exited(status),
        ending = stop => Waited::Stopped(ending.unwrap_or(Ending::Dropped)),
    };
    let (status, ending) = match waited {
        Waited::Exited(status) => (status, Ending::Running),
        Waited::Stopped(ending) => {
            killed(kill, &mut child).await;
            (child.wait().await, ending)
        }
    };
    cleared(group).await;
    let end = match status {
        Ok(status) => status.code().map_or(End::Signalled, End::Exited),
        Err(error) => End::Unwaited(error.to_string()),
    };
    (end, ending)
}

async fn killed(kill: Kill, child: &mut Child) {
    match kill {
        Kill::Group(pid) => {
            let ended = pid.is_some_and(|pid| super::group::kill_group(pid).is_ok());
            if !ended {
                let _ = child.start_kill();
            }
        }
        Kill::Stdin(pipe) => drop(pipe),
    }
}

async fn cleared(group: Option<u32>) {
    if let Some(pid) = group {
        let _ = super::group::kill_group(pid);
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::out;
    use super::*;

    const AB: &str = "abababababababababababababababababababab";
    const CD: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
    #[cfg(not(target_os = "macos"))]
    use crate::placed::compute::decide::{Outcome, ended};
    #[cfg(not(target_os = "macos"))]
    use crate::placed::compute::log::unstamped;
    use serde_json::json;

    #[test]
    fn a_kept_kind_puts_out_as_blobs_of_that_kind_and_blobs_alone_puts_them_as_output() {
        let kept = |keep: Value| {
            Workload::read(&json!({"command": ["x"], "keep": keep})).map(|read| read.outputs)
        };
        let blobs = |kind: &str| {
            Ok(Outputs::Blobs {
                kind: kind.to_owned(),
            })
        };
        let program = json!({"to": "/a", "kind": "program"});
        let both = json!({"to": "/a", "outputs": "blobs", "kind": "program"});
        let files = json!({"to": "/a", "outputs": "files"});
        assert_eq!(kept(json!({"to": "/a", "outputs": "blobs"})), blobs(OUTPUT));
        assert_eq!(kept(program), blobs("program"));
        assert_eq!(kept(both), blobs("program"));
        assert_eq!(kept(files), Ok(Outputs::Files));
        let clash = json!({"to": "/a", "outputs": "files", "kind": "program"});
        assert!(kept(clash).unwrap_err().contains("outputs files"));
        let spaced = json!({"to": "/a", "kind": "two words"});
        assert!(kept(spaced).unwrap_err().contains("one non-empty word"));
    }

    #[test]
    fn a_run_names_its_cache_line_or_keeps_its_requesters_own() {
        let named = serde_json::json!({
            "command": ["true"],
            "keep": {"to": "/shared/x"},
            "cache": {"line": "core refs/heads/dev", "writes": false},
        });
        let line = Caching::Line {
            name: "core refs/heads/dev".into(),
            writes: false,
        };
        assert_eq!(Workload::read(&named).unwrap().caching, line);
        let unnamed = serde_json::json!({"command": ["true"], "keep": {"to": "/shared/x"}});
        let own = Workload::read(&unnamed).unwrap().caching;
        assert_eq!(own, Caching::Requesters);
        let unwritten = serde_json::json!({
            "command": ["true"],
            "keep": {"to": "/shared/x"},
            "cache": {"line": "core refs/heads/dev"},
        });
        assert!(Workload::read(&unwritten).unwrap_err().contains("writes"));
    }

    pub(in crate::placed::compute) fn workload(command: &[&str]) -> Workload {
        Workload {
            toolchain: None,
            command: command.iter().map(|part| part.to_string()).collect(),
            env: vec![("GREETING".into(), "hi".into())],
            workdir: None,
            inputs: Vec::new(),
            keep: "/shared/x".into(),
            outputs: Outputs::Files,
            hold: false,
            label: None,
            caching: Caching::Requesters,
        }
    }

    fn opened(dir: &Path) -> Log {
        fresh(dir).unwrap();
        made(dir).unwrap();
        Log::create(&dir.join("log")).unwrap()
    }

    fn shell_machine(root: &Path) -> Machine {
        let system = ["/usr", "/bin", "/lib", "/lib64", "/etc"];
        let read = system
            .iter()
            .map(PathBuf::from)
            .filter(|path| path.exists())
            .collect();
        Machine {
            read,
            connect: None,
            toolchains: BTreeMap::new(),
            helper: helper(root, "0-0").unwrap(),
            mirrors: mirrors(root),
            xcode: None,
            runs_as: super::super::group::RunsAs::Halo,
        }
    }

    #[cfg(not(target_os = "macos"))]
    async fn started(launched: Result<(Child, Kill), String>) -> Option<(Child, Kill)> {
        match (launched, sandbox::backend()) {
            (Ok(started), Ok(_)) => Some(started),
            (Err(refused), Err(below)) => {
                assert!(refused.contains(&below.to_string()), "{refused}");
                None
            }
            (Err(refused), Ok(backend)) => {
                panic!("a shell run does not start under {backend}: {refused}")
            }
            (Ok(_), Err(below)) => panic!("a shell run started unconfined where {below}"),
        }
    }

    #[test]
    fn a_wrapped_run_sees_one_short_path_whatever_its_name_or_host_and_its_folders_are_made_on_the_host()
     {
        let root = tempfile::tempdir().unwrap();
        let wrapping = Wrapping::Bubblewrap {
            bwrap: Path::new("/usr/bin/bwrap"),
            cache: None,
            net: None,
            cgroup: Path::new("/c/runs/cgroup.procs"),
        };
        let mut shell = workload(&["true"]);
        shell.workdir = Some("app".into());
        let seen: Vec<_> = ["r-1", "r-2"]
            .iter()
            .map(|name| {
                let dir = root.path().join("m").join(name);
                let at = wrapping.seen_at(&dir);
                let cache = wrapping.cache_at(&dir);
                let made =
                    prepared(&shell_machine(root.path()), &dir, &at, &cache, &shell).unwrap();
                assert!(dir.join("work/app").is_dir() && dir.join("tmp").is_dir());
                (made.cwd, made.env, made.rules.write)
            })
            .collect();
        assert_eq!(seen[0], seen[1]);
        let at = Path::new(SEEN);
        assert_eq!(seen[0].0, at.join("work/app"));
        let cache = ("CACHE".to_owned(), at.join("cache").into_os_string());
        assert!(seen[0].1.contains(&cache), "{:?}", seen[0].1);
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn a_runs_git_names_as_its_node_a_member_the_runs_connect_list_reaches() {
        let forge = Forge {
            chain: "pond-0a1b2c3d".into(),
            node: "http://127.0.0.1:9180".into(),
            members: vec!["ws://10.0.0.1:9000".into(), "wss://pond.test:443".into()],
        };
        let root = tempfile::tempdir().unwrap();
        let unreached = root.path().join("1-0");
        homed(&unreached, &forge, &[]).unwrap();
        assert!(!unreached.join("tmp/.gitconfig").exists());
        let dir = root.path().join("1-1");
        let log = opened(&dir);
        homed(&dir, &forge, &[443]).unwrap();
        let asked = workload(&["git", "config", "--get", "duck.pond-0a1b2c3d.node"]);
        let launched = launch(
            &shell_machine(root.path()),
            &dir,
            &asked,
            &log,
            Wrapping::Bare { cache: None },
        );
        let Some((child, kill)) = started(launched).await else {
            return;
        };
        let (_kept, stop) = oneshot::channel();
        let (end, _) = wait(child, kill, stop).await;
        log.closed().await.unwrap();
        let logged = unstamped(&std::fs::read_to_string(dir.join("log")).unwrap());
        assert_eq!(
            (end, logged.as_str()),
            (End::Exited(0), "https://pond.test:443\n")
        );
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn a_shell_run_sees_only_its_own_environment_and_ends_as_its_command_exits() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("1-1");
        let log = opened(&dir);
        let script = "echo \"$GREETING\"; echo \"home=$HOME cargo=$CARGO_MANIFEST_DIR\"; \
                      echo made > \"$OUT/x\"; exit 3";
        let shell = workload(&["sh", "-c", script]);
        let launched = launch(
            &shell_machine(root.path()),
            &dir,
            &shell,
            &log,
            Wrapping::Bare { cache: None },
        );
        let Some((child, kill)) = started(launched).await else {
            return;
        };
        let (_kept, stop) = oneshot::channel();
        let (end, ending) = wait(child, kill, stop).await;
        assert_eq!((end.clone(), ending), (End::Exited(3), Ending::Running));
        assert_eq!(ended(&end, ending).0, Outcome::Failed);
        log.closed().await.unwrap();
        let logged = unstamped(&std::fs::read_to_string(dir.join("log")).unwrap());
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines[0], "hi");
        let home = format!("home={} cargo=", dir.join("tmp").display());
        assert_eq!(lines[1], home, "a run's home is its own tmp: {logged}");
        assert_eq!(
            std::fs::read_to_string(dir.join("out/x")).unwrap(),
            "made\n"
        );
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.join("out/x"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "a run writes under umask 077");
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn a_stopped_shell_run_ends_with_its_whole_group_and_reads_as_cancelled() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("2-1");
        let log = opened(&dir);
        let script = "tail -f /dev/null & wait";
        let shell = workload(&["sh", "-c", script]);
        let launched = launch(
            &shell_machine(root.path()),
            &dir,
            &shell,
            &log,
            Wrapping::Bare { cache: None },
        );
        let Some((child, kill)) = started(launched).await else {
            return;
        };
        let (stopper, stop) = oneshot::channel();
        stopper.send(Ending::Stopped).unwrap();
        let (end, ending) = wait(child, kill, stop).await;
        assert_eq!((end.clone(), ending), (End::Signalled, Ending::Stopped));
        assert_eq!(ended(&end, ending).0, Outcome::Cancelled);
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn a_run_whose_stopper_goes_away_is_stopped_as_dropped() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("3-1");
        let log = opened(&dir);
        let shell = workload(&["sh", "-c", "tail -f /dev/null & wait"]);
        let launched = launch(
            &shell_machine(root.path()),
            &dir,
            &shell,
            &log,
            Wrapping::Bare { cache: None },
        );
        let Some((child, kill)) = started(launched).await else {
            return;
        };
        let (stopper, stop) = oneshot::channel::<Ending>();
        drop(stopper);
        let (end, ending) = wait(child, kill, stop).await;
        assert_eq!((end, ending), (End::Signalled, Ending::Dropped));
    }

    #[cfg(not(target_os = "macos"))]
    #[tokio::test]
    async fn a_shell_run_reads_no_key_and_no_other_run_and_signals_no_machine() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("machine.key"), "the machine's key").unwrap();
        let other = root.path().join("work").join("m").join("1-1");
        fresh(&other).unwrap();
        made(&other).unwrap();
        std::fs::write(other.join("out").join("result"), "another run's output").unwrap();
        let dir = root.path().join("work").join("m").join("2-1");
        let log = opened(&dir);
        let script = "cat \"$KEY\"; cat \"$THEIRS/out/result\"; \
                      echo planted > \"$THEIRS/work/planted\"; kill -0 \"$MACHINE\"; echo ran";
        let mut shell = workload(&["sh", "-c", script]);
        shell.env = vec![
            (
                "KEY".into(),
                workspace.join("machine.key").display().to_string(),
            ),
            ("THEIRS".into(), other.display().to_string()),
            ("MACHINE".into(), std::process::id().to_string()),
        ];
        let launched = launch(
            &shell_machine(root.path()),
            &dir,
            &shell,
            &log,
            Wrapping::Bare { cache: None },
        );
        let Some((child, kill)) = started(launched).await else {
            return;
        };
        let (_kept, stop) = oneshot::channel();
        let (end, _) = wait(child, kill, stop).await;
        log.closed().await.unwrap();
        let logged = unstamped(&std::fs::read_to_string(dir.join("log")).unwrap());
        assert!(!logged.contains("the machine's key"), "{logged}");
        assert!(!logged.contains("another run's output"), "{logged}");
        assert_eq!(logged.matches("Permission denied").count(), 3, "{logged}");
        assert!(logged.contains("Operation not permitted"), "{logged}");
        assert!(logged.ends_with("ran\n"), "{logged}");
        assert_eq!(end, End::Exited(0));
        assert!(!other.join("work").join("planted").exists());
    }

    #[test]
    fn an_input_lands_inside_the_work_tree_and_never_above_it() {
        let root = Path::new("/w");
        assert_eq!(inside(root, "/src/a").unwrap(), Path::new("/w/src/a"));
        assert_eq!(inside(root, "out").unwrap(), Path::new("/w/out"));
        assert!(inside(root, "/src/../../key").is_err());
    }

    #[test]
    fn inputs_whose_paths_lie_in_or_above_one_another_are_refused_naming_both_in_either_order() {
        let blob = json!({"sha256": "ab".repeat(32)});
        let forge = json!({"repo": "core", "commit": AB});
        let read = |inputs: Value| {
            Workload::read(&json!({"command": ["x"], "keep": {"to": "/a"}, "inputs": inputs}))
        };
        let config_under_checkout = json!([
            {"path": "x/.git/config", "blob": blob},
            {"path": "x", "forge": forge},
        ]);
        let refused = read(config_under_checkout).unwrap_err();
        let named = refused.contains("\"x\"") && refused.contains("\"x/.git/config\"");
        assert!(named, "{refused}");
        let file_through_checkout = json!([
            {"path": "/x", "forge": forge},
            {"path": "./x/l/f", "blob": blob},
        ]);
        let refused = read(file_through_checkout).unwrap_err();
        let named = refused.contains("\"/x\"") && refused.contains("\"./x/l/f\"");
        assert!(named, "{refused}");
        let same = json!([{"path": "x", "forge": forge}, {"path": "x/", "blob": blob}]);
        assert!(read(same).is_err());
        let whole = json!([{"path": "/", "forge": forge}, {"path": "y", "blob": blob}]);
        assert!(read(whole).is_err());
        let apart = json!([
            {"path": "x", "forge": forge},
            {"path": "x.pack", "blob": blob},
            {"path": "xy/f", "blob": blob},
            {"path": "y/f", "blob": blob},
            {"path": "y/g", "blob": blob},
        ]);
        assert!(read(apart).is_ok());
    }

    #[test]
    fn a_runs_commits_list_reads_each_line_and_names_each_it_refuses() {
        let commit = "ab".repeat(20);
        let text = format!(
            "core {commit} /src\n\napp nothex /src\n../x {commit} /src\ncore {commit} relative\n"
        );
        let (read, refused) = commits(&text);
        assert_eq!(
            read,
            [Commit {
                repo: "core".into(),
                commit: commit.clone(),
                path: "/src".into(),
            }]
        );
        assert_eq!(refused.len(), 3, "{refused:?}");
    }

    #[test]
    fn a_commits_path_lies_in_the_runs_work_tree() {
        let dir = Path::new("/w/1-1");
        assert_eq!(git_dir(dir, "/src").unwrap(), Path::new("/w/1-1/work/src"));
        assert!(git_dir(dir, "/src/../../etc").is_err());
    }

    #[test]
    fn a_run_reads_as_the_pods_shape_and_is_refused_a_toolchain_the_machine_lacks() {
        let asked = json!({
            "toolchain": "rust-1.92",
            "command": ["cargo", "test"],
            "env": {"CARGO_TERM_COLOR": "never"},
            "inputs": [
                {"path": "/src", "forge": {"repo": "core", "commit": AB}},
                {"path": "/in/a", "chunks": [{"sha256": "00".repeat(32)}]},
            ],
            "keep": {"to": "/shared/jobs/J-1/runs/r1"},
        });
        let read = Workload::read(&asked).unwrap();
        assert_eq!(read.toolchain.as_deref(), Some("rust-1.92"));
        assert_eq!(
            read.env,
            [("CARGO_TERM_COLOR".to_owned(), "never".to_owned())]
        );
        assert_eq!(
            (read.keep.as_str(), &read.outputs),
            ("/shared/jobs/J-1/runs/r1", &Outputs::Files)
        );
        let neither = json!({"command": ["x"], "keep": {"to": "/a", "outputs": "both"}});
        assert!(Workload::read(&neither).unwrap_err().contains("neither"));
        assert!(matches!(read.inputs[0], Input::Forge { .. }));
        assert!(matches!(&read.inputs[1], Input::Chunks { chunks, .. } if chunks.len() == 1));
        let two = json!({
            "command": ["x"],
            "keep": {"to": "/a"},
            "inputs": [{"path": "/a", "blob": {"sha256": "00"}, "chunks": []}],
        });
        assert!(Workload::read(&two).unwrap_err().contains("exactly one"));
        let unkept = Workload::read(&json!({"command": ["x"]})).unwrap_err();
        assert!(unkept.contains("keep.to"), "{unkept}");
        let mut held = BTreeMap::new();
        held.insert(
            "rust-1.91".to_owned(),
            PathBuf::from("/opt/toolchains/rust-1.91"),
        );
        let refused = refuses(&read, &held).unwrap();
        assert!(refused.contains("no toolchain rust-1.92"), "{refused}");
        held.insert(
            "rust-1.92".to_owned(),
            PathBuf::from("/opt/toolchains/rust-1.92"),
        );
        assert_eq!(refuses(&read, &held), None);
    }

    #[test]
    fn a_toolchain_puts_its_bin_first_and_its_programs_are_found_there() {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("cargo"), "").unwrap();
        assert_eq!(resolved("cargo", Some(root.path())), bin.join("cargo"));
        assert_eq!(
            resolved("/x/cargo", Some(root.path())),
            Path::new("/x/cargo")
        );
        let dir = Path::new("/w/1-1");
        let cache = dir.join("cache");
        let env = toolchained(Some(root.path()), dir, &cache, None, None).unwrap();
        let path: Vec<PathBuf> = std::env::split_paths(&env[0].1).collect();
        assert_eq!((env[0].0.as_str(), path[0].clone()), ("PATH", bin));
        assert_eq!(
            path[1],
            Path::new("/usr/local/bin"),
            "what the host installs itself is found"
        );
        assert!(
            toolchained(None, dir, &cache, None, None)
                .unwrap()
                .is_empty()
        );
        let lines = "# rustup\nRUSTUP_HOME=${TOOLCHAIN}/rustup\n\nCARGO_HOME=${TMPDIR}/cargo\n";
        std::fs::write(root.path().join("env"), lines).unwrap();
        let env = toolchained(Some(root.path()), dir, &cache, None, None).unwrap();
        let named: Vec<(&str, String)> = env[2..]
            .iter()
            .map(|(name, value)| (name.as_str(), value.to_string_lossy().into_owned()))
            .collect();
        let rustup = format!("{}/rustup", root.path().display());
        assert_eq!(
            named,
            [
                ("RUSTUP_HOME", rustup),
                ("CARGO_HOME", "/w/1-1/tmp/cargo".to_owned())
            ]
        );
        std::fs::write(root.path().join("env"), "NOEQUALS\n").unwrap();
        let refused = toolchained(Some(root.path()), dir, &cache, None, None).unwrap_err();
        assert!(refused.contains("no NAME=VALUE"), "{refused}");
    }

    #[test]
    fn a_toolchains_env_names_the_cache_the_run_is_handed_where_the_host_lends_it_apart() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("toolchain");
        std::fs::create_dir_all(&folder).unwrap();
        let lines = "CARGO_HOME=${CACHE}/cargo\nCARGO_TARGET_DIR=${CACHE}/target\n";
        std::fs::write(folder.join("env"), lines).unwrap();
        let machine = Machine {
            toolchains: BTreeMap::from([("rust".to_owned(), folder)]),
            ..shell_machine(root.path())
        };
        let mut asked = workload(&["cargo"]);
        asked.toolchain = Some("rust".into());
        let dir = root.path().join("runs").join("1-1");
        let lent = root.path().join("cache").join("1-1").join("upper");
        let ran = prepared(&machine, &dir, &dir, &lent, &asked).unwrap();
        let named = |name: &str| {
            let found = ran.env.iter().rev().find(|(named, _)| named == name);
            found.map(|(_, value)| PathBuf::from(value))
        };
        assert_eq!(named("CACHE"), Some(lent.clone()));
        assert_eq!(named("CARGO_HOME"), Some(lent.join("cargo")));
        assert_eq!(named("CARGO_TARGET_DIR"), Some(lent.join("target")));
        assert!(ran.rules.write.contains(&lent), "{:?}", ran.rules.write);
    }

    #[test]
    fn a_machine_that_found_xcode_hands_each_run_its_tools_next_and_its_sdk() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("toolchain");
        let developer = PathBuf::from("/X/Developer");
        let xcode = super::super::ready::Xcode {
            sdk: developer.join("SDKs/MacOSX.sdk"),
            bin: developer.join("usr/bin"),
            developer,
        };
        let dir = Path::new("/w/1-1");
        let env = toolchained(
            Some(&folder),
            dir,
            &dir.join("cache"),
            None,
            Some(&xcode.bin),
        )
        .unwrap();
        let path: Vec<PathBuf> = std::env::split_paths(&env[0].1).collect();
        assert_eq!(
            path[..3],
            [
                folder.join("bin"),
                xcode.bin.clone(),
                "/usr/local/bin".into()
            ]
        );
        let machine = Machine {
            xcode: Some(xcode.clone()),
            ..shell_machine(root.path())
        };
        let dir = root.path().join("runs").join("1-1");
        let cache = dir.join("cache");
        let mut asked = workload(&["cc"]);
        let ran = prepared(&machine, &dir, &dir, &cache, &asked).unwrap();
        let named = |env: &[(String, std::ffi::OsString)], name: &str| {
            let found = env.iter().rev().find(|(named, _)| named == name);
            found.map(|(_, value)| PathBuf::from(value))
        };
        assert_eq!(
            named(&ran.env, "DEVELOPER_DIR"),
            Some(xcode.developer.clone())
        );
        assert_eq!(named(&ran.env, "SDKROOT"), Some(xcode.sdk.clone()));
        asked.env.push(("SDKROOT".into(), "/own".into()));
        let ran = prepared(&machine, &dir, &dir, &cache, &asked).unwrap();
        assert_eq!(
            named(&ran.env, "SDKROOT"),
            Some("/own".into()),
            "the workload's own wins"
        );
        let bare = prepared(&shell_machine(root.path()), &dir, &dir, &cache, &asked).unwrap();
        assert_eq!(named(&bare.env, "DEVELOPER_DIR"), None);
    }

    #[test]
    fn the_node_keeps_a_git_remote_duck_that_runs_its_own_executable() {
        let root = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let link = helper(root.path(), "1-1").unwrap();
        assert_eq!(link, root.path().join("bin").join(GIT_REMOTE));
        assert_eq!(std::fs::read_link(&link).unwrap(), exe);
        assert_eq!(helper(root.path(), "1-2").unwrap(), link);
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("/elsewhere", &link).unwrap();
        helper(root.path(), "1-3").unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), exe);
        let path = helped(&link);
        assert_eq!(
            std::env::split_paths(&path).next(),
            Some(root.path().join("bin")),
            "the node's own git finds the helper first"
        );
        let names: Vec<_> = std::fs::read_dir(root.path().join("bin"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(GIT_REMOTE)]);
    }

    #[test]
    fn a_run_finds_the_git_remote_duck_the_machine_clones_with_and_reads_that_file_alone() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("toolchain");
        let home = root.path().join("home").join("bin");
        std::fs::create_dir_all(&home).unwrap();
        let remote = home.join(GIT_REMOTE);
        std::fs::write(&remote, "").unwrap();
        let dir = Path::new("/w/1-1");
        let env = toolchained(Some(&folder), dir, &dir.join("cache"), Some(&remote), None).unwrap();
        let path: Vec<PathBuf> = std::env::split_paths(&env[0].1).collect();
        assert_eq!(
            path.last(),
            Some(&home),
            "a helper in the halo's own bin is on the run's PATH"
        );
        let usual = Path::new("/usr/local/bin/git-remote-duck");
        let env = toolchained(Some(&folder), dir, &dir.join("cache"), Some(usual), None).unwrap();
        assert_eq!(std::env::split_paths(&env[0].1).count(), 4, "named once");
        let machine = Machine {
            helper: remote.clone(),
            ..shell_machine(root.path())
        };
        let read = rules(dir, &dir.join("cache"), &machine, Some(&folder)).read;
        assert!(read.contains(&remote), "{read:?}");
        assert!(
            !read.contains(&home),
            "the rest of that folder stays unseen"
        );
    }

    #[test]
    fn a_run_writes_its_own_folders_and_on_a_mac_its_own_users_folders_too() {
        let root = tempfile::tempdir().unwrap();
        let dir = Path::new("/w/1-1");
        let machine = shell_machine(root.path());
        let write = rules(dir, &dir.join("cache"), &machine, None).write;
        assert!(write.contains(&dir.join("work")), "{write:?}");
        let users = PathBuf::from(USER_FOLDERS);
        assert_eq!(own_folders(super::super::System::Mac), Some(users.clone()));
        assert_eq!(own_folders(super::super::System::Linux), None);
        let mac = super::super::System::THIS == super::super::System::Mac;
        assert_eq!(write.contains(&users), mac, "{write:?}");
    }

    #[test]
    fn a_fetch_the_node_cut_or_answered_502_is_fetched_again_and_a_missing_repository_is_not() {
        let read_cut = "error: error decoding response body\n\ncaused by: unexpected EOF during chunk size line\nfatal: early EOF";
        assert!(cut(read_cut));
        assert!(cut(
            "fatal: no node of duckpond answered: HTTP status server error (502 Bad Gateway)"
        ));
        assert!(!cut(
            "fatal: repository 'duck://duckpond-725bcad1/forge/nope' not found"
        ));
        assert!(cut(
            "duck: listing objects, page 30fatal: remote error: the node failed (502): error code: 502"
        ));
        let progress = "duck: read 502/993 objects (504 KiB)\rfatal: no commit 1f2e in duck://duckpond-725bcad1/forge/core";
        assert!(!cut(progress));
    }

    #[cfg(unix)]
    #[test]
    fn a_commit_is_packed_only_from_a_repository_inside_the_runs_folder() {
        let root = tempfile::tempdir().unwrap();
        let (_, made, commit) = out::tests::made_commit(root.path());
        let dir = root.path().join("run");
        let work = dir.join("work");
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&made, work.join("away")).unwrap();
        let from = made.to_string_lossy().into_owned();
        out::tests::git_in(&work, &["clone", "--quiet", &from, "src"]);
        for name in ["linked", "common", "loose"] {
            out::tests::git_in(&work, &["clone", "--quiet", &from, name]);
        }
        let objects = work.join("linked/.git/objects");
        std::fs::remove_dir_all(&objects).unwrap();
        std::os::unix::fs::symlink(made.join(".git/objects"), &objects).unwrap();
        std::fs::write(
            work.join("common/.git/commondir"),
            made.join(".git").to_string_lossy().as_bytes(),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            made.join(".git/objects/pack"),
            work.join("loose/.git/objects/borrowed"),
        )
        .unwrap();
        let lines = format!(
            "core {commit} /src\ncore {commit} /away\ncore {commit} /linked\ncore {commit} /common\ncore {commit} /loose\n"
        );
        std::fs::write(dir.join("out").join(COMMITS), lines).unwrap();
        let (packs, refused) = packs(&dir);
        assert_eq!(packs.len(), 1, "{refused:?}");
        let inside = std::fs::canonicalize(work.join("src/.git")).unwrap();
        assert_eq!(packs[0].git, inside);
        assert_eq!(refused.len(), 4, "{refused:?}");
        assert!(
            refused[0].contains("/away's repository lies outside"),
            "{refused:?}"
        );
        assert!(
            refused[1].contains("/linked's objects lie outside"),
            "{refused:?}"
        );
        assert!(
            refused[2].contains("/common's repository shares"),
            "{refused:?}"
        );
        assert!(
            refused[3].contains("/loose's objects hold a link"),
            "{refused:?}"
        );
    }

    #[tokio::test]
    async fn a_whole_forge_input_fetches_its_commit_alone_and_no_other_branch_can_stop_it() {
        let root = tempfile::tempdir().unwrap();
        let (origin, _, _) = out::tests::made_commit(root.path());
        let first = out::tests::git_in(&origin, &["rev-parse", "HEAD"]);
        let mirror = root.path().join("mirrors").join("core.git");
        let log = Log::create(&root.path().join("log")).unwrap();
        let url = origin.to_string_lossy().into_owned();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let node = "duck.test.node=http://127.0.0.1:9";
        let place = |at: PathBuf, commit: String| {
            let (url, mirror, log, path) = (url.clone(), mirror.clone(), &log, path.clone());
            async move {
                let fetch = (url.as_str(), node, path.as_os_str());
                cloned(&at, fetch, (&commit, None), None, &mirror, log, "core").await
            }
        };

        let commit_of = |file: &str| {
            std::fs::write(origin.join(file), file).unwrap();
            out::tests::git_in(&origin, &["add", file]);
            out::tests::git_in(&origin, &["commit", "--quiet", "-m", file]);
            out::tests::git_in(&origin, &["rev-parse", "HEAD"])
        };

        out::tests::git_in(&origin, &["checkout", "--quiet", "-b", "unservable"]);
        commit_of("lost");
        let lost = out::tests::git_in(&origin, &["rev-parse", "HEAD:lost"]);
        out::tests::git_in(&origin, &["checkout", "--quiet", "-"]);
        let (folder, file) = lost.split_at(2);
        let lost_at = origin.join(".git/objects").join(folder).join(file);
        std::fs::remove_file(lost_at).unwrap();
        let fresh = place(root.path().join("fresh"), first.clone())
            .await
            .unwrap();
        out::tests::git_in(&mirror, &["update-ref", "refs/remotes/origin/gone", &first]);
        let second = commit_of("c");
        let again = root.path().join("again");
        let next = place(again.clone(), second.clone()).await.unwrap();
        let held = place(root.path().join("held"), first.clone())
            .await
            .unwrap();
        let lacking = place(root.path().join("lacking"), "0".repeat(40))
            .await
            .unwrap();

        assert!(
            matches!(fresh, Cloned::CheckedOut),
            "a branch forge cannot serve stops no run"
        );
        assert!(matches!(next, Cloned::CheckedOut));
        assert!(matches!(held, Cloned::CheckedOut));
        assert!(matches!(lacking, Cloned::Missing(_)));
        assert_eq!(out::tests::git_in(&again, &["rev-parse", "HEAD"]), second);
        assert_eq!(
            out::tests::git_in(&again, &["for-each-ref"]),
            "",
            "the run's repository holds no branch"
        );
        let named = out::tests::git_in(&mirror, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(named, LAST_FETCHED, "the mirror names one commit");
        let last = out::tests::git_in(&mirror, &["rev-parse", LAST_FETCHED]);
        assert_eq!(last, first, "the commit it fetched last");
        assert_eq!(
            out::tests::git_in(&again, &["remote", "get-url", "origin"]),
            url
        );
        assert!(!again.join(".git/objects/info/alternates").exists());
        out::tests::git_in(&again, &["fsck", "--connectivity-only"]);
    }

    #[tokio::test]
    async fn a_forge_input_forge_lacks_is_filled_from_the_pack_the_machines_packer_made() {
        let root = tempfile::tempdir().unwrap();
        let (_, made, commit) = out::tests::made_commit(root.path());
        let pack = root.path().join("made.pack");
        out::packed(&made.join(".git"), &commit, &pack).unwrap();
        out::tests::git_in(root.path(), &["clone", "--quiet", "origin", "fresh"]);
        let fresh = root.path().join("fresh");
        let log = Log::create(&root.path().join("log")).unwrap();
        assert!(git(checkout(&fresh, &commit), &log, "core").await.is_err());
        filled(&fresh, &pack, &log, "core").await.unwrap();
        git(checkout(&fresh, &commit), &log, "core").await.unwrap();
        assert_eq!(std::fs::read_to_string(fresh.join("b")).unwrap(), "b");
    }

    #[test]
    fn a_forge_inputs_depth_is_a_count_of_commits_above_zero_or_left_out() {
        let read = |forge: serde_json::Value| {
            let inputs = json!([{"path": "/src", "forge": forge}]);
            Workload::read(&json!({"command": ["x"], "keep": {"to": "/a"}, "inputs": inputs}))
        };
        let depth = |forge| match &read(forge).unwrap().inputs[0] {
            Input::Forge { depth, .. } => *depth,
            other => panic!("{other:?} is no forge input"),
        };
        assert_eq!(depth(json!({"repo": "core", "commit": AB})), None);
        assert_eq!(
            depth(json!({"repo": "core", "commit": AB, "depth": 1})),
            Some(1)
        );
        for bad in [json!(0), json!("1"), json!(-1), json!(u64::MAX)] {
            let refused = read(json!({"repo": "core", "commit": AB, "depth": bad})).unwrap_err();
            assert!(refused.contains("depth"), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_forge_input_with_a_depth_holds_that_many_commits_and_no_branch_heads() {
        let root = tempfile::tempdir().unwrap();
        let (origin, _, _) = out::tests::made_commit(root.path());
        std::fs::write(origin.join("c"), "c").unwrap();
        out::tests::git_in(&origin, &["add", "c"]);
        out::tests::git_in(&origin, &["commit", "--quiet", "-m", "c"]);
        let commit = out::tests::git_in(&origin, &["rev-parse", "HEAD"]);
        let url = format!("file://{}", origin.display());
        let node = "duck.test.node=http://localhost";
        let log = Log::create(&root.path().join("log")).unwrap();
        let path = helped(&root.path().join("bin").join(GIT_REMOTE));
        let cases = [("whole", None, "2"), ("shallow", Some(1), "1")];
        for (name, depth, commits) in cases {
            let at = root.path().join(name);
            let mirror = root.path().join("mirrors").join("core.git");
            let fetch = (url.as_str(), node, path.as_os_str());
            let outcome = cloned(&at, fetch, (&commit, depth), None, &mirror, &log, "core").await;
            assert!(matches!(outcome, Ok(Cloned::CheckedOut)), "{name}");
            assert_eq!(std::fs::read_to_string(at.join("c")).unwrap(), "c");
            let counted = out::tests::git_in(&at, &["rev-list", "--count", "HEAD"]);
            assert_eq!(counted, commits, "{name}");
            let branches = out::tests::git_in(&at, &["for-each-ref"]);
            assert_eq!(branches, "", "{name}");
        }
    }

    #[test]
    fn a_forge_inputs_target_is_a_branch_and_a_commit_with_an_optional_depth() {
        let read = |forge: serde_json::Value| {
            let inputs = json!([{"path": "/src", "forge": forge}]);
            Workload::read(&json!({"command": ["x"], "keep": {"to": "/a"}, "inputs": inputs}))
        };
        let target = |forge| match &read(forge).unwrap().inputs[0] {
            Input::Forge { target, .. } => target.clone(),
            other => panic!("{other:?} is no forge input"),
        };
        assert_eq!(target(json!({"repo": "core", "commit": AB})), None);
        let named = json!({"branch": "main", "commit": CD, "depth": 2});
        let expected = Target {
            branch: "main".to_owned(),
            commit: CD.to_owned(),
            depth: Some(2),
        };
        assert_eq!(
            target(json!({"repo": "core", "commit": AB, "target": named})),
            Some(expected)
        );
        let refused = [
            json!({"commit": CD}),
            json!({"branch": "main"}),
            json!({"branch": "main", "commit": CD, "depth": 0}),
        ];
        for bad in refused {
            let forge = json!({"repo": "core", "commit": AB, "target": bad});
            assert!(read(forge).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_forge_input_takes_only_a_full_hex_commit_a_repository_name_and_a_branch_git_takes() {
        let read = |forge: serde_json::Value| {
            let inputs = json!([{"path": "/src", "forge": forge}]);
            Workload::read(&json!({"command": ["x"], "keep": {"to": "/a"}, "inputs": inputs}))
        };
        let sha256 = "ab".repeat(32);
        assert!(read(json!({"repo": "core", "commit": AB})).is_ok());
        assert!(read(json!({"repo": "chief-main", "commit": sha256})).is_ok());
        let upper = AB.to_uppercase();
        let long = format!("{AB}0");
        for commit in [
            "--upload-pack=x",
            "ab",
            "HEAD",
            upper.as_str(),
            long.as_str(),
        ] {
            let refused = read(json!({"repo": "core", "commit": commit})).unwrap_err();
            assert!(refused.contains("commit"), "{refused}");
        }
        for repo in ["--upload-pack=x", "../core", "a/b", ""] {
            let refused = read(json!({"repo": repo, "commit": AB})).unwrap_err();
            assert!(refused.contains("repo"), "{refused}");
        }
        let targeted = |branch: &str, commit: &str| {
            let target = json!({"branch": branch, "commit": commit});
            read(json!({"repo": "core", "commit": AB, "target": target}))
        };
        for branch in ["main", "t-1343/checkout-target", "release/v1.2"] {
            assert!(targeted(branch, CD).is_ok(), "{branch}");
        }
        let refused_branches = [
            "-x",
            "--upload-pack=x",
            "a..b",
            "a//b",
            "a/",
            ".a",
            "a/.b",
            "a.lock",
            "a.",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?",
            "a*",
            "a[b",
            "a\\b",
            "a\tb",
            "@",
            "a@{1}",
            "",
        ];
        for branch in refused_branches {
            let refused = targeted(branch, CD).unwrap_err();
            assert!(refused.contains("branch"), "{branch:?}: {refused}");
        }
        for commit in ["--upload-pack=x", "cd"] {
            let refused = targeted("main", commit).unwrap_err();
            assert!(refused.contains("commit"), "{refused}");
        }
    }

    #[tokio::test]
    async fn a_forge_input_with_a_target_holds_it_as_its_branch_down_to_their_merge_base() {
        let root = tempfile::tempdir().unwrap();
        let (origin, _, _) = out::tests::made_commit(root.path());
        out::tests::git_in(
            &origin,
            &["config", "uploadpack.allowAnySHA1InWant", "true"],
        );
        let commit_of = |file: &str| {
            std::fs::write(origin.join(file), file).unwrap();
            out::tests::git_in(&origin, &["add", file]);
            out::tests::git_in(&origin, &["commit", "--quiet", "-m", file]);
            out::tests::git_in(&origin, &["rev-parse", "HEAD"])
        };
        let first = out::tests::git_in(&origin, &["rev-parse", "HEAD"]);
        let started_on = out::tests::git_in(&origin, &["rev-parse", "--abbrev-ref", "HEAD"]);
        let base = commit_of("base");
        out::tests::git_in(&origin, &["checkout", "--quiet", "-b", "change"]);
        commit_of("one");
        let change = commit_of("two");
        out::tests::git_in(&origin, &["checkout", "--quiet", &started_on]);
        let main = commit_of("main");
        let url = format!("file://{}", origin.display());
        let node = "duck.test.node=http://localhost";
        let log = Log::create(&root.path().join("log")).unwrap();
        let path = helped(&root.path().join("bin").join(GIT_REMOTE));
        let mirror = root.path().join("mirrors").join("core.git");
        let fetch = (url.as_str(), node, path.as_os_str());
        let holds = |at: &Path, commit: &str| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
                .status()
                .unwrap()
                .success()
        };

        let shallow = root.path().join("shallow");
        let target = Target {
            branch: "main".to_owned(),
            commit: main.clone(),
            depth: Some(2),
        };
        let wants = (change.as_str(), Some(3));
        let outcome = cloned(&shallow, fetch, wants, Some(&target), &mirror, &log, "core").await;
        assert!(matches!(outcome, Ok(Cloned::CheckedOut)));
        assert_eq!(out::tests::git_in(&shallow, &["rev-parse", "HEAD"]), change);
        let branch = out::tests::git_in(&shallow, &["rev-parse", "refs/remotes/origin/main"]);
        assert_eq!(branch, main);
        let merge_base = out::tests::git_in(&shallow, &["merge-base", "HEAD", "origin/main"]);
        assert_eq!(merge_base, base);
        assert!(!holds(&shallow, &first), "nothing below the merge base");

        let whole = root.path().join("whole");
        let previous = Target {
            branch: "main".to_owned(),
            commit: base.clone(),
            depth: None,
        };
        let wants = (change.as_str(), None);
        let outcome = cloned(&whole, fetch, wants, Some(&previous), &mirror, &log, "core").await;
        assert!(matches!(outcome, Ok(Cloned::CheckedOut)));
        let branch = out::tests::git_in(&whole, &["rev-parse", "refs/remotes/origin/main"]);
        assert_eq!(
            branch, base,
            "the target names the branch, not the mirror's head"
        );
        let merge_base = out::tests::git_in(&whole, &["merge-base", "HEAD", "origin/main"]);
        assert_eq!(merge_base, base);
        assert!(holds(&whole, &first));
    }
}
