//! `halo-run-as`, the root helper a Mac's halo starts each confined run through: the run gets a
//! hidden macOS user of its own for its life, and once it ends or its halo closes its stdin, every
//! process of that user dies, its trees go back to the halo's user and the user is removed.
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};

const NAME: &str = "halo-run-as";
const FIRST_UID: u32 = 70000;
const STAFF: u32 = 20;
const CLAIMS: &str = "/var/run/halo-run-as";
const DSCL: &str = "/usr/bin/dscl";
const CHMOD: &str = "/bin/chmod";
const LAUNCHCTL: &str = "/bin/launchctl";
const GETCONF: &str = "/usr/bin/getconf";
const SZOMB: u32 = 5;
const PROC_UID_ONLY: u32 = 4;

#[derive(Debug, PartialEq, Eq)]
struct Asked {
    trees: Vec<PathBuf>,
    command: Vec<OsString>,
}

struct User {
    uid: u32,
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Heard {
    Exited,
    Closed,
}

pub fn helped() -> Option<ExitCode> {
    let first = std::env::args_os().next()?;
    if Path::new(&first).file_name() != Some(OsStr::new(NAME)) {
        return None;
    }
    let done = asked(std::env::args_os().skip(1)).and_then(ran);
    Some(match done {
        Ok(status) => mirrored(status),
        Err(why) => {
            eprintln!("{NAME}: {why}");
            ExitCode::from(1)
        }
    })
}

fn asked(args: impl IntoIterator<Item = OsString>) -> Result<Asked, String> {
    let mut args = args.into_iter();
    let mut trees = Vec::new();
    loop {
        match args.next() {
            Some(flag) if flag == "--tree" => {
                let tree = args.next().ok_or("--tree names no folder")?;
                trees.push(PathBuf::from(tree));
            }
            Some(flag) if flag == "--" => break,
            Some(other) => {
                return Err(format!(
                    "{} is no argument of {NAME}",
                    other.to_string_lossy()
                ));
            }
            None => return Err(format!("{NAME} names no command after --")),
        }
    }
    let command: Vec<OsString> = args.collect();
    match command.is_empty() {
        true => Err(format!("{NAME} names no command after --")),
        false => Ok(Asked { trees, command }),
    }
}

fn ran(asked: Asked) -> Result<ExitStatus, String> {
    let halo = caller()?;
    let trees = (asked.trees.iter())
        .map(|tree| owned(tree, halo))
        .collect::<Result<Vec<_>, _>>()?;
    let user = claimed()?;
    let opened = lent(&user, halo, &trees);
    let ended = match &opened {
        Ok(_) => started(&user, &asked.command).and_then(|child| waited(child, &user)),
        Err(why) => Err(why.clone()),
    };
    let returned = returned(&user, halo, &trees, opened.unwrap_or_default());
    match (ended, returned) {
        (Ok(status), Ok(())) => Ok(status),
        (Ok(status), Err(why)) => Err(format!("the run ended ({status}), but {why}")),
        (Err(why), Ok(())) => Err(why),
        (Err(why), Err(then)) => Err(format!("{why}; then {then}")),
    }
}

fn caller() -> Result<u32, String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err(format!("{NAME} runs as root, through sudo"));
    }
    let said = std::env::var("SUDO_UID").map_err(|_| format!("{NAME} is run by sudo alone"))?;
    said.parse()
        .map_err(|_| format!("SUDO_UID {said:?} is no user id"))
}

fn owned(tree: &Path, halo: u32) -> Result<PathBuf, String> {
    let real =
        std::fs::canonicalize(tree).map_err(|error| format!("{}: {error}", tree.display()))?;
    if real != tree {
        return Err(format!("{} is not its own real path", tree.display()));
    }
    let meta =
        std::fs::symlink_metadata(tree).map_err(|error| format!("{}: {error}", tree.display()))?;
    match meta.is_dir() && meta.uid() == halo {
        true => Ok(real),
        false => Err(format!(
            "{} is not a folder of the user that asked",
            tree.display()
        )),
    }
}

fn claimed() -> Result<User, String> {
    std::fs::create_dir_all(CLAIMS).map_err(|error| format!("{CLAIMS}: {error}"))?;
    let free = |uid: &u32| unsafe { libc::getpwuid(*uid) }.is_null();
    let claim = |uid: &u32| std::fs::create_dir(Path::new(CLAIMS).join(uid.to_string())).is_ok();
    let uid = (FIRST_UID..u32::MAX)
        .filter(free)
        .find(claim)
        .ok_or("no user id is free for a run")?;
    let user = User {
        uid,
        name: format!("_halorun{uid}"),
    };
    let record = format!("/Users/{}", user.name);
    let uid = uid.to_string();
    let staff = STAFF.to_string();
    let fields: [&[&str]; 6] = [
        &[],
        &["UniqueID", uid.as_str()],
        &["PrimaryGroupID", staff.as_str()],
        &["NFSHomeDirectory", "/var/empty"],
        &["UserShell", "/usr/bin/false"],
        &["IsHidden", "1"],
    ];
    for field in fields {
        let mut dscl = Command::new(DSCL);
        dscl.args([".", "-create", record.as_str()]).args(field);
        succeeded(dscl)?;
    }
    Ok(user)
}

fn lent(user: &User, halo: u32, trees: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    for tree in trees {
        handed(tree, halo, &mut |path| chowned(path, user.uid))
            .map_err(|error| format!("{} is not lent to {}: {error}", tree.display(), user.name))?;
    }
    let mut opened = Vec::new();
    for folder in closed(trees, |folder| shut(folder, user.uid, STAFF)) {
        let mut chmod = Command::new(CHMOD);
        chmod.arg("+a").arg(searching(user)).arg(&folder);
        succeeded(chmod)?;
        opened.push(folder);
    }
    Ok(opened)
}

fn handed(
    path: &Path,
    from: u32,
    chown: &mut impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.uid() == from {
        chown(path)?;
    }
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            handed(&entry?.path(), from, chown)?;
        }
    }
    Ok(())
}

fn chowned(path: &Path, to: u32) -> io::Result<()> {
    std::os::unix::fs::lchown(path, Some(to), None)
}

fn closed(trees: &[PathBuf], shut: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut closed: Vec<PathBuf> = Vec::new();
    let ancestors = trees.iter().flat_map(|tree| tree.ancestors().skip(1));
    for folder in ancestors {
        if shut(folder) && !closed.iter().any(|seen| seen == folder) {
            closed.push(folder.to_path_buf());
        }
    }
    closed
}

fn shut(folder: &Path, uid: u32, gid: u32) -> bool {
    let Ok(meta) = std::fs::metadata(folder) else {
        return false;
    };
    !searchable(meta.mode(), (meta.uid(), meta.gid()), (uid, gid))
}

fn searchable(mode: u32, (owner, group): (u32, u32), (uid, gid): (u32, u32)) -> bool {
    match (owner == uid, group == gid) {
        (true, _) => mode & 0o100 != 0,
        (false, true) => mode & 0o010 != 0,
        (false, false) => mode & 0o001 != 0,
    }
}

fn searching(user: &User) -> String {
    format!("{} allow search", user.name)
}

fn started(user: &User, command: &[OsString]) -> Result<Child, String> {
    let (program, args) = command.split_first().ok_or("no command")?;
    let mut run = Command::new(program);
    run.args(args)
        .env_clear()
        .stdin(Stdio::null())
        .uid(user.uid)
        .gid(STAFF);
    unsafe {
        run.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        });
    }
    run.spawn().map_err(|error| {
        let program = program.to_string_lossy();
        format!("{program} does not start as {}: {error}", user.name)
    })
}

fn waited(mut child: Child, user: &User) -> Result<ExitStatus, String> {
    let queue = Queue::opened()?;
    queue.watched(libc::STDIN_FILENO as libc::uintptr_t, libc::EVFILT_READ, 0)?;
    let pid = child.id() as libc::uintptr_t;
    let running = queue
        .watched(pid, libc::EVFILT_PROC, libc::NOTE_EXIT)
        .is_ok();
    if running && queue.heard()? == Heard::Closed {
        killed(user)?;
    }
    child
        .wait()
        .map_err(|error| format!("the run's end was not read: {error}"))
}

fn returned(user: &User, halo: u32, trees: &[PathBuf], opened: Vec<PathBuf>) -> Result<(), String> {
    let failed = cleaned(user, halo, trees, opened);
    freed(user, failed, || {
        let record = format!("/Users/{}", user.name);
        let mut delete = Command::new(DSCL);
        delete.args([".", "-delete", record.as_str()]);
        succeeded(delete).map_err(|why| format!("{} stays claimed: {why}", user.name))?;
        let claim = Path::new(CLAIMS).join(user.uid.to_string());
        std::fs::remove_dir(&claim).map_err(|error| format!("{}: {error}", claim.display()))
    })
}

fn freed(
    user: &User,
    failed: Vec<String>,
    free: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    match failed.is_empty() {
        true => free(),
        false => Err(format!(
            "{} stays out of the pool: {}",
            user.name,
            failed.join("; ")
        )),
    }
}

fn cleaned(user: &User, halo: u32, trees: &[PathBuf], opened: Vec<PathBuf>) -> Vec<String> {
    let mut failed = Vec::new();
    let mut step = |done: Result<(), String>| {
        if let Err(why) = done {
            failed.push(why);
        }
    };
    step(killed(user));
    let mut bootout = Command::new(LAUNCHCTL);
    bootout
        .arg("bootout")
        .arg(format!("user/{}", user.uid))
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = bootout.status();
    step(killed(user));
    step(folder_removed(user));
    for tree in trees {
        let back = handed(tree, user.uid, &mut |path| chowned(path, halo));
        step(back.map_err(|error| format!("{} is not handed back: {error}", tree.display())));
    }
    for folder in opened {
        let mut chmod = Command::new(CHMOD);
        chmod.arg("-a").arg(searching(user)).arg(&folder);
        step(succeeded(chmod));
    }
    failed
}

fn killed(user: &User) -> Result<(), String> {
    loop {
        let living = living(user)?;
        if living.is_empty() {
            return Ok(());
        }
        let queue = Queue::opened()?;
        let watched = (living.iter())
            .filter(|pid| {
                let pid = **pid as libc::uintptr_t;
                queue
                    .watched(pid, libc::EVFILT_PROC, libc::NOTE_EXIT)
                    .is_ok()
            })
            .count();
        signalled(user)?;
        for _ in 0..watched {
            queue.heard()?;
        }
    }
}

fn signalled(user: &User) -> Result<(), String> {
    match unsafe { libc::fork() } {
        -1 => Err(format!(
            "no process forks to end {}'s: {}",
            user.name,
            io::Error::last_os_error()
        )),
        0 => unsafe {
            if libc::setgid(STAFF) != 0 || libc::setuid(user.uid) != 0 {
                libc::_exit(2);
            }
            libc::kill(-1, libc::SIGKILL);
            libc::_exit(0)
        },
        killer => {
            let mut status = 0;
            let reaped = unsafe { libc::waitpid(killer, &mut status, 0) };
            let ended = ExitStatus::from_raw(status);
            match reaped == killer && swept(ended) {
                true => Ok(()),
                false => Err(format!(
                    "{}'s processes were not signalled ({ended})",
                    user.name
                )),
            }
        }
    }
}

fn swept(ended: ExitStatus) -> bool {
    ended.success() || ended.signal() == Some(libc::SIGKILL)
}

fn living(user: &User) -> Result<Vec<libc::c_int>, String> {
    let unread = || {
        format!(
            "{}'s processes are not listed: {}",
            user.name,
            io::Error::last_os_error()
        )
    };
    let wide = std::mem::size_of::<libc::c_int>();
    let room = unsafe { libc::proc_listpids(PROC_UID_ONLY, user.uid, std::ptr::null_mut(), 0) };
    if room < 0 {
        return Err(unread());
    }
    let mut pids: Vec<libc::c_int> = vec![0; room as usize / wide];
    let bytes = (pids.len() * wide) as libc::c_int;
    let filled =
        unsafe { libc::proc_listpids(PROC_UID_ONLY, user.uid, pids.as_mut_ptr().cast(), bytes) };
    if filled < 0 {
        return Err(unread());
    }
    pids.truncate(filled as usize / wide);
    pids.retain(|pid| *pid > 0 && alive(*pid));
    Ok(pids)
}

fn alive(pid: libc::c_int) -> bool {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let wide = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            wide,
        )
    };
    read == wide && info.pbi_status != SZOMB
}

fn folder_removed(user: &User) -> Result<(), String> {
    let said = Command::new(GETCONF)
        .arg("DARWIN_USER_DIR")
        .env_clear()
        .uid(user.uid)
        .gid(STAFF)
        .output()
        .map_err(|error| format!("{GETCONF} does not start as {}: {error}", user.name))?;
    let said = String::from_utf8_lossy(&said.stdout);
    let folder = user_folder(said.trim())?;
    match std::fs::remove_dir_all(&folder) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", folder.display())),
    }
}

fn user_folder(said: &str) -> Result<PathBuf, String> {
    let path = Path::new(said);
    let parts: Vec<&OsStr> = path.iter().collect();
    let shaped = matches!(
        parts.as_slice(),
        [root, var, folders, two, _, zero]
            if *root == "/" && *var == "var" && *folders == "folders" && two.len() == 2 && *zero == "0"
    );
    match (shaped, path.parent()) {
        (true, Some(folder)) => Ok(folder.to_path_buf()),
        _ => Err(format!(
            "{said:?} is not a user's folder under /var/folders"
        )),
    }
}

fn succeeded(mut command: Command) -> Result<(), String> {
    let asked = format!("{command:?}");
    let ran = command
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("{asked} does not start: {error}"))?;
    match ran.status.success() {
        true => Ok(()),
        false => Err(format!(
            "{asked} ended {}: {}",
            ran.status,
            String::from_utf8_lossy(&ran.stderr).trim()
        )),
    }
}

pub(super) fn mirrored(status: ExitStatus) -> ExitCode {
    if let Some(code) = status.code() {
        return ExitCode::from(u8::try_from(code).unwrap_or(1));
    }
    let signal = status.signal().unwrap_or(libc::SIGKILL);
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
    ExitCode::from(u8::try_from(128 + signal).unwrap_or(1))
}

pub(super) struct Queue(OwnedFd);

impl Queue {
    pub(super) fn opened() -> Result<Queue, String> {
        let made = unsafe { libc::kqueue() };
        if made < 0 {
            return Err(format!("no kqueue opens: {}", io::Error::last_os_error()));
        }
        Ok(Queue(unsafe { OwnedFd::from_raw_fd(made) }))
    }

    pub(super) fn watched(
        &self,
        ident: libc::uintptr_t,
        filter: i16,
        fflags: u32,
    ) -> Result<(), String> {
        let change = libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let none = std::ptr::null_mut();
        let made =
            unsafe { libc::kevent(self.0.as_raw_fd(), &change, 1, none, 0, std::ptr::null()) };
        match made {
            0 => Ok(()),
            _ => Err(format!(
                "kqueue watches nothing: {}",
                io::Error::last_os_error()
            )),
        }
    }

    pub(super) fn heard(&self) -> Result<Heard, String> {
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let got = unsafe {
            libc::kevent(
                self.0.as_raw_fd(),
                std::ptr::null(),
                0,
                &mut event,
                1,
                std::ptr::null(),
            )
        };
        match (got, event.filter) {
            (1, libc::EVFILT_READ) => Ok(Heard::Closed),
            (1, _) => Ok(Heard::Exited),
            _ => Err(format!(
                "kqueue heard nothing: {}",
                io::Error::last_os_error()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_trees_come_before_the_command_and_a_command_is_named() {
        let asked = asked(os(&[
            "--tree",
            "/a",
            "--tree",
            "/b",
            "--",
            "/usr/bin/env",
            "-i",
            "x",
        ]));
        let expected = Asked {
            trees: vec![PathBuf::from("/a"), PathBuf::from("/b")],
            command: os(&["/usr/bin/env", "-i", "x"]),
        };
        assert_eq!(asked, Ok(expected));
        assert!(super::asked(os(&["--tree", "/a", "--"])).is_err());
        assert!(super::asked(os(&["--tree"])).is_err());
        assert!(super::asked(os(&["--user", "0", "--", "x"])).is_err());
    }

    #[test]
    fn a_tree_is_a_real_folder_of_the_user_that_asked() {
        let root = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(root.path()).unwrap();
        let me = unsafe { libc::getuid() };
        assert_eq!(owned(&real, me), Ok(real.clone()));
        assert!(owned(&real, me + 1).is_err());
        let file = real.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(owned(&file, me).is_err());
        let link = real.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(owned(&link, me).is_err());
        assert!(owned(&real.join("work/.."), me).is_err());
    }

    #[test]
    fn a_tree_is_handed_over_entry_by_entry_without_following_a_link_or_taking_anothers_file() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("tree");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(tree.join("work/deep")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(tree.join("work/deep/file"), "x").unwrap();
        std::fs::write(outside.join("theirs"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("work/link")).unwrap();
        let me = unsafe { libc::getuid() };
        let mut seen = Vec::new();
        handed(&tree, me, &mut |path| {
            seen.push(path.strip_prefix(&tree).unwrap().to_path_buf());
            Ok(())
        })
        .unwrap();
        seen.sort();
        let expected = ["", "work", "work/deep", "work/deep/file", "work/link"];
        assert_eq!(seen, expected.map(PathBuf::from));
        let mut none = Vec::new();
        handed(&tree, me + 1, &mut |path| {
            none.push(path.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert!(none.is_empty(), "{none:?}");
    }

    #[test]
    fn only_the_folders_above_a_tree_its_user_cannot_search_are_opened_each_once() {
        let shut = [Path::new("/shut"), Path::new("/shut/open/tree")];
        let trees = [
            PathBuf::from("/shut/open/tree"),
            PathBuf::from("/shut/other"),
        ];
        let opened = closed(&trees, |folder| shut.contains(&folder));
        assert_eq!(opened, [PathBuf::from("/shut")]);
        assert!(closed(&trees, |_| false).is_empty());
    }

    #[test]
    fn a_folder_is_searchable_by_the_one_bit_that_answers_for_the_user() {
        let (me, staff) = (501, 20);
        assert!(searchable(0o700, (me, 1), (me, staff)));
        assert!(!searchable(0o077, (me, staff), (me, staff)));
        assert!(searchable(0o710, (2, staff), (me, staff)));
        assert!(!searchable(0o701, (2, staff), (me, staff)));
        assert!(searchable(0o711, (2, 3), (me, staff)));
        assert!(!searchable(0o770, (2, 3), (me, staff)));
    }

    #[test]
    fn only_a_users_own_folder_under_var_folders_is_removed() {
        let said = "/var/folders/p7/95bflg056ls93j_tm_tzb5tc0024gg/0/";
        let folder = PathBuf::from("/var/folders/p7/95bflg056ls93j_tm_tzb5tc0024gg");
        assert_eq!(user_folder(said), Ok(folder));
        for wrong in [
            "",
            "/",
            "/var/folders/p7/0",
            "/var/folders/p7/x/T/",
            "/tmp/p7/x/0/",
            "/var/folders/p77/x/0",
        ] {
            assert!(user_folder(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_sweeper_killed_by_its_own_sweep_has_swept() {
        assert!(swept(ExitStatus::from_raw(libc::SIGKILL)));
        assert!(swept(ExitStatus::from_raw(0)));
        assert!(!swept(ExitStatus::from_raw(2 << 8)));
        assert!(!swept(ExitStatus::from_raw(libc::SIGTERM)));
    }

    #[test]
    fn a_uid_with_no_process_has_none_living() {
        let user = User {
            uid: u32::MAX - 1,
            name: "nobody here".into(),
        };
        assert_eq!(living(&user), Ok(Vec::new()));
        assert!(alive(std::process::id() as libc::c_int));
    }

    #[test]
    fn a_uid_goes_back_to_the_pool_only_after_a_clean_cleanup() {
        let user = User {
            uid: 70000,
            name: "_halorun70000".into(),
        };
        let mut asked = false;
        let kept = freed(&user, vec!["EPERM".into()], || {
            asked = true;
            Ok(())
        });
        assert_eq!(
            kept,
            Err("_halorun70000 stays out of the pool: EPERM".into())
        );
        assert!(!asked);
        assert_eq!(freed(&user, Vec::new(), || Ok(())), Ok(()));
        assert_eq!(
            freed(&user, Vec::new(), || Err("no".into())),
            Err("no".into())
        );
    }
}
