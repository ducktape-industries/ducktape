//! A workspace's process kept running by the OS's service manager (launchd on macOS, systemd
//! --user elsewhere) or by a process of ours, started apart by `ducktape start` or at a terminal by `halo
//! join`: each hands it its HTTP socket, and ours its hold, so it answers from the moment it starts.
//! `run` has the manager run it where it does not, `start` anew where nothing keeps its workspace.
use std::ffi::{CStr, OsString};
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener};
use std::os::fd::{BorrowedFd, FromRawFd as _, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::process::Command;

use commonware_cryptography::{Hasher as _, Sha256};

use crate::adopted;

pub const LOG: &str = crate::names::SERVICE_LOG;
pub const UNSPLIT: &str = "unsplit";
#[cfg(any(target_os = "macos", test))]
const SOCKET: &str = "http";

pub struct Unit {
    pub id: String,
    pub arguments: Vec<String>,
    pub http: SocketAddr,
    pub log: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Standing {
    Absent,
    Stopped,
    Running(u32),
}

/// Why no service was installed: no service manager answers here, so nothing was written, or what it or the disk said.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    #[error("{0}")]
    NoManager(NoManager),
    #[error("{0}")]
    Failed(String),
}

/// That no service manager answers here, and what its person can do to have it answer, where it is one that would.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{why}")]
pub struct NoManager {
    pub why: String,
    pub answers_once_they: Option<&'static str>,
}

impl From<String> for Refused {
    fn from(said: String) -> Self {
        Self::Failed(said)
    }
}

/// A node the service manager keeps, as its definition has it run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub workspace: PathBuf,
    /// Where its key is, for one that is not in its workspace.
    pub keys: Option<PathBuf>,
    pub program: PathBuf,
}

pub use manager::{
    arguments, exited, install, name, registered, run, standing, start, stop, uninstall,
};

#[cfg(target_os = "macos")]
pub(crate) use manager::keeps_any;

/// The address the service manager keeps for the process in `workspace`, which install told whoever
/// asked: that process serves there or not at all, handed the socket or not.
pub fn kept_http(workspace: &crate::Workspace) -> Option<SocketAddr> {
    manager::kept_http(&service_id(&workspace_dir(workspace.dir()).ok()?))
}

pub fn status(id: &str) -> Result<String, String> {
    let name = manager::name(id);
    let standing = match manager::standing(id)? {
        Standing::Absent => "not installed".to_owned(),
        Standing::Stopped => format!("installed with {name}, not running"),
        Standing::Running(pid) => format!("running as pid {pid}, with {name}"),
    };
    Ok(standing)
}

/// The nodes defined in `folder`, each file named with what stands `before` and `after` its id, by their workspaces'
/// order: a halo's definition there is none of them.
fn registered_in(
    folder: &Path,
    (before, after): (&str, &str),
    arguments: fn(&str) -> Option<Vec<String>>,
) -> Result<Vec<Registered>, String> {
    let entries = match std::fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        read => read.map_err(|error| unread(folder, error))?,
    };
    let mut nodes = Vec::new();
    for entry in entries {
        let path = entry.map_err(|error| unread(folder, error))?.path();
        let name = path.file_name().and_then(|name| name.to_str());
        let is_ours = name.is_some_and(|name| name.starts_with(before) && name.ends_with(after));
        if !is_ours {
            continue;
        }
        let defined = match std::fs::read_to_string(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            read => read.map_err(|error| unread(&path, error))?,
        };
        nodes.extend(arguments(&defined).as_deref().and_then(node_of));
    }
    nodes.sort_by(|one, other| one.workspace.cmp(&other.workspace));
    Ok(nodes)
}

fn unread(path: &Path, error: std::io::Error) -> String {
    format!("{}: {error}", path.display())
}

fn node_of(arguments: &[String]) -> Option<Registered> {
    let (program, workspace, keys) = match arguments {
        [program, flag, workspace, verb] if flag == "--workspace" && verb == "run" => {
            (program, workspace, None)
        }
        [program, flag, workspace, keys_flag, keys, verb]
            if flag == "--workspace" && keys_flag == "--node-keys" && verb == "run" =>
        {
            (program, workspace, Some(keys))
        }
        _ => return None,
    };
    Some(Registered {
        workspace: PathBuf::from(workspace),
        keys: keys.map(PathBuf::from),
        program: PathBuf::from(program),
    })
}

fn arguments_in(
    defined: &Path,
    arguments: fn(&str) -> Option<Vec<String>>,
) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(defined).map_err(|error| unread(defined, error))?;
    let read = arguments(&text).filter(|arguments| !arguments.is_empty());
    read.ok_or_else(|| format!("{}: it names no program", defined.display()))
}

const KEEPER: &str = "DUCKTAPE_KEEPER";
const KEEPER_C: &CStr = c"DUCKTAPE_KEEPER";
/// Names who keeps the app a node runs under, left to that app. `KEEPER` names the app itself to such a node, since an
/// earlier core that takes its place takes nothing but its parent for its keeper.
const APP_KEEPER: &str = "DUCKTAPE_APP_KEEPER";
const HANDED_TO: &str = "LISTEN_PID";
const FIRST_HANDED: RawFd = 3;
const LAST_HANDED: RawFd = 4;
const FIRST_SPARE: RawFd = 10;
const HANDED_HOLD: &str = "hold";
const HANDED_NAMES: &str = "http:hold";
const HANDED_NAMES_C: &CStr = c"http:hold";

pub struct Handed {
    pub http: Option<TcpListener>,
    pub hold: Option<OwnedFd>,
}

#[derive(Debug, PartialEq, Eq)]
struct Listened {
    hold: Option<RawFd>,
}

/// Whether this process was handed a workspace's hold, read before it takes what it was handed.
pub fn hands_a_hold() -> bool {
    listened_here().is_some_and(|listened| listened.hold.is_some())
}

/// Whether this process was handed anything.
#[cfg(target_os = "macos")]
pub(crate) fn is_handed() -> bool {
    listened_here().is_some()
}

/// Has the socket launchd listens on for this process stand where one that was handed to it does, so that whatever takes
/// this process's place has it too: launchd hands it to this process alone.
#[cfg(target_os = "macos")]
pub(crate) fn takes_launchds_socket() -> Result<(), String> {
    let Some(http) = listened_here().map_or_else(manager::launchd_http, |_| None) else {
        return Ok(());
    };
    let spare = rustix::io::fcntl_dupfd_cloexec(&http, FIRST_SPARE).map_err(said)?;
    drop(http);
    placed(&spare, FIRST_HANDED).map_err(said)?;
    let own = std::process::id().to_string();
    for (name, value) in [(HANDED_TO, own.as_str()), ("LISTEN_FDS", "1")] {
        // SAFETY: what other thread this process may run here, which waits for a stop, reads the env by std alone
        unsafe { std::env::set_var(name, value) };
    }
    Ok(())
}

/// Closes all this process was handed, which from now on is its child's alone: a socket that one closes is closed.
pub(crate) fn lets_go_of_what_it_was_handed() -> std::io::Result<()> {
    let open = std::fs::read_dir("/dev/fd")?;
    let open = open.map(|entry| Ok(entry?.file_name().to_str().and_then(|fd| fd.parse().ok())));
    let open: Vec<Option<RawFd>> = open.collect::<std::io::Result<_>>()?;
    for fd in open.into_iter().flatten().filter(|fd| *fd >= FIRST_HANDED) {
        // SAFETY: nothing in this process holds a descriptor it opened itself
        unsafe { libc::close(fd) };
    }
    Ok(())
}

/// What the env says once the process `app`, which was handed this workspace, has the child `next` in its place: the app
/// is that one's keeper, and whoever kept `app` keeps the app.
pub(crate) fn taken_over(
    app: u32,
    next: u32,
    env: impl Fn(&str) -> Option<OsString>,
) -> Vec<(&'static str, OsString)> {
    let handed = env(HANDED_TO).is_some_and(|to| to == app.to_string().as_str());
    let handed = handed.then(|| (HANDED_TO, next.to_string().into()));
    let named = OsString::from(app.to_string());
    let above = env(KEEPER).filter(|keeper| *keeper != named);
    let above = above.map(|keeper| (APP_KEEPER, adopted::leaving(app, keeper)));
    let kept = [(KEEPER, named)].into_iter().chain(above);
    handed.into_iter().chain(kept).collect()
}

fn listened_here() -> Option<Listened> {
    listened(|name| std::env::var(name).ok(), std::process::id())
}

pub fn reserves_what_it_hands_on_at() -> std::io::Result<()> {
    for at in FIRST_HANDED..=LAST_HANDED {
        // SAFETY: F_GETFD reads no memory of this process
        let is_open = unsafe { libc::fcntl(at, libc::F_GETFD) } != -1;
        if !is_open {
            reserved(at)?;
        }
    }
    Ok(())
}

fn reserved(at: RawFd) -> std::io::Result<()> {
    let nothing = std::fs::File::open("/dev/null")?;
    let nothing = rustix::io::fcntl_dupfd_cloexec(nothing, FIRST_SPARE)?;
    placed(&nothing, at)?;
    // SAFETY: the line above opened it
    let reserved = unsafe { BorrowedFd::borrow_raw(at) };
    Ok(rustix::io::fcntl_setfd(
        reserved,
        rustix::io::FdFlags::CLOEXEC,
    )?)
}

fn taken(at: RawFd) -> std::io::Result<OwnedFd> {
    // SAFETY: whoever LISTEN_PID names this process for handed it this descriptor
    let handed = unsafe { BorrowedFd::borrow_raw(at) };
    let taken = rustix::io::fcntl_dupfd_cloexec(handed, FIRST_SPARE)?;
    reserved(at)?;
    Ok(taken)
}

pub fn handed() -> Result<Handed, String> {
    let Some(listened) = listened_here() else {
        return Ok(Handed {
            http: None,
            hold: None,
        });
    };
    let http = TcpListener::from(taken(FIRST_HANDED).map_err(said)?);
    let hold = listened.hold.map(taken).transpose().map_err(said)?;
    #[cfg(target_os = "macos")]
    manager::leave_port_to_any_user(&http).map_err(said)?;
    let http = Some(http);
    Ok(Handed { http, hold })
}

fn listened(env: impl Fn(&str) -> Option<String>, pid: u32) -> Option<Listened> {
    let number = |name: &str| env(name)?.parse::<u32>().ok();
    let for_this_process = number(HANDED_TO) == Some(pid);
    let count = number("LISTEN_FDS").unwrap_or(0);
    let handed = for_this_process && count > 0;
    if !handed {
        return None;
    }
    let names = env("LISTEN_FDNAMES").unwrap_or_default();
    let hold_at = names
        .split(':')
        .take(count as usize)
        .position(|name| name == HANDED_HOLD)
        .filter(|at| *at > 0);
    let hold = hold_at.map(|at| FIRST_HANDED + at as RawFd);
    Some(Listened { hold })
}

pub fn hand_over(command: &mut Command, http: &TcpListener, hold: OwnedFd) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    let http = rustix::io::fcntl_dupfd_cloexec(http, FIRST_SPARE).map_err(said)?;
    let hold = rustix::io::fcntl_dupfd_cloexec(&hold, FIRST_SPARE).map_err(said)?;
    // SAFETY: the closure runs in the forked child before exec, and calls only dup2, getpid and
    // setenv, on descriptors and strings made before the fork
    unsafe {
        command.pre_exec(move || in_child(&http, &hold));
    }
    Ok(())
}

/// Names this process to the node it is about to start, as the one that keeps it.
pub(crate) fn kept_by_this(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    let named = || {
        let mut digits = [0; 11];
        let parent = parent().unwrap_or_default();
        set_env(KEEPER_C, decimal(parent, &mut digits))
    };
    // SAFETY: the closure runs in the forked child before exec, and calls only getppid and setenv,
    // on strings made in the child
    unsafe {
        command.pre_exec(named);
    }
}

/// The process that keeps this node, while it is there to: one named to it that is still its parent. Where that is the
/// app it runs under, it is who keeps the app, if anyone but a service manager does: that one runs the node again, so it
/// has to hear of each stop, which the app would hand to the node alone.
pub(crate) fn keeper() -> Option<u32> {
    keeper_of(parent()?, |name| std::env::var_os(name))
}

fn keeper_of(parent: u32, env: impl Fn(&str) -> Option<OsString>) -> Option<u32> {
    let number = |said: OsString| -> Option<u32> { said.to_str()?.parse().ok() };
    let named = env(KEEPER).and_then(number);
    let named = named.filter(|named| *named == parent)?;
    let above = env(APP_KEEPER).and_then(|above| adopted::left_to(parent, &above));
    Some(above.and_then(number).unwrap_or(named))
}

pub(crate) fn parent() -> Option<u32> {
    let parent = rustix::process::getppid()?;
    Some(parent.as_raw_nonzero().get().unsigned_abs())
}

/// Has the program run in a session of its own, so it stays when whoever asked for it goes.
pub(crate) fn set_apart(command: &mut Command) {
    use std::os::unix::process::CommandExt as _;
    // SAFETY: the closure runs in the forked child before exec, and calls setsid alone
    unsafe {
        command.pre_exec(|| rustix::process::setsid().map(drop).map_err(Into::into));
    }
}

/// Hands the socket and the hold to the program this process itself is about to turn into.
pub fn hand_on(command: &mut Command, http: &TcpListener, hold: OwnedFd) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    let http = rustix::io::fcntl_dupfd_cloexec(http, FIRST_SPARE).map_err(said)?;
    let hold = rustix::io::fcntl_dupfd_cloexec(&hold, FIRST_SPARE).map_err(said)?;
    command
        .env(HANDED_TO, std::process::id().to_string())
        .env("LISTEN_FDS", "2")
        .env("LISTEN_FDNAMES", HANDED_NAMES);
    // SAFETY: the closure runs right before exec and calls only dup2, on descriptors made before it
    unsafe {
        command.pre_exec(move || both_placed(&http, &hold));
    }
    Ok(())
}

fn both_placed(http: &OwnedFd, hold: &OwnedFd) -> std::io::Result<()> {
    placed(http, FIRST_HANDED)?;
    placed(hold, LAST_HANDED)
}

fn in_child(http: &OwnedFd, hold: &OwnedFd) -> std::io::Result<()> {
    both_placed(http, hold)?;
    let pid = rustix::process::getpid()
        .as_raw_nonzero()
        .get()
        .unsigned_abs();
    let mut digits = [0; 11];
    set_env(c"LISTEN_PID", decimal(pid, &mut digits))?;
    set_env(c"LISTEN_FDS", c"2")?;
    set_env(c"LISTEN_FDNAMES", HANDED_NAMES_C)
}

fn placed(fd: &OwnedFd, at: RawFd) -> std::io::Result<()> {
    // SAFETY: `at` is the number the child hands this descriptor on at; the OwnedFd is never dropped
    let mut target = std::mem::ManuallyDrop::new(unsafe { OwnedFd::from_raw_fd(at) });
    rustix::io::dup2(fd, &mut target)?;
    Ok(())
}

fn set_env(name: &CStr, value: &CStr) -> std::io::Result<()> {
    // SAFETY: the forked child runs one thread, so nothing reads the environment as it changes
    let set = unsafe { libc::setenv(name.as_ptr(), value.as_ptr(), 1) };
    match set {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

fn decimal(mut number: u32, digits: &mut [u8; 11]) -> &CStr {
    let mut at = digits.len() - 1;
    digits[at] = 0;
    loop {
        at -= 1;
        digits[at] = b'0' + (number % 10) as u8;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    CStr::from_bytes_with_nul(&digits[at..]).unwrap_or_default()
}

pub fn workspace_dir(dir: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(dir).map_err(said)?;
    Ok(absolute.components().collect())
}

pub fn service_id(dir: &Path) -> String {
    let digest = Sha256::hash(&[dir.as_os_str().as_encoded_bytes()]);
    let digest: &[u8] = digest.as_ref();
    hex::encode(&digest[..4])
}

pub fn keep_private(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map(drop)
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub(crate) fn ran(program: &str, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new(program)
        .args(arguments)
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(format!(
            "{program} {}: {}",
            arguments.join(" "),
            stderr.trim()
        )),
    }
}

pub(crate) fn home() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").filter(|home| !home.is_empty());
    home.map(PathBuf::from)
        .ok_or_else(|| "the service manager's folder is under $HOME, which is not set".to_owned())
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(format!("{}: {error}", path.display()))
        }
        Err(_) | Ok(()) => Ok(()),
    }
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(any(target_os = "macos", test))]
const LAUNCHD_FILES: (&str, &str) = ("industries.ducktape.node.", ".plist");
/// The desktop app, whose name System Settings then gives a node or halo its publisher signed
/// (launchd.plist(5), `AssociatedBundleIdentifiers`).
#[cfg(any(target_os = "macos", test))]
const DESKTOP_APP: &str = "industries.ducktape.mobile";

#[cfg(any(target_os = "macos", test))]
fn launchd_label(id: &str) -> String {
    let (before, _) = LAUNCHD_FILES;
    format!("{before}{id}")
}

#[cfg(any(target_os = "macos", test))]
fn plist(unit: &Unit) -> String {
    let label = launchd_label(&unit.id);
    let arguments: String = unit
        .arguments
        .iter()
        .map(|argument| format!("<string>{}</string>", xml_escaped(argument)))
        .collect();
    let family = match unit.http {
        SocketAddr::V4(_) => "IPv4",
        SocketAddr::V6(_) => "IPv6",
    };
    let log = xml_escaped(&unit.log.display().to_string());
    let (host, port) = (unit.http.ip(), unit.http.port());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{label}</string>\n\
         <key>AssociatedBundleIdentifiers</key><string>{DESKTOP_APP}</string>\n\
         <key>ProgramArguments</key><array>{arguments}</array>\n\
         <key>RunAtLoad</key><true/>\n\
         <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
         <key>Sockets</key><dict><key>{SOCKET}</key><dict>\
         <key>SockNodeName</key><string>{host}</string>\
         <key>SockServiceName</key><string>{port}</string>\
         <key>SockFamily</key><string>{family}</string></dict></dict>\n\
         <key>StandardOutPath</key><string>{log}</string>\n\
         <key>StandardErrorPath</key><string>{log}</string>\n\
         </dict></plist>\n"
    )
}

#[cfg(any(target_os = "macos", test))]
fn launchd_arguments(plist: &str) -> Option<Vec<String>> {
    let (_, after) = plist.split_once("<key>ProgramArguments</key>")?;
    let (_, array) = after.split_once("<array>")?;
    let (array, _) = array.split_once("</array>")?;
    let arguments = array.split("<string>").skip(1).map(|rest| {
        let (argument, _) = rest.split_once("</string>")?;
        Some(xml_unescaped(argument))
    });
    arguments.collect()
}

#[cfg(any(target_os = "macos", test))]
fn launchd_address(plist: &str) -> Option<SocketAddr> {
    let value = |key: &str| {
        let (_, after) = plist.split_once(&format!("<key>{key}</key><string>"))?;
        after.split_once("</string>").map(|(value, _)| value)
    };
    let (host, port) = (value("SockNodeName")?, value("SockServiceName")?);
    Some(SocketAddr::new(host.parse().ok()?, port.parse().ok()?))
}

/// Answers once launchd has closed `address`, where it listened for a service whose process has ended. launchd closes it a
/// moment after that end and tells nobody (`bootout --wait` would, but macOS 15 refuses the flag); a connection waiting
/// there ends as it does. Whoever else answers there hears at once that nothing is asked, and an address this computer
/// has left since is not asked, for it leads to another one.
#[cfg(any(target_os = "macos", test))]
fn let_go(address: SocketAddr) {
    use std::io::Read as _;
    use std::net::{Shutdown, TcpStream, UdpSocket};
    let is_here = UdpSocket::bind((address.ip(), 0)).is_ok();
    let Some(Ok(mut waiting)) = is_here.then(|| TcpStream::connect(address)) else {
        return;
    };
    let _ = waiting.shutdown(Shutdown::Write);
    let _ = waiting.read(&mut [0]);
}

#[cfg(any(target_os = "macos", test))]
fn xml_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "macos", test))]
fn xml_unescaped(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// launchd names a process as soon as it has one, also while that is still becoming the program.
#[cfg(any(target_os = "macos", test))]
fn launchd_standing(printed: &str) -> Standing {
    let process = |line: &str| line.trim().strip_prefix("pid = ")?.parse().ok();
    printed
        .lines()
        .find_map(process)
        .map_or(Standing::Stopped, Standing::Running)
}

/// The process `launchctl kickstart -p` says it started or found running: the last number in what it prints.
#[cfg(any(target_os = "macos", test))]
fn kickstarted(printed: &str) -> Option<u32> {
    let numbers = printed.split(|letter: char| !letter.is_ascii_digit());
    numbers.filter_map(|number| number.parse().ok()).next_back()
}

#[cfg(any(not(target_os = "macos"), test))]
const SYSTEMD_FILES: (&str, &str) = ("ducktape-", ".service");

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_service_name(id: &str) -> String {
    let (before, after) = SYSTEMD_FILES;
    format!("{before}{id}{after}")
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_socket_name(id: &str) -> String {
    format!("ducktape-{id}.socket")
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_socket(http: SocketAddr) -> String {
    format!(
        "[Unit]\nDescription=the ducktape node's HTTP socket\n\n\
         [Socket]\nListenStream={http}\n\n\
         [Install]\nWantedBy=sockets.target\n"
    )
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_address(socket: &str) -> Option<SocketAddr> {
    let named = |line: &str| line.strip_prefix("ListenStream=")?.parse().ok();
    socket.lines().find_map(named)
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_service(unit: &Unit) -> String {
    let quoted: Vec<String> = unit
        .arguments
        .iter()
        .map(|argument| systemd_quoted(argument))
        .collect();
    let command = quoted.join(" ");
    let program = &quoted[0];
    let log = unit.log.display();
    let socket = systemd_socket_name(&unit.id);
    format!(
        "[Unit]\nDescription=the ducktape node\nWants={socket}\nAfter={socket}\nStartLimitIntervalSec=0\n\n\
         [Service]\nExecStart={command}\nExecStopPost={program} {UNSPLIT}\nRestart=on-failure\nRestartSec=10\nDelegate=yes\nDelegateSubgroup=halo\nKillMode=process\n\
         StandardOutput=append:{log}\nStandardError=append:{log}\n\n\
         [Install]\nWantedBy=default.target\n"
    )
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_arguments(service: &str) -> Option<Vec<String>> {
    let defined = |line: &str| line.strip_prefix("ExecStart=").map(str::to_owned);
    let command = service.lines().find_map(defined)?;
    let mut arguments = Vec::new();
    let mut letters = command.chars();
    let mut quoted: Option<String> = None;
    while let Some(letter) = letters.next() {
        match (quoted.take(), letter) {
            (None, '"') => quoted = Some(String::new()),
            (None, _) => {}
            (Some(argument), '"') => arguments.push(argument),
            (Some(mut argument), letter) => {
                let escapes = matches!(letter, '\\' | '%' | '$');
                argument.push(match escapes {
                    true => letters.next()?,
                    false => letter,
                });
                quoted = Some(argument);
            }
        }
    }
    quoted.is_none().then_some(arguments)
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_quoted(argument: &str) -> String {
    let escaped = argument
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
        .replace('$', "$$");
    format!("\"{escaped}\"")
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_standing(shown: &str) -> Standing {
    let value = |key: &str| {
        let valued = |line: &str| Some(line.strip_prefix(key)?.strip_prefix('=')?.to_owned());
        shown.lines().find_map(valued)
    };
    let active = value("ActiveState").as_deref() == Some("active");
    let pid = value("MainPID").and_then(|pid| pid.parse::<u32>().ok());
    match (active, pid.filter(|pid| *pid > 0)) {
        (true, Some(pid)) => Standing::Running(pid),
        _ => Standing::Stopped,
    }
}

#[cfg(target_os = "macos")]
mod manager {
    use std::io::ErrorKind;
    use std::net::{SocketAddr, TcpListener};
    use std::path::PathBuf;

    use super::{
        LAUNCHD_FILES, NoManager, Refused, Registered, SOCKET, Standing, Unit, home,
        launchd_arguments, launchd_label, ran, remove,
    };

    pub fn name(id: &str) -> String {
        format!("launchd as {}", launchd_label(id))
    }

    fn folder() -> Result<PathBuf, String> {
        Ok(home()?.join("Library").join("LaunchAgents"))
    }

    fn plist(id: &str) -> Result<PathBuf, String> {
        let (_, after) = LAUNCHD_FILES;
        Ok(folder()?.join(format!("{}{after}", launchd_label(id))))
    }

    pub fn registered() -> Result<Vec<Registered>, String> {
        super::registered_in(&folder()?, LAUNCHD_FILES, launchd_arguments)
    }

    /// Whether launchd keeps any node or halo of this account.
    pub fn keeps_any() -> Result<bool, String> {
        let folder = folder()?;
        let entries = match std::fs::read_dir(&folder) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            read => read.map_err(|error| super::unread(&folder, error))?,
        };
        let (before, _) = LAUNCHD_FILES;
        let mut names = entries.flatten().map(|entry| entry.file_name());
        Ok(names.any(|name| name.to_string_lossy().starts_with(before)))
    }

    pub fn arguments(id: &str) -> Result<Option<Vec<String>>, String> {
        let plist = plist(id)?;
        match plist.exists() {
            true => super::arguments_in(&plist, launchd_arguments).map(Some),
            false => Ok(None),
        }
    }

    pub fn kept_http(id: &str) -> Option<SocketAddr> {
        let defined = std::fs::read_to_string(plist(id).ok()?);
        super::launchd_address(&defined.ok()?)
    }

    fn domain() -> String {
        format!("gui/{}", rustix::process::getuid().as_raw())
    }

    fn service(id: &str) -> String {
        format!("{}/{}", domain(), launchd_label(id))
    }

    fn loaded(id: &str) -> bool {
        ran("launchctl", &["print", &service(id)]).is_ok()
    }

    pub fn install(
        unit: &Unit,
        make_way: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), Refused> {
        let path = plist(&unit.id)?;
        let defined = super::plist(unit);
        let before = std::fs::read_to_string(&path).ok();
        let standing_as_defined = before.as_ref() == Some(&defined) && loaded(&unit.id);
        if standing_as_defined {
            return Ok(());
        }
        answers().map_err(Refused::NoManager)?;
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, defined));
        written.map_err(|error| format!("{}: {error}", path.display()))?;
        taken_off(&unit.id, before.as_deref().and_then(super::launchd_address))?;
        make_way()?;
        load(&unit.id)?;
        Ok(())
    }

    /// launchd keeps an account's services only while that account is logged in at the Mac's screen.
    fn answers() -> Result<(), NoManager> {
        let answered = ran("launchctl", &["print", &domain()]);
        answered.map(drop).map_err(|why| NoManager {
            why: format!("launchd keeps this running only once this account is logged in at this Mac's screen: {why}"),
            answers_once_they: Some("log in to this account at this Mac's screen"),
        })
    }

    fn load(id: &str) -> Result<(), String> {
        let path = plist(id)?.display().to_string();
        ran("launchctl", &["bootstrap", &domain(), &path]).map(drop)
    }

    fn kickstart(id: &str, how: &str) -> Result<u32, String> {
        let printed = ran("launchctl", &["kickstart", how, &service(id)])?;
        let process = super::kickstarted(&printed);
        process.ok_or_else(|| format!("launchctl kickstart named no process: {}", printed.trim()))
    }

    pub fn run(id: &str) -> Result<u32, String> {
        kickstart(id, "-p")
    }

    /// Runs the service anew, once launchd answered and `make_way` was done.
    pub fn start(id: &str, make_way: impl FnOnce() -> Result<(), String>) -> Result<u32, String> {
        let is_loaded = loaded(id);
        if !is_loaded {
            answers().map_err(|none| none.to_string())?;
        }
        make_way()?;
        if is_loaded {
            return kickstart(id, "-kp");
        }
        load(id)?;
        run(id)
    }

    pub fn stop(id: &str) -> Result<(), String> {
        taken_off(id, kept_http(id))
    }

    fn taken_off(id: &str, held: Option<SocketAddr>) -> Result<(), String> {
        let Ok(printed) = ran("launchctl", &["print", &service(id)]) else {
            return Ok(());
        };
        let standing = super::launchd_standing(&printed);
        ran("launchctl", &["bootout", &service(id)])?;
        if let Standing::Running(pid) = standing {
            exited(pid)?;
            if let Some(address) = held {
                super::let_go(address);
            }
        }
        Ok(())
    }

    pub fn exited(pid: u32) -> Result<(), String> {
        use std::ffi::{c_int, c_void};
        use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
        #[repr(C)]
        struct Kevent {
            ident: usize,
            filter: i16,
            flags: u16,
            fflags: u32,
            data: isize,
            udata: *mut c_void,
        }
        unsafe extern "C" {
            fn kqueue() -> c_int;
            fn kevent(
                queue: c_int,
                changes: *const Kevent,
                changed: c_int,
                events: *mut Kevent,
                held: c_int,
                timeout: *const c_void,
            ) -> c_int;
        }
        const EVFILT_PROC: i16 = -5;
        const EV_ADD: u16 = 0x1;
        const EV_ONESHOT: u16 = 0x10;
        const NOTE_EXIT: u32 = 0x8000_0000;
        const EV_ERROR: u16 = 0x4000;
        const ESRCH: isize = 3;
        let ident = usize::try_from(pid).map_err(|error| error.to_string())?;
        // SAFETY: kqueue takes no arguments and answers a new descriptor, or -1
        let queue = unsafe { kqueue() };
        if queue < 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        // SAFETY: the descriptor kqueue answered is this process's alone, closed once dropped
        let queue = unsafe { OwnedFd::from_raw_fd(queue) };
        let watch = Kevent {
            ident,
            filter: EVFILT_PROC,
            flags: EV_ADD | EV_ONESHOT,
            fflags: NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let mut heard = Kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: one change is read from `watch` and at most one event is written to `heard`;
        // a null timeout waits until the process exits, or answers at once if it is gone
        let answered = unsafe {
            kevent(
                queue.as_raw_fd(),
                &watch,
                1,
                &mut heard,
                1,
                std::ptr::null(),
            )
        };
        if answered == -1 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        let refused = heard.flags & EV_ERROR != 0;
        if refused {
            return match heard.data {
                ESRCH => Ok(()),
                errno => Err(format!(
                    "watching pid {pid} for its exit: {}",
                    i32::try_from(errno).map_or_else(
                        |_| format!("errno {errno}"),
                        |raw| std::io::Error::from_raw_os_error(raw).to_string()
                    )
                )),
            };
        }
        let exit_heard = heard.fflags & NOTE_EXIT != 0;
        match exit_heard {
            true => Ok(()),
            false => Err(format!("kqueue answered pid {pid} with no exit")),
        }
    }

    pub fn uninstall(id: &str) -> Result<(), String> {
        stop(id)?;
        remove(&plist(id)?)
    }

    pub fn standing(id: &str) -> Result<Standing, String> {
        let installed = plist(id)?.exists();
        if !installed {
            return Ok(Standing::Absent);
        }
        let Ok(printed) = ran("launchctl", &["print", &service(id)]) else {
            return Ok(Standing::Stopped);
        };
        Ok(super::launchd_standing(&printed))
    }

    pub fn launchd_http() -> Option<TcpListener> {
        use std::ffi::{CString, c_char, c_int, c_void};
        use std::os::fd::FromRawFd as _;
        unsafe extern "C" {
            fn launch_activate_socket(
                name: *const c_char,
                fds: *mut *mut c_int,
                count: *mut usize,
            ) -> c_int;
            fn free(pointer: *mut c_void);
        }
        let name = CString::new(SOCKET).ok()?;
        let mut fds: *mut c_int = std::ptr::null_mut();
        let mut count = 0usize;
        // SAFETY: launchd writes a malloc'd array of `count` descriptors to `fds` when it answers 0
        let answered = unsafe { launch_activate_socket(name.as_ptr(), &mut fds, &mut count) };
        let handed = answered == 0 && !fds.is_null();
        if !handed {
            return None;
        }
        // SAFETY: the array holds `count` descriptors this process now owns; it is freed once read
        let listeners: Vec<TcpListener> = unsafe {
            let held = std::slice::from_raw_parts(fds, count);
            let listeners = held
                .iter()
                .map(|fd| TcpListener::from_raw_fd(*fd))
                .collect();
            free(fds.cast());
            listeners
        };
        listeners.into_iter().next()
    }

    /// Has the port of `http` free for every user once nobody listens there. launchd's socket is root's, and macOS keeps
    /// a port from any other user for some 30 seconds after the last connection a socket of root's had there has closed. A
    /// node at every address leaves that so: while it runs, the same rule keeps another user from one of them.
    pub fn leave_port_to_any_user(http: &TcpListener) -> std::io::Result<()> {
        use std::os::fd::AsRawFd as _;
        if http.local_addr()?.ip().is_unspecified() {
            return Ok(());
        }
        let on: libc::c_int = 1;
        // SAFETY: the option is read from `on`, which outlives the call, at its own size
        let set = unsafe {
            libc::setsockopt(
                http.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_REUSESHAREUID,
                (&raw const on).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        match set {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod manager {
    use std::net::SocketAddr;
    use std::path::PathBuf;

    use super::{
        NoManager, Refused, Registered, SYSTEMD_FILES, Standing, Unit, home, ran, remove,
        systemd_arguments, systemd_service_name as service, systemd_socket_name as socket,
    };

    pub fn name(id: &str) -> String {
        format!("systemd --user as {}", service(id))
    }

    fn folder() -> Result<PathBuf, String> {
        let config = std::env::var_os("XDG_CONFIG_HOME").filter(|config| !config.is_empty());
        let config = match config {
            Some(config) => PathBuf::from(config),
            None => home()?.join(".config"),
        };
        Ok(config.join("systemd").join("user"))
    }

    pub fn registered() -> Result<Vec<Registered>, String> {
        let systemd = Systemd::here()?;
        match systemd.runs_here {
            true => super::registered_in(&systemd.folder, SYSTEMD_FILES, systemd_arguments),
            false => Ok(Vec::new()),
        }
    }

    pub fn arguments(id: &str) -> Result<Option<Vec<String>>, String> {
        Systemd::here()?.arguments(id)
    }

    pub fn kept_http(id: &str) -> Option<SocketAddr> {
        let defined = std::fs::read_to_string(folder().ok()?.join(socket(id)));
        super::systemd_address(&defined.ok()?)
    }

    fn systemctl(arguments: &[&str]) -> Result<String, String> {
        let user: Vec<&str> = std::iter::once("--user")
            .chain(arguments.iter().copied())
            .collect();
        ran("systemctl", &user)
    }

    /// The user's systemd: its unit folder, whether systemd runs this computer at all, and how it is asked.
    pub(super) struct Systemd {
        pub(super) folder: PathBuf,
        pub(super) runs_here: bool,
        pub(super) ask: fn(&[&str]) -> Result<String, String>,
    }

    impl Systemd {
        fn here() -> Result<Self, String> {
            Ok(Self {
                folder: folder()?,
                runs_here: crate::logout::systemd_runs_here(),
                ask: systemctl,
            })
        }

        fn answers(&self) -> Result<(), NoManager> {
            let answered = (self.ask)(&["show", "--property=Version"]);
            answered.map(drop).map_err(|why| match self.runs_here {
                true => NoManager {
                    why: format!(
                        "systemd --user answers only a session this account opened itself, over ssh or at the desktop \
                         and not through su or sudo: {why}"
                    ),
                    answers_once_they: Some(
                        "log in to this account itself, over ssh or at the desktop and not through su or sudo",
                    ),
                },
                false => NoManager {
                    why: format!("this computer runs no systemd to keep a service with: {why}"),
                    answers_once_they: None,
                },
            })
        }

        /// How the service this computer's systemd starts as `id` runs, and none for a definition it will never start.
        pub(super) fn arguments(&self, id: &str) -> Result<Option<Vec<String>>, String> {
            let service = self.folder.join(service(id));
            let is_kept = self.runs_here && service.exists() && self.is_enabled(id);
            match is_kept {
                true => super::arguments_in(&service, systemd_arguments).map(Some),
                false => Ok(None),
            }
        }

        fn enabled(&self, id: &str) -> [PathBuf; 2] {
            [
                self.folder.join("default.target.wants").join(service(id)),
                self.folder.join("sockets.target.wants").join(socket(id)),
            ]
        }

        fn is_enabled(&self, id: &str) -> bool {
            self.enabled(id).iter().any(|link| link.is_symlink())
        }

        /// Has systemd do `what` to the service once it answered and `make_way` was done, saying where it does not
        /// answer that the node is that service's.
        pub(super) fn told(
            &self,
            what: &str,
            id: &str,
            make_way: impl FnOnce() -> Result<(), String>,
        ) -> Result<(), String> {
            let service = service(id);
            self.answers()
                .map_err(|why| left_as_it_was(&service, &why))?;
            make_way()?;
            (self.ask)(&[what, &service]).map(drop)
        }

        pub(super) fn install(
            &self,
            unit: &Unit,
            make_way: impl FnOnce() -> Result<(), String>,
        ) -> Result<(), Refused> {
            self.answers().map_err(Refused::NoManager)?;
            let (service, socket) = (service(&unit.id), socket(&unit.id));
            let socket_defined = super::systemd_socket(unit.http);
            let service_defined = super::systemd_service(unit);
            let held = |name: &str, defined: &str| {
                std::fs::read_to_string(self.folder.join(name)).is_ok_and(|held| held == defined)
            };
            let active = (self.ask)(&["is-active", "--quiet", &socket]).is_ok();
            let standing_as_defined =
                held(&socket, &socket_defined) && held(&service, &service_defined) && active;
            if standing_as_defined {
                return Ok(());
            }
            let written = std::fs::create_dir_all(&self.folder)
                .and_then(|()| std::fs::write(self.folder.join(&socket), socket_defined))
                .and_then(|()| std::fs::write(self.folder.join(&service), service_defined));
            written.map_err(|error| format!("{}: {error}", self.folder.display()))?;
            (self.ask)(&["daemon-reload"])?;
            (self.ask)(&["stop", &service, &socket])?;
            make_way()?;
            (self.ask)(&["enable", "--now", &socket])?;
            (self.ask)(&["enable", "--now", &service])?;
            Ok(())
        }

        /// Has systemd stop what it runs of the service, one it would not start by itself too. Where it does not
        /// answer, only one it starts by itself is an error: any other is then nobody's but the node's own.
        pub(super) fn stop(&self, id: &str) -> Result<(), String> {
            let (service, socket) = (service(id), socket(id));
            let is_here = self.runs_here && self.folder.join(&service).exists();
            if !is_here {
                return Ok(());
            }
            match self.answers() {
                Ok(()) => (self.ask)(&["stop", &service, &socket]).map(drop),
                Err(why) if self.is_enabled(id) => Err(left_as_it_was(&service, &why)),
                Err(_) => Ok(()),
            }
        }

        pub(super) fn uninstall(&self, id: &str) -> Result<(), String> {
            let (service, socket) = (service(id), socket(id));
            let installed = self.folder.join(&service).exists();
            if !installed {
                return Ok(());
            }
            let enabled = self.enabled(id);
            let answers = self.answers();
            let will_start = self.runs_here && self.is_enabled(id);
            match &answers {
                Ok(()) => _ = (self.ask)(&["disable", "--now", &service, &socket])?,
                Err(why) if will_start => return Err(left_as_it_was(&service, why)),
                Err(_) => {}
            }
            let defined = [self.folder.join(&service), self.folder.join(&socket)];
            for file in enabled.iter().chain(&defined) {
                remove(file)?;
            }
            match answers {
                Ok(()) => (self.ask)(&["daemon-reload"]).map(drop),
                Err(_) => Ok(()),
            }
        }
    }

    fn left_as_it_was(service: &str, why: &NoManager) -> String {
        format!("this workspace is kept running as {service}, which was left as it is: {why}")
    }

    pub fn install(
        unit: &Unit,
        make_way: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), Refused> {
        Systemd::here()?.install(unit, make_way)
    }

    pub fn run(id: &str) -> Result<u32, String> {
        Systemd::here()?.told("start", id, || Ok(()))?;
        process(id)
    }

    /// Runs the service anew, once systemd answered and `make_way` was done.
    pub fn start(id: &str, make_way: impl FnOnce() -> Result<(), String>) -> Result<u32, String> {
        Systemd::here()?.told("restart", id, make_way)?;
        process(id)
    }

    fn process(id: &str) -> Result<u32, String> {
        match standing(id)? {
            Standing::Running(pid) => Ok(pid),
            Standing::Absent | Standing::Stopped => Err(format!(
                "{} ended as it started: its log says why",
                service(id)
            )),
        }
    }

    pub fn stop(id: &str) -> Result<(), String> {
        Systemd::here()?.stop(id)
    }

    pub fn exited(pid: u32) -> Result<(), String> {
        use rustix::event::{PollFd, PollFlags, poll};
        use rustix::process::{Pid, PidfdFlags, pidfd_open};
        let unwatched = |why: String| format!("watching pid {pid} for its exit: {why}");
        let named = i32::try_from(pid).ok().and_then(Pid::from_raw);
        let named = named.ok_or_else(|| unwatched("it names no process".to_owned()))?;
        let process = match pidfd_open(named, PidfdFlags::empty()) {
            Err(rustix::io::Errno::SRCH) => return Ok(()),
            opened => opened.map_err(|errno| unwatched(errno.to_string()))?,
        };
        let mut watched = [PollFd::new(&process, PollFlags::IN)];
        rustix::io::retry_on_intr(|| poll(&mut watched, None))
            .map(drop)
            .map_err(|errno| unwatched(errno.to_string()))
    }

    pub fn uninstall(id: &str) -> Result<(), String> {
        Systemd::here()?.uninstall(id)
    }

    pub fn standing(id: &str) -> Result<Standing, String> {
        let service = service(id);
        let installed = folder()?.join(&service).exists();
        if !installed {
            return Ok(Standing::Absent);
        }
        let asked = [
            "show",
            &service,
            "--property=ActiveState",
            "--property=MainPID",
        ];
        Ok(super::systemd_standing(&systemctl(&asked)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_node_takes_what_its_starter_or_systemd_hands_it_and_nothing_handed_elsewhere() {
        let env = |pid: &'static str, count: &'static str, names: Option<&'static str>| {
            move |name: &str| match name {
                "LISTEN_PID" => Some(pid.to_owned()),
                "LISTEN_FDS" => Some(count.to_owned()),
                "LISTEN_FDNAMES" => names.map(str::to_owned),
                _ => None,
            }
        };
        let started = listened(env("40", "2", Some("http:hold")), 40);
        assert_eq!(started, Some(Listened { hold: Some(4) }));
        let socket_unit = listened(env("40", "1", Some("ducktape-1a2b3c4d.socket")), 40);
        assert_eq!(socket_unit, Some(Listened { hold: None }));
        let unnamed = listened(env("40", "1", None), 40);
        assert_eq!(unnamed, Some(Listened { hold: None }));
        let hold_first = listened(env("40", "2", Some("hold:http")), 40);
        assert_eq!(hold_first, Some(Listened { hold: None }));
        let past_the_count = listened(env("40", "1", Some("http:hold")), 40);
        assert_eq!(past_the_count, Some(Listened { hold: None }));
        assert_eq!(listened(env("41", "2", Some("http:hold")), 40), None);
        assert_eq!(listened(env("40", "0", None), 40), None);
    }

    #[test]
    fn a_node_is_kept_by_what_runs_it_again_over_its_app_too() {
        let keeper = |parent, named: &str, above: Option<&str>| {
            keeper_of(parent, |name| match name {
                KEEPER => Some(named.into()),
                APP_KEEPER => above.map(OsString::from),
                _ => None,
            })
        };
        assert_eq!(keeper_of(9, |_| None), None);
        assert_eq!(keeper(9, "9", None), Some(9));
        assert_eq!(keeper(1, "9", None), None, "it is gone");
        assert_eq!(
            keeper(40, "40", None),
            Some(40),
            "a service manager keeps the app"
        );
        assert_eq!(keeper(40, "40", Some("40:9")), Some(9));
        assert_eq!(keeper(41, "41", Some("40:9")), Some(41), "it is inherited");
    }

    const TURN: &str = "NODE_HOME_TEST_TURN";
    const AT: &str = "NODE_HOME_TEST_AT";

    #[test]
    fn a_program_this_process_turns_into_is_handed_its_socket_and_its_hold() {
        let turn = std::env::var(TURN).ok();
        match turn.as_deref() {
            Some("first") => return turns(),
            Some(_) => return says_what_it_was_handed(),
            None => {}
        }
        let dir = tempfile::tempdir().unwrap();
        let ran = this_test("first").env(AT, dir.path()).output().unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let said = |turn: &str| std::fs::read_to_string(dir.path().join(turn)).unwrap();
        assert_eq!(said("second"), said("first"));
    }

    fn this_test(turn: &str) -> Command {
        let name =
            "service::tests::a_program_this_process_turns_into_is_handed_its_socket_and_its_hold";
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", name]).env(TURN, turn);
        command
    }

    fn workspace() -> crate::Workspace {
        crate::Workspace::at(std::env::var_os(AT).unwrap())
    }

    fn says(turn: &str, http: &TcpListener) {
        let said = format!("{} {}", std::process::id(), http.local_addr().unwrap());
        std::fs::write(workspace().dir().join(turn), said).unwrap();
    }

    fn turns() {
        use std::os::unix::process::CommandExt as _;
        let hold = workspace().hold(crate::Holder::Run).unwrap();
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        says("first", &http);
        let mut second = this_test("second");
        hand_on(&mut second, &http, hold.handed().unwrap()).unwrap();
        panic!("{}", second.exec());
    }

    fn says_what_it_was_handed() {
        let handed = handed().unwrap();
        assert!(workspace().hold(crate::Holder::Run).is_err());
        workspace().handed_hold(handed.hold.unwrap()).unwrap();
        says("second", &handed.http.unwrap());
    }

    #[test]
    fn a_process_is_waited_for_until_it_is_gone_and_one_gone_already_is_not() {
        let mut child = Command::new("sleep").arg("600").spawn().unwrap();
        let pid = child.id();
        let (told, hears) = std::sync::mpsc::channel();
        let watching = std::thread::spawn(move || told.send(exited(pid)).unwrap());
        assert!(hears.try_recv().is_err());
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(hears.recv().unwrap(), Ok(()));
        watching.join().unwrap();
        assert_eq!(exited(pid), Ok(()));
    }

    #[test]
    fn a_service_is_off_once_launchd_has_closed_the_address_it_held_for_it() {
        use rustix::event::{PollFd, PollFlags, poll};
        let launchd = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = launchd.local_addr().unwrap();
        let (told, hears) = std::sync::mpsc::channel();
        let waiting = std::thread::spawn(move || {
            let_go(address);
            told.send(()).unwrap();
        });
        poll(&mut [PollFd::new(&launchd, PollFlags::IN)], None).unwrap();
        assert!(hears.try_recv().is_err());
        drop(launchd);
        hears.recv().unwrap();
        waiting.join().unwrap();
        let_go(address);
    }

    #[test]
    fn another_program_or_computer_at_the_address_of_a_service_taken_off_holds_nobody_up() {
        let another = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = another.local_addr().unwrap();
        let answers = std::thread::spawn(move || {
            let (mut asked, _) = another.accept().unwrap();
            std::io::copy(&mut asked, &mut std::io::sink()).unwrap()
        });
        let_go(address);
        assert_eq!(answers.join().unwrap(), 0);
        let_go("192.0.2.1:8545".parse().unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_connection_keeps_the_port_from_no_user_but_where_the_node_is_at_every_address() {
        use std::os::fd::AsRawFd as _;
        let left_to_any_user = |host: &str| {
            let http = TcpListener::bind((host, 0)).unwrap();
            manager::leave_port_to_any_user(&http).unwrap();
            let port = http.local_addr().unwrap().port();
            let _asked = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            let (connection, _) = http.accept().unwrap();
            let mut left: libc::c_int = 0;
            let mut size = size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: the option is written to `left`, of the size `size` says
            let read = unsafe {
                libc::getsockopt(
                    connection.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_REUSESHAREUID,
                    (&raw mut left).cast(),
                    &mut size,
                )
            };
            assert_eq!(read, 0);
            left != 0
        };
        assert!(left_to_any_user("127.0.0.1"));
        assert!(!left_to_any_user("0.0.0.0"));
    }

    #[test]
    fn a_pid_is_written_out_in_decimal() {
        let mut digits = [0; 11];
        assert_eq!(decimal(0, &mut digits), c"0");
        assert_eq!(decimal(40, &mut digits), c"40");
        assert_eq!(decimal(u32::MAX, &mut digits), c"4294967295");
    }

    fn unit() -> Unit {
        Unit {
            id: "1a2b3c4d".to_owned(),
            arguments: [
                "/Users/a b/.local/bin/ducktape",
                "--workspace",
                "/Users/a b/.ducktape",
                "run",
            ]
            .map(str::to_owned)
            .to_vec(),
            http: SocketAddr::from(([127, 0, 0, 1], 8545)),
            log: PathBuf::from("/Users/a b/.ducktape/service.log"),
        }
    }

    #[test]
    fn each_workspace_is_a_service_of_its_own_named_the_same_from_any_spelling_of_its_path() {
        let home = workspace_dir(Path::new("/Users/a/.ducktape/")).unwrap();
        let again = workspace_dir(Path::new("/Users/a//.ducktape/./")).unwrap();
        assert_eq!(service_id(&home), service_id(&again));
        let other = workspace_dir(Path::new("/Users/a/other")).unwrap();
        assert_ne!(service_id(&home), service_id(&other));
        assert_eq!(service_id(&home).len(), 8);
        let id = service_id(&home);
        assert_eq!(launchd_label(&id), format!("industries.ducktape.node.{id}"));
        assert_eq!(systemd_service_name(&id), format!("ducktape-{id}.service"));
        assert_eq!(systemd_socket_name(&id), format!("ducktape-{id}.socket"));
    }

    #[test]
    fn launchd_holds_the_http_socket_and_runs_the_node_again_after_a_crash() {
        let plist = plist(&unit());
        let label = "<key>Label</key><string>industries.ducktape.node.1a2b3c4d</string>";
        assert!(plist.contains(label), "{plist}");
        let app =
            "<key>AssociatedBundleIdentifiers</key><string>industries.ducktape.mobile</string>";
        assert!(plist.contains(app), "{plist}");
        let arguments = "<array><string>/Users/a b/.local/bin/ducktape</string>\
                         <string>--workspace</string><string>/Users/a b/.ducktape</string>\
                         <string>run</string></array>";
        assert!(plist.contains(arguments), "{plist}");
        let socket = "<key>http</key><dict><key>SockNodeName</key><string>127.0.0.1</string>\
                      <key>SockServiceName</key><string>8545</string>\
                      <key>SockFamily</key><string>IPv4</string></dict>";
        assert!(plist.contains(socket), "{plist}");
        assert!(plist.contains("<key>RunAtLoad</key><true/>"), "{plist}");
        assert!(
            plist.contains("<key>SuccessfulExit</key><false/>"),
            "{plist}"
        );
        let log = "<key>StandardOutPath</key><string>/Users/a b/.ducktape/service.log</string>";
        assert!(plist.contains(log), "{plist}");
    }

    #[test]
    fn systemd_listens_where_the_node_answers_and_runs_it_from_that_socket() {
        let socket = systemd_socket(unit().http);
        assert!(socket.contains("ListenStream=127.0.0.1:8545"), "{socket}");
        let service = systemd_service(&unit());
        let command = "ExecStart=\"/Users/a b/.local/bin/ducktape\" \"--workspace\" \
                       \"/Users/a b/.ducktape\" \"run\"\n";
        assert!(service.contains(command), "{service}");
        assert!(
            service.contains("\nWants=ducktape-1a2b3c4d.socket\n"),
            "{service}"
        );
        assert!(!service.contains("Requires="), "{service}");
        assert!(service.contains("StandardOutput=append:/Users/a b/.ducktape/service.log"));
        assert!(
            service.contains("\nRestart=on-failure\nRestartSec=10\n"),
            "{service}"
        );
        assert!(service.contains("\nStartLimitIntervalSec=0\n"), "{service}");
        assert!(service.contains("\nDelegate=yes\n"), "{service}");
        assert!(service.contains("\nDelegateSubgroup=halo\n"), "{service}");
        assert!(service.contains("\nKillMode=process\n"), "{service}");
        let undone = "\nExecStopPost=\"/Users/a b/.local/bin/ducktape\" unsplit\n";
        assert!(service.contains(undone), "{service}");
    }

    #[test]
    fn the_address_a_manager_keeps_reads_back_from_its_definition() {
        for http in ["127.0.0.1:41169", "[::1]:8545"] {
            let http: SocketAddr = http.parse().unwrap();
            let unit = Unit { http, ..unit() };
            assert_eq!(launchd_address(&plist(&unit)), Some(http));
            assert_eq!(systemd_address(&systemd_socket(http)), Some(http));
        }
        assert_eq!(launchd_address(""), None);
        assert_eq!(systemd_address("ListenStream=/run/other"), None);
    }

    #[test]
    fn a_path_is_escaped_for_each_manager() {
        assert_eq!(xml_escaped("a&b<c>\"d'"), "a&amp;b&lt;c&gt;&quot;d&apos;");
        assert_eq!(
            systemd_quoted("a \"b\" 5% $X\\"),
            "\"a \\\"b\\\" 5%% $$X\\\\\""
        );
    }

    #[test]
    fn a_definition_reads_back_as_the_arguments_it_was_written_with() {
        let mut unit = unit();
        unit.arguments[2] = "/Users/a & b/<5%> $X \\ \"it's\"".to_owned();
        assert_eq!(
            launchd_arguments(&plist(&unit)),
            Some(unit.arguments.clone())
        );
        assert_eq!(
            systemd_arguments(&systemd_service(&unit)),
            Some(unit.arguments)
        );
        for other in [
            "",
            "ExecStart=\"/bin/a",
            "<key>ProgramArguments</key><array><string>",
        ] {
            assert_eq!(launchd_arguments(other), None);
            assert_eq!(systemd_arguments(other), None);
        }
    }

    #[test]
    fn the_nodes_a_manager_keeps_are_read_from_their_definitions_and_no_halo_is_one() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("agents");
        let nodes = |names, arguments| registered_in(&folder, names, arguments).unwrap();
        assert!(nodes(LAUNCHD_FILES, launchd_arguments).is_empty());
        std::fs::create_dir(&folder).unwrap();
        let define = |id: &str, arguments: &[&str]| {
            let arguments = arguments.iter().map(|argument| (*argument).to_owned());
            let unit = Unit {
                id: id.to_owned(),
                arguments: arguments.collect(),
                ..unit()
            };
            let agent = folder.join(format!("{}.plist", launchd_label(id)));
            std::fs::write(agent, plist(&unit)).unwrap();
            let service = folder.join(systemd_service_name(id));
            std::fs::write(service, systemd_service(&unit)).unwrap();
        };
        define("0000000a", &["/bin/ducktape", "--workspace", "/b", "run"]);
        define("0000000b", &["/bin/ducktape", "--workspace", "/a", "run"]);
        define(
            "0000000c",
            &["/bin/halo", "--workspace", "/c", "--owner", "7"],
        );
        let keys_elsewhere = [
            "/bin/ducktape",
            "--workspace",
            "/d",
            "--node-keys",
            "/k",
            "run",
        ];
        define("0000000d", &keys_elsewhere);
        std::fs::write(folder.join("com.example.other.plist"), b"other").unwrap();
        std::fs::write(folder.join("ducktape-0000000a.socket"), b"other").unwrap();
        let node = |workspace: &str, keys: Option<&str>| Registered {
            workspace: PathBuf::from(workspace),
            keys: keys.map(PathBuf::from),
            program: PathBuf::from("/bin/ducktape"),
        };
        let kept = [node("/a", None), node("/b", None), node("/d", Some("/k"))];
        assert_eq!(nodes(LAUNCHD_FILES, launchd_arguments), kept);
        assert_eq!(nodes(SYSTEMD_FILES, systemd_arguments), kept);
    }

    #[cfg(not(target_os = "macos"))]
    fn silent(folder: &Path, runs_here: bool) -> manager::Systemd {
        manager::Systemd {
            folder: folder.to_owned(),
            runs_here,
            ask: |_| Err("Failed to connect to user scope bus".to_owned()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn an_install_no_manager_answers_writes_nothing() {
        let folder = tempfile::tempdir().unwrap();
        for runs_here in [true, false] {
            let refused =
                silent(folder.path(), runs_here).install(&unit(), || panic!("it runs on"));
            assert!(matches!(refused, Err(Refused::NoManager(_))), "{refused:?}");
        }
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn with_no_manager_answering_only_a_service_it_will_never_start_is_taken_away() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let unit = unit();
        let service = systemd_service_name(&unit.id);
        let enabled = folder.join("default.target.wants");
        std::fs::create_dir(&enabled).unwrap();
        let define = || {
            std::fs::write(folder.join(&service), systemd_service(&unit)).unwrap();
            std::fs::write(folder.join(systemd_socket_name(&unit.id)), b"").unwrap();
        };
        let enable =
            || std::os::unix::fs::symlink(folder.join(&service), enabled.join(&service)).unwrap();
        let left = || {
            let defined = std::fs::read_dir(folder).unwrap().count() - 1;
            defined + std::fs::read_dir(&enabled).unwrap().count()
        };
        define();
        silent(folder, true).uninstall(&unit.id).unwrap();
        assert_eq!(left(), 0, "an install that never took effect stayed");
        define();
        enable();
        silent(folder, true).uninstall(&unit.id).unwrap_err();
        assert_eq!(left(), 3, "a service systemd starts lost its definition");
        silent(folder, false).uninstall(&unit.id).unwrap();
        assert_eq!(left(), 0, "a computer with no systemd kept a service");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_node_makes_way_once_its_service_is_defined_and_before_that_runs() {
        use std::cell::RefCell;
        thread_local!(static SAID: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });
        let folder = tempfile::tempdir().unwrap();
        let systemd = manager::Systemd {
            folder: folder.path().to_owned(),
            runs_here: true,
            ask: |asked| {
                SAID.with_borrow_mut(|said| said.push(asked[0].to_owned()));
                match asked[0] {
                    "is-active" => Err("inactive".to_owned()),
                    _ => Ok(String::new()),
                }
            },
        };
        let unit = unit();
        let make_way = || {
            assert!(folder.path().join(systemd_service_name(&unit.id)).exists());
            SAID.with_borrow_mut(|said| said.push("made way".to_owned()));
            Ok(())
        };
        systemd.install(&unit, make_way).unwrap();
        let said = SAID.take();
        assert_eq!(
            said[said.len() - 4..],
            ["stop", "made way", "enable", "enable"]
        );
        assert_eq!(
            systemd.arguments(&unit.id).unwrap(),
            None,
            "none enabled it"
        );
        let refused = systemd.install(&unit, || Err("it does not end".to_owned()));
        assert!(matches!(refused, Err(Refused::Failed(_))), "{refused:?}");
        assert_eq!(SAID.take().last().unwrap(), "stop");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_workspace_is_the_services_only_where_systemd_will_start_it_and_says_so_when_unheard() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let unit = unit();
        let service = systemd_service_name(&unit.id);
        let of = |runs_here| silent(folder, runs_here).arguments(&unit.id).unwrap();
        assert_eq!(of(true), None);
        std::fs::write(folder.join(&service), systemd_service(&unit)).unwrap();
        assert_eq!(of(true), None, "an install that never took effect");
        let enabled = folder.join("default.target.wants");
        std::fs::create_dir(&enabled).unwrap();
        std::os::unix::fs::symlink(folder.join(&service), enabled.join(&service)).unwrap();
        assert_eq!(of(true), Some(unit.arguments.clone()));
        assert_eq!(of(false), None, "a copy on a computer with no systemd");
        let unheard = silent(folder, true).told("restart", &unit.id, || panic!("it runs on"));
        let unheard = unheard.unwrap_err();
        assert!(unheard.contains(&service), "{unheard}");
        assert!(unheard.contains("over ssh or at the desktop"), "{unheard}");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_stop_reaches_a_service_systemd_runs_and_would_not_start_by_itself() {
        use std::cell::RefCell;
        thread_local!(static SAID: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let unit = unit();
        let service = systemd_service_name(&unit.id);
        let heard = manager::Systemd {
            folder: folder.to_owned(),
            runs_here: true,
            ask: |asked| {
                SAID.with_borrow_mut(|said| said.push(asked.join(" ")));
                Ok(String::new())
            },
        };
        heard.stop(&unit.id).unwrap();
        assert_eq!(SAID.take(), [""; 0], "nothing is defined");
        std::fs::write(folder.join(&service), systemd_service(&unit)).unwrap();
        assert_eq!(heard.arguments(&unit.id).unwrap(), None, "none enabled it");
        heard.stop(&unit.id).unwrap();
        let stopped = format!("stop {service} {}", systemd_socket_name(&unit.id));
        assert_eq!(SAID.take().pop(), Some(stopped));
        silent(folder, true).stop(&unit.id).unwrap();
        let enabled = folder.join("default.target.wants");
        std::fs::create_dir(&enabled).unwrap();
        std::os::unix::fs::symlink(folder.join(&service), enabled.join(&service)).unwrap();
        let unheard = silent(folder, true).stop(&unit.id).unwrap_err();
        assert!(unheard.contains(&service), "{unheard}");
        silent(folder, false).stop(&unit.id).unwrap();
    }

    #[test]
    fn a_kickstarted_process_is_the_number_launchctl_ends_on() {
        assert_eq!(kickstarted("4242\n"), Some(4242));
        let told = "service spawned with pid: 4242\n";
        assert_eq!(kickstarted(told), Some(4242));
        assert_eq!(kickstarted(""), None);
    }

    #[test]
    fn standing_reads_each_managers_own_words() {
        let running = "gui/501/industries.ducktape.node = {\n\tstate = running\n\tpid = 4242\n}";
        assert_eq!(launchd_standing(running), Standing::Running(4242));
        let starting = "gui/501/industries.ducktape.node = {\n\tstate = xpcproxy\n\tpid = 4242\n}";
        assert_eq!(launchd_standing(starting), Standing::Running(4242));
        assert_eq!(
            launchd_standing("x = {\n\tstate = not running\n}"),
            Standing::Stopped
        );
        assert_eq!(
            systemd_standing("ActiveState=active\nMainPID=77\n"),
            Standing::Running(77)
        );
        assert_eq!(
            systemd_standing("ActiveState=inactive\nMainPID=0\n"),
            Standing::Stopped
        );
    }
}
