//! The kernel's side of PID 1: its mounts and the switch to the system partition, the signals it
//! supervises with, the children it reaps and powering the machine off.

use std::ffi::CString;
use std::fmt;
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const SUPERVISED_SIGNALS: [libc::c_int; 4] =
    [libc::SIGCHLD, libc::SIGTERM, libc::SIGINT, libc::SIGPWR];
const NEW_ROOT: &str = "/sysroot";
pub const EVERY_PROCESS: i32 = -1;
const CARRIED_MOUNTS: [&str; 4] = ["dev", "proc", "sys", "run"];

/// A supervised signal, as the supervisor tells them apart.
pub enum Signal {
    /// A child of PID 1 changed state.
    ChildExited,
    /// The console or the kernel asked the machine to stop.
    StopAsked,
}

/// How a reaped process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// It exited with this status.
    Status(i32),
    /// This signal ended it.
    Signal(i32),
}

impl fmt::Display for Exit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Exit::Status(status) => write!(formatter, "status {status}"),
            Exit::Signal(signal) => write!(formatter, "signal {signal}"),
        }
    }
}

pub fn check(result: libc::c_int) -> io::Result<libc::c_int> {
    let failed = result < 0;
    match failed {
        true => Err(io::Error::last_os_error()),
        false => Ok(result),
    }
}

pub fn owned(descriptor: libc::c_int) -> io::Result<OwnedFd> {
    let descriptor = check(descriptor)?;
    // SAFETY: the kernel just returned this descriptor open, and nothing else owns it.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor) })
}

pub fn c_path(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)
}

fn mount(
    source: &Path,
    target: &Path,
    kind: &str,
    flags: libc::c_ulong,
    data: &str,
) -> io::Result<()> {
    fs::create_dir_all(target)?;
    let source_c = c_path(source)?;
    let target_c = c_path(target)?;
    let kind = CString::new(kind).map_err(io::Error::other)?;
    let data = CString::new(data).map_err(io::Error::other)?;
    // SAFETY: every pointer is a NUL-terminated string that outlives the call.
    let result = unsafe {
        libc::mount(
            source_c.as_ptr(),
            target_c.as_ptr(),
            kind.as_ptr(),
            flags,
            data.as_ptr().cast(),
        )
    };
    check(result).map(drop).map_err(|error| {
        let mounted = format!("mount {} on {}", source.display(), target.display());
        io::Error::new(error.kind(), format!("{mounted}: {error}"))
    })
}

fn move_mount(source: &Path, target: &Path) -> io::Result<()> {
    mount(source, target, "", libc::MS_MOVE, "")
}

pub fn mount_kernel_filesystems() -> io::Result<()> {
    let no_devices_or_programs = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC;
    let no_devices = libc::MS_NOSUID | libc::MS_NODEV;
    let devices = Path::new("/dev");
    mount(
        Path::new("devtmpfs"),
        devices,
        "devtmpfs",
        libc::MS_NOSUID,
        "mode=0755",
    )?;
    mount(
        Path::new("tmpfs"),
        &devices.join("shm"),
        "tmpfs",
        no_devices,
        "mode=1777",
    )?;
    mount(
        Path::new("proc"),
        Path::new("/proc"),
        "proc",
        no_devices_or_programs,
        "",
    )?;
    mount(
        Path::new("sysfs"),
        Path::new("/sys"),
        "sysfs",
        no_devices_or_programs,
        "",
    )?;
    mount(
        Path::new("tmpfs"),
        Path::new("/run"),
        "tmpfs",
        no_devices,
        "mode=0755",
    )
}

pub fn switch_root(system: &Path, state: &Path) -> io::Result<()> {
    let new_root = Path::new(NEW_ROOT);
    mount(system, new_root, "squashfs", libc::MS_RDONLY, "")?;
    let state_mount = new_root.join(crate::STATE_MOUNT.trim_start_matches('/'));
    mount(state, &state_mount, "ext4", libc::MS_NOATIME, "")?;
    for carried in CARRIED_MOUNTS {
        move_mount(&Path::new("/").join(carried), &new_root.join(carried))?;
    }
    std::env::set_current_dir(new_root)?;
    move_mount(Path::new("."), Path::new("/"))?;
    // SAFETY: the path is a NUL-terminated literal.
    check(unsafe { libc::chroot(c".".as_ptr()) })?;
    std::env::set_current_dir("/")?;
    let no_devices = libc::MS_NOSUID | libc::MS_NODEV;
    mount(
        Path::new("tmpfs"),
        Path::new("/tmp"),
        "tmpfs",
        no_devices,
        "mode=1777",
    )
}

pub fn disable_ctrl_alt_del() -> io::Result<()> {
    // SAFETY: RB_DISABLE_CAD only makes the kernel send PID 1 SIGINT on Ctrl-Alt-Del.
    check(unsafe { libc::reboot(libc::RB_DISABLE_CAD) }).map(drop)
}

fn supervised_set() -> libc::sigset_t {
    // SAFETY: a zeroed sigset_t is storage sigemptyset may initialise.
    let mut set: libc::sigset_t = unsafe { std::mem::zeroed() };
    // SAFETY: both calls only write the set they are given.
    unsafe {
        libc::sigemptyset(&mut set);
        for signal in SUPERVISED_SIGNALS {
            libc::sigaddset(&mut set, signal);
        }
    }
    set
}

pub fn block_supervised_signals() -> io::Result<()> {
    let set = supervised_set();
    // SAFETY: the set is initialised, and the old mask is not asked for.
    let result = unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) };
    match result {
        0 => Ok(()),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

pub fn supervised_signals() -> io::Result<OwnedFd> {
    let set = supervised_set();
    // SAFETY: the set is initialised, and -1 asks for a new descriptor.
    owned(unsafe { libc::signalfd(-1, &set, libc::SFD_CLOEXEC) })
}

pub fn read_signal(signals: &OwnedFd) -> io::Result<Signal> {
    // SAFETY: signalfd_siginfo is plain data, valid when zeroed.
    let mut info: libc::signalfd_siginfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::signalfd_siginfo>();
    // SAFETY: info is writable for exactly size bytes.
    let read = unsafe { libc::read(signals.as_raw_fd(), (&raw mut info).cast(), size) };
    let whole = usize::try_from(read).is_ok_and(|read| read == size);
    if !whole {
        return Err(io::Error::last_os_error());
    }
    let is_child = info.ssi_signo.cast_signed() == libc::SIGCHLD;
    match is_child {
        true => Ok(Signal::ChildExited),
        false => Ok(Signal::StopAsked),
    }
}

pub fn wait_for_stop() -> io::Result<()> {
    let signals = supervised_signals()?;
    loop {
        match read_signal(&signals)? {
            Signal::ChildExited => drop(reap()),
            Signal::StopAsked => return Ok(()),
        }
    }
}

pub fn reap() -> Vec<(i32, Exit)> {
    let mut exited = Vec::new();
    loop {
        let mut status = 0;
        // SAFETY: status is a writable int, and WNOHANG never blocks.
        let pid = unsafe { libc::waitpid(-1, &mut status, libc::WNOHANG) };
        let none_left = pid <= 0;
        if none_left {
            return exited;
        }
        exited.push((pid, exit_of(status)));
    }
}

pub fn has_children() -> bool {
    // SAFETY: siginfo_t is plain data, valid when zeroed.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    // SAFETY: info is writable, and WNOWAIT leaves any exited child to be reaped.
    let waited = unsafe { libc::waitid(libc::P_ALL, 0, &mut info, options) };
    let failed = waited < 0;
    if !failed {
        return true;
    }
    let none = io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
    !none
}

fn exit_of(status: libc::c_int) -> Exit {
    let exited = libc::WIFEXITED(status);
    match exited {
        true => Exit::Status(libc::WEXITSTATUS(status)),
        false => Exit::Signal(libc::WTERMSIG(status)),
    }
}

pub fn signal(pid: i32, signal: libc::c_int) {
    // SAFETY: kill only sends a signal.
    let _ = unsafe { libc::kill(pid, signal) };
}

fn unmount(target: &Path) -> io::Result<()> {
    let target = c_path(target)?;
    // SAFETY: target is a NUL-terminated path that outlives the call.
    check(unsafe { libc::umount2(target.as_ptr(), 0) }).map(drop)
}

fn close_state() -> io::Result<()> {
    let state = Path::new(crate::STATE_MOUNT);
    let Err(busy) = unmount(state) else {
        return Ok(());
    };
    crate::say(&format!(
        "{} stays mounted ({busy}); making it read-only",
        state.display()
    ));
    let read_only = libc::MS_REMOUNT | libc::MS_RDONLY;
    mount(state, state, "", read_only, "")
}

pub fn power_off() -> ! {
    crate::say("powering off");
    // SAFETY: sync takes no arguments and only flushes.
    unsafe { libc::sync() };
    if let Err(error) = close_state() {
        crate::say(&format!("the state partition was not closed: {error}"));
    }
    // SAFETY: every write was flushed above; powering off ends the machine.
    let _ = unsafe { libc::reboot(libc::RB_POWER_OFF) };
    loop {
        // SAFETY: pause only waits for a signal.
        unsafe { libc::pause() };
    }
}
