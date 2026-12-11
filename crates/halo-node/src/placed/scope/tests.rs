// A shell's reach: its folder under the placement's, its logs, the paths opened to it, read-only
// or writable, and the system folders read; what it runs, the file child included, kept to them.
use std::collections::BTreeMap;

use super::*;

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn scope(opened: Vec<Opened>) -> Scope {
    Scope {
        folder: "21".into(),
        opened,
    }
}

fn opened(path: &Path, writable: bool) -> Opened {
    Opened {
        path: path.display().to_string(),
        writable,
    }
}

fn real(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

#[test]
fn the_folder_is_written_and_its_logs_read_and_both_are_made() {
    let (dir, logs) = (folder(), folder());
    let scoped = scoped(dir.path(), logs.path(), &scope(Vec::new())).unwrap();
    let made = real(&dir.path().join("21"));
    let logged = real(&logs.path().join(LOGS).join("21"));
    assert_eq!(scoped.folder(), made);
    assert_eq!(scoped.logs(), logged);
    assert!(scoped.rules.write.contains(&made));
    assert!(scoped.rules.read.contains(&logged));
    assert!(!scoped.rules.write.contains(&logged));
    assert_eq!(scoped.rules.net, Net::Host);
}

#[test]
fn a_folder_that_is_not_a_plain_path_inside_the_placements_is_refused() {
    let (dir, logs) = (folder(), folder());
    for asked in ["", "/abs", "../x", "a/../b", "./a", "secrets", "secrets/a"] {
        let refused = scoped(
            dir.path(),
            logs.path(),
            &Scope {
                folder: asked.into(),
                opened: Vec::new(),
            },
        )
        .unwrap_err();
        assert_eq!(refused.reason, reason::INVALID_INPUT, "{asked:?}");
    }
}

#[test]
fn an_opened_path_is_read_or_written_as_it_was_opened() {
    let (dir, logs, shown, shared) = (folder(), folder(), folder(), folder());
    let opened = vec![opened(shown.path(), false), opened(shared.path(), true)];
    let scoped = scoped(dir.path(), logs.path(), &scope(opened)).unwrap();
    assert!(scoped.rules.read.contains(&real(shown.path())));
    assert!(!scoped.rules.write.contains(&real(shown.path())));
    assert!(scoped.rules.write.contains(&real(shared.path())));
}

#[test]
fn an_opened_path_that_is_not_there_opens_nothing_and_a_relative_one_is_refused() {
    let (dir, logs) = (folder(), folder());
    let gone = dir.path().join("gone");
    let scoped = scoped(dir.path(), logs.path(), &scope(vec![opened(&gone, true)])).unwrap();
    let held = scoped.rules.read.iter().chain(&scoped.rules.write);
    assert!(held.into_iter().all(|path| !path.ends_with("gone")));
    let relative = Opened {
        path: "home/a".into(),
        writable: false,
    };
    let refused = super::scoped(dir.path(), logs.path(), &scope(vec![relative])).unwrap_err();
    assert_eq!(refused.reason, reason::INVALID_INPUT);
}

#[test]
fn the_file_child_runs_under_the_shells_rules_with_its_program_read_and_no_network() {
    let (dir, logs) = (folder(), folder());
    let scoped = scoped(dir.path(), logs.path(), &scope(Vec::new())).unwrap();
    let exe = Path::new("/opt/halo/bin/halo");
    let rules = scoped.answerer(exe);
    assert_eq!(rules.write, scoped.rules.write);
    assert!(rules.read.contains(&exe.to_owned()));
    assert_eq!(rules.net, Net::default());
}

#[test]
fn a_shell_runs_in_its_folder_with_only_the_kept_env_or_is_refused_where_nothing_confines() {
    let folder = Path::new("/placement/21");
    let made = std::process::Command::new("/bin/sh");
    let command = commanded(Ok(made), folder, &["-c", "true"]).unwrap();
    let command = command.as_std();
    assert_eq!(command.get_current_dir(), Some(folder));
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(args, [OsStr::new("-c"), OsStr::new("true")]);
    let env: BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(
        env.get(&OsStr::new("HOME")),
        Some(&Some(folder.as_os_str()))
    );
    assert_eq!(
        env.get(&OsStr::new("TMPDIR")),
        Some(&Some(folder.as_os_str()))
    );
    let kept = ["HOME", "TMPDIR", "PATH", "LANG"].map(OsStr::new);
    assert!(env.keys().all(|name| kept.contains(name)), "{env:?}");
    let refused = commanded::<&str>(Err("no confinement".into()), folder, &[]).unwrap_err();
    assert_eq!(refused.reason, reason::WRONG_STATE);
}
