//! A kept command's keeper: its parent in a session of its own, so the command lives on when the
//! halo that started it goes. It holds its folder's lock for its life, runs the command or a run's
//! steps in turn, writes their output as its keeping says, takes a stop and leaves the end there,
//! beside what the command used.
mod capture;

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use rustix::fs::{FlockOperation, Mode, OFlags};
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};

use super::cgroup::{OOM_SCORE_ADJ, Runs};
use super::decide::{self, End, Ending};
use super::used;
use crate::placed::{asks, beyond, dialogue};

pub const VERB: &str = "keep";
pub const IMAGE: &str = "image";
pub(in crate::placed) const IMAGES: &str = "images";
pub const OWN: &str = "halo";
const LOCK: &str = "keeper.lock";
const STOP: &str = "stop";
const END: &str = "end";
const END_WRITING: &str = "end.new";
const LOG: &str = "log";
const OUT: &str = "stdout";
const ERR: &str = "stderr";
const RUN: &str = "run";
const LOGGED: &str = "log";
const ANSWERED: &str = "answer";
const DIALOGUE: &str = "dialogue";
const WITHIN: &str = "--within";
const READ: &str = "--read";
const WRITE: &str = "--write";
const PID: &str = "pid";
const STEPS: &str = "steps";
/// Which step of a run goes on now, by its place among them.
const STEP_NOW: &str = "step";
const SELF_IMAGE: &str = "/proc/self/exe";
#[cfg(target_os = "linux")]
const MAPS: &str = "/proc/self/maps";
const LOCK_FD: RawFd = 3;
const STOP_FD: RawFd = 4;
const HANDED_ABOVE: RawFd = 10;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kept {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
        stopped: bool,
    },
    Unstarted(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keeping {
    Run,
    Logged(PathBuf),
    Answered,
    /// Its input written and its output read while it runs, by whoever keeps it.
    Dialogue,
}

impl Keeping {
    fn args(&self) -> Vec<OsString> {
        match self {
            Keeping::Run => vec![RUN.into()],
            Keeping::Logged(log) => vec![LOGGED.into(), log.into()],
            Keeping::Answered => vec![ANSWERED.into()],
            Keeping::Dialogue => vec![DIALOGUE.into()],
        }
    }

    fn read(args: &mut impl Iterator<Item = OsString>) -> Result<Keeping, String> {
        let how = args.next().ok_or("the keeper is told no keeping")?;
        match how.to_str() {
            Some(RUN) => Ok(Keeping::Run),
            Some(ANSWERED) => Ok(Keeping::Answered),
            Some(DIALOGUE) => Ok(Keeping::Dialogue),
            Some(LOGGED) => (args.next().map(|log| Keeping::Logged(PathBuf::from(log))))
                .ok_or_else(|| "the keeper is told to log nowhere".to_owned()),
            _ => Err(format!("{} is no keeping", how.to_string_lossy())),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Within {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
}

impl Within {
    fn args(&self) -> Vec<OsString> {
        let mut args = vec![OsString::from(WITHIN)];
        for path in &self.read {
            args.extend([OsString::from(READ), path.into()]);
        }
        for path in &self.write {
            args.extend([OsString::from(WRITE), path.into()]);
        }
        args
    }

    fn command(self, program: &OsStr) -> Result<Command, String> {
        let rules = sandbox::Rules {
            read: self.read,
            write: self.write,
            net: sandbox::Net::Host,
        };
        let confined = (rules.confined(sandbox::Pids::Shared))
            .map_err(|refused| format!("this computer confines no shell: {refused}"))?;
        Ok(confined.command(program))
    }
}

pub struct Handed {
    lock: OwnedFd,
    stop: OwnedFd,
}

#[cfg(target_os = "linux")]
pub fn own_image() -> io::Result<PathBuf> {
    Ok(PathBuf::from(format!("/proc/{}/exe", std::process::id())))
}

#[cfg(not(target_os = "linux"))]
pub fn own_image() -> io::Result<PathBuf> {
    std::env::current_exe()
}

/// The halo's own program as what it confines is shown it, and what is read to start it: on Linux, its folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub program: PathBuf,
    pub read: PathBuf,
}

pub fn handed(folder: &Path) -> io::Result<Handed> {
    let lock =
        (File::options().create(true).truncate(false).write(true)).open(folder.join(LOCK))?;
    rustix::fs::flock(&lock, FlockOperation::NonBlockingLockExclusive)?;
    removed_if_there(&folder.join(END))?;
    removed_if_there(&folder.join(PID))?;
    let stop = folder.join(STOP);
    removed_if_there(&stop)?;
    let named = CString::new(stop.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: named is a NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(named.as_ptr(), 0o600) };
    if made != 0 {
        return Err(io::Error::last_os_error());
    }
    let stop = rustix::fs::open(&stop, OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())?;
    Ok(Handed {
        lock: lock.into(),
        stop,
    })
}

fn removed_if_there(at: &Path) -> io::Result<()> {
    match std::fs::remove_file(at) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

pub fn launched(folder: &Path, steps: &[Command], runs: &Runs) -> Result<(), String> {
    let image =
        own_image().map_err(|error| format!("this halo's own program is not found: {error}"))?;
    stepped_into(folder, steps)?;
    let mut keeper = Command::new(&image);
    keeper.env_clear();
    entering(&mut keeper, runs);
    let handed = handed(folder)
        .map_err(|error| format!("the run's folder hands its keeper nothing: {error}"))?;
    told(&mut keeper, folder, &Keeping::Run, None, &[]);
    started(keeper, &handed, &Keeping::Run, None)
        .map_err(|error| format!("the run's keeper does not start: {error}"))
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Step {
    argv: Vec<Vec<u8>>,
    env: Vec<(Vec<u8>, Vec<u8>)>,
    cwd: Option<Vec<u8>>,
}

impl Step {
    fn of(command: &Command) -> Step {
        let bytes = |text: &OsStr| text.as_bytes().to_vec();
        let argv = std::iter::once(command.get_program()).chain(command.get_args());
        let env =
            (command.get_envs()).filter_map(|(name, value)| Some((bytes(name), bytes(value?))));
        Step {
            argv: argv.map(bytes).collect(),
            env: env.collect(),
            cwd: command.get_current_dir().map(|dir| bytes(dir.as_os_str())),
        }
    }

    fn command(self) -> Result<Command, String> {
        let mut argv = self.argv.into_iter().map(OsString::from_vec);
        let program = argv.next().ok_or("a step names no command")?;
        let mut command = Command::new(program);
        command.args(argv).env_clear();
        let env = self.env.into_iter();
        command
            .envs(env.map(|(name, value)| (OsString::from_vec(name), OsString::from_vec(value))));
        if let Some(cwd) = self.cwd {
            command.current_dir(OsString::from_vec(cwd));
        }
        Ok(command)
    }
}

fn stepped_into(folder: &Path, steps: &[Command]) -> Result<(), String> {
    let steps: Vec<Step> = steps.iter().map(Step::of).collect();
    let text = serde_json::to_vec(&steps).map_err(|error| error.to_string())?;
    let written = std::fs::write(folder.join(STEPS), text);
    written.map_err(|error| format!("the run's steps were not written: {error}"))
}

fn steps_read(folder: &Path) -> Result<Vec<Command>, String> {
    let text = std::fs::read(folder.join(STEPS))
        .map_err(|error| format!("the run's steps were not read: {error}"))?;
    let steps: Vec<Step> = serde_json::from_slice(&text)
        .map_err(|error| format!("the run's steps do not read: {error}"))?;
    steps.into_iter().map(Step::command).collect()
}

pub fn kept_launched(
    folder: &Path,
    keeping: &Keeping,
    mut keeper: Command,
    within: Option<&Within>,
    argv: &[OsString],
) -> Result<u32, String> {
    let unstarted = |error: io::Error| format!("the command's keeper does not start: {error}");
    let unhanded =
        |error: io::Error| format!("the command's folder hands its keeper nothing: {error}");
    let handed = handed(folder).map_err(unhanded)?;
    if *keeping == Keeping::Dialogue {
        dialogue::made(folder).map_err(unhanded)?;
    }
    told(&mut keeper, folder, keeping, within, argv);
    let (mut heard, report) = io::pipe().map_err(unstarted)?;
    started(keeper, &handed, keeping, Some(report)).map_err(unstarted)?;
    drop(handed);
    let mut said = Vec::new();
    heard.read_to_end(&mut said).map_err(unstarted)?;
    match pid(folder) {
        Some(pid) => Ok(pid),
        None => Err(match ended(folder) {
            Ok(Kept::Unstarted(why)) => why,
            Ok(Kept::Exited { .. }) => "the command's keeper showed no command".to_owned(),
            Err(why) => why,
        }),
    }
}

pub fn entering(keeper: &mut Command, runs: &Runs) {
    let Runs { keepers, cpus } = runs;
    if keepers.is_none() && cpus.is_none() {
        return;
    }
    keeper.arg("enter");
    if let Some(keepers) = keepers {
        keeper.arg("--keepers").arg(keepers);
        keeper.arg("--oom").arg(OOM_SCORE_ADJ);
    }
    if let Some(cpus) = cpus {
        keeper.arg("--cpus").arg(cpus.to_string());
    }
    keeper.arg("--").arg(SELF_IMAGE);
}

fn told(
    keeper: &mut Command,
    folder: &Path,
    keeping: &Keeping,
    within: Option<&Within>,
    argv: &[OsString],
) {
    keeper.arg(VERB).arg(folder).args(keeping.args());
    keeper.args(within.map(Within::args).unwrap_or_default());
    keeper.arg("--").args(argv);
    keeper
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
}

fn started(
    mut keeper: Command,
    handed: &Handed,
    keeping: &Keeping,
    report: Option<io::PipeWriter>,
) -> io::Result<()> {
    if let Some(report) = report {
        keeper.stdout(report);
    }
    let lock = rustix::io::fcntl_dupfd_cloexec(&handed.lock, HANDED_ABOVE)?;
    let stop = rustix::io::fcntl_dupfd_cloexec(&handed.stop, HANDED_ABOVE)?;
    let (lock_at, stop_at) = (lock.as_raw_fd(), stop.as_raw_fd());
    let private = *keeping == Keeping::Run;
    // SAFETY: the hook calls only setsid, umask and dup2, which are async-signal-safe.
    unsafe {
        keeper.pre_exec(move || {
            let apart = libc::setsid() >= 0;
            if private {
                libc::umask(0o077);
            }
            let lock_handed = libc::dup2(lock_at, LOCK_FD) == LOCK_FD;
            let stop_handed = libc::dup2(stop_at, STOP_FD) == STOP_FD;
            let handed = apart & lock_handed & stop_handed;
            match handed {
                true => Ok(()),
                false => Err(io::Error::last_os_error()),
            }
        });
    }
    let mut child = tokio::process::Command::from(keeper).spawn()?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

pub fn keep() -> ExitCode {
    // SAFETY: the halo that starts a keeper hands it fds 3 and 4 and nothing else owns them here.
    let handed = unsafe {
        Handed {
            lock: OwnedFd::from_raw_fd(LOCK_FD),
            stop: OwnedFd::from_raw_fd(STOP_FD),
        }
    };
    let report = reporting();
    let Ok((folder, keeping, within, command)) = asked(std::env::args_os().skip(2)) else {
        return ExitCode::from(2);
    };
    let made = match &keeping {
        Keeping::Run => steps_read(&folder),
        Keeping::Logged(_) | Keeping::Answered | Keeping::Dialogue => {
            commanded(within, &command).map(|run| vec![run])
        }
    };
    let runs = match made {
        Ok(runs) => runs,
        Err(why) => {
            let _ = written(&folder, &Kept::Unstarted(why));
            drop((handed, report));
            return ExitCode::from(1);
        }
    };
    match kept(&folder, &keeping, runs, handed, report) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::from(1),
    }
}

type Asked = (PathBuf, Keeping, Option<Within>, Vec<OsString>);

fn commanded(within: Option<Within>, command: &[OsString]) -> Result<Command, String> {
    let (program, args) = command.split_first().ok_or("the keeper names no command")?;
    let mut run = match within {
        Some(within) => within.command(program)?,
        None => Command::new(program),
    };
    run.args(args);
    Ok(run)
}

fn asked(args: impl IntoIterator<Item = OsString>) -> Result<Asked, String> {
    let mut args = args.into_iter();
    let folder = args.next().ok_or("the keeper names no folder")?;
    let keeping = Keeping::read(&mut args)?;
    let mut within: Option<Within> = None;
    loop {
        let arg = args.next().ok_or("the keeper names no command")?;
        let reading = match arg.to_str() {
            Some("--") => break,
            Some(WITHIN) => {
                within = Some(Within::default());
                continue;
            }
            Some(READ) => true,
            Some(WRITE) => false,
            _ => {
                let said = arg.to_string_lossy();
                return Err(format!("{said} is no argument of the keeper"));
            }
        };
        let path = PathBuf::from(args.next().ok_or("the keeper names a reach with no path")?);
        let reach = within
            .as_mut()
            .ok_or("the keeper names a reach outside --within")?;
        match reading {
            true => reach.read.push(path),
            false => reach.write.push(path),
        }
    }
    let command: Vec<OsString> = args.collect();
    Ok((PathBuf::from(folder), keeping, within, command))
}

fn reporting() -> Option<OwnedFd> {
    // SAFETY: fd 1 is the stdout the halo handed this keeper, and F_DUPFD_CLOEXEC only copies it.
    let report = unsafe { libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, HANDED_ABOVE) };
    let null = File::options().write(true).open("/dev/null");
    // SAFETY: fd 1 is replaced by /dev/null, or closed, so the copy alone holds what it named.
    unsafe {
        match &null {
            Ok(null) => libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO),
            Err(_) => libc::close(libc::STDOUT_FILENO),
        };
    }
    // SAFETY: report is the descriptor fcntl just made, owned by nothing else.
    (report >= 0).then(|| unsafe { OwnedFd::from_raw_fd(report) })
}

fn shown(folder: &Path, pid: u32, report: Option<OwnedFd>) {
    let _ = std::fs::write(folder.join(PID), pid.to_string());
    drop(report);
}

pub fn pid(folder: &Path) -> Option<u32> {
    std::fs::read_to_string(folder.join(PID))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub fn kept(
    folder: &Path,
    keeping: &Keeping,
    runs: Vec<Command>,
    handed: Handed,
    report: Option<OwnedFd>,
) -> io::Result<()> {
    let Handed { lock, stop } = handed;
    rustix::io::fcntl_setfd(&lock, rustix::io::FdFlags::CLOEXEC)?;
    rustix::io::fcntl_setfd(&stop, rustix::io::FdFlags::CLOEXEC)?;
    let _unmeasured_while_it_runs = used::began(folder);
    let held = asks::heard_while_running(folder)
        .and_then(|asked| Ok((asked, beyond::heard_while_running(folder)?)));
    let kept = held
        .map_err(|error| format!("the command's folder is not kept open: {error}"))
        .and_then(|_held| ran(folder, keeping, runs, stop, report))
        .unwrap_or_else(Kept::Unstarted);
    let _unmeasured = used::ended(folder);
    let written = written(folder, &kept);
    drop(lock);
    written
}

#[cfg(target_os = "linux")]
pub fn image_kept(root: &Path, folder: &Path) -> Result<Image, String> {
    let shown = image_shown(root)?;
    let kept = folder.join(IMAGE);
    super::backend::fresh(&kept)
        .and_then(|()| linked_into(&shown.read, &kept).map_err(|error| error.to_string()))
        .map_err(|error| format!("the halo's own program is not shown to the run: {error}"))?;
    Ok(image_in(kept))
}

#[cfg(not(target_os = "linux"))]
pub fn image_kept(root: &Path, _: &Path) -> Result<Image, String> {
    image_shown(root)
}

#[cfg(target_os = "linux")]
pub fn image_shown(root: &Path) -> Result<Image, String> {
    let images = running_image(root)
        .map_err(|error| format!("the halo's own program is not shown: {error}"))?;
    Ok(image_in(images))
}

#[cfg(not(target_os = "linux"))]
pub fn image_shown(_: &Path) -> Result<Image, String> {
    let program =
        own_image().map_err(|error| format!("the halo's own program is not found: {error}"))?;
    Ok(Image {
        read: program.clone(),
        program,
    })
}

#[cfg(target_os = "linux")]
fn image_in(folder: PathBuf) -> Image {
    Image {
        program: folder.join(OWN),
        read: folder,
    }
}

#[cfg(target_os = "linux")]
fn linked_into(images: &Path, kept: &Path) -> io::Result<()> {
    for entry in std::fs::read_dir(images)? {
        let entry = entry?;
        std::fs::hard_link(entry.path(), kept.join(entry.file_name()))?;
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn libraries_run_from_the_folder_of(
    program: &Path,
    maps: &[u8],
) -> std::collections::BTreeSet<PathBuf> {
    let mapped = maps.split(|byte| *byte == b'\n').filter_map(|line| {
        let mut fields = line.splitn(6, |byte| *byte == b' ');
        let runs = fields.nth(1)?.contains(&b'x');
        let file = Path::new(OsStr::from_bytes(fields.nth(3)?.trim_ascii_start()));
        runs.then_some(file)
    });
    mapped
        .filter(|file| *file != program && file.parent() == program.parent())
        .map(Path::to_path_buf)
        .collect()
}

/// The folder of the program this halo runs, copied once by each program with the libraries beside it: a halo that
/// becomes a voted core stays the same process under the same id, and only what it holds in memory begins anew.
#[cfg(target_os = "linux")]
fn running_image(root: &Path) -> io::Result<PathBuf> {
    static MADE: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let images = root.join(IMAGES);
    let image = images.join(OWN);
    let mut made = MADE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if made.contains(&image) && image.exists() {
        return Ok(images);
    }
    std::fs::create_dir_all(&images)?;
    for entry in std::fs::read_dir(&images)? {
        removed_if_there(&entry?.path())?;
    }
    let program = std::env::current_exe()?;
    for library in libraries_run_from_the_folder_of(&program, &std::fs::read(MAPS)?) {
        let name = library.file_name().unwrap_or_default();
        std::fs::copy(&library, images.join(name))?;
    }
    let making = image.with_extension("new");
    written_apart(Path::new(SELF_IMAGE), &making)?;
    std::fs::rename(&making, &image)?;
    made.insert(image);
    Ok(images)
}

#[cfg(target_os = "linux")]
fn written_apart(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let to = CString::new(to.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: the child only closes, opens, reads and writes through syscalls, allocating nothing, then calls _exit.
    let writer = unsafe { libc::fork() };
    if writer == 0 {
        let all = libc::c_uint::MAX;
        // SAFETY: close_range drops this child's copies of every descriptor the halo had open, none of which it uses.
        let apart = unsafe { libc::syscall(libc::SYS_close_range, 0u32, all, 0u32) };
        let ended = match apart {
            0 => match copied(&from, &to) {
                Ok(()) => 0,
                Err(errno) => errno.raw_os_error(),
            },
            _ => io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::EIO),
        };
        // SAFETY: _exit ends this forked child without running anything the parent registered.
        unsafe { libc::_exit(ended) };
    }
    if writer < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut status = 0;
    // SAFETY: writer is this process's own child and status outlives the call.
    if unsafe { libc::waitpid(writer, &mut status, 0) } != writer {
        return Err(io::Error::last_os_error());
    }
    match (libc::WIFEXITED(status), libc::WEXITSTATUS(status)) {
        (true, 0) => Ok(()),
        (true, errno) => Err(io::Error::from_raw_os_error(errno)),
        (false, _) => Err(io::Error::other("the image's writer did not exit")),
    }
}

#[cfg(target_os = "linux")]
fn copied(from: &std::ffi::CStr, to: &std::ffi::CStr) -> rustix::io::Result<()> {
    let writing = OFlags::WRONLY | OFlags::CREATE | OFlags::TRUNC | OFlags::CLOEXEC;
    let into = rustix::fs::open(to, writing, Mode::RWXU)?;
    let out_of = rustix::fs::open(from, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    rustix::fs::fchmod(
        &into,
        Mode::from_bits_truncate(rustix::fs::fstat(&out_of)?.st_mode),
    )?;
    let mut chunk = [0u8; 1 << 16];
    loop {
        let read = rustix::io::read(&out_of, &mut chunk[..])?;
        if read == 0 {
            return Ok(());
        }
        let mut left = &chunk[..read];
        while !left.is_empty() {
            left = &left[rustix::io::write(&into, left)?..];
        }
    }
}

fn ran(
    folder: &Path,
    keeping: &Keeping,
    runs: Vec<Command>,
    stop: OwnedFd,
    report: Option<OwnedFd>,
) -> Result<Kept, String> {
    let stopped = Arc::new(AtomicBool::new(false));
    let running = Arc::new(AtomicU32::new(0));
    let (heard, at) = (stopped.clone(), running.clone());
    let kept = folder.to_owned();
    std::thread::spawn(move || stop_heard(&kept, stop, &at, &heard));
    let mut report = report;
    let mut last = None;
    for (number, run) in runs.into_iter().enumerate() {
        if stopped.load(Ordering::SeqCst) {
            break;
        }
        if *keeping == Keeping::Run {
            std::fs::write(folder.join(STEP_NOW), number.to_string())
                .map_err(|error| format!("the run's step was not kept: {error}"))?;
        }
        let status = stepped(folder, keeping, run, (&running, &stopped), report.take())?;
        last = Some(status);
        if !status.success() {
            break;
        }
    }
    Ok(Kept::Exited {
        code: last.and_then(|status| status.code()),
        signal: last.and_then(|status| status.signal()),
        stopped: stopped.load(Ordering::SeqCst),
    })
}

fn stepped(
    folder: &Path,
    keeping: &Keeping,
    mut run: Command,
    (running, stopped): (&AtomicU32, &AtomicBool),
    report: Option<OwnedFd>,
) -> Result<ExitStatus, String> {
    let program = run.get_program().to_string_lossy().into_owned();
    run.stdin(Stdio::null());
    let captured = output(folder, keeping, &mut run)?;
    match keeping {
        Keeping::Run => super::group::own_group(&mut run),
        Keeping::Logged(_) | Keeping::Answered | Keeping::Dialogue => {
            super::group::command_group(&mut run);
        }
    }
    let spawned = run.spawn();
    drop(run);
    let mut child = spawned.map_err(|error| format!("{program} does not start: {error}"))?;
    let pid = child.id();
    running.store(pid, Ordering::SeqCst);
    let stopped_before_it_was_seen = stopped.load(Ordering::SeqCst);
    if stopped_before_it_was_seen {
        end_whole(folder, pid);
    }
    shown(folder, pid, report);
    let finish = captured.map(capture::Capture::start);
    let status = child.wait();
    let clears_group = matches!(keeping, Keeping::Run | Keeping::Dialogue);
    if clears_group {
        end_whole(folder, pid);
    }
    if let Some(finish) = finish {
        finish();
    }
    status.map_err(|error| format!("the command was not waited on: {error}"))
}

fn output(
    folder: &Path,
    keeping: &Keeping,
    run: &mut Command,
) -> Result<Option<capture::Capture>, String> {
    let unopened = |error: io::Error| format!("the command's output does not open: {error}");
    let appended = |at: &Path| File::options().append(true).create(true).open(at);
    match keeping {
        Keeping::Run => {
            let log = appended(folder.join(LOG).as_path()).map_err(unopened)?;
            capture::Capture::attach(run, log)
                .map(Some)
                .map_err(unopened)
        }
        Keeping::Logged(log) => {
            let log = appended(log.as_path()).map_err(unopened)?;
            let output = log.try_clone().map_err(unopened)?;
            run.stdout(output).stderr(log);
            Ok(None)
        }
        Keeping::Answered => {
            let out = File::create(folder.join(OUT)).map_err(unopened)?;
            let err = File::create(folder.join(ERR)).map_err(unopened)?;
            run.stdout(out).stderr(err);
            Ok(None)
        }
        Keeping::Dialogue => {
            let (input, copying) = dialogue::Copying::opened(folder).map_err(unopened)?;
            let err = File::create(folder.join(ERR)).map_err(unopened)?;
            run.stdin(input).stderr(err);
            capture::Capture::attach_dialogue(run, copying)
                .map(Some)
                .map_err(unopened)
        }
    }
}

/// What marks the command kept in `folder` on a Mac, where a command that is fully confined ends with
/// all it started by its mark, as on Linux by its process namespace.
pub fn mark(folder: &Path) -> String {
    use sha2::{Digest as _, Sha256};
    let named = Sha256::digest(folder.as_os_str().as_bytes());
    format!("ducktape.kept.{}", hex::encode(named))
}

fn end_whole(folder: &Path, pid: u32) {
    let _ = super::group::kill_group(pid);
    end_marked(folder);
}

#[cfg(target_os = "macos")]
fn end_marked(folder: &Path) {
    let _ = sandbox::end_marked(&mark(folder));
}

#[cfg(not(target_os = "macos"))]
fn end_marked(_: &Path) {}

fn stop_heard(folder: &Path, stop: OwnedFd, running: &AtomicU32, stopped: &AtomicBool) {
    let mut asked = [0u8; 1];
    let heard = File::from(stop).read(&mut asked).is_ok_and(|read| read > 0);
    if !heard {
        return;
    }
    stopped.store(true, Ordering::SeqCst);
    let pid = running.load(Ordering::SeqCst);
    let a_step_started = pid != 0;
    if a_step_started {
        end_whole(folder, pid);
    }
}

fn written(folder: &Path, kept: &Kept) -> io::Result<()> {
    let text = serde_json::to_vec(kept).map_err(io::Error::other)?;
    let writing = folder.join(END_WRITING);
    std::fs::write(&writing, text)?;
    std::fs::rename(&writing, folder.join(END))
}

pub fn stop(folder: &Path) -> io::Result<()> {
    let flags = OFlags::WRONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
    match rustix::fs::open(folder.join(STOP), flags, Mode::empty()) {
        Ok(fifo) => rustix::io::write(&fifo, &[1])
            .map(drop)
            .map_err(io::Error::from),
        Err(rustix::io::Errno::NXIO | rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn ended(folder: &Path) -> Result<Kept, String> {
    let lock = File::open(folder.join(LOCK))
        .map_err(|error| format!("the command's keeper left no lock: {error}"))?;
    gone(&lock).map_err(|error| format!("the command's keeper was not waited on: {error}"))?;
    match std::fs::read(folder.join(END)) {
        Ok(text) => serde_json::from_slice(&text)
            .map_err(|error| format!("the command's end does not read: {error}")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            end_marked(folder);
            Err("the command's keeper ended leaving no end, so the command was lost".to_owned())
        }
        Err(error) => Err(format!("the command's end was not read: {error}")),
    }
}

pub fn running(folder: &Path) -> bool {
    let Ok(lock) = File::open(folder.join(LOCK)) else {
        return false;
    };
    match rustix::fs::flock(&lock, FlockOperation::NonBlockingLockShared) {
        Ok(()) => {
            let _ = rustix::fs::flock(&lock, FlockOperation::Unlock);
            false
        }
        Err(errno) => errno == rustix::io::Errno::WOULDBLOCK,
    }
}

pub fn step_now(folder: &Path) -> Option<u32> {
    let step = std::fs::read_to_string(folder.join(STEP_NOW)).ok()?;
    step.parse().ok()
}

pub fn answered(folder: &Path) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let read = |name: &str| match std::fs::read(folder.join(name)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        read => read,
    };
    Ok((read(OUT)?, read(ERR)?))
}

pub fn gone(lock: &File) -> io::Result<()> {
    loop {
        match rustix::fs::flock(lock, FlockOperation::LockShared) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(errno) => return Err(errno.into()),
            Ok(()) => return Ok(rustix::fs::flock(lock, FlockOperation::Unlock)?),
        }
    }
}

pub fn apart<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (said, heard) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = said.send(work());
    });
    heard
}

pub async fn waited(folder: &Path, stopping: &mut watch::Receiver<Ending>) -> (End, Ending) {
    let at = folder.to_path_buf();
    let mut end = apart(move || ended(&at));
    let kept = tokio::select! {
        kept = &mut end => kept,
        _ = decide::moved(stopping) => {
            let _ = stop(folder);
            end.await
        }
    };
    let kept = kept.map_err(|error| error.to_string());
    read(kept.and_then(|kept| kept), *stopping.borrow())
}

fn read(kept: Result<Kept, String>, ending: Ending) -> (End, Ending) {
    match kept {
        Ok(Kept::Exited {
            code: Some(code),
            stopped,
            ..
        }) => (End::Exited(code), stopped_or(ending, stopped)),
        Ok(Kept::Exited {
            code: None,
            stopped,
            ..
        }) => (End::Signalled, stopped_or(ending, stopped)),
        Ok(Kept::Unstarted(why)) => (
            End::Unwaited(format!("the run did not start: {why}")),
            ending,
        ),
        Err(why) => (End::Unwaited(why), ending),
    }
}

fn stopped_or(ending: Ending, stopped: bool) -> Ending {
    match (ending, stopped) {
        (Ending::Running, true) => Ending::Stopped,
        (ending, _) => ending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kept_in_turn(
        folder: &Path,
        keeping: Keeping,
        command: &[&str],
    ) -> std::thread::JoinHandle<()> {
        let handed = handed(folder).unwrap();
        let folder = folder.to_path_buf();
        let mut run = Command::new(command[0]);
        run.args(&command[1..]);
        std::thread::spawn(move || kept(&folder, &keeping, vec![run], handed, None).unwrap())
    }

    const SPEAKS: &[&str] = &["/bin/sh", "-c", "echo out; echo err >&2; exit 3"];

    fn exited(code: i32) -> Kept {
        Kept::Exited {
            code: Some(code),
            signal: None,
            stopped: false,
        }
    }

    #[test]
    fn a_kept_run_leaves_its_end_and_output_in_its_folder_and_frees_its_lock_only_then() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = kept_in_turn(dir.path(), Keeping::Run, SPEAKS);
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert_eq!(end, exited(3));
        let log = std::fs::read_to_string(dir.path().join(LOG)).unwrap();
        assert!(log.contains(" out\n"), "{log}");
        assert!(log.contains(" err\n"), "{log}");
    }

    #[test]
    fn an_answered_command_leaves_its_output_and_errors_apart_as_they_were_written() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = kept_in_turn(dir.path(), Keeping::Answered, SPEAKS);
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert_eq!(end, exited(3));
        let (out, err) = answered(dir.path()).unwrap();
        assert_eq!(
            (out.as_slice(), err.as_slice()),
            (&b"out\n"[..], &b"err\n"[..])
        );
    }

    #[test]
    fn a_logged_command_writes_its_output_as_it_was_written_into_the_log_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("7.log");
        let keeper = kept_in_turn(dir.path(), Keeping::Logged(log.clone()), SPEAKS);
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert_eq!(end, exited(3));
        let mut lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        assert_eq!(lines, ["err", "out"]);
        assert_eq!(answered(dir.path()).unwrap(), (Vec::new(), Vec::new()));
    }

    #[test]
    fn a_stop_through_the_folder_ends_the_run_and_its_end_says_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let waits_for_ever: &[&str] = match super::super::System::THIS {
            super::super::System::Mac => &["/bin/cat"],
            _ => &["/bin/sleep", "100000"],
        };
        let keeper = kept_in_turn(dir.path(), Keeping::Run, waits_for_ever);
        stop(dir.path()).unwrap();
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert!(matches!(end, Kept::Exited { stopped: true, .. }), "{end:?}");
    }

    #[test]
    fn a_commands_asks_folder_is_held_for_as_long_as_the_command_runs() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("asks");
        asks::folder_made(&at).unwrap();
        let up = at.join("asks").to_str().unwrap().to_owned();
        let runs = ["/bin/sh", "-c", "echo up > \"$0\"; exec sleep 100000", &up];
        let keeper = kept_in_turn(dir.path(), Keeping::Answered, &runs);
        assert_eq!(std::fs::read_to_string(&up).unwrap(), "up\n");
        let held = File::open(at.join("running")).unwrap();
        let taken = rustix::fs::flock(&held, FlockOperation::NonBlockingLockShared);
        assert_eq!(taken, Err(rustix::io::Errno::WOULDBLOCK));
        stop(dir.path()).unwrap();
        gone(&held).unwrap();
        keeper.join().unwrap();
    }

    #[test]
    fn a_stop_through_the_folder_ends_a_command_and_its_end_says_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = kept_in_turn(dir.path(), Keeping::Answered, &["/bin/sleep", "100000"]);
        stop(dir.path()).unwrap();
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert!(matches!(end, Kept::Exited { stopped: true, .. }), "{end:?}");
    }

    #[test]
    fn a_command_that_does_not_start_leaves_its_reason_as_its_end() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = kept_in_turn(dir.path(), Keeping::Run, &["/nonexistent/program"]);
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert!(
            matches!(&end, Kept::Unstarted(why) if why.contains("does not start")),
            "{end:?}"
        );
        let read = read(Ok(end), Ending::Running);
        assert!(
            matches!(read, (End::Unwaited(_), Ending::Running)),
            "{read:?}"
        );
    }

    #[test]
    fn a_folder_is_running_while_its_keeper_holds_it_and_no_longer() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!running(dir.path()));
        let held = handed(dir.path()).unwrap();
        assert!(running(dir.path()));
        drop(held);
        gone(&File::open(dir.path().join(LOCK)).unwrap()).unwrap();
        assert!(!running(dir.path()));
    }

    #[test]
    fn a_keeper_gone_without_an_end_reads_as_a_lost_run_and_a_stop_to_it_is_nothing_to_do() {
        let dir = tempfile::tempdir().unwrap();
        stop(dir.path()).unwrap();
        drop(handed(dir.path()).unwrap());
        stop(dir.path()).unwrap();
        let lost = ended(dir.path()).unwrap_err();
        assert!(lost.contains("lost"), "{lost}");
    }

    #[test]
    fn a_keeper_seen_gone_leaves_no_lock_on_any_copy_of_the_waiters_lock() {
        let dir = tempfile::tempdir().unwrap();
        drop(handed(dir.path()).unwrap());
        let lock = File::open(dir.path().join(LOCK)).unwrap();
        let forked = lock.try_clone().unwrap();
        gone(&lock).unwrap();
        assert!(!running(dir.path()));
        drop(handed(dir.path()).unwrap());
        drop((lock, forked));
    }

    #[test]
    fn a_folder_handed_again_refuses_while_its_keeper_holds_it_and_forgets_the_last_end() {
        let dir = tempfile::tempdir().unwrap();
        let first = handed(dir.path()).unwrap();
        assert!(handed(dir.path()).is_err());
        written(dir.path(), &Kept::Unstarted("before".into())).unwrap();
        drop(first);
        gone(&File::open(dir.path().join(LOCK)).unwrap()).unwrap();
        drop(handed(dir.path()).unwrap());
        assert!(!dir.path().join(END).exists());
    }

    #[test]
    fn a_runs_keeper_line_names_its_folder_and_keeping_and_its_steps_read_back_from_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut wrapped = Command::new("/opt/bwrap");
        wrapped
            .arg("--unshare-pid")
            .env_clear()
            .env("A", "1")
            .current_dir("/");
        let mut bare = Command::new("/bin/true");
        bare.env_clear();
        stepped_into(dir.path(), &[wrapped, bare]).unwrap();
        let read: Vec<Step> = (steps_read(dir.path()).unwrap().iter())
            .map(Step::of)
            .collect();
        let first = Step {
            argv: vec![b"/opt/bwrap".to_vec(), b"--unshare-pid".to_vec()],
            env: vec![(b"A".to_vec(), b"1".to_vec())],
            cwd: Some(b"/".to_vec()),
        };
        let second = Step {
            argv: vec![b"/bin/true".to_vec()],
            env: Vec::new(),
            cwd: None,
        };
        assert_eq!(read, [first, second]);
        let mut keeper = Command::new("/proc/7/exe");
        told(
            &mut keeper,
            Path::new("/w/runs/r"),
            &Keeping::Run,
            None,
            &[],
        );
        let line: Vec<String> = (keeper.get_args())
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(line, [VERB, "/w/runs/r", RUN, "--"]);
        let asked = asked(line.iter().skip(1).map(OsString::from)).unwrap();
        assert_eq!(asked.0, PathBuf::from("/w/runs/r"));
        assert_eq!(asked.1, Keeping::Run);
        assert_eq!(asked.2, None);
        assert!(asked.3.is_empty());
        assert!(super::asked(["/w".into(), "-x".into()]).is_err());
        assert!(super::asked(["/w".into(), RUN.into(), "-x".into()]).is_err());
    }

    #[test]
    fn a_runs_steps_run_in_turn_into_one_log_and_the_first_that_fails_ends_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let step = |script: &str| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        };
        let steps = [
            step("echo one"),
            step("echo two; exit 4"),
            step("echo three"),
        ];
        let handed = handed(dir.path()).unwrap();
        let folder = dir.path().to_path_buf();
        let keeper = std::thread::spawn(move || {
            kept(&folder, &Keeping::Run, steps.into(), handed, None).unwrap()
        });
        let end = ended(dir.path()).unwrap();
        keeper.join().unwrap();
        assert_eq!(end, exited(4));
        let log = std::fs::read_to_string(dir.path().join(LOG)).unwrap();
        assert!(log.contains(" one\n") && log.contains(" two\n"), "{log}");
        assert!(!log.contains("three"), "{log}");
    }

    #[test]
    fn each_keeping_reads_back_from_the_keepers_command_line_as_it_was_told() {
        let keepings = [
            Keeping::Run,
            Keeping::Answered,
            Keeping::Logged(PathBuf::from("/l/7.log")),
            Keeping::Dialogue,
        ];
        for keeping in keepings {
            let mut keeper = Command::new("/proc/7/exe");
            let ls = [OsString::from("ls")];
            told(&mut keeper, Path::new("/k"), &keeping, None, &ls);
            let line = keeper.get_args().skip(1).map(ToOwned::to_owned);
            let (_, read, _, _) = asked(line).unwrap();
            assert_eq!(read, keeping);
        }
        let nowhere = asked(["/k".into(), LOGGED.into()]).unwrap_err();
        assert!(nowhere.contains("nowhere"), "{nowhere}");
    }

    #[test]
    fn a_run_ended_by_a_stop_an_earlier_halo_sent_reads_as_stopped() {
        let stopped = Kept::Exited {
            code: None,
            signal: Some(9),
            stopped: true,
        };
        assert_eq!(
            read(Ok(stopped), Ending::Running),
            (End::Signalled, Ending::Stopped)
        );
        assert_eq!(
            read(Ok(exited(0)), Ending::Running),
            (End::Exited(0), Ending::Running)
        );
        assert_eq!(
            read(Ok(exited(0)), Ending::Dropped),
            (End::Exited(0), Ending::Dropped)
        );
    }

    #[test]
    fn a_keeper_shows_its_commands_pid_in_its_folder_before_it_closes_its_report() {
        use std::io::Read as _;
        let dir = tempfile::tempdir().unwrap();
        let handed = handed(dir.path()).unwrap();
        let (mut heard, report) = io::pipe().unwrap();
        let mut run = Command::new("/bin/sh");
        run.args(["-c", "echo $$"]);
        let folder = dir.path().to_path_buf();
        let report = Some(OwnedFd::from(report));
        let keeper = std::thread::spawn(move || {
            kept(&folder, &Keeping::Answered, vec![run], handed, report).unwrap()
        });
        let mut said = Vec::new();
        heard.read_to_end(&mut said).unwrap();
        let shown = pid(dir.path()).expect("the pid is shown before the report closes");
        assert_eq!(ended(dir.path()).unwrap(), exited(0));
        keeper.join().unwrap();
        let (out, _) = answered(dir.path()).unwrap();
        assert_eq!(String::from_utf8(out).unwrap().trim(), shown.to_string());
    }

    #[test]
    fn a_runs_keeper_enters_what_is_set_apart_then_keeps_the_run_as_the_program_it_entered() {
        let line = |keepers: Option<&str>, cpus: Option<Vec<usize>>| {
            let mut keeper = Command::new("/proc/7/exe");
            let runs = Runs {
                keepers: keepers.map(PathBuf::from),
                cpus: cpus.map(node_home::CpuList::of),
            };
            entering(&mut keeper, &runs);
            told(
                &mut keeper,
                Path::new("/w/runs/r"),
                &Keeping::Run,
                None,
                &[],
            );
            let line = keeper.get_args().map(|arg| arg.to_string_lossy());
            line.collect::<Vec<_>>().join(" ")
        };
        let keepers = Some("/c/keepers");
        let cpus = Some(vec![6, 7, 8]);
        let keeps = format!("{VERB} /w/runs/r {RUN} --");
        let leaf = format!("--keepers /c/keepers --oom {OOM_SCORE_ADJ}");
        assert_eq!(line(None, None), keeps);
        assert_eq!(
            line(keepers, None),
            format!("enter {leaf} -- {SELF_IMAGE} {keeps}")
        );
        assert_eq!(
            line(None, cpus.clone()),
            format!("enter --cpus 6,7,8 -- {SELF_IMAGE} {keeps}")
        );
        assert_eq!(
            line(keepers, cpus),
            format!("enter {leaf} --cpus 6,7,8 -- {SELF_IMAGE} {keeps}")
        );
    }

    #[test]
    fn a_keeper_reads_back_the_reach_it_confines_its_command_to_and_none_where_told_none() {
        let within = Within {
            read: vec![PathBuf::from("/usr"), PathBuf::from("/l/w")],
            write: vec![PathBuf::from("/w/21")],
        };
        let argv = [OsString::from("sh")];
        let mut keeper = Command::new("/proc/7/exe");
        told(
            &mut keeper,
            Path::new("/k"),
            &Keeping::Answered,
            Some(&within),
            &argv,
        );
        let line = keeper.get_args().skip(1).map(ToOwned::to_owned);
        let (_, _, read, command) = asked(line).unwrap();
        assert_eq!((read, command), (Some(within), argv.to_vec()));
        let mut bare = Command::new("/proc/7/exe");
        told(&mut bare, Path::new("/k"), &Keeping::Answered, None, &argv);
        let (_, _, none, _) = asked(bare.get_args().skip(1).map(ToOwned::to_owned)).unwrap();
        assert_eq!(none, None);
        let words = ["/k", ANSWERED, READ, "/usr", "--", "sh"];
        let outside = asked(words.map(OsString::from)).unwrap_err();
        assert!(outside.contains("outside"), "{outside}");
    }

    #[test]
    fn a_runtime_that_ends_while_it_waits_on_a_keeper_lets_it_go_and_the_command_lives_on() {
        let dir = tempfile::tempdir().unwrap();
        let keeper = kept_in_turn(dir.path(), Keeping::Answered, &["/bin/sleep", "100000"]);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let folder = dir.path().to_path_buf();
        runtime.block_on(async move {
            let (_asked, mut stop) = watch::channel(Ending::Running);
            let waiting = tokio::spawn(async move { waited(&folder, &mut stop).await });
            tokio::task::yield_now().await;
            assert!(!waiting.is_finished());
        });
        drop(runtime);
        assert!(running(dir.path()));
        stop(dir.path()).unwrap();
        keeper.join().unwrap();
        let end = ended(dir.path()).unwrap();
        assert!(matches!(end, Kept::Exited { stopped: true, .. }), "{end:?}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn runs_are_shown_their_halos_running_program_through_one_copy() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let root = tempfile::tempdir().unwrap();
        let images = root.path().join(IMAGES);
        let trees = ["runs/1", "runs/2", "runs/3"].map(|tree| root.path().join(tree));
        for tree in &trees {
            std::fs::create_dir_all(tree).unwrap();
        }
        std::fs::create_dir_all(&images).unwrap();
        std::fs::write(images.join("1-1"), "an earlier start's").unwrap();
        std::fs::hard_link(images.join("1-1"), trees[2].join(IMAGE)).unwrap();
        std::os::unix::fs::symlink(SELF_IMAGE, trees[0].join(IMAGE)).unwrap();
        let kept = [&trees[0], &trees[1]].map(|tree| image_kept(root.path(), tree).unwrap());
        assert_eq!(kept[0].read, trees[0].join(IMAGE));
        let shown =
            (kept.each_ref()).map(|image| std::fs::symlink_metadata(&image.program).unwrap());
        assert!(shown.iter().all(|meta| meta.file_type().is_file()));
        assert!(
            shown
                .iter()
                .all(|meta| meta.permissions().mode() & 0o100 != 0)
        );
        assert_eq!(shown[0].ino(), shown[1].ino());
        assert_eq!(files(&images), [OWN]);
        assert_eq!(files(&kept[0].read), [OWN]);
        assert!(std::fs::read(&kept[0].program).unwrap() == std::fs::read(SELF_IMAGE).unwrap());
        assert_eq!(
            std::fs::read_to_string(trees[2].join(IMAGE)).unwrap(),
            "an earlier start's"
        );
    }

    #[cfg(target_os = "linux")]
    fn files(folder: &Path) -> Vec<String> {
        let entries = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<String> = entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_unstable();
        names
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_libraries_a_program_runs_from_its_folder_are_told_from_its_data_and_the_systems() {
        let maps = b"5581-5592 r-xp 0009e000 08:02 131 /opt/app 2/ducktape-app\n\
            7f1a-7f1b r--p 00000000 08:02 132 /opt/app 2/libcef.so\n\
            7f1b-7f2c r-xp 0372e000 08:02 132                        /opt/app 2/libcef.so\n\
            7f2c-7f2d r--p 00000000 08:02 133                        /opt/app 2/icudtl.dat\n\
            7f2d-7f2e r-xp 00026000 08:02 77                         /usr/lib/libc.so.6\n\
            7f2e-7f2f r-xp 00000000 00:00 0 \n\
            7ffc-7ffd r-xp 00000000 00:00 0                          [vdso]\n";
        let own = Path::new("/opt/app 2/ducktape-app");
        let found: Vec<PathBuf> =
            (libraries_run_from_the_folder_of(own, maps).into_iter()).collect();
        assert_eq!(found, [Path::new("/opt/app 2/libcef.so")]);
        assert!(libraries_run_from_the_folder_of(Path::new("/usr/bin/ducktape"), maps).is_empty());
    }

    #[cfg(target_os = "linux")]
    const SHIPPED_AT: &str = "KEEP_TEST_SHIPPED_AT";

    #[cfg(target_os = "linux")]
    #[test]
    fn a_halo_whose_program_starts_with_a_library_beside_it_shows_its_runs_both() {
        const LIBRARY: &str = "libshipped.so";
        let Some(root) = std::env::var_os(SHIPPED_AT).map(PathBuf::from) else {
            let root = tempfile::tempdir().unwrap();
            let shipped = root.path().join("shipped");
            std::fs::create_dir(&shipped).unwrap();
            let program = shipped.join("app");
            written_apart(Path::new(SELF_IMAGE), &program).unwrap();
            let maps = std::fs::read_to_string(MAPS).unwrap();
            let libc = (maps.lines())
                .find_map(|line| {
                    Some(&line[line.find('/')?..]).filter(|at| at.contains("/libc.so"))
                })
                .unwrap();
            std::fs::copy(libc, shipped.join(LIBRARY)).unwrap();
            let ran = Command::new(&program)
                .args(["--exact", "placed::compute::keep::tests::a_halo_whose_program_starts_with_a_library_beside_it_shows_its_runs_both"])
                .env(SHIPPED_AT, root.path())
                .env("LD_PRELOAD", shipped.join(LIBRARY))
                .output()
                .unwrap();
            assert!(ran.status.success(), "{ran:?}");
            assert!(root.path().join("showed").exists(), "{ran:?}");
            return;
        };
        let run = root.join("runs/1");
        std::fs::create_dir_all(&run).unwrap();
        let shown = image_kept(&root, &run).unwrap();
        assert_eq!(files(&shown.read), [OWN, LIBRARY]);
        let bytes = |at: &Path| std::fs::read(at).unwrap();
        assert!(bytes(&shown.read.join(LIBRARY)) == bytes(&root.join("shipped").join(LIBRARY)));
        std::fs::write(root.join("showed"), "").unwrap();
    }

    #[cfg(target_os = "linux")]
    const BECOMES_AT: &str = "KEEP_TEST_BECOMES_AT";

    #[cfg(target_os = "linux")]
    fn becoming(program: &Path, root: &Path) -> Command {
        let name = "placed::compute::keep::tests::a_halo_that_became_another_program_shows_its_runs_that_one";
        let mut command = Command::new(program);
        command.args(["--exact", name]).env(BECOMES_AT, root);
        command
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_halo_that_became_another_program_shows_its_runs_that_one() {
        use std::io::Write as _;
        let Some(root) = std::env::var_os(BECOMES_AT).map(PathBuf::from) else {
            let root = tempfile::tempdir().unwrap();
            let first = std::env::current_exe().unwrap();
            let ran = becoming(&first, root.path()).output().unwrap();
            assert!(ran.status.success(), "{ran:?}");
            assert!(root.path().join("became").exists(), "{ran:?}");
            return;
        };
        let (tree, next) = (root.join("runs/1"), root.join("next"));
        std::fs::create_dir_all(&tree).unwrap();
        let shown = image_kept(&root, &tree).unwrap();
        let size = |path: &Path| std::fs::metadata(path).unwrap().len();
        assert_eq!(size(&shown.program), size(Path::new(SELF_IMAGE)));
        if next.exists() {
            std::fs::write(root.join("became"), "").unwrap();
            return;
        }
        std::fs::copy(SELF_IMAGE, &next).unwrap();
        let mut longer = File::options().append(true).open(&next).unwrap();
        longer.write_all(b"the next core").unwrap();
        drop(longer);
        panic!("{}", becoming(&next, &root).exec());
    }

    #[cfg(target_os = "linux")]
    fn started_once_written(
        write: fn(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<std::process::ExitStatus> {
        use std::io::{Read as _, Write as _};
        use std::os::fd::AsRawFd as _;
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::process::CommandExt as _;
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        let named = CString::new(from.as_os_str().as_bytes()).unwrap();
        // SAFETY: named is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), 0o700) }, 0);
        std::fs::set_permissions(&from, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writing = std::thread::spawn({
            let (from, to) = (from.clone(), to.clone());
            move || write(&from, &to)
        });
        let mut source = File::options().write(true).open(&from).unwrap();
        let (mut forked, forked_told) = io::pipe().unwrap();
        let (release, mut released) = io::pipe().unwrap();
        let (held, told, waits) = (
            source.as_raw_fd(),
            forked_told.as_raw_fd(),
            release.as_raw_fd(),
        );
        let mut sibling = Command::new("/bin/true");
        // SAFETY: the hook calls only close, write and read, which are async-signal-safe.
        unsafe {
            sibling.pre_exec(move || {
                let mut byte = 0u8;
                libc::close(held);
                libc::write(told, (&raw const byte).cast(), 1);
                libc::read(waits, (&raw mut byte).cast(), 1);
                Ok(())
            });
        }
        let parked = std::thread::spawn(move || sibling.status());
        forked.read_exact(&mut [0]).unwrap();
        source.write_all(b"#!/bin/sh\n").unwrap();
        drop(source);
        writing.join().unwrap().unwrap();
        let started = Command::new(&to).status();
        released.write_all(&[0]).unwrap();
        assert!(parked.join().unwrap().unwrap().success());
        started
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_image_written_apart_starts_while_a_child_forked_during_its_writing_has_not_started_yet() {
        fn written_here(from: &Path, to: &Path) -> io::Result<()> {
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut into = File::options()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o755)
                .open(to)?;
            io::copy(&mut File::open(from)?, &mut into).map(drop)
        }
        assert!(started_once_written(written_apart).unwrap().success());
        let busy = started_once_written(written_here).unwrap_err();
        assert_eq!(busy.kind(), io::ErrorKind::ExecutableFileBusy, "{busy}");
    }
}
