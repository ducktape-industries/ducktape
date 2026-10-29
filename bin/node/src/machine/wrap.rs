//! Each run starts inside bubblewrap, in user, mount, pid, ipc and uts namespaces of its own that
//! see only the machine's read paths, the run's work, out, tmp and cache, and nothing else of the
//! host; `ducktape machine confine` then sets Landlock and seccomp inside and execs the command.
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub struct Overlay {
    pub lower: PathBuf,
    pub upper: PathBuf,
    pub work: PathBuf,
    pub at: PathBuf,
}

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

fn device(path: &Path) -> bool {
    path.starts_with("/dev")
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
    overlay: Option<&Overlay>,
    cwd: &Path,
    env: &Path,
    program: &Path,
    args: &[String],
) -> Result<Command, String> {
    let exe = std::env::current_exe()
        .map_err(|error| format!("the machine's own program is not found: {error}"))?;
    let mut command = Command::new(bwrap);
    command.env_clear().current_dir("/");
    command.args(UNSHARED);
    for path in rules.read.iter().filter(|path| !device(path)) {
        command.arg("--ro-bind-try").arg(path).arg(path);
    }
    command.arg("--ro-bind").arg(&exe).arg(&exe);
    command.arg("--ro-bind").arg(env).arg(env);
    let mounted = overlay.map(|overlay| overlay.at.as_path());
    let bound = rules.write.iter().filter(|path| !device(path));
    for path in bound.filter(|path| Some(path.as_path()) != mounted) {
        command.arg("--bind").arg(path).arg(path);
    }
    if let Some(overlay) = overlay {
        command
            .arg("--overlay-src")
            .arg(&overlay.lower)
            .arg("--overlay")
            .arg(&overlay.upper)
            .arg(&overlay.work)
            .arg(&overlay.at);
    }
    command.arg("--chdir").arg(cwd).arg("--").arg(&exe);
    command.args(["machine", "confine"]);
    for path in &rules.read {
        command.arg("--read").arg(path);
    }
    for path in &rules.write {
        command.arg("--write").arg(path);
    }
    for port in &rules.connect {
        command.arg("--connect").arg(port.to_string());
    }
    command.arg("--env").arg(env);
    command.arg("--").arg(program).args(args);
    Ok(command)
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
    env: PathBuf,
    command: Vec<OsString>,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt as _;
    let (program, args) = command.split_first().ok_or("confine names no command")?;
    let env = env_read(&env)?;
    let rules = sandbox::Rules {
        read,
        write,
        connect,
    };
    let mut confined = inner(&rules, Path::new(program), args)?;
    let error = confined.env_clear().envs(env).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

pub fn probe(bwrap: &Path, scratch: Option<&Path>) -> Result<(), String> {
    let mut command = Command::new(bwrap);
    command.args(UNSHARED);
    command.args(["--ro-bind", "/", "/", "--tmpfs", "/tmp"]);
    if let Some(scratch) = scratch {
        for part in ["lower", "upper", "work"] {
            std::fs::create_dir_all(scratch.join(part))
                .map_err(|error| format!("{} is not made: {error}", scratch.display()))?;
        }
        command
            .arg("--overlay-src")
            .arg(scratch.join("lower"))
            .arg("--overlay")
            .arg(scratch.join("upper"))
            .arg(scratch.join("work"))
            .arg("/tmp/cache");
    }
    command.args(["--", "true"]).stdin(Stdio::null());
    let output = command.output();
    if let Some(scratch) = scratch {
        let _ = std::fs::remove_dir_all(scratch);
    }
    let output = output
        .map_err(|error| format!("bubblewrap {} does not start: {error}", bwrap.display()))?;
    if output.status.success() {
        return Ok(());
    }
    let what = match scratch {
        Some(_) => "namespaces and cache overlay",
        None => "namespaces",
    };
    Err(format!(
        "bubblewrap {} makes no run's {what}: {}",
        bwrap.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn a_run_is_wrapped_in_namespaces_that_bind_only_its_paths_and_confined_inside() {
        let rules = sandbox::Rules {
            read: vec!["/usr".into(), "/dev/urandom".into()],
            write: vec!["/w/r/work".into(), "/w/r/cache".into(), "/dev/null".into()],
            connect: vec![443],
        };
        let overlay = Overlay {
            lower: "/c/3".into(),
            upper: "/c/runs/r/upper".into(),
            work: "/c/runs/r/work".into(),
            at: "/w/r/cache".into(),
        };
        let args = ["-c".to_owned(), "make".to_owned()];
        let command = wrapped(
            Path::new("/opt/bwrap"),
            &rules,
            Some(&overlay),
            Path::new("/w/r/work"),
            Path::new("/w/r/env"),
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
        assert_eq!(after(&args, "--bind"), ["/w/r/work"]);
        assert_eq!(after(&args, "--overlay-src"), ["/c/3"]);
        assert_eq!(after(&args, "--overlay"), ["/c/runs/r/upper"]);
        assert_eq!(after(&args, "--chdir"), ["/w/r/work"]);
        assert_eq!(after(&args, "--read"), ["/usr", "/dev/urandom"]);
        assert_eq!(
            after(&args, "--write"),
            ["/w/r/work", "/w/r/cache", "/dev/null"]
        );
        assert_eq!(after(&args, "--connect"), ["443"]);
        assert!(after(&args, "--ro-bind").contains(&"/w/r/env"));
        assert_eq!(after(&args, "--env"), ["/w/r/env"]);
        let tail = &args[args.len() - 3..];
        assert_eq!(tail, ["/usr/bin/sh", "-c", "make"]);
        let confine = args.iter().position(|arg| arg == "confine").unwrap();
        assert_eq!(args[confine - 1], "machine");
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
