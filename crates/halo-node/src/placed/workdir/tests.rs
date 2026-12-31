// A workdir's reach: inside the placement's folder with Workdir alone, its secrets left out and no
// link leading out of it, or what the operator set outside for a name; anywhere with Shell.
use std::os::unix::fs::symlink;
use std::sync::Arc;

use abi::role::halo::Scope;

use super::*;
use crate::placed::tenancy::Tenancy;

fn folder() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// The reach of a placement whose computer's operator set nothing outside.
fn inside(dir: &Path) -> Reach {
    Reach::Folder {
        outside: dir.join("outside"),
        kept: Kept::Secrets,
    }
}

fn read_at(dir: &Path, reach: &Reach, path: &str) -> Result<Contents, Refusal> {
    let ask = WorkdirAsk::Read { path: path.into() };
    answered(dir, reach, ask).map(|answer| abi::decode(&answer).unwrap())
}

#[test]
fn a_path_inside_the_folder_is_written_and_read() {
    let dir = folder();
    let write = WorkdirAsk::Write {
        path: "a/b.txt".into(),
        bytes: b"hi".to_vec(),
    };
    answered(dir.path(), &inside(dir.path()), write).unwrap();
    let read = read_at(dir.path(), &inside(dir.path()), "./a/b.txt").unwrap();
    assert_eq!(read.bytes, b"hi".to_vec());
}

#[test]
fn two_writes_of_one_file_at_once_never_share_the_name_they_are_written_under() {
    let dir = folder();
    let path = dir.path().join("a.txt");
    let (one, other) = (
        beside_for_one_write(&path).unwrap(),
        beside_for_one_write(&path).unwrap(),
    );
    assert_ne!(one, other);
    assert_eq!(one.parent(), path.parent());
}

#[test]
fn a_path_that_leaves_the_folder_or_enters_its_secrets_is_refused_without_shell() {
    let dir = folder();
    for path in [
        "/etc/hostname",
        "../x",
        "a/../../x",
        "secrets/key",
        "./secrets/key",
    ] {
        let refused = read_at(dir.path(), &inside(dir.path()), path).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{path}");
    }
}

#[test]
fn a_link_leading_out_of_the_folder_is_refused_without_shell() {
    let dir = folder();
    let away = folder();
    fs::write(away.path().join("x"), b"far").unwrap();
    symlink(away.path(), dir.path().join("out")).unwrap();
    let refused = read_at(dir.path(), &inside(dir.path()), "out/x").unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    let write = WorkdirAsk::Write {
        path: "out/y".into(),
        bytes: Vec::new(),
    };
    let refused = answered(dir.path(), &inside(dir.path()), write).unwrap_err();
    assert_eq!(refused.reason, reason::UNAUTHORIZED);
    assert!(!away.path().join("y").exists());
}

#[test]
fn a_name_the_operator_set_outside_is_taken_there_and_refused_while_it_leads_nowhere() {
    let (dir, outside, disk) = (folder(), folder(), folder());
    let reach = Reach::Folder {
        outside: outside.path().to_owned(),
        kept: Kept::Secrets,
    };
    symlink(disk.path(), outside.path().join("files")).unwrap();
    symlink("/", outside.path().join(SECRETS)).unwrap();
    symlink("/", disk.path().join("out")).unwrap();
    let keep = |path: &str| {
        let ask = WorkdirAsk::Keep {
            path: path.into(),
            bytes: b"kept".to_vec(),
        };
        answered(dir.path(), &reach, ask)
    };
    keep("files/a/b").unwrap();
    keep("own/b").unwrap();
    assert_eq!(fs::read(disk.path().join("a/b")).unwrap(), b"kept");
    assert_eq!(fs::read(dir.path().join("own/b")).unwrap(), b"kept");
    assert!(!dir.path().join("files").exists());
    let read = read_at(dir.path(), &reach, "files/a/b").unwrap();
    assert_eq!(read.bytes, b"kept".to_vec());
    for path in ["files/out/x", "files/../x", "secrets/key"] {
        let refused = keep(path).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{path}");
    }
    let away = disk.path().to_owned();
    drop(disk);
    assert!(!away.exists());
    let refused = keep("files/a/b").unwrap_err();
    assert_eq!(refused.reason, reason::WRONG_STATE);
    assert!(!dir.path().join("files").exists());
}

#[test]
fn a_deleted_file_is_gone_and_deleting_it_again_says_there_was_none() {
    let dir = folder();
    fs::write(dir.path().join("a"), b"a").unwrap();
    let delete = || {
        let ask = WorkdirAsk::Delete { path: "a".into() };
        abi::decode::<bool>(&answered(dir.path(), &inside(dir.path()), ask).unwrap()).unwrap()
    };
    assert!(delete());
    assert!(!delete());
    let folder = WorkdirAsk::Delete { path: ".".into() };
    assert!(answered(dir.path(), &inside(dir.path()), folder).is_err());
}

#[test]
fn shell_reaches_a_path_outside_the_folder() {
    let dir = folder();
    let away = folder();
    fs::write(away.path().join("x"), b"far").unwrap();
    let path = away.path().join("x").display().to_string();
    let read = read_at(dir.path(), &Reach::Anywhere, &path).unwrap();
    assert_eq!(read.bytes, b"far".to_vec());
}

#[test]
fn a_walk_of_the_folder_leaves_its_secrets_out() {
    let dir = folder();
    fs::create_dir_all(dir.path().join(SECRETS)).unwrap();
    fs::write(dir.path().join(SECRETS).join("key"), b"k").unwrap();
    fs::write(dir.path().join("kept"), b"v").unwrap();
    let walk = WorkdirAsk::Walk {
        path: None,
        glob: None,
        after: None,
        limit: 10,
    };
    let answer = answered(dir.path(), &inside(dir.path()), walk).unwrap();
    let walked: Walked = abi::decode(&answer).unwrap();
    let paths: Vec<String> = walked.files.into_iter().map(|found| found.path).collect();
    assert_eq!(paths, vec![dir.path().join("kept").display().to_string()]);
}

#[test]
fn the_confined_child_answers_a_plain_ask_in_its_folder_and_refuses_a_scoped_one() {
    let dir = folder();
    let answer_of = |ask: WorkdirAsk| -> Result<Vec<u8>, Refusal> {
        abi::decode(&child_answer(dir.path(), &abi::encode(&ask))).unwrap()
    };
    let write = WorkdirAsk::Write {
        path: "a.txt".into(),
        bytes: b"hi".to_vec(),
    };
    answer_of(write).unwrap();
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"hi".to_vec());
    let walk = WorkdirAsk::Walk {
        path: None,
        glob: None,
        after: None,
        limit: 10,
    };
    let walked: Walked = abi::decode(&answer_of(walk).unwrap()).unwrap();
    let paths: Vec<String> = walked.files.into_iter().map(|found| found.path).collect();
    assert_eq!(paths, vec![dir.path().join("a.txt").display().to_string()]);
    let scoped = WorkdirAsk::ReadWithin {
        scope: Scope {
            folder: "21".into(),
            opened: Vec::new(),
        },
        path: "a.txt".into(),
    };
    assert_eq!(answer_of(scoped).unwrap_err().reason, reason::INVALID_INPUT);
    let garbled: Result<Vec<u8>, Refusal> =
        abi::decode(&child_answer(dir.path(), b"\xff")).unwrap();
    assert!(garbled.is_err());
}

#[test]
fn a_scoped_ask_is_split_into_its_scope_and_the_plain_ask_its_child_answers() {
    let scope = Scope {
        folder: "21".into(),
        opened: Vec::new(),
    };
    let within = WorkdirAsk::WriteWithin {
        scope: scope.clone(),
        path: "a".into(),
        bytes: b"x".to_vec(),
    };
    let plain = WorkdirAsk::Write {
        path: "a".into(),
        bytes: b"x".to_vec(),
    };
    assert_eq!(unscoped(within), (Some(scope), plain.clone()));
    assert_eq!(unscoped(plain.clone()), (None, plain));
}

#[test]
fn shell_reaches_anywhere_and_confined_commands_leave_the_envs_alone() {
    let of = |powers: &[Capability]| {
        let given = Given {
            powers: powers.to_vec(),
            ..Given::default()
        };
        Reach::of(&given, PathBuf::from("outside"))
    };
    let folder = |kept| Reach::Folder {
        outside: PathBuf::from("outside"),
        kept,
    };
    use Capability::{Command, Confined, Process, Shell, Workdir};
    assert_eq!(of(&[Workdir]), folder(Kept::Secrets));
    assert_eq!(of(&[Workdir, Process]), folder(Kept::Commands));
    assert_eq!(of(&[Workdir, Command]), folder(Kept::Commands));
    assert_eq!(of(&[Workdir, Confined]), Reach::Envs);
    assert_eq!(of(&[Workdir, Confined, Shell]), Reach::Anywhere);
}

#[test]
fn a_program_that_runs_commands_touches_nothing_the_halo_keeps_of_them() {
    let dir = folder();
    let reach = Reach::Folder {
        outside: dir.path().join("outside"),
        kept: Kept::Commands,
    };
    for kept in [
        "images/halo",
        "kept/7/command",
        "compute/runs/9-1/asked",
        "numbered",
    ] {
        let at = dir.path().join(kept);
        fs::create_dir_all(at.parent().unwrap()).unwrap();
        fs::write(&at, "the halo's").unwrap();
        let ask = WorkdirAsk::Write {
            path: kept.into(),
            bytes: b"the program's".to_vec(),
        };
        let refused = answered(dir.path(), &reach, ask).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED, "{kept}");
        assert_eq!(fs::read(&at).unwrap(), b"the halo's");
    }
    fs::write(dir.path().join("own"), "x").unwrap();
    let ask = WorkdirAsk::Walk {
        path: None,
        glob: None,
        after: None,
        limit: 10,
    };
    let walked: Walked = abi::decode(&answered(dir.path(), &reach, ask).unwrap()).unwrap();
    let own = dir.path().join("own").display().to_string();
    let paths: Vec<String> = walked.files.into_iter().map(|found| found.path).collect();
    assert_eq!(paths, [own]);
}

#[test]
fn a_program_whose_commands_are_confined_names_an_env_for_each_file() {
    let dir = folder();
    fs::create_dir(dir.path().join("21")).unwrap();
    symlink("/etc", dir.path().join("21/x")).unwrap();
    let ask = WorkdirAsk::Write {
        path: "21/x/passwd".into(),
        bytes: Vec::new(),
    };
    let walk = WorkdirAsk::Walk {
        path: None,
        glob: None,
        after: None,
        limit: 10,
    };
    for ask in [ask, walk] {
        let refused = answered(dir.path(), &Reach::Envs, ask).unwrap_err();
        assert_eq!(refused.reason, reason::UNAUTHORIZED);
        assert!(refused.sentence.contains("scope"), "{refused}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn the_confined_file_child_starts_from_the_image_shown_to_confined_runs_not_the_halos_proc_link() {
    let (dir, logs) = (folder(), folder());
    let scope = Scope {
        folder: "21".into(),
        opened: Vec::new(),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let place = PlaceNow {
            tenancy: Arc::new(Tenancy::new(&Given {
                powers: vec![Capability::Confined],
                ..Given::default()
            })),
            written: tokio::sync::watch::channel(Default::default()).1,
            dir: dir.path().to_owned(),
            home: dir.path().to_owned(),
        };
        let mut child = file_child(&place, logs.path(), &scope, "--list").unwrap();
        let listed = child.output().await.unwrap();
        let said = String::from_utf8_lossy(&listed.stderr);
        assert!(listed.status.success(), "{said}");
        let linked = keep::Image {
            program: keep::own_image().unwrap(),
            read: keep::own_image().unwrap(),
        };
        let opening = place.now(|place| Opening::of(&place)).unwrap();
        let from_link =
            env::file_child(dir.path(), logs.path(), &scope, &opening, &linked, "--list");
        let mut from_link = from_link.unwrap();
        let refused = from_link.spawn().unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::PermissionDenied, "{refused}");
    });
}
