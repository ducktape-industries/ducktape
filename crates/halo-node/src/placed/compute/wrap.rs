//! Each run starts inside bubblewrap, in user, mount, pid, ipc and uts namespaces of its own that
//! see only the asked read paths and the run's work, out, tmp and cache, at one path whatever the
//! run; `halo confine` then sets Landlock and seccomp inside and execs the command.
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

pub struct Overlay {
    pub lowers: Vec<PathBuf>,
    pub upper: PathBuf,
    pub work: PathBuf,
}

pub struct Limit {
    pub bytes: usize,
}

impl Limit {
    pub fn of_machine() -> Self {
        Limit {
            bytes: rustix::param::page_size(),
        }
    }
}

const OLD_ROOT: &str = "/oldroot";

pub fn overlay_options(lowers: &[PathBuf], upper: &Path, work: &Path) -> OsString {
    let mut options = OsString::from("upperdir=");
    options.push(OLD_ROOT);
    options.push(upper);
    options.push(",workdir=");
    options.push(OLD_ROOT);
    options.push(work);
    options.push(",lowerdir=");
    for (place, lower) in lowers.iter().rev().enumerate() {
        if place > 0 {
            options.push(":");
        }
        options.push(OLD_ROOT);
        options.push(lower);
    }
    options.push(",userxattr");
    options
}

pub fn mountable(limit: &Limit, lowers: &[PathBuf], upper: &Path, work: &Path) -> bool {
    overlay_options(lowers, upper, work).len() < limit.bytes
}

pub(super) fn cached(command: &mut Command, overlay: &Overlay, at: &Path) {
    if overlay.lowers.is_empty() {
        command.arg("--bind").arg(&overlay.upper).arg(at);
        return;
    }
    for lower in &overlay.lowers {
        command.arg("--overlay-src").arg(lower);
    }
    command
        .arg("--overlay")
        .arg(&overlay.upper)
        .arg(&overlay.work)
        .arg(at);
}

pub struct Mounts<'a> {
    pub dir: &'a Path,
    pub at: &'a Path,
    pub cache: Option<&'a Overlay>,
    pub net: Option<Net<'a>>,
}

pub struct Net<'a> {
    pub pasta: &'a Path,
    pub resolv: &'a Path,
    pub uid: u32,
    pub gid: u32,
}

const BOUND: [&str; 3] = ["work", "out", "tmp"];

const UNSHARED: [&str; 10] = [
    "--unshare-user",
    "--unshare-pid",
    "--unshare-ipc",
    "--unshare-uts",
    "--unshare-cgroup-try",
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
    "-T",
    "none",
    "-u",
    "none",
    "-U",
    "none",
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

fn bwrapped(bwrap: &Path, pasta: Option<&Path>) -> Command {
    let Some(pasta) = pasta else {
        return Command::new(bwrap);
    };
    let mut command = Command::new(pasta);
    command.args(PASTA).arg("--").arg(bwrap);
    command
}

pub fn resolv() -> Result<String, String> {
    upstreams(&read(RESOLV)?, || read(UPSTREAMS)).map(|servers| resolv_text(&servers))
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
) -> Result<Vec<std::net::IpAddr>, String> {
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

fn nameservers(named: &str) -> (Vec<std::net::IpAddr>, bool) {
    let named: Vec<std::net::IpAddr> = named
        .lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|server| server.trim().parse::<std::net::IpAddr>().ok())
        .collect();
    let stubbed = named.iter().any(|server| server.is_loopback());
    let servers = named
        .into_iter()
        .filter(|server| server.is_ipv4() && !server.is_loopback())
        .collect();
    (servers, stubbed)
}

fn resolv_text(servers: &[std::net::IpAddr]) -> String {
    let mut text: String = servers
        .iter()
        .map(|server| format!("nameserver {server}\n"))
        .collect();
    text.push_str("options use-vc no-aaaa\n");
    text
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

fn env_read(at: &Path) -> Result<Vec<(OsString, OsString)>, String> {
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
    let exe = std::env::current_exe()
        .map_err(|error| format!("the machine's own program is not found: {error}"))?;
    let mut command = bwrapped(bwrap, mounts.net.as_ref().map(|net| net.pasta));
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
    command.arg("--ro-bind").arg(&exe).arg(&exe);
    command.arg("--ro-bind").arg(env).arg(env);
    for part in BOUND {
        command
            .arg("--bind")
            .arg(mounts.dir.join(part))
            .arg(mounts.at.join(part));
    }
    let cache = mounts.at.join("cache");
    match mounts.cache {
        Some(overlay) => cached(&mut command, overlay, &cache),
        None => {
            command
                .arg("--bind")
                .arg(mounts.dir.join("cache"))
                .arg(&cache);
        }
    }
    command.arg("--chdir").arg(cwd).arg("--").arg(&exe);
    command.arg("confine");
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

pub fn inner<A: AsRef<OsStr>>(
    rules: &sandbox::Rules,
    program: &Path,
    args: &[A],
) -> Result<Command, String> {
    let confined = rules
        .confined()
        .map_err(|refused| format!("the run is not started unconfined: {refused}"))?;
    let mut command = confined.command(program);
    command.args(args);
    Ok(command)
}

pub fn confine(
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    connect: Vec<u16>,
    listen: bool,
    own_net: bool,
    env: PathBuf,
    command: Vec<OsString>,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    let (program, args) = command.split_first().ok_or("confine names no command")?;
    let env = env_read(&env)?;
    if let Some(said) = no_unix(sandbox::backend()) {
        eprintln!("{said}");
    }
    let net = match (own_net, listen) {
        (true, _) => sandbox::Net::Own,
        (false, true) => sandbox::Net::Ports {
            connect,
            peers: ephemeral()?.collect(),
            listen,
        },
        (false, false) => sandbox::Net::Ports {
            connect,
            peers: Vec::new(),
            listen,
        },
    };
    let rules = sandbox::Rules { read, write, net };
    let mut confined = inner(&rules, Path::new(program), args)?;
    let error = confined.env_clear().envs(env).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

fn no_unix(backend: Result<sandbox::Backend, sandbox::Refused>) -> Option<String> {
    let backend = backend.ok().filter(|backend| !backend.unix())?;
    Some(format!(
        "this run makes no Unix socket but a socketpair: this computer confines it by {backend}, and Landlock keeps a run to the Unix sockets it makes itself only from ABI {}, so every other Unix socket the run opens is refused with EPERM",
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
        let overlay = Overlay {
            lowers: vec!["/c/l/0".into(), "/c/l/1".into()],
            upper: "/c/runs/r/upper".into(),
            work: "/c/runs/r/work".into(),
        };
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            at: Path::new("/w/run"),
            cache: Some(&overlay),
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
        for unshared in ["--unshare-user", "--unshare-pid", "--die-with-parent"] {
            assert!(args.iter().any(|arg| arg == unshared), "{args:?}");
        }
        assert_eq!(after(&args, "--ro-bind-try"), ["/usr"]);
        assert_eq!(
            bound(&args),
            [
                ["/w/r-1/work", "/w/run/work"],
                ["/w/r-1/out", "/w/run/out"],
                ["/w/r-1/tmp", "/w/run/tmp"],
            ]
        );
        assert_eq!(after(&args, "--overlay-src"), ["/c/l/0", "/c/l/1"]);
        let overlaid: Vec<&str> = args
            .windows(4)
            .find(|four| four[0] == "--overlay")
            .unwrap()
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            overlaid,
            [
                "--overlay",
                "/c/runs/r/upper",
                "/c/runs/r/work",
                "/w/run/cache"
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
            at: Path::new("/w/run"),
            cache: None,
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
            at: Path::new("/w/run"),
            cache: None,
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
    fn a_run_with_its_own_network_starts_under_pasta_that_forwards_nothing_and_carries_no_udp() {
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            at: Path::new("/w/run"),
            cache: None,
            net: Some(Net {
                pasta: Path::new("/usr/bin/pasta"),
                resolv: Path::new("/w/r-1/resolv.conf"),
                uid: 994,
                gid: 985,
            }),
        };
        let command = wrapped(
            Path::new("/opt/bwrap"),
            &sandbox::Rules::default(),
            &mounts,
            Path::new("/w/run/work"),
            Path::new("/w/r-1/env"),
            Path::new("/usr/bin/true"),
            &[],
        )
        .unwrap();
        assert_eq!(command.get_program(), "/usr/bin/pasta");
        assert_eq!(command.get_envs().count(), 0);
        let args = texts(&command);
        let bwrap = args.iter().position(|arg| arg == "/opt/bwrap").unwrap();
        assert_eq!(args[..bwrap - 1], PASTA);
        assert_eq!(args[bwrap - 1], "--");
        assert!(args[..bwrap].iter().any(|arg| arg == "--no-map-gw"));
        assert!(args[..bwrap].iter().any(|arg| arg == "--no-udp"));
        for closed in ["-t", "-T", "-u", "-U"] {
            assert_eq!(after(&args[..bwrap], closed), ["none"]);
        }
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
    fn a_line_with_no_layers_binds_the_runs_upper_where_its_cache_is() {
        let overlay = Overlay {
            lowers: Vec::new(),
            upper: "/c/runs/r/upper".into(),
            work: "/c/runs/r/work".into(),
        };
        let mut command = Command::new("/opt/bwrap");
        cached(&mut command, &overlay, Path::new("/w/run/cache"));
        let args = texts(&command);
        assert_eq!(bound(&args), [["/c/runs/r/upper", "/w/run/cache"]]);
        assert!(after(&args, "--overlay-src").is_empty(), "{args:?}");
    }

    #[test]
    fn overlay_options_are_the_ones_bwrap_mounts_with_the_top_layer_first() {
        let lowers = [PathBuf::from("/c/l1"), PathBuf::from("/c/l2")];
        let options = overlay_options(&lowers, Path::new("/c/u"), Path::new("/c/w"));
        assert_eq!(
            options,
            "upperdir=/oldroot/c/u,workdir=/oldroot/c/w,lowerdir=/oldroot/c/l2:/oldroot/c/l1,userxattr"
        );
        let fit = Limit {
            bytes: options.len() + 1,
        };
        let over = Limit {
            bytes: options.len(),
        };
        let (upper, work) = (Path::new("/c/u"), Path::new("/c/w"));
        assert!(mountable(&fit, &lowers, upper, work));
        assert!(!mountable(&over, &lowers, upper, work));
    }

    #[test]
    fn a_run_with_no_cache_line_sees_its_own_cache_folder_where_a_cached_run_sees_its_overlay() {
        let rules = sandbox::Rules {
            read: Vec::new(),
            write: Vec::new(),
            net: sandbox::Net::default(),
        };
        let mounts = Mounts {
            dir: Path::new("/w/r-1"),
            at: Path::new("/w/run"),
            cache: None,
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
        assert!(
            bound(&args).contains(&["/w/r-1/cache", "/w/run/cache"]),
            "{args:?}"
        );
        assert!(after(&args, "--overlay-src").is_empty(), "{args:?}");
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
