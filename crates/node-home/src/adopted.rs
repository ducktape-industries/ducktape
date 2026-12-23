//! The core a network's vote names for a protocol version on this platform (`abi::protocol::CORES`), kept in
//! a workspace's `core/<version>/`, or that it names none. A `ducktape run` or `halo` there becomes the
//! one last named as it starts, and again in place when the network adopts a newer one while it runs.
use std::io::{ErrorKind, Write as _};
use std::net::TcpListener;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use abi::BlobId;
use abi::carrier::Runs;
use abi::open::Open;
use abi::protocol::{Binary, Core, Platform};

use crate::{Error, Hold, On as _, Result, Workspace, cpus, service};

const FOLDER: &str = "core";
const PART: &str = ".part";
const RUNS: u32 = 0o755;
const READS: u32 = 0o644;
const RUNNING: &str = "DUCKTAPE_CORE";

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
    /// The workspace already holds the one the vote adopted.
    Taken,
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
        (false, true) => Due::Taken,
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
    let path = folder(workspace, version).join(role.taken());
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
    let dir = folder(workspace, version);
    std::fs::create_dir_all(&dir).on(dir.display())?;
    placed(&dir.join(role.file()), body, RUNS)?;
    placed(&dir.join(role.taken()), &abi::encode(blob), READS)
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
    named_for(std::process::id(), &std::env::var(RUNNING).ok()?)
}

/// What this process tells its network it runs.
pub fn runs(protocol: u64) -> Open<Runs> {
    Open::of(&Runs {
        commit: crate::build_commit().and_then(commit),
        core: running(),
        protocol,
    })
}

/// A build's commit as nodes tell it, out of the hex it is written in.
pub fn commit(named: &str) -> Option<BlobId> {
    let id = hex::decode(named).ok()?;
    let sha1 = <[u8; 20]>::try_from(id.as_slice()).map(BlobId::Sha1);
    let sha256 = <[u8; 32]>::try_from(id.as_slice()).map(BlobId::Sha256);
    sha1.or(sha256).ok()
}

fn naming(process: u32, blob: &BlobId) -> String {
    format!("{process}:{}", hex::encode(abi::encode(blob)))
}

fn named_for(process: u32, named: &str) -> Option<BlobId> {
    let (pid, blob) = named.split_once(':')?;
    let for_this_process = pid.parse() == Ok(process);
    let blob = hex::decode(blob).ok().filter(|_| for_this_process)?;
    abi::decode(&blob).ok()
}

/// Why a process did not become the adopted program.
#[derive(Debug, PartialEq, Eq)]
pub enum Stayed {
    /// It was asked to stop first.
    Asked,
    Failed(String),
}

/// Turns a file that executes protocol versions up to `executes` into the adopted program it is to
/// run as, if there is another one.
pub fn become_at_start(
    workspace: &Workspace,
    role: Role,
    executes: u64,
) -> std::result::Result<(), String> {
    let follows = workspace.settings().map_err(said)?.follows_the_core();
    if !follows {
        return Ok(());
    }
    let named = named_last(workspace.dir(), role, executes).map_err(said)?;
    let running = running();
    match named.filter(|named| running != Some(named.blob)) {
        Some(named) => {
            let error = command(&named).exec();
            Err(unstarted(&named, &error))
        }
        None => Ok(()),
    }
}

/// Turns this process into the newest adopted program, or says why it stayed what it is. Whether a
/// stop was asked is read last, right before the program runs.
pub fn become_in_place(
    workspace: &Workspace,
    role: Role,
    http: &TcpListener,
    hold: &Hold,
    stop_was_asked: impl FnOnce() -> bool,
) -> Stayed {
    let newest = match newest(workspace.dir(), role) {
        Ok(Some(newest)) => newest,
        Ok(None) => return Stayed::Failed("the adopted core left this workspace".to_owned()),
        Err(error) => return Stayed::Failed(error.to_string()),
    };
    let mut command = command(&newest);
    let handed = hold
        .handed()
        .map_err(said)
        .and_then(|hold| service::hand_on(&mut command, http, hold))
        .and_then(|()| cpus::unpin_first().map_err(said));
    if let Err(why) = handed {
        return Stayed::Failed(why);
    }
    if stop_was_asked() {
        return Stayed::Asked;
    }
    let error = command.exec();
    Stayed::Failed(unstarted(&newest, &error))
}

fn command(newest: &Newest) -> Command {
    let mut command = Command::new(&newest.program);
    command
        .args(std::env::args_os().skip(1))
        .env(RUNNING, naming(std::process::id(), &newest.blob));
    command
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
    file.sync_all().on(part.display())?;
    std::fs::rename(&part, path).on(path.display())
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
        assert_eq!(due_on(Role::Node, LINUX, Some(1), None), Due::Taken);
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

    #[test]
    fn a_workspace_that_does_not_follow_the_core_leaves_a_process_as_it_is() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        take(dir.path(), Role::Node, 3, &blob(1), b"three").unwrap();
        let program = newest(dir.path(), Role::Node).unwrap().unwrap().program;
        let unstarting = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(program, unstarting).unwrap();
        let unstarted = become_at_start(&workspace, Role::Node, 3).unwrap_err();
        assert!(unstarted.contains("does not start"), "{unstarted}");
        std::fs::write(workspace.settings_file(), "follow_core = false\n").unwrap();
        assert_eq!(become_at_start(&workspace, Role::Node, 3), Ok(()));
    }

    fn becomes(stop_was_asked: impl FnOnce() -> bool) -> Stayed {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        take(dir.path(), Role::Node, 3, &blob(1), b"three").unwrap();
        let hold = workspace.hold(crate::Holder::Run).unwrap();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        become_in_place(&workspace, Role::Node, &http, &hold, stop_was_asked)
    }

    #[test]
    fn a_stop_asked_before_a_process_becomes_the_core_ends_it_instead() {
        assert_eq!(becomes(|| true), Stayed::Asked);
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
        let named = naming(7, &blob(7));
        assert_eq!(named_for(7, &named), Some(blob(7)));
        assert_eq!(named_for(8, &named), None);
        assert_eq!(named_for(7, "nonsense"), None);
    }
}
