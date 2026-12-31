//! Each step of a run starts in bubblewrap under its keeper, which `halo enter` put in its runs'
//! cgroup, in namespaces that see only the asked read paths, its tree, the lines the step names and
//! its keeper's program, with the libraries it starts with, at one path whatever the run; `halo confine`
//! inside sets Landlock and seccomp, told which of those namespaces are its own.
use std::ffi::{OsStr, OsString};
use std::net::{IpAddr, Ipv4Addr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::placed::beyond;

pub struct Mounts<'a> {
    pub dir: &'a Path,
    pub tree: &'a Path,
    pub at: &'a Path,
    pub lines: &'a [Seen],
    pub lent: &'a [String],
    pub net: Option<Net<'a>>,
}

/// A host folder a step sees at `at` in its namespaces: the run's own copy of a line, which it writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub from: PathBuf,
    pub at: PathBuf,
}

pub struct Net<'a> {
    pub pasta: &'a Path,
    pub leads: &'a Leads,
    pub resolv: &'a Path,
    pub uid: u32,
    pub gid: u32,
}

/// Where a run's own network leads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Leads {
    /// Wherever its computer's own does, and to this port of its loopback.
    AsItsComputer { loopback: Option<u16> },
    /// To these ports of the internet past its computer and the network that stands in and to nothing of
    /// either, whose public addresses `here` are, but the computer's name servers and the one place its
    /// owner named. It hears of each further address in its folder (`beyond::made`).
    Beyond {
        here: Vec<Ipv4Addr>,
        names: Vec<Ipv4Addr>,
        ports: Vec<u16>,
        place: Option<SocketAddrV4>,
    },
}

const HALO_SEEN: &str = "/halo";

const LENT: &str = "lent";

const UNSHARED: [&str; 11] = [
    "--unshare-user",
    "--unshare-pid",
    "--unshare-ipc",
    "--unshare-uts",
    "--unshare-cgroup-try",
    "--new-session",
    "--die-with-parent",
    "--proc",
    "/proc",
    "--dev",
    "/dev",
];

const PASTA: [&str; 13] = [
    "--config-net",
    "--quiet",
    "--foreground",
    "--no-map-gw",
    "--no-udp",
    "-t",
    "none",
    "-u",
    "none",
    "-U",
    "none",
    "--dns",
    "none",
];

/// What pasta otherwise takes from the computer's own network, which may not be up as its halo starts.
const AN_OUTSIDE_ON_LOOPBACK: [&str; 11] = [
    "-4",
    "-i",
    "lo",
    "-I",
    "run0",
    "-a",
    "192.168.0.2",
    "-g",
    "192.168.0.1",
    "-M",
    "02:00:00:00:00:01",
];

const PROC: &str = "/proc";

const RESOLV: &str = "/etc/resolv.conf";

const UPSTREAMS: &str = "/run/systemd/resolve/resolv.conf";

pub fn proc_probe(bwrap: &Path) -> Command {
    let mut command = Command::new(bwrap);
    command
        .args(["--ro-bind", "/", "/"])
        .args(UNSHARED)
        .arg("true");
    command
}

/// Starts bwrap in pasta's network and, given the halo's own `image`, by the `halo beyond` that leads one
/// past its computer, as an approved command starts.
pub fn net_probe(pasta: &Path, image: Option<&Path>, bwrap: &Path) -> Command {
    let mut command = Command::new(pasta);
    command
        .args(PASTA)
        .args(["-T", "none"])
        .args(AN_OUTSIDE_ON_LOOPBACK)
        .arg("--");
    if let Some(image) = image {
        command
            .arg(image)
            .args([beyond::VERB, "--connect", "443", "--"]);
    }
    let inside = proc_probe(bwrap);
    command.arg(inside.get_program()).args(inside.get_args());
    command
}

/// A network that leads beyond its computer is of IPv4 alone, as the names a run resolves are, and the
/// halo's own image says where it leads before bubblewrap starts there, while it still may.
fn bwrapped(bwrap: &Path, mounts: &Mounts<'_>) -> Command {
    let Some(net) = &mounts.net else {
        return Command::new(bwrap);
    };
    let mut command = Command::new(net.pasta);
    command.args(PASTA).arg("-T");
    match net.leads {
        Leads::AsItsComputer { loopback } => {
            let out = loopback.map(|port| port.to_string());
            command.arg(out.as_deref().unwrap_or("none")).arg("--");
        }
        Leads::Beyond {
            here,
            names,
            ports,
            place,
        } => {
            command.args(["none", "-4", "--"]);
            command.arg(image_kept_in(mounts.dir)).arg(beyond::VERB);
            for ip in here {
                command.arg("--here").arg(ip.to_string());
            }
            for ip in names {
                command.arg("--names").arg(ip.to_string());
            }
            for port in ports {
                command.arg("--connect").arg(port.to_string());
            }
            if let Some(place) = place {
                command.arg("--place").arg(place.to_string());
            }
            command
                .arg("--further")
                .arg(mounts.dir.join(beyond::FURTHER));
            command.arg("--");
        }
    }
    command.arg(bwrap);
    command
}

fn image_kept_in(dir: &Path) -> PathBuf {
    dir.join(super::keep::IMAGE).join(super::keep::OWN)
}

pub fn resolv() -> Result<String, String> {
    name_servers().map(|servers| resolv_text(&servers))
}

fn name_servers() -> Result<Vec<Ipv4Addr>, String> {
    upstreams(&read(RESOLV)?, || read(UPSTREAMS))
}

impl Leads {
    pub fn beyond(here: Vec<Ipv4Addr>, ports: Vec<u16>, place: Option<SocketAddrV4>) -> Leads {
        Leads::Beyond {
            here,
            names: name_servers().unwrap_or_default(),
            ports,
            place,
        }
    }
}

fn read(at: &str) -> Result<String, String> {
    std::fs::read_to_string(at).map_err(|error| format!("the host's {at} is not read: {error}"))
}

pub fn unresolved(said: &str) -> String {
    format!("# {said}\n{}", resolv_text(&[]))
}

fn upstreams(
    named: &str,
    stub: impl FnOnce() -> Result<String, String>,
) -> Result<Vec<Ipv4Addr>, String> {
    let (servers, stubbed) = nameservers(named);
    if !servers.is_empty() {
        return Ok(servers);
    }
    if !stubbed {
        return Err(format!(
            "the host's {RESOLV} names no IPv4 nameserver outside loopback"
        ));
    }
    let (servers, _) = nameservers(&stub()?);
    if servers.is_empty() {
        return Err(format!(
            "the host's {RESOLV} names a loopback stub alone and {UPSTREAMS} names no IPv4 nameserver outside loopback"
        ));
    }
    Ok(servers)
}

fn nameservers(named: &str) -> (Vec<Ipv4Addr>, bool) {
    let named: Vec<IpAddr> = named
        .lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|server| server.trim().parse().ok())
        .collect();
    let stubbed = named.iter().any(|server| server.is_loopback());
    let servers = named
        .into_iter()
        .filter_map(|server| match server {
            IpAddr::V4(server) => Some(server),
            IpAddr::V6(_) => None,
        })
        .filter(|server| !server.is_loopback())
        .collect();
    (servers, stubbed)
}

fn resolv_text(servers: &[Ipv4Addr]) -> String {
    let mut text: String = servers
        .iter()
        .map(|server| format!("nameserver {server}\n"))
        .collect();
    text.push_str("options use-vc no-aaaa\n");
    text
}

/// The ports a run that listens reaches itself at: Landlock opens those a rule names, and Seatbelt, which
/// would open them on the whole computer, none.
fn peers() -> Result<Vec<u16>, String> {
    match super::System::THIS {
        super::System::Linux => Ok(ephemeral()?.collect()),
        super::System::Mac | super::System::Other => Ok(Vec::new()),
    }
}

fn ephemeral() -> Result<std::ops::RangeInclusive<u16>, String> {
    let at = "/proc/sys/net/ipv4/ip_local_port_range";
    let read = std::fs::read_to_string(at).map_err(|error| format!("{at} is not read: {error}"))?;
    ports(&read).ok_or_else(|| format!("{at} holds no port range: {}", read.trim()))
}

fn ports(range: &str) -> Option<std::ops::RangeInclusive<u16>> {
    let mut ends = range.split_whitespace().map(str::parse::<u16>);
    let (Some(Ok(low)), Some(Ok(high))) = (ends.next(), ends.next()) else {
        return None;
    };
    (low <= high).then_some(low..=high)
}

pub fn image_seen() -> PathBuf {
    Path::new(HALO_SEEN).join(super::keep::IMAGE)
}

pub fn lent_seen() -> PathBuf {
    Path::new(HALO_SEEN).join(LENT)
}

fn own_mount(path: &Path) -> bool {
    path.starts_with("/dev") || path.starts_with(PROC)
}

pub fn env_file(at: &Path, env: &[(String, OsString)]) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut bytes = Vec::new();
    for (name, value) in env {
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(b'=');
        bytes.extend_from_slice(value.as_bytes());
        bytes.push(0);
    }
    let said = |error: std::io::Error| format!("{} is not written: {error}", at.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(at)
        .map_err(said)?;
    file.write_all(&bytes).map_err(said)
}

pub(super) fn env_read(at: &Path) -> Result<Vec<(OsString, OsString)>, String> {
    use std::os::unix::ffi::OsStrExt as _;
    let bytes =
        std::fs::read(at).map_err(|error| format!("{} is not read: {error}", at.display()))?;
    let entries = bytes
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty());
    entries
        .map(|entry| {
            let equals = entry
                .iter()
                .position(|byte| *byte == b'=')
                .ok_or_else(|| format!("{} holds an entry with no =", at.display()))?;
            let (name, value) = (&entry[..equals], &entry[equals + 1..]);
            Ok((
                OsStr::from_bytes(name).to_owned(),
                OsStr::from_bytes(value).to_owned(),
            ))
        })
        .collect()
}

pub fn wrapped(
    bwrap: &Path,
    rules: &sandbox::Rules,
    mounts: &Mounts<'_>,
    cwd: &Path,
    env: &Path,
    program: &Path,
    args: &[String],
) -> Result<Command, String> {
    let shown = mounts.dir.join(super::keep::IMAGE);
    let halo = image_seen().join(super::keep::OWN);
    let mut command = bwrapped(bwrap, mounts);
    command.env_clear().current_dir("/");
    command.args(UNSHARED);
    if let Some(net) = &mounts.net {
        command.arg("--uid").arg(net.uid.to_string());
        command.arg("--gid").arg(net.gid.to_string());
    }
    for path in rules.read.iter().filter(|path| !own_mount(path)) {
        command.arg("--ro-bind-try").arg(path).arg(path);
    }
    let offered =
        (rules.write.iter()).filter(|path| !own_mount(path) && !path.starts_with(mounts.at));
    for path in offered {
        command.arg("--bind").arg(path).arg(path);
    }
    let mut resolv_read = None;
    if let Some(net) = &mounts.net {
        let at = resolv_at(&rules.read, linked(Path::new(RESOLV)));
        command.arg("--ro-bind").arg(net.resolv).arg(&at);
        resolv_read = Some(at);
    }
    command.arg("--ro-bind").arg(&shown).arg(image_seen());
    for name in mounts.lent {
        command
            .arg("--symlink")
            .arg(&halo)
            .arg(lent_seen().join(name));
    }
    command.arg("--ro-bind").arg(env).arg(env);
    command.arg("--bind").arg(mounts.tree).arg(mounts.at);
    for line in mounts.lines {
        command.arg("--bind").arg(&line.from).arg(&line.at);
    }
    command.arg("--chdir").arg(cwd).arg("--").arg(&halo);
    command.args(["confine", "--own-pids"]);
    let read = rules
        .read
        .iter()
        .map(PathBuf::as_path)
        .filter(|path| !path.starts_with(PROC));
    let read = std::iter::once(Path::new(PROC))
        .chain(read)
        .chain(resolv_read.as_deref());
    for path in read {
        command.arg("--read").arg(path);
    }
    for path in &rules.write {
        command.arg("--write").arg(path);
    }
    match &rules.net {
        sandbox::Net::Own => {
            command.arg("--own-net");
        }
        sandbox::Net::Host => {
            return Err("a compute run's network is its own or its ports, never the host's".into());
        }
        sandbox::Net::Ports { connect, .. } => {
            if mounts.net.is_some() {
                command.arg("--listen");
            }
            for port in connect {
                command.arg("--connect").arg(port.to_string());
            }
        }
    }
    command.arg("--env").arg(env);
    command.arg("--").arg(program).args(args);
    Ok(command)
}

fn linked(path: &Path) -> Option<PathBuf> {
    let link = std::fs::symlink_metadata(path)
        .ok()?
        .file_type()
        .is_symlink();
    link.then(|| std::fs::canonicalize(path).ok()).flatten()
}

fn resolv_at(read: &[PathBuf], linked: Option<PathBuf>) -> PathBuf {
    let shown = read
        .iter()
        .any(|path| path != Path::new(RESOLV) && Path::new(RESOLV).starts_with(path));
    match linked {
        Some(target) if shown => target,
        _ => PathBuf::from(RESOLV),
    }
}

pub fn inner(rules: &sandbox::Rules, program: &Path, args: &[String]) -> Result<Command, String> {
    ruled(rules, sandbox::Pids::Shared, None, program, args)
}

fn ruled<A: AsRef<OsStr>>(
    rules: &sandbox::Rules,
    pids: sandbox::Pids,
    mark: Option<&str>,
    program: &Path,
    args: &[A],
) -> Result<Command, String> {
    let confined = rules
        .confined(pids)
        .map_err(|refused| format!("the run is not started unconfined: {refused}"))?;
    let confined = marked(confined, mark);
    let mut command = confined.command(program);
    command.args(args);
    Ok(command)
}

#[cfg(target_os = "macos")]
fn marked(confined: sandbox::Confined, mark: Option<&str>) -> sandbox::Confined {
    match mark {
        Some(mark) => confined.marked(mark),
        None => confined,
    }
}

/// What a command started ends with it by its process namespace, so no mark is left on it.
#[cfg(not(target_os = "macos"))]
fn marked(confined: sandbox::Confined, _: Option<&str>) -> sandbox::Confined {
    confined
}

/// Which namespaces are a confined command's own, as the wrapper that made them tells `halo confine`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::Args)]
pub struct Namespaces {
    #[arg(long)]
    pub own_pids: bool,
    #[arg(long)]
    pub listen: bool,
    #[arg(long)]
    pub own_net: bool,
}

pub fn confine(
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    connect: Vec<u16>,
    namespaces: Namespaces,
    env: PathBuf,
    mark: Option<String>,
    command: Vec<OsString>,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    let (program, args) = command.split_first().ok_or("confine names no command")?;
    let env = env_read(&env)?;
    if let Some(said) = no_unix(sandbox::backend()) {
        eprintln!("{said}");
    }
    let Namespaces {
        own_pids,
        listen,
        own_net,
    } = namespaces;
    let pids = match own_pids {
        true => sandbox::Pids::Own,
        false => sandbox::Pids::Shared,
    };
    let net = match (own_net, listen) {
        (true, _) => sandbox::Net::Own,
        (false, true) => sandbox::Net::Ports {
            connect,
            peers: peers()?,
            listen,
        },
        (false, false) => sandbox::Net::Ports {
            connect,
            peers: Vec::new(),
            listen,
        },
    };
    let rules = sandbox::Rules { read, write, net };
    let mut confined = ruled(&rules, pids, mark.as_deref(), Path::new(program), args)?;
    let error = confined.env_clear().envs(env).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

fn no_unix(backend: Result<sandbox::Backend, sandbox::Refused>) -> Option<String> {
    let backend = backend.ok().filter(|backend| !backend.unix())?;
    Some(format!(
        "this run makes no Unix socket but a stream or seqpacket socketpair: this computer confines it by {backend}, and Landlock keeps a run to the Unix sockets it makes itself only from ABI {}, so every other Unix socket the run opens is refused with EPERM",
        sandbox::UNIX_FROM
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_whose_landlock_keeps_it_to_no_unix_socket_of_its_own_is_told_so_and_one_above_is_not()
    {
        let below = no_unix(Ok(sandbox::Backend::Landlock { abi: 6 })).unwrap();
        assert!(below.contains("Landlock ABI 6 and seccomp"), "{below}");
        assert!(below.contains("only from ABI 9"), "{below}");
        let at = sandbox::Backend::Landlock {
            abi: sandbox::UNIX_FROM,
        };
        assert_eq!(no_unix(Ok(at)), None);
        assert_eq!(no_unix(Err(sandbox::Refused::Unsupported)), None);
    }

    fn texts(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn after<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
        args.windows(2)
            .filter(|pair| pair[0] == flag)
            .map(|pair| pair[1].as_str())
            .collect()
    }

    fn bound(args: &[String]) -> Vec<[&str; 2]> {
        args.windows(3)
            .filter(|three| three[0] == "--bind")
            .map(|three| [three[1].as_str(), three[2].as_str()])
            .collect()
    }

    #[test]
    fn a_run_is_wrapped_in_namespaces_that_bind_only_its_paths_and_confined_inside() {
        let rules = sandbox::Rules {
            read: vec!["/usr".into(), "/dev/urandom".into()],
            write: vec![
                "/w/run/work".into(),
                "/w/run/cache".into(),
                "/dev/null".into(),
            ],
            net: sandbox::Net::Ports {
                connect: vec![443],
                peers: Vec::new(),
                listen: false,
            },
        };
        let lines = [
            Seen {
                from: "/c/runs/r/upper".into(),
                at: "/w/run/cache".into(),
            },
            Seen {
                from: "/c/runs/g/upper".into(),
                at: "/w/run/git".into(),
            },
        ];
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            tree: Path::new("/w/r-1/tree"),
            at: Path::new("/w/run"),
            lines: &lines,
            lent: &["git-remote-duck".to_owned()],
            net: None,
        };
        let args = ["-c".to_owned(), "make".to_owned()];
        let command = wrapped(
            Path::new("/opt/bwrap"),
            &rules,
            &mounts,
            Path::new("/w/run/work"),
            Path::new("/w/r-1/env"),
            Path::new("/usr/bin/sh"),
            &args,
        )
        .unwrap();
        assert_eq!(command.get_program(), "/opt/bwrap");
        assert_eq!(command.get_current_dir(), Some(Path::new("/")));
        assert_eq!(command.get_envs().count(), 0);
        let args = texts(&command);
        for unshared in [
            "--unshare-user",
            "--unshare-pid",
            "--new-session",
            "--die-with-parent",
        ] {
            assert!(args.iter().any(|arg| arg == unshared), "{args:?}");
        }
        assert_eq!(after(&args, "--ro-bind-try"), ["/usr"]);
        assert_eq!(
            bound(&args),
            [
                ["/w/r-1/tree", "/w/run"],
                ["/c/runs/r/upper", "/w/run/cache"],
                ["/c/runs/g/upper", "/w/run/git"],
            ]
        );
        assert_eq!(after(&args, "--chdir"), ["/w/run/work"]);
        assert_eq!(after(&args, "--read"), ["/proc", "/usr", "/dev/urandom"]);
        assert_eq!(
            after(&args, "--write"),
            ["/w/run/work", "/w/run/cache", "/dev/null"]
        );
        assert_eq!(after(&args, "--connect"), ["443"]);
        assert!(!args.iter().any(|arg| arg == "--listen"), "{args:?}");
        assert!(after(&args, "--uid").is_empty());
        assert!(after(&args, "--ro-bind").contains(&"/w/r-1/env"));
        assert_eq!(after(&args, "--env"), ["/w/r-1/env"]);
        let tail = &args[args.len() - 3..];
        assert_eq!(tail, ["/usr/bin/sh", "-c", "make"]);
        let confine = args.iter().position(|arg| arg == "confine").unwrap();
        assert_eq!(args[confine - 2], "--");
        assert_eq!(args[confine - 1], "/halo/image/halo");
        assert_eq!(args[confine + 1], "--own-pids");
        let three = |words: [&str; 3]| args.windows(3).any(|seen| seen == words);
        assert!(
            three(["--ro-bind", "/w/r-1/image", "/halo/image"]),
            "{args:?}"
        );
        let lent = "/halo/lent/git-remote-duck";
        assert!(three(["--symlink", "/halo/image/halo", lent]), "{args:?}");
    }

    #[test]
    fn a_folder_the_offer_lets_runs_write_is_bound_writable_over_the_read_binds() {
        let rules = sandbox::Rules {
            read: vec!["/usr".into(), "/srv".into()],
            write: vec![
                "/w/run/work".into(),
                "/srv/shared".into(),
                "/dev/null".into(),
            ],
            net: sandbox::Net::default(),
        };
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            tree: Path::new("/w/r-1/tree"),
            at: Path::new("/w/run"),
            lines: &[],
            lent: &[],
            net: None,
        };
        let command = wrapped(
            Path::new("/opt/bwrap"),
            &rules,
            &mounts,
            Path::new("/w/run/work"),
            Path::new("/w/r-1/env"),
            Path::new("/usr/bin/sh"),
            &[],
        )
        .unwrap();
        let args = texts(&command);
        let binds = bound(&args);
        assert_eq!(binds[0], ["/srv/shared", "/srv/shared"], "{args:?}");
        assert!(!binds.iter().any(|bind| bind[0] == "/dev/null"), "{args:?}");
        let read_bind = args.iter().position(|arg| arg == "/srv").unwrap();
        let write_bind = args.iter().position(|arg| arg == "/srv/shared").unwrap();
        assert!(read_bind < write_bind, "{args:?}");
        assert!(after(&args, "--write").contains(&"/srv/shared"), "{args:?}");
    }

    #[test]
    fn a_run_reads_its_own_proc_and_a_proc_read_path_never_binds_the_hosts() {
        let rules = sandbox::Rules {
            read: vec!["/proc".into(), "/usr".into(), "/proc/self".into()],
            write: vec!["/w/run/work".into()],
            net: sandbox::Net::default(),
        };
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            tree: Path::new("/w/r-1/tree"),
            at: Path::new("/w/run"),
            lines: &[],
            lent: &[],
            net: None,
        };
        let command = wrapped(
            Path::new("/opt/bwrap"),
            &rules,
            &mounts,
            Path::new("/w/run/work"),
            Path::new("/w/r-1/env"),
            Path::new("/usr/bin/true"),
            &[],
        )
        .unwrap();
        let args = texts(&command);
        assert_eq!(after(&args, "--proc"), ["/proc"]);
        assert_eq!(after(&args, "--ro-bind-try"), ["/usr"]);
        assert_eq!(after(&args, "--read"), ["/proc", "/usr"]);
    }

    #[test]
    fn a_run_with_its_own_network_starts_under_pasta_that_forwards_out_its_nodes_port_alone_and_carries_no_udp()
     {
        let started = |leads: Leads| {
            let rules = sandbox::Rules {
                net: sandbox::Net::Ports {
                    connect: vec![443],
                    peers: Vec::new(),
                    listen: false,
                },
                ..sandbox::Rules::default()
            };
            let mounts = Mounts {
                dir: Path::new("/w/r-1"),
                tree: Path::new("/w/r-1/tree"),
                at: Path::new("/w/run"),
                lines: &[],
                lent: &[],
                net: Some(Net {
                    pasta: Path::new("/usr/bin/pasta"),
                    leads: &leads,
                    resolv: Path::new("/w/r-1/resolv.conf"),
                    uid: 994,
                    gid: 985,
                }),
            };
            wrapped(
                Path::new("/opt/bwrap"),
                &rules,
                &mounts,
                Path::new("/w/run/work"),
                Path::new("/w/r-1/env"),
                Path::new("/usr/bin/true"),
                &[],
            )
            .unwrap()
        };
        let to = |loopback| started(Leads::AsItsComputer { loopback });
        let command = to(None);
        assert_eq!(command.get_program(), "/usr/bin/pasta");
        assert_eq!(command.get_envs().count(), 0);
        let args = texts(&command);
        let bwrap = args.iter().position(|arg| arg == "/opt/bwrap").unwrap();
        assert_eq!(args[..PASTA.len()], PASTA);
        assert_eq!(args[bwrap - 1], "--");
        assert!(args[..bwrap].iter().any(|arg| arg == "--no-map-gw"));
        assert!(args[..bwrap].iter().any(|arg| arg == "--no-udp"));
        for closed in ["-t", "-T", "-u", "-U"] {
            assert_eq!(after(&args[..bwrap], closed), ["none"]);
        }
        let mut out = texts(&to(Some(9180)));
        assert_eq!(after(&out, "-T"), ["9180"]);
        let named = out.iter().position(|arg| arg == "9180").unwrap();
        out[named] = "none".to_owned();
        assert_eq!(out, args, "nothing else of it moves");
        assert!(!args.iter().any(|arg| arg == "--unshare-net"));
        assert_eq!(after(&args, "--uid"), ["994"]);
        assert_eq!(after(&args, "--gid"), ["985"]);
        let resolv = args
            .windows(3)
            .find(|three| three[0] == "--ro-bind" && three[2] == "/etc/resolv.conf")
            .unwrap();
        assert_eq!(resolv[1], "/w/r-1/resolv.conf");
        assert!(after(&args, "--read").contains(&"/etc/resolv.conf"));
        assert!(args.iter().any(|arg| arg == "--listen"));
        let here = vec![Ipv4Addr::new(5, 9, 0, 1)];
        let names = vec![Ipv4Addr::new(192, 168, 1, 1)];
        let beyond = texts(&started(Leads::Beyond {
            here,
            names,
            ports: vec![53],
            place: Some(SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 9), 443)),
        }));
        let first = beyond.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(after(&beyond[..first], "-T"), ["none"]);
        assert!(beyond[..first].iter().any(|arg| arg == "-4"), "{beyond:?}");
        let leading = [
            "/w/r-1/image/halo",
            "beyond",
            "--here",
            "5.9.0.1",
            "--names",
            "192.168.1.1",
            "--connect",
            "53",
            "--place",
            "192.168.1.9:443",
            "--further",
            "/w/r-1/further",
            "--",
        ];
        let inside = first + 1 + leading.len();
        assert_eq!(beyond[first + 1..inside], leading);
        assert_eq!(beyond[inside..], args[bwrap..], "inside, nothing moves");
    }

    #[test]
    fn the_network_probe_starts_bwrap_as_a_run_does_and_asks_nothing_of_the_computers_network() {
        let (pasta, bwrap) = (Path::new("/usr/bin/pasta"), Path::new("/opt/bwrap"));
        let command = net_probe(pasta, None, bwrap);
        assert_eq!(command.get_program(), pasta);
        let args = texts(&command);
        assert_eq!(args[..PASTA.len()], PASTA);
        assert_eq!(after(&args, "-i"), ["lo"]);
        let split = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[split + 1], "/opt/bwrap");
        assert_eq!(args[split + 2..], texts(&proc_probe(bwrap)));
        let image = Path::new("/w/command-check/images/halo");
        let beyond = texts(&net_probe(pasta, Some(image), bwrap));
        assert_eq!(beyond[..=split], args[..=split]);
        let leading = [
            "/w/command-check/images/halo",
            "beyond",
            "--connect",
            "443",
            "--",
        ];
        let inside = split + 1 + leading.len();
        assert_eq!(beyond[split + 1..inside], leading);
        assert_eq!(beyond[inside..], args[split + 1..]);
    }

    #[test]
    fn a_runs_resolv_lands_where_a_bound_etcs_resolv_conf_link_leads_and_else_on_it() {
        let stub = PathBuf::from("/run/systemd/resolve/stub-resolv.conf");
        let etc = [PathBuf::from("/usr"), PathBuf::from("/etc")];
        assert_eq!(resolv_at(&etc, Some(stub.clone())), stub);
        assert_eq!(resolv_at(&etc, None), Path::new(RESOLV));
        let usr = [PathBuf::from("/usr")];
        assert_eq!(resolv_at(&usr, Some(stub.clone())), Path::new(RESOLV));
        let file = [PathBuf::from(RESOLV)];
        assert_eq!(resolv_at(&file, Some(stub)), Path::new(RESOLV));
    }

    #[test]
    fn a_runs_resolv_names_only_the_hosts_ipv4_upstreams_outside_loopback_and_asks_for_a_records() {
        let unread = || Err("resolved's list is not read".to_owned());
        let upstream = "# by resolved\nnameserver 192.168.1.1\nnameserver 2001:4860:4860::8888\n\
                        nameserver 10.0.0.53\nsearch .\n";
        let stub = "nameserver 127.0.0.53\noptions edns0 trust-ad\n";
        assert_eq!(
            upstreams("nameserver 10.0.0.2\n", unread).map(|servers| resolv_text(&servers)),
            Ok("nameserver 10.0.0.2\noptions use-vc no-aaaa\n".to_owned())
        );
        assert_eq!(
            upstreams(stub, || Ok(upstream.to_owned())).map(|servers| resolv_text(&servers)),
            Ok("nameserver 192.168.1.1\nnameserver 10.0.0.53\noptions use-vc no-aaaa\n".to_owned())
        );
        assert_eq!(
            upstreams(stub, || Ok("# no link dns\n".to_owned())),
            Err("the host's /etc/resolv.conf names a loopback stub alone and /run/systemd/resolve/resolv.conf names no IPv4 nameserver outside loopback".to_owned())
        );
        assert_eq!(
            upstreams(stub, unread),
            Err("resolved's list is not read".to_owned())
        );
        assert_eq!(
            upstreams("nameserver 2001:db8::1\n", || Ok(upstream.to_owned())),
            Err("the host's /etc/resolv.conf names no IPv4 nameserver outside loopback".to_owned())
        );
        assert_eq!(
            unresolved("this run has no nameserver"),
            "# this run has no nameserver\noptions use-vc no-aaaa\n"
        );
        assert_eq!(ports("32768\t60999\n"), Some(32768..=60999));
        assert_eq!(ports("9 3"), None);
        assert_eq!(ports(""), None);
    }

    #[test]
    fn a_step_that_names_no_line_sees_its_tree_alone() {
        let rules = sandbox::Rules {
            read: Vec::new(),
            write: Vec::new(),
            net: sandbox::Net::default(),
        };
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            tree: Path::new("/w/r-1/tree"),
            at: Path::new("/w/run"),
            lines: &[],
            lent: &[],
            net: None,
        };
        let command = wrapped(
            Path::new("/opt/bwrap"),
            &rules,
            &mounts,
            Path::new("/w/run/work"),
            Path::new("/w/r-1/env"),
            Path::new("/usr/bin/true"),
            &[],
        )
        .unwrap();
        let args = texts(&command);
        assert_eq!(bound(&args), [["/w/r-1/tree", "/w/run"]], "{args:?}");
        assert!(
            !args.iter().any(|arg| arg.starts_with("--overlay")),
            "{args:?}"
        );
    }

    #[test]
    fn a_run_env_file_reads_back_as_written_and_only_its_owner_reads_it() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("env");
        let env = vec![
            ("PATH".to_owned(), OsString::from("/t/bin:/usr/bin")),
            ("EMPTY".to_owned(), OsString::new()),
            ("EQUALS".to_owned(), OsString::from("a=b")),
        ];
        env_file(&at, &env).unwrap();
        let mode = std::fs::metadata(&at).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let read = env_read(&at).unwrap();
        let written: Vec<(OsString, OsString)> = env
            .into_iter()
            .map(|(name, value)| (OsString::from(name), value))
            .collect();
        assert_eq!(read, written);
    }
}
