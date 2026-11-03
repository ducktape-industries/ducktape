//! `ducktape service`: a workspace's node kept running by the OS's service manager (launchd on
//! macOS, systemd --user elsewhere) under a name of that workspace's own, which holds the node's
//! HTTP socket so the node answers from the moment install returns, and starts it at each login.
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;

use clap::Subcommand;
use commonware_cryptography::{Hasher as _, Sha256};
use noded::{Settings, Workspace};

const LOG: &str = "service.log";
#[cfg(any(target_os = "macos", test))]
const SOCKET: &str = "http";

#[derive(Subcommand)]
pub enum ServiceVerb {
    #[command(
        about = "register this workspace's node with the service manager and start it; it starts \
                 again at each login, and one already running as this would install it is left \
                 running. Prints JSON: the address the node answers at and, until a \
                 network is founded or joined there, the setup code it waits under"
    )]
    Install,
    #[command(about = "print whether the service manager runs this workspace's node")]
    Status,
    #[command(about = "stop this workspace's node until the next login or install")]
    Stop,
    #[command(
        about = "stop this workspace's node and remove it from the service manager; the \
                 workspace stays"
    )]
    Uninstall,
}

/// What the service manager is told to run, under the name `id` makes for its workspace.
struct Unit {
    id: String,
    arguments: Vec<String>,
    http: SocketAddr,
    log: PathBuf,
}

/// Where the service manager has the node.
#[derive(Debug, PartialEq, Eq)]
enum Standing {
    /// No definition is installed.
    Absent,
    /// Installed and not running.
    Stopped,
    /// Running as this process id.
    Running(u32),
}

pub fn execute(workspace: &Workspace, verb: ServiceVerb) -> Result<(), String> {
    let dir = workspace_dir(workspace.dir())?;
    let id = service_id(&dir);
    match verb {
        ServiceVerb::Install => install(workspace, &dir, id),
        ServiceVerb::Status => status(&id),
        ServiceVerb::Stop => manager::stop(&id),
        ServiceVerb::Uninstall => manager::uninstall(&id),
    }
}

pub fn activated_http() -> Result<Option<TcpListener>, String> {
    let Some(http) = manager::activated_http() else {
        return Ok(None);
    };
    rustix::io::fcntl_setfd(&http, rustix::io::FdFlags::CLOEXEC).map_err(said)?;
    Ok(Some(http))
}

fn workspace_dir(dir: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(dir).map_err(said)?;
    Ok(absolute.components().collect())
}

fn service_id(dir: &Path) -> String {
    let digest = Sha256::hash(&[dir.as_os_str().as_encoded_bytes()]);
    let digest: &[u8] = digest.as_ref();
    hex::encode(&digest[..4])
}

fn install(workspace: &Workspace, dir: &Path, id: String) -> Result<(), String> {
    let (http, _) = noded::settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let halo_node = workspace.halo_node().map_err(said)?.is_some();
    let waits_to_be_set_up = !workspace.joined() && !halo_node;
    let setup_code = match waits_to_be_set_up {
        true => Some(workspace.setup_code().map_err(said)?.to_string()),
        false => None,
    };
    let unit = unit_of(workspace, dir, http, id)?;
    keep_private(&unit.log)?;
    manager::install(&unit)?;
    let address = format!("http://{http}");
    let installed = serde_json::json!({ "address": address, "setup_code": setup_code });
    println!("{installed}");
    Ok(())
}

fn status(id: &str) -> Result<(), String> {
    let name = manager::name(id);
    let standing = match manager::standing(id)? {
        Standing::Absent => "not installed".to_owned(),
        Standing::Stopped => format!("installed with {name}, not running"),
        Standing::Running(pid) => format!("running as pid {pid}, with {name}"),
    };
    println!("{standing}");
    Ok(())
}

fn unit_of(
    workspace: &Workspace,
    dir: &Path,
    http: SocketAddr,
    id: String,
) -> Result<Unit, String> {
    let binary = std::env::current_exe().map_err(said)?;
    let keys = workspace_dir(workspace.keys_dir())?;
    let mut arguments = vec![
        binary.display().to_string(),
        "--workspace".to_owned(),
        dir.display().to_string(),
    ];
    let keys_elsewhere = keys != dir;
    if keys_elsewhere {
        arguments.extend(["--node-keys".to_owned(), keys.display().to_string()]);
    }
    arguments.push("run".to_owned());
    Ok(Unit {
        id,
        arguments,
        http,
        log: dir.join(LOG),
    })
}

fn keep_private(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)
        .map(drop)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn ran(program: &str, arguments: &[&str]) -> Result<String, String> {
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

fn home() -> Result<PathBuf, String> {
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
fn launchd_label(id: &str) -> String {
    format!("industries.ducktape.node.{id}")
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
fn xml_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "macos", test))]
fn launchd_standing(printed: &str) -> Standing {
    let value = |key: &str| {
        let valued = |line: &str| {
            Some(
                line.trim()
                    .strip_prefix(key)?
                    .strip_prefix(" = ")?
                    .to_owned(),
            )
        };
        printed.lines().find_map(valued)
    };
    let running = value("state").as_deref() == Some("running");
    let pid = value("pid").and_then(|pid| pid.parse::<u32>().ok());
    match (running, pid) {
        (true, Some(pid)) => Standing::Running(pid),
        _ => Standing::Stopped,
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn systemd_service_name(id: &str) -> String {
    format!("ducktape-{id}.service")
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
fn systemd_service(unit: &Unit) -> String {
    let quoted: Vec<String> = unit
        .arguments
        .iter()
        .map(|argument| systemd_quoted(argument))
        .collect();
    let command = quoted.join(" ");
    let log = unit.log.display();
    let socket = systemd_socket_name(&unit.id);
    format!(
        "[Unit]\nDescription=the ducktape node\nRequires={socket}\nAfter={socket}\n\n\
         [Service]\nExecStart={command}\nRestart=on-failure\n\
         StandardOutput=append:{log}\nStandardError=append:{log}\n\n\
         [Install]\nWantedBy=default.target\n"
    )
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
    use std::net::TcpListener;
    use std::path::PathBuf;

    use super::{SOCKET, Standing, Unit, home, launchd_label, ran, remove};

    pub fn name(id: &str) -> String {
        format!("launchd as {}", launchd_label(id))
    }

    fn plist(id: &str) -> Result<PathBuf, String> {
        let agents = home()?.join("Library").join("LaunchAgents");
        Ok(agents.join(format!("{}.plist", launchd_label(id))))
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

    pub fn install(unit: &Unit) -> Result<(), String> {
        let path = plist(&unit.id)?;
        let defined = super::plist(unit);
        let held = std::fs::read_to_string(&path).is_ok_and(|held| held == defined);
        let standing_as_defined = held && loaded(&unit.id);
        if standing_as_defined {
            return Ok(());
        }
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, defined));
        written.map_err(|error| format!("{}: {error}", path.display()))?;
        stop(&unit.id)?;
        ran(
            "launchctl",
            &["bootstrap", &domain(), &path.display().to_string()],
        )
        .map(drop)
    }

    pub fn stop(id: &str) -> Result<(), String> {
        if !loaded(id) {
            return Ok(());
        }
        ran("launchctl", &["bootout", &service(id)]).map(drop)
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

    pub fn activated_http() -> Option<TcpListener> {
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
}

#[cfg(not(target_os = "macos"))]
mod manager {
    use std::net::TcpListener;
    use std::path::PathBuf;

    use super::{
        Standing, Unit, home, ran, remove, systemd_service_name as service,
        systemd_socket_name as socket,
    };

    const FIRST_HANDED: i32 = 3;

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

    fn systemctl(arguments: &[&str]) -> Result<String, String> {
        let user: Vec<&str> = std::iter::once("--user")
            .chain(arguments.iter().copied())
            .collect();
        ran("systemctl", &user)
    }

    pub fn install(unit: &Unit) -> Result<(), String> {
        let (service, socket) = (service(&unit.id), socket(&unit.id));
        let folder = folder()?;
        let socket_defined = super::systemd_socket(unit.http);
        let service_defined = super::systemd_service(unit);
        let held = |name: &str, defined: &str| {
            std::fs::read_to_string(folder.join(name)).is_ok_and(|held| held == defined)
        };
        let active = systemctl(&["is-active", "--quiet", &socket]).is_ok();
        let standing_as_defined =
            held(&socket, &socket_defined) && held(&service, &service_defined) && active;
        if standing_as_defined {
            return Ok(());
        }
        let written = std::fs::create_dir_all(&folder)
            .and_then(|()| std::fs::write(folder.join(&socket), socket_defined))
            .and_then(|()| std::fs::write(folder.join(&service), service_defined));
        written.map_err(|error| format!("{}: {error}", folder.display()))?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["stop", &service, &socket])?;
        systemctl(&["enable", "--now", &socket, &service]).map(drop)
    }

    pub fn stop(id: &str) -> Result<(), String> {
        let (service, socket) = (service(id), socket(id));
        let installed = folder()?.join(&service).exists();
        if !installed {
            return Ok(());
        }
        systemctl(&["stop", &service, &socket]).map(drop)
    }

    pub fn uninstall(id: &str) -> Result<(), String> {
        let (service, socket) = (service(id), socket(id));
        let folder = folder()?;
        let installed = folder.join(&service).exists();
        if !installed {
            return Ok(());
        }
        systemctl(&["disable", "--now", &service, &socket])?;
        remove(&folder.join(&service))?;
        remove(&folder.join(&socket))?;
        systemctl(&["daemon-reload"]).map(drop)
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

    pub fn activated_http() -> Option<TcpListener> {
        use std::os::fd::FromRawFd as _;
        let number = |name: &str| std::env::var(name).ok()?.parse::<u32>().ok();
        let for_this_process = number("LISTEN_PID") == Some(std::process::id());
        let handed = number("LISTEN_FDS").is_some_and(|count| count > 0);
        let activated = for_this_process && handed;
        if !activated {
            return None;
        }
        // SAFETY: systemd hands the process LISTEN_PID names its sockets from descriptor 3 on
        Some(unsafe { TcpListener::from_raw_fd(FIRST_HANDED) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            service.contains("Requires=ducktape-1a2b3c4d.socket"),
            "{service}"
        );
        assert!(service.contains("StandardOutput=append:/Users/a b/.ducktape/service.log"));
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
    fn standing_reads_each_managers_own_words() {
        let running = "gui/501/industries.ducktape.node = {\n\tstate = running\n\tpid = 4242\n}";
        assert_eq!(launchd_standing(running), Standing::Running(4242));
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
