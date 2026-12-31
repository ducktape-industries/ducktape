//! The core a network's vote names for a protocol version on this platform (`abi::protocol::CORES`), kept in
//! a workspace's `core/<version>/`, or that it names none. A `ducktape run` or `halo` there becomes the one it
//! moved to last as it starts ([`moves`]), and a newer one in place, from a file no core taken later replaces.
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, Write as _};
use std::net::TcpListener;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use abi::BlobId;
use abi::carrier::{Runs, WentBack};
use abi::open::{Later, Open};
use abi::protocol::{Binary, Core, Platform};

use crate::{
    Error, Hold, On as _, Result, Workspace, cpus, inherited, mac_app, service, signal, whole,
};

pub mod moves;

use moves::{Step, Try};

const FOLDER: &str = crate::names::CORE;
const PREVIOUS: &str = "previous";
const RUNS_FROM: &str = "running";
const PART: &str = ".part";
const RUNS: u32 = 0o755;
const READS: u32 = 0o644;
const RUNNING: &str = "DUCKTAPE_CORE";
const STARTED_WITH: &str = "DUCKTAPE_STARTED_WITH";
const ASKED_AT: &str = "DUCKTAPE_ASKED_AT";

pub const TAKES_OVER: &str = "takes-over";

/// Which of a core's two programs a process is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Node,
    Halo,
}

impl Role {
    fn file(self) -> &'static str {
        match self {
            Role::Node => "ducktape",
            Role::Halo => "halo",
        }
    }

    fn taken(self) -> &'static str {
        match self {
            Role::Node => "node.blob",
            Role::Halo => "halo.blob",
        }
    }

    fn unnamed(self) -> &'static str {
        match self {
            Role::Node => "node.none",
            Role::Halo => "halo.none",
        }
    }

    fn of(self, platform: &Platform) -> &Binary {
        match self {
            Role::Node => &platform.node,
            Role::Halo => &platform.halo,
        }
    }
}

/// What a process has to do for the core a vote adopted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// This process is the one the vote adopted.
    Running,
    /// The workspace already holds the one the vote adopted, taken from this blob.
    Taken(BlobId),
    /// The vote adopted this blob, which the workspace has not taken yet.
    Take(BlobId),
    /// The vote adopted none for this platform.
    Unreleased,
}

/// The newest adopted program a workspace holds and the blob it was taken from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Newest {
    pub version: u64,
    pub program: PathBuf,
    pub blob: BlobId,
}

pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

pub fn due(
    adopted: Option<&Core>,
    role: Role,
    platform: &str,
    taken: Option<BlobId>,
    running: Option<BlobId>,
) -> Due {
    let Some(blob) = blob_named(adopted, role, platform) else {
        return Due::Unreleased;
    };
    match (running == Some(blob), taken == Some(blob)) {
        (true, _) => Due::Running,
        (false, true) => Due::Taken(blob),
        (false, false) => Due::Take(blob),
    }
}

/// The blob the vote adopted for this role on `platform`.
pub fn blob_named(adopted: Option<&Core>, role: Role, platform: &str) -> Option<BlobId> {
    let platform = adopted.and_then(|core| named(core, platform))?;
    Some(role.of(platform).blob)
}

fn named<'a>(core: &'a Core, platform: &str) -> Option<&'a Platform> {
    core.platforms.iter().find(|entry| entry.name == platform)
}

fn folder(workspace: &Path, version: u64) -> PathBuf {
    workspace.join(FOLDER).join(format!("{version:020}"))
}

pub fn taken(workspace: &Path, role: Role, version: u64) -> Result<Option<BlobId>> {
    taken_in(&folder(workspace, version), role)
}

fn taken_in(dir: &Path, role: Role) -> Result<Option<BlobId>> {
    let path = dir.join(role.taken());
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(path.display(), error)),
    };
    abi::decode(&bytes)
        .map(Some)
        .map_err(|error| Error::Corrupt(format!("{}: {error:?}", path.display())))
}

pub fn take(workspace: &Path, role: Role, version: u64, blob: &BlobId, body: &[u8]) -> Result<()> {
    keep_what_worked(workspace, role, version, blob)?;
    let dir = folder(workspace, version);
    std::fs::create_dir_all(&dir).on(dir.display())?;
    unmarked(&dir, role)?;
    placed(&dir.join(role.file()), body, RUNS)?;
    placed(&dir.join(role.taken()), &abi::encode(blob), READS)
}

/// Removes each program of `role` that was taken here and is neither the one that worked last nor the one that runs.
pub fn lets_go_of_the_rest(workspace: &Path, role: Role) -> Result<()> {
    let kept = [moves::worked(workspace, role)?, running()];
    for version in versions(workspace)? {
        let taken = taken(workspace, role, version)?;
        let is_kept = taken.is_some() && kept.contains(&taken);
        if is_kept {
            continue;
        }
        let dir = folder(workspace, version);
        unmarked(&dir, role)?;
        removed(&dir.join(role.file()))?;
    }
    Ok(())
}

fn unmarked(dir: &Path, role: Role) -> Result<()> {
    removed(&dir.join(role.taken()))?;
    let folder = std::fs::File::open(dir).on(dir.display())?;
    disk::sync_all(&folder).on(dir.display())
}

fn removed(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(Error::io(path.display(), error)),
        _ => Ok(()),
    }
}

fn keep_what_worked(workspace: &Path, role: Role, version: u64, next: &BlobId) -> Result<()> {
    let Some(held) = held(workspace, role, version)? else {
        return Ok(());
    };
    let worked = moves::worked(workspace, role)? == Some(held.blob);
    let is_replaced = held.blob != *next;
    let kept = worked && is_replaced;
    if !kept {
        return Ok(());
    }
    let dir = workspace.join(FOLDER).join(PREVIOUS);
    std::fs::create_dir_all(&dir).on(dir.display())?;
    let program = dir.join(role.file());
    unmarked(&dir, role)?;
    removed(&program)?;
    std::fs::hard_link(&held.program, &program).on(program.display())?;
    placed(&dir.join(role.taken()), &abi::encode(&held.blob), READS)
}

fn runs_from(workspace: &Path, blob: &BlobId) -> PathBuf {
    let cores = workspace.join(FOLDER).join(RUNS_FROM);
    cores.join(hex::encode(abi::encode(blob)))
}

fn own_file(workspace: &Path, role: Role, newest: &Newest) -> Result<PathBuf> {
    let dir = runs_from(workspace, &newest.blob);
    std::fs::create_dir_all(&dir).on(dir.display())?;
    let program = dir.join(role.file());
    match std::fs::hard_link(&newest.program, &program) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => {
            Err(Error::io(program.display(), error))
        }
        _ => Ok(program),
    }
}

fn the_holder_lets_go_of_others(workspace: &Path, role: Role, next: &BlobId) -> Result<()> {
    let used = running().into_iter().chain([*next]);
    let used: Vec<PathBuf> = used.map(|blob| runs_from(workspace, &blob)).collect();
    let cores = workspace.join(FOLDER).join(RUNS_FROM);
    for entry in std::fs::read_dir(&cores).on(cores.display())? {
        let core = entry.on(cores.display())?.path();
        let is_left = core.is_dir() && !used.contains(&core);
        if is_left {
            removed(&core.join(role.file()))?;
        }
    }
    Ok(())
}

fn program_of(workspace: &Path, role: Role, blob: BlobId) -> Result<Option<Newest>> {
    for version in versions(workspace)? {
        let held = held(workspace, role, version)?;
        if let Some(held) = held.filter(|held| held.blob == blob) {
            return Ok(Some(held));
        }
    }
    let dir = workspace.join(FOLDER).join(PREVIOUS);
    let program = dir.join(role.file());
    let taken = taken_in(&dir, role)?.filter(|taken| *taken == blob && program.exists());
    Ok(taken.map(|blob| Newest {
        version: 0,
        program,
        blob,
    }))
}

/// Keeps that the vote names no program of `role` for this platform at `version`.
pub fn unnamed(workspace: &Path, role: Role, version: u64) -> Result<()> {
    let dir = folder(workspace, version);
    let path = dir.join(role.unnamed());
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir).on(dir.display())?;
    placed(&path, &[], READS)
}

/// The newest adopted program the workspace holds, whatever the vote named since.
pub fn newest(workspace: &Path, role: Role) -> Result<Option<Newest>> {
    for version in versions(workspace)? {
        if let Some(newest) = held(workspace, role, version)? {
            return Ok(Some(newest));
        }
    }
    Ok(None)
}

fn runs_as_it_is(workspace: &Path, role: Role, executes: u64) -> Result<bool> {
    let Some(version) = versions(workspace)?.into_iter().next() else {
        return Ok(false);
    };
    let named = held(workspace, role, version)?.is_some();
    let unnamed = folder(workspace, version).join(role.unnamed()).exists();
    Ok(!named && unnamed && version <= executes)
}

/// The adopted program a file that executes up to `executes` becomes: the one last named, or, where
/// none is named for the newest version and the file does not execute it, the newest one held.
fn named_last(workspace: &Path, role: Role, executes: u64) -> Result<Option<Newest>> {
    for version in versions(workspace)? {
        if let Some(newest) = held(workspace, role, version)? {
            return Ok(Some(newest));
        }
        let unnamed = folder(workspace, version).join(role.unnamed()).exists();
        let runs_as_it_is = unnamed && version <= executes;
        if runs_as_it_is {
            return Ok(None);
        }
    }
    Ok(None)
}

fn held(workspace: &Path, role: Role, version: u64) -> Result<Option<Newest>> {
    let program = folder(workspace, version).join(role.file());
    let taken = taken(workspace, role, version)?.filter(|_| program.exists());
    Ok(taken.map(|blob| Newest {
        version,
        program,
        blob,
    }))
}

fn versions(workspace: &Path) -> Result<Vec<u64>> {
    let cores = workspace.join(FOLDER);
    let entries = match std::fs::read_dir(&cores) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io(cores.display(), error)),
    };
    let mut versions = Vec::new();
    for entry in entries {
        let name = entry.on(cores.display())?.file_name();
        versions.extend(name.to_str().and_then(|name| name.parse::<u64>().ok()));
    }
    versions.sort_unstable_by_key(|version| std::cmp::Reverse(*version));
    Ok(versions)
}

pub fn running() -> Option<BlobId> {
    blob_read(&left_to_this_process(RUNNING)?)
}

/// The height the run before this one, in this process, was asked to start again at, which ended it.
pub fn asked_at() -> Option<u64> {
    left_to_this_process(ASKED_AT)?.to_str()?.parse().ok()
}

/// The file this process was started with, whatever core it became since and whatever took that file's place.
fn started_with() -> std::io::Result<PathBuf> {
    static FILE: OnceLock<PathBuf> = OnceLock::new();
    if let Some(file) = FILE.get() {
        return Ok(file.clone());
    }
    let file = match left_to_this_process(STARTED_WITH) {
        Some(file) => PathBuf::from(file),
        None => std::env::current_exe()?,
    };
    Ok(FILE.get_or_init(|| file).clone())
}

/// What a node or a halo tells of itself that its build does not say.
#[derive(Default)]
pub struct Tells {
    pub leaves: Option<u64>,
    pub went_back: Option<Try>,
    pub starts_again: bool,
    pub caught_up: Option<u64>,
    pub keeps_logs: bool,
    pub in_app: bool,
    pub reads_given: bool,
}

pub fn runs(protocol: u64, tells: Tells) -> Open<Runs> {
    let went_back = tells.went_back.and_then(|tried| match tried.step {
        Step::Failed { why } => Some(WentBack {
            core: tried.core,
            decision: tried.decision,
            why,
        }),
        Step::Next | Step::Started => None,
    });
    let mut runs = Runs {
        commit: crate::build_commit().and_then(commit),
        core: running(),
        protocol,
        leaves: Later(tells.leaves),
        went_back: Later(went_back),
        starts_again: Later(tells.starts_again),
        caught_up: Later(tells.caught_up),
        keeps_logs: Later(tells.keeps_logs),
        in_app: Later(tells.in_app),
        reads_given: Later(tells.reads_given),
    };
    let past = abi::encode(&runs).len().saturating_sub(Runs::BYTES);
    if let Some(back) = &mut runs.went_back.0 {
        let fits = back.why.len().saturating_sub(past);
        back.why.truncate(back.why.floor_char_boundary(fits));
    }
    Open::of(&runs)
}

/// A build's commit as nodes tell it, out of the hex it is written in.
pub fn commit(named: &str) -> Option<BlobId> {
    let id = hex::decode(named).ok()?;
    let sha1 = <[u8; 20]>::try_from(id.as_slice()).map(BlobId::Sha1);
    let sha256 = <[u8; 32]>::try_from(id.as_slice()).map(BlobId::Sha256);
    sha1.or(sha256).ok()
}

fn blob_named_as(blob: &BlobId) -> String {
    hex::encode(abi::encode(blob))
}

fn blob_read(named: &OsStr) -> Option<BlobId> {
    abi::decode(&hex::decode(named.as_bytes()).ok()?).ok()
}

/// What the env says once all that `before` was left is left to `next`, its child.
pub(crate) fn taken_over(
    before: u32,
    next: u32,
    env: impl Fn(&str) -> Option<OsString>,
) -> Vec<(&'static str, OsString)> {
    let taken = |variable: &'static str| {
        let what = left_to(before, &env(variable)?)?;
        Some((variable, leaving(next, what)))
    };
    let left = [RUNNING, STARTED_WITH, ASKED_AT];
    left.into_iter().filter_map(taken).collect()
}

fn left_to_this_process(variable: &str) -> Option<OsString> {
    left_to(std::process::id(), &std::env::var_os(variable)?)
}

/// What one program leaves the next that takes its place in `process`: what that one starts inherits it, and is not
/// told by it.
pub(crate) fn leaving(process: u32, what: impl AsRef<OsStr>) -> OsString {
    let mut left = OsString::from(format!("{process}:"));
    left.push(what);
    left
}

pub(crate) fn left_to(process: u32, left: &OsStr) -> Option<OsString> {
    let left = left.as_bytes();
    let colon = left.iter().position(|byte| *byte == b':')?;
    let for_this_process = std::str::from_utf8(&left[..colon]).ok()?.parse() == Ok(process);
    for_this_process.then(|| OsStr::from_bytes(&left[colon + 1..]).to_owned())
}

/// Why a process did not become the program it was to run in its own place.
#[derive(Debug, PartialEq, Eq)]
pub enum Stayed {
    /// It was asked to stop first.
    Asked,
    Failed(String),
}

pub fn follows(workspace: &Workspace, blob: BlobId) -> Result<bool> {
    let follows = workspace.settings()?.follows_the_core();
    Ok(follows || moves::accepted(workspace.dir())?.contains(&blob))
}

pub fn become_at_start(
    workspace: &Workspace,
    role: Role,
    executes: u64,
) -> std::result::Result<(), String> {
    let is_answered_for = mac_app::is_answered_for()?;
    // named now, since another file may take its name on disk while this process runs
    let _ = started_with();
    begins(workspace, role).map_err(said)?;
    if !is_answered_for {
        mac_app::answered_for(workspace, role)?;
    }
    let Some((program, mut command)) = starts_as(workspace, role, executes)? else {
        inherited::reaped_as_they_end();
        return Ok(());
    };
    let error = command.exec();
    Err(unstarted(&program, &error))
}

/// Has the workspace run the file this process was started with where that was built later, at `built`, than the core a
/// start would run here: a person put it there since. Each core here was taken as the version its own time says, and a
/// file that names no time is later than none.
pub fn runs_a_later_file(workspace: &Workspace, role: Role, built: Option<u64>) -> Result<()> {
    let dir = workspace.dir();
    let is_the_file = running().is_none();
    let record = moves::read(dir, role)?.filter(|_| is_the_file);
    let Some(runs) = record.and_then(|record| moves::at_start(record).0) else {
        return Ok(());
    };
    let core = program_of(dir, role, runs)?;
    match core.is_some_and(|core| built > Some(core.version)) {
        true => moves::runs_the_file_it_is_started_with(dir, role),
        false => Ok(()),
    }
}

fn begins(workspace: &Workspace, role: Role) -> Result<()> {
    let dir = workspace.dir();
    if !moves::is_tried_here(dir, role)? {
        return Ok(());
    }
    let stopped = dir.to_owned();
    let keeps = move || {
        if let Err(error) = moves::stops(&stopped, role) {
            tracing::error!(target: "ducktape::core", event = "core_unmarked", %error, "the workspace does not keep that this core was stopped");
        }
    };
    signal::at_a_stop(keeps).on("the stop signals")?;
    moves::begins(dir, role)
}

pub fn through_another<T>(
    workspace: &Workspace,
    role: Role,
    turns: impl FnOnce() -> T,
) -> std::result::Result<Option<T>, String> {
    moves::stops(workspace.dir(), role).map_err(said)?;
    let unheard = signal::Unheard::from_now();
    if signal::is_asked() {
        return Ok(None);
    }
    let stayed = turns();
    drop(unheard);
    moves::begins(workspace.dir(), role).map_err(said)?;
    Ok(Some(stayed))
}

fn takes_over(command: &Command) -> bool {
    let mut asked = Command::new(command.get_program());
    asked
        .args([TAKES_OVER, "--"])
        .args(command.get_args())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    asked.status().is_ok_and(|ended| ended.success())
}

type Starts = std::result::Result<Option<(Newest, Command)>, String>;

fn starts_as(workspace: &Workspace, role: Role, executes: u64) -> Starts {
    let dir = workspace.dir();
    let Some(record) = moves::read(dir, role).map_err(said)? else {
        return starts_as_the_last_named(workspace, role, executes);
    };
    if moves::is_tried_here(dir, role).map_err(said)? {
        return Ok(None);
    }
    let (runs, left) = moves::at_start(record);
    let is_tried_now = left
        .tries
        .as_ref()
        .is_some_and(|tried| tried.step == Step::Started);
    let runs_as_it_is = !is_tried_now && runs_as_it_is(dir, role, executes).map_err(said)?;
    let becomes = runs.filter(|blob| !runs_as_it_is && running() != Some(*blob));
    let Some(blob) = becomes else {
        moves::started(dir, role, &left).map_err(said)?;
        return Ok(None);
    };
    let program = program_of(dir, role, blob).map_err(said)?;
    let program = program.ok_or_else(|| format!("the core {blob:?} left this workspace"))?;
    let command = command(dir, role, &program)?;
    let says_it_itself = is_tried_now && takes_over(&command);
    if !says_it_itself {
        moves::started(dir, role, &left).map_err(said)?;
    }
    Ok(Some((program, command)))
}

fn starts_as_the_last_named(workspace: &Workspace, role: Role, executes: u64) -> Starts {
    let follows = workspace.settings().map_err(said)?.follows_the_core();
    if !follows {
        return Ok(None);
    }
    let named = named_last(workspace.dir(), role, executes).map_err(said)?;
    let running = running();
    let Some(named) = named.filter(|named| running != Some(named.blob)) else {
        return Ok(None);
    };
    let command = command(workspace.dir(), role, &named)?;
    Ok(Some((named, command)))
}

/// The socket a process serves on and the hold it keeps, for the program that takes its place. One that serves no HTTP
/// hands on neither: its hold is let go as the next program begins, which takes it anew.
pub type Hands<'a> = Option<(&'a TcpListener, &'a Hold)>;

pub fn become_in_place(
    workspace: &Workspace,
    role: Role,
    hands: Hands,
    stop_was_asked: impl FnOnce() -> bool,
) -> Stayed {
    let chosen = chosen(workspace.dir(), role).and_then(|(program, left)| {
        let command = command(workspace.dir(), role, &program)?;
        the_holder_lets_go_of_others(workspace.dir(), role, &program.blob).map_err(said)?;
        let unsaid = (!takes_over(&command)).then_some(left);
        Ok((program, unsaid, command))
    });
    let (program, unsaid, mut command) = match chosen {
        Ok(chosen) => chosen,
        Err(why) => return Stayed::Failed(why),
    };
    if let Err(stayed) = handed_on(&mut command, hands, stop_was_asked) {
        return stayed;
    }
    let said_for_it = unsaid.map(|left| moves::started(workspace.dir(), role, &left));
    if let Some(Err(why)) = said_for_it {
        return Stayed::Failed(why.to_string());
    }
    let error = command.exec();
    Stayed::Failed(unstarted(&program, &error))
}

/// Starts this process anew in its place, asked at the height `at` where its network asked, as whoever started it would:
/// the file it was started with, with the same arguments, which then becomes the core its workspace names, if it names one.
pub fn start_again_in_place(
    at: Option<u64>,
    hands: Hands,
    stop_was_asked: impl FnOnce() -> bool,
) -> Stayed {
    let mut command = match started_with().and_then(|file| anew(&file, at)) {
        Ok(command) => command,
        Err(error) => return Stayed::Failed(format!("the file this was started with: {error}")),
    };
    if let Err(stayed) = handed_on(&mut command, hands, stop_was_asked) {
        return stayed;
    }
    let error = command.exec();
    Stayed::Failed(format!(
        "{} does not start again: {error}",
        command.get_program().display()
    ))
}

/// Where the file is gone from the disk, the program this process runs still starts, and the computer comes back.
fn anew(file: &Path, at: Option<u64>) -> std::io::Result<Command> {
    let program = match file.exists() {
        true => file.to_owned(),
        false => own_program()?,
    };
    let mut command = Command::new(program);
    command
        .arg0(file)
        .args(std::env::args_os().skip(1))
        .env_remove(ASKED_AT)
        .env_remove(STARTED_WITH)
        .env_remove(RUNNING);
    if let Some(at) = at {
        command.env(ASKED_AT, leaving(std::process::id(), at.to_string()));
    }
    Ok(command)
}

/// The program this process runs, even once another one took its place on disk.
pub fn own_program() -> std::io::Result<PathBuf> {
    match cfg!(target_os = "linux") {
        true => Ok("/proc/self/exe".into()),
        false => std::env::current_exe(),
    }
}

fn handed_on(
    command: &mut Command,
    hands: Hands,
    stop_was_asked: impl FnOnce() -> bool,
) -> std::result::Result<(), Stayed> {
    let handed = match hands {
        Some((http, hold)) => hold
            .handed()
            .map_err(said)
            .and_then(|hold| service::hand_on(command, http, hold)),
        None => Ok(()),
    };
    let handed = handed.and_then(|()| cpus::unpin_first().map_err(said));
    handed.map_err(Stayed::Failed)?;
    match stop_was_asked() {
        true => Err(Stayed::Asked),
        false => Ok(()),
    }
}

fn chosen(workspace: &Path, role: Role) -> std::result::Result<(Newest, moves::Moves), String> {
    let left_the_workspace = || "the adopted core left this workspace".to_owned();
    let record = moves::read(workspace, role).map_err(said)?;
    let (runs, left) = moves::at_start(record.ok_or_else(left_the_workspace)?);
    let blob = runs.ok_or_else(left_the_workspace)?;
    let program = program_of(workspace, role, blob).map_err(said)?;
    Ok((program.ok_or_else(left_the_workspace)?, left))
}

fn command(workspace: &Path, role: Role, newest: &Newest) -> std::result::Result<Command, String> {
    let mut command = Command::new(own_file(workspace, role, newest).map_err(said)?);
    let file = started_with().map_err(said)?;
    let process = std::process::id();
    command
        .args(std::env::args_os().skip(1))
        .env(STARTED_WITH, leaving(process, file))
        .env(RUNNING, leaving(process, blob_named_as(&newest.blob)));
    Ok(command)
}

fn unstarted(newest: &Newest, error: &std::io::Error) -> String {
    format!(
        "{}, the core this network adopted, does not start: {error}",
        newest.program.display()
    )
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn placed(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    let mut part = path.as_os_str().to_owned();
    part.push(PART);
    let part = PathBuf::from(part);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(mode)
        .open(&part)
        .on(part.display())?;
    file.write_all(bytes).on(part.display())?;
    disk::sync_all(&file).on(part.display())?;
    std::fs::rename(&part, path).on(path.display())?;
    whole::closed_by_all(file, path).on(path.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: &str = "linux-x86_64";

    fn blob(byte: u8) -> BlobId {
        BlobId::Sha256([byte; 32])
    }

    fn adopted() -> Core {
        Core {
            version: 3,
            platforms: vec![Platform {
                name: LINUX.to_owned(),
                node: Binary {
                    blob: blob(1),
                    len: 1,
                },
                halo: Binary {
                    blob: blob(9),
                    len: 1,
                },
            }],
        }
    }

    #[test]
    fn each_role_takes_the_program_its_vote_adopted_once_and_none_named_is_unreleased() {
        let core = adopted();
        let due_on = |role, platform: &str, taken: Option<u8>, running: Option<u8>| {
            due(
                Some(&core),
                role,
                platform,
                taken.map(blob),
                running.map(blob),
            )
        };
        assert_eq!(due_on(Role::Node, LINUX, None, None), Due::Take(blob(1)));
        assert_eq!(due_on(Role::Halo, LINUX, None, None), Due::Take(blob(9)));
        assert_eq!(
            due_on(Role::Node, LINUX, Some(1), None),
            Due::Taken(blob(1))
        );
        assert_eq!(due_on(Role::Node, LINUX, Some(2), None), Due::Take(blob(1)));
        assert_eq!(due_on(Role::Node, LINUX, Some(1), Some(1)), Due::Running);
        assert_eq!(
            due_on(Role::Node, LINUX, Some(2), Some(2)),
            Due::Take(blob(1))
        );
        assert_eq!(
            due_on(Role::Node, "macos-aarch64", None, None),
            Due::Unreleased
        );
        assert_eq!(due(None, Role::Node, LINUX, None, None), Due::Unreleased);
    }

    #[test]
    fn the_newest_version_taken_whole_runs_and_each_role_has_its_own() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path();
        assert_eq!(newest(dir, Role::Node).unwrap(), None);
        take(dir, Role::Node, 3, &blob(1), b"three").unwrap();
        take(dir, Role::Node, 2, &blob(4), b"two").unwrap();
        take(dir, Role::Halo, 2, &blob(5), b"halo").unwrap();
        let program = folder(dir, 3).join("ducktape");
        assert_eq!(std::fs::read(&program).unwrap(), b"three");
        assert_eq!(taken(dir, Role::Node, 3).unwrap(), Some(blob(1)));
        assert_eq!(taken(dir, Role::Halo, 3).unwrap(), None);
        let three = Newest {
            version: 3,
            program,
            blob: blob(1),
        };
        assert_eq!(newest(dir, Role::Node).unwrap(), Some(three.clone()));
        let halo = newest(dir, Role::Halo).unwrap().unwrap();
        assert_eq!(std::fs::read(halo.program).unwrap(), b"halo");
        std::fs::create_dir_all(folder(dir, 4)).unwrap();
        std::fs::write(folder(dir, 4).join("ducktape"), b"cut").unwrap();
        let broke_off = newest(dir, Role::Node).unwrap();
        assert_eq!(
            broke_off,
            Some(three),
            "a taking that broke off is passed over"
        );
    }

    #[test]
    fn a_file_runs_as_it_is_where_the_vote_names_none_for_the_newest_version_it_executes() {
        let workspace = tempfile::tempdir().unwrap();
        let dir = workspace.path();
        let runs = |executes: u64| {
            let named = named_last(dir, Role::Node, executes).unwrap();
            named.map(|named| named.blob)
        };
        take(dir, Role::Node, 3, &blob(1), b"three").unwrap();
        assert_eq!(runs(4), Some(blob(1)), "the last vote named one");
        unnamed(dir, Role::Node, 4).unwrap();
        unnamed(dir, Role::Node, 4).unwrap();
        assert_eq!(runs(4), None, "a file put there for version 4 runs");
        assert_eq!(runs(2), Some(blob(1)), "one that is older still does not");
        assert_eq!(newest(dir, Role::Node).unwrap().unwrap().blob, blob(1));
        assert_eq!(named_last(dir, Role::Halo, 4).unwrap(), None);
        take(dir, Role::Node, 4, &blob(2), b"four").unwrap();
        assert_eq!(runs(9), Some(blob(2)), "the vote named one after all");
    }

    fn starts(workspace: &Workspace) -> Option<PathBuf> {
        let starts = starts_as(workspace, Role::Node, 3).unwrap();
        starts.map(|(program, _)| program.program)
    }

    #[test]
    fn a_workspace_that_does_not_follow_the_core_leaves_a_process_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        take(dir.path(), Role::Node, 3, &blob(1), b"three").unwrap();
        let three = folder(dir.path(), 3).join("ducktape");
        assert_eq!(starts(&workspace), Some(three));
        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        assert_eq!(starts(&workspace), None);
    }

    fn becomes(stop_was_asked: impl FnOnce() -> bool) -> Stayed {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        take(dir.path(), Role::Node, 3, &blob(1), b"three").unwrap();
        moves::choose(dir.path(), Role::Node, blob(1), Some(1), 3).unwrap();
        let hold = workspace.hold(crate::Holder::Run).unwrap();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        become_in_place(&workspace, Role::Node, Some((&http, &hold)), stop_was_asked)
    }

    #[test]
    fn a_stop_asked_before_a_process_becomes_the_core_ends_it_instead() {
        assert_eq!(becomes(|| true), Stayed::Asked);
    }

    #[test]
    fn a_stop_asked_before_a_process_starts_again_ends_it_instead() {
        let dir = tempfile::tempdir().unwrap();
        let hold = Workspace::at(dir.path()).hold(crate::Holder::Run).unwrap();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let stayed = start_again_in_place(Some(7), Some((&http, &hold)), || true);
        assert_eq!(stayed, Stayed::Asked);
    }

    #[test]
    fn a_start_runs_what_the_workspace_moved_to_and_never_a_core_it_has_not_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let program = |blob| program_of(dir, Role::Node, blob).unwrap();
        take(dir, Role::Node, 3, &blob(1), b"one").unwrap();
        let worked = moves::Moves {
            worked: Some(blob(1)),
            tries: None,
        };
        moves::started(dir, Role::Node, &worked).unwrap();
        take(dir, Role::Node, 3, &blob(2), b"two").unwrap();
        let kept = program(blob(1)).unwrap().program;
        assert_eq!(std::fs::read(kept).unwrap(), b"one", "the way back is kept");
        assert_eq!(moves::at_start(worked.clone()), (Some(blob(1)), worked));
        moves::choose(dir, Role::Node, blob(2), Some(4), 3).unwrap();
        let (two, left) = chosen(dir, Role::Node).unwrap();
        assert_eq!(std::fs::read(two.program).unwrap(), b"two");
        assert_eq!(left.tries.unwrap().step, Step::Started);
        take(dir, Role::Node, 3, &blob(3), b"three").unwrap();
        assert_eq!(program(blob(2)), None);
        take(dir, Role::Node, 4, &blob(1), b"one").unwrap();
        assert_eq!(program(blob(1)).unwrap().version, 4);
    }

    #[test]
    fn a_workspace_comes_back_to_no_core_it_tries_nor_to_one_its_operator_leaves() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let comes_back_to = |core| moves::comes_back_to(dir, Role::Node, core).unwrap();
        moves::began(dir, Role::Node).unwrap();
        assert!(comes_back_to(None), "a file somebody started works");
        let tries = moves::Try {
            core: blob(2),
            decision: Some(7),
            executes_before: 3,
            step: Step::Started,
        };
        let trying = moves::Moves {
            worked: Some(blob(1)),
            tries: Some(tries),
        };
        moves::started(dir, Role::Node, &trying).unwrap();
        assert!(comes_back_to(Some(blob(1))));
        assert!(!comes_back_to(Some(blob(2))));
        moves::runs_the_file_it_is_started_with(dir, Role::Node).unwrap();
        assert!(
            !comes_back_to(Some(blob(2))),
            "it still runs, and its try is withdrawn"
        );
        assert!(comes_back_to(None));
    }

    #[test]
    fn a_running_core_keeps_its_file_whatever_is_taken_until_the_next_one_runs() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let taken = |byte: u8, body: &[u8]| {
            take(dir, Role::Node, 3, &blob(byte), body).unwrap();
            newest(dir, Role::Node).unwrap().unwrap()
        };
        let runs = |newest: &Newest| {
            let command = command(dir, Role::Node, newest).unwrap();
            PathBuf::from(command.get_program())
        };
        let one = runs(&taken(1, b"one"));
        let two = taken(2, b"two");
        assert_eq!(std::fs::read(&one).unwrap(), b"one", "it never worked");
        let halo = Newest {
            blob: blob(1),
            ..two.clone()
        };
        let halo = command(dir, Role::Halo, &halo).unwrap();
        assert!(one.exists(), "a halo leaves the node's alone");
        let two = runs(&two);
        assert_eq!(std::fs::read(&two).unwrap(), b"two");
        assert!(one.exists(), "a start that holds nothing takes nothing");
        the_holder_lets_go_of_others(dir, Role::Node, &blob(2)).unwrap();
        assert_eq!((one.exists(), two.exists()), (false, true));
        assert!(Path::new(halo.get_program()).exists());
    }

    #[test]
    fn a_take_that_was_cut_short_leaves_the_core_that_worked_and_never_the_next_one_in_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        take(dir, Role::Node, 3, &blob(1), b"one").unwrap();
        let worked = moves::Moves {
            worked: Some(blob(1)),
            tries: None,
        };
        moves::started(dir, Role::Node, &worked).unwrap();
        let marker = folder(dir, 3).join("node.blob.part");
        std::fs::create_dir(&marker).unwrap();
        take(dir, Role::Node, 3, &blob(2), b"two").unwrap_err();
        let runs = |blob| {
            let program = program_of(dir, Role::Node, blob).unwrap();
            program.map(|held| std::fs::read(held.program).unwrap())
        };
        assert_eq!((runs(blob(1)), runs(blob(2))), (Some(b"one".into()), None));
        std::fs::remove_dir(&marker).unwrap();
        take(dir, Role::Node, 3, &blob(2), b"two").unwrap();
        assert_eq!(runs(blob(1)), Some(b"one".into()));
        assert_eq!(runs(blob(2)), Some(b"two".into()));
    }

    #[test]
    fn a_restart_goes_back_to_the_core_that_worked_whether_or_not_the_workspace_follows() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        let dir = dir.path();
        take(dir, Role::Node, 3, &blob(1), b"one").unwrap();
        let record = moves::Moves {
            worked: Some(blob(1)),
            tries: None,
        };
        moves::started(dir, Role::Node, &record).unwrap();
        let one = folder(dir, 3).join("ducktape");
        assert_eq!(starts(&workspace), Some(one.clone()));
        take(dir, Role::Node, 4, &blob(2), b"two").unwrap();
        let tries = Some(Try {
            core: blob(2),
            decision: Some(4),
            executes_before: 3,
            step: Step::Started,
        });
        moves::started(dir, Role::Node, &moves::Moves { tries, ..record }).unwrap();
        assert_eq!(starts(&workspace), Some(one));
        let went_back = moves::went_back(dir, Role::Node).unwrap().unwrap();
        assert_eq!((went_back.core, went_back.decision), (blob(2), Some(4)));
    }

    #[test]
    fn a_workspace_told_to_run_the_file_it_is_started_with_leaves_the_core_that_worked() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let dir = dir.path();
        take(dir, Role::Node, 3, &blob(1), b"one").unwrap();
        let one = folder(dir, 3).join("ducktape");
        assert_eq!(starts(&workspace), Some(one.clone()));
        moves::runs_the_file_it_is_started_with(dir, Role::Node).unwrap();
        let runs_its_file = "no record named what this workspace runs";
        assert_eq!(starts(&workspace), None, "{runs_its_file}");
        let tried = |step| moves::Moves {
            worked: Some(blob(1)),
            tries: Some(Try {
                core: blob(2),
                decision: Some(4),
                executes_before: 3,
                step,
            }),
        };
        let why = "no".to_owned();
        for (step, is_told) in [
            (Step::Next, false),
            (Step::Started, false),
            (Step::Failed { why }, true),
        ] {
            moves::started(dir, Role::Node, &tried(step)).unwrap();
            moves::runs_the_file_it_is_started_with(dir, Role::Node).unwrap();
            assert_eq!((starts(&workspace), starts(&workspace)), (None, None));
            let went_back = moves::went_back(dir, Role::Node).unwrap();
            assert_eq!(went_back.is_some(), is_told);
        }
        moves::choose(dir, Role::Node, blob(1), Some(5), 3).unwrap();
        let next = "it moves to the next core it chooses";
        assert_eq!(starts(&workspace), Some(one), "{next}");
    }

    #[test]
    fn a_file_built_later_than_the_core_a_start_would_run_runs_in_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let dir = dir.path();
        let built = |at| {
            runs_a_later_file(&workspace, Role::Node, Some(at)).unwrap();
            starts(&workspace)
        };
        moves::began(dir, Role::Node).unwrap();
        assert_eq!(built(20), None);
        take(dir, Role::Node, 20, &blob(1), b"one").unwrap();
        let worked = moves::Moves {
            worked: Some(blob(1)),
            tries: None,
        };
        moves::started(dir, Role::Node, &worked).unwrap();
        assert_eq!(built(20), Some(folder(dir, 20).join("ducktape")));
        assert_eq!(built(21), None);
    }

    #[test]
    fn a_workspace_lets_go_of_every_core_but_the_one_that_worked() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        take(dir, Role::Halo, 10, &blob(1), b"worked").unwrap();
        take(dir, Role::Halo, 20, &blob(2), b"went back").unwrap();
        take(dir, Role::Node, 20, &blob(3), b"a node").unwrap();
        std::fs::create_dir_all(folder(dir, 30)).unwrap();
        std::fs::write(folder(dir, 30).join("halo"), b"cut").unwrap();
        let worked = moves::Moves {
            worked: Some(blob(1)),
            tries: None,
        };
        moves::started(dir, Role::Halo, &worked).unwrap();
        lets_go_of_the_rest(dir, Role::Halo).unwrap();
        assert_eq!(newest(dir, Role::Halo).unwrap().unwrap().blob, blob(1));
        assert!(!folder(dir, 20).join("halo").exists());
        assert!(!folder(dir, 30).join("halo").exists());
        assert_eq!(newest(dir, Role::Node).unwrap().unwrap().blob, blob(3));
    }

    #[test]
    fn a_workspace_that_does_not_follow_takes_only_what_its_operator_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        assert!(follows(&workspace, blob(1)).unwrap());
        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        assert!(!follows(&workspace, blob(1)).unwrap());
        moves::accept(dir.path(), &[blob(1)]).unwrap();
        assert!(follows(&workspace, blob(1)).unwrap());
        assert!(!follows(&workspace, blob(2)).unwrap());
    }

    #[test]
    fn whoever_goes_back_to_the_installed_file_takes_back_the_cores_they_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let dir = dir.path();
        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        moves::accept(dir, &[blob(1), blob(2)]).unwrap();
        moves::runs_the_file_it_is_started_with(dir, Role::Node).unwrap();
        moves::runs_the_file_it_is_started_with(dir, Role::Halo).unwrap();
        assert!(!follows(&workspace, blob(1)).unwrap());
        assert!(!follows(&workspace, blob(2)).unwrap());
        moves::accept(dir, &[blob(2)]).unwrap();
        assert!(follows(&workspace, blob(2)).unwrap());
        assert!(!follows(&workspace, blob(1)).unwrap());
    }

    #[test]
    fn why_a_core_was_left_is_told_within_what_a_network_keeps() {
        let tells = |leaves, why: &str| Tells {
            leaves,
            went_back: Some(Try {
                core: blob(2),
                decision: Some(4),
                executes_before: 3,
                step: Step::Failed {
                    why: why.to_owned(),
                },
            }),
            starts_again: true,
            caught_up: Some(7),
            keeps_logs: true,
            in_app: true,
            reads_given: true,
        };
        let told = runs(9, tells(None, &"가".repeat(Runs::BYTES)));
        assert_eq!(Runs::told(&told), Ok(()));
        let told = runs(9, tells(Some(4), "no disk")).read().unwrap();
        assert_eq!(told.caught_up, Later(Some(7)));
        assert_eq!((told.keeps_logs, told.in_app), (Later(true), Later(true)));
        assert_eq!(told.reads_given, Later(true));
        assert_eq!(told.leaves, Later(Some(4)));
        assert_eq!(told.went_back.0.unwrap().why, "no disk");
    }

    #[test]
    fn a_process_that_pinned_itself_becomes_the_core_on_the_cpus_it_started_with() {
        let all = cpus::usable().unwrap();
        let first = all[..1].to_vec();
        let pinned = std::thread::spawn(move || {
            cpus::pin_first(&first).unwrap();
            let mut ready = Vec::new();
            becomes(|| {
                ready = cpus::usable().unwrap();
                true
            });
            ready
        });
        assert_eq!(pinned.join().unwrap(), all);
    }

    #[test]
    fn a_build_names_its_commit_by_either_hash_and_nothing_else() {
        assert_eq!(commit(&"0a".repeat(20)), Some(BlobId::Sha1([10; 20])));
        assert_eq!(commit(&"0b".repeat(32)), Some(BlobId::Sha256([11; 32])));
        assert_eq!(commit("0a0b"), None);
        assert_eq!(commit("main"), None);
    }

    #[test]
    fn a_process_is_the_core_it_became_and_what_it_starts_is_not() {
        let left = leaving(7, blob_named_as(&blob(7)));
        assert_eq!(left_to(7, &left).unwrap(), *blob_named_as(&blob(7)));
        assert_eq!(blob_read(&left_to(7, &left).unwrap()), Some(blob(7)));
        assert_eq!(left_to(8, &left), None);
        assert_eq!(left_to(7, OsStr::new("nonsense")), None);
        assert_eq!(blob_read(OsStr::new("nonsense")), None);
    }

    fn left_by<'a>(command: &'a Command, variable: &str) -> Option<Option<&'a OsStr>> {
        let mut envs = command.get_envs();
        envs.find_map(|(name, value)| (name == variable).then_some(value))
    }

    #[test]
    fn a_core_asked_to_start_again_runs_the_file_it_was_started_with_and_no_core_it_left() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        take(dir.path(), Role::Node, 3, &blob(1), b"bad").unwrap();
        let bad = newest(dir.path(), Role::Node).unwrap().unwrap();
        let core = command(dir.path(), Role::Node, &bad).unwrap();
        let process = std::process::id();
        let left = left_by(&core, STARTED_WITH).flatten().unwrap();
        let file = PathBuf::from(left_to(process, left).unwrap());
        assert_eq!(file, std::env::current_exe().unwrap());
        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        moves::runs_the_file_it_is_started_with(dir.path(), Role::Node).unwrap();
        let again = anew(&file, Some(91)).unwrap();
        assert_eq!(Path::new(again.get_program()), file);
        assert_eq!(left_by(&again, RUNNING), Some(None), "it is no core yet");
        assert_eq!(left_by(&again, STARTED_WITH), Some(None));
        let asked = left_by(&again, ASKED_AT).flatten().unwrap();
        assert_eq!(left_to(process, asked).unwrap(), "91");
        assert_eq!(starts(&workspace), None, "nor becomes one");
    }

    #[test]
    fn a_process_whose_file_is_gone_starts_again_as_the_program_it_runs() {
        let gone = tempfile::tempdir().unwrap().path().join("ducktape");
        let again = anew(&gone, Some(91)).unwrap();
        assert_eq!(Path::new(again.get_program()), own_program().unwrap());
    }
}
