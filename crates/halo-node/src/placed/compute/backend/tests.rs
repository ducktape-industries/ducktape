use std::collections::BTreeMap;
use std::ffi::OsStr;

use abi::role::halo::{Keep, KeptAs, Line, LineUse};

use super::*;
use crate::attached::way::told;
use crate::placed::opening::{Read, Shown};

thread_local! {
    pub(super) static RULED: std::cell::RefCell<Vec<(Vec<PathBuf>, Vec<PathBuf>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn ruled(
    rules: &sandbox::Rules,
    program: &Path,
    args: &[String],
) -> Result<std::process::Command, String> {
    let kept = (rules.read.clone(), rules.write.clone());
    RULED.with(|ruled| ruled.borrow_mut().push(kept));
    let mut command = std::process::Command::new(program);
    command.args(args);
    Ok(command)
}

pub(super) fn shell_machine(_root: &Path) -> Machine {
    let system = ["/usr", "/bin", "/lib", "/lib64", "/etc"];
    let read = system
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.exists())
        .collect();
    Machine {
        read: reading(read),
        opened: Vec::new(),
        connect: None,
        xcode: None,
    }
}

fn reading(folders: Vec<PathBuf>) -> Read {
    Read {
        folders,
        toolchains: BTreeMap::new(),
        shown: Shown::of_a_run(Vec::new()),
    }
}

fn toolchain(at: PathBuf) -> Toolchain {
    Toolchain {
        read: vec![at.clone()],
        at,
    }
}

fn lent() -> Option<Lent> {
    Some(Lent::told("/command/ab"))
}

pub(super) fn step(argv: &[&str]) -> Step {
    Step {
        argv: argv.iter().map(|part| part.to_string()).collect(),
        env: vec![("GREETING".into(), "hi".into())],
        workdir: None,
        toolchain: None,
        lines: Vec::new(),
        lend: Vec::new(),
    }
}

pub(super) fn steps(steps: Vec<Step>) -> Steps {
    Steps {
        name: "0-0".into(),
        read: Vec::new(),
        toolchains: Vec::new(),
        connect: None,
        lines: Vec::new(),
        places: Vec::new(),
        steps,
        keep: vec![Keep {
            folder: "out".into(),
            kept: KeptAs::Files,
        }],
    }
}

fn lined(mut run: Steps) -> Steps {
    run.lines = vec![
        Line {
            name: "build".into(),
            at: "cache".into(),
        },
        Line {
            name: "objects".into(),
            at: "git".into(),
        },
    ];
    run
}

fn bwrap() -> Wrapping<'static> {
    Wrapping::Bubblewrap {
        bwrap: Path::new("/opt/bwrap"),
        net: None,
    }
}

fn texts(command: &std::process::Command) -> Vec<String> {
    (command.get_args())
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

fn refused(run: &Steps) -> String {
    let root = tempfile::tempdir().unwrap();
    checked(run, &shell_machine(root.path())).unwrap_err()
}

#[test]
fn a_run_is_refused_whatever_would_reach_outside_its_tree_or_name_what_it_lacks() {
    assert!(refused(&steps(Vec::new())).contains("no step"));
    assert!(refused(&steps(vec![step(&[])])).contains("no command"));
    let mut far = step(&["true"]);
    far.workdir = Some("../up".into());
    assert!(refused(&steps(vec![far])).contains("outside"));
    let mut chained = step(&["true"]);
    chained.toolchain = Some("rust-0".into());
    assert!(refused(&steps(vec![chained])).contains("no toolchain rust-0"));
    let mut unknown = step(&["true"]);
    unknown.lines = vec![LineUse {
        line: 2,
        writes: false,
    }];
    assert!(refused(&lined(steps(vec![unknown]))).contains("line 2"));
    for name in ["", ".", "..", "a/b"] {
        let mut lending = step(&["true"]);
        lending.lend = vec![name.into()];
        assert!(
            refused(&steps(vec![lending])).contains("no name to lend"),
            "{name:?}"
        );
    }
    let mut named = step(&["true"]);
    named.env = vec![("A=B".into(), "c".into())];
    assert!(refused(&steps(vec![named])).contains("NAME=VALUE"));
    let mut twice = lined(steps(vec![step(&["true"])]));
    twice.lines[1].name = "build".into();
    assert!(refused(&twice).contains("named twice"));
    let mut hidden = lined(steps(vec![step(&["true"])]));
    hidden.places = vec![Place {
        path: "git/config".into(),
        content: Content::Bytes(Vec::new()),
        exec: false,
    }];
    assert!(refused(&hidden).contains("hides it"));
    let mut above = steps(vec![step(&["true"])]);
    above.keep[0].folder = "/../out".into();
    assert!(refused(&above).contains("outside"));
    let root = tempfile::tempdir().unwrap();
    let fine = lined(steps(vec![step(&["true"])]));
    checked(&fine, &shell_machine(root.path())).unwrap();
}

#[test]
fn a_step_sees_its_tree_and_only_the_lines_it_names_each_its_own_copy_written_whatever_it_gives_back()
 {
    let root = tempfile::tempdir().unwrap();
    let machine = shell_machine(root.path());
    let dir = root.path().join("runs/r-1");
    let tree = dir.join(TREE);
    let mut fetch = step(&["git", "fetch"]);
    fetch.lines = vec![LineUse {
        line: 1,
        writes: true,
    }];
    fetch.lend = vec!["git-remote-duck".into()];
    let link = "duck://${DUCKTAPE_NETWORK}/@ducktape-industries/forge/core";
    fetch.env = vec![("FORGE_URL".into(), link.into())];
    let mut build = step(&["make"]);
    build.lines = vec![LineUse {
        line: 0,
        writes: false,
    }];
    let run = lined(steps(vec![fetch, build]));
    let lines = [root.path().join("lines/b"), root.path().join("lines/o")];
    let wrapping = bwrap();
    made(&tree, &run, &lines, true).unwrap();
    assert!(tree.join("cache").is_dir() && tree.join("git").is_dir());
    let launched = launched(
        &Run {
            machine: &machine,
            dir: &dir,
            tree: &tree,
            steps: &run,
            lines: &lines,
            way: &told::public("https://node.example"),
            lent: &[lent(), lent()],
            network: Some("pond-0a1b2c3d"),
        },
        &wrapping,
        wrap::inner,
    )
    .unwrap();
    let fetching = texts(&launched[0]);
    let building = texts(&launched[1]);
    let seen = |args: &[String], flag: &str, from: &Path, at: &str| {
        let from = from.to_string_lossy();
        (args.windows(3)).any(|bind| bind[0] == flag && bind[1] == from && bind[2] == at)
    };
    assert!(
        seen(&fetching, "--bind", &lines[1], "/compute/git"),
        "{fetching:?}"
    );
    assert!(
        !fetching
            .iter()
            .any(|arg| *arg == lines[0].to_string_lossy())
    );
    assert!(
        seen(&building, "--bind", &lines[0], "/compute/cache"),
        "{building:?}"
    );
    assert!(
        !building
            .iter()
            .any(|arg| *arg == lines[1].to_string_lossy())
    );
    assert!(seen(&fetching, "--bind", &tree, "/compute"));
    assert!(
        fetching
            .iter()
            .any(|arg| arg == "/halo/lent/git-remote-duck")
    );
    assert!(!building.iter().any(|arg| arg.starts_with("/halo/lent")));
    let env = wrap::env_read(&dir.join("env.0")).unwrap();
    let named = |name: &str| {
        env.iter()
            .find(|(named, _)| named == name)
            .map(|(_, value)| value.clone())
    };
    assert_eq!(named("TREE").as_deref(), Some(OsStr::new("/compute")));
    assert_eq!(named("HOME").as_deref(), Some(OsStr::new("/compute/tmp")));
    assert_eq!(
        named(NODE).as_deref(),
        Some(OsStr::new("https://node.example"))
    );
    assert_eq!(named(NETWORK).as_deref(), Some(OsStr::new("pond-0a1b2c3d")));
    assert_eq!(
        named("FORGE_URL").as_deref(),
        Some(OsStr::new(
            "duck://pond-0a1b2c3d/@ducktape-industries/forge/core"
        ))
    );
    let path = named("PATH").unwrap();
    assert_eq!(
        std::env::split_paths(&path).next(),
        Some(PathBuf::from("/halo/lent"))
    );
    let building_env = wrap::env_read(&dir.join("env.1")).unwrap();
    assert!(!building_env.iter().any(|(name, _)| name == "PATH"));
}

#[test]
fn a_step_handed_the_halos_own_api_reaches_that_port_of_this_computer_beside_its_own() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = shell_machine(root.path());
    machine.connect = Some(vec![443]);
    let dir = root.path().join("runs/r-1");
    let tree = dir.join(TREE);
    let run = steps(vec![step(&["git", "fetch"])]);
    made(&tree, &run, &[], true).unwrap();
    let own = told::own("127.0.0.1:9180");
    let public = told::public("https://node.example");
    let door = told::lent("127.0.0.1:9180");
    let wrapping = Wrapping::Bubblewrap {
        bwrap: Path::new("/opt/bwrap"),
        net: Some((Path::new("/usr/bin/pasta"), "")),
    };
    let reaches_it = || ("9180", vec!["443", "9180"]);
    let reaches_none = || ("none", vec!["443"]);
    let at_the_door = "http://127.0.0.1:9180/command/ab";
    let asked = [
        (&own, lent(), Some("http://127.0.0.1:9180"), reaches_it()),
        (&door, lent(), Some(at_the_door), reaches_it()),
        (&door, None, None, reaches_none()),
        (
            &public,
            lent(),
            Some("https://node.example"),
            reaches_none(),
        ),
    ];
    for (way, lent, url, (forwarded, connects)) in asked {
        let runs = Run {
            machine: &machine,
            dir: &dir,
            tree: &tree,
            steps: &run,
            lines: &[],
            way,
            lent: &[lent],
            network: None,
        };
        let launched = launched(&runs, &wrapping, wrap::inner).unwrap();
        let args = texts(&launched[0]);
        let after = |flag: &str| -> Vec<&str> {
            (args.windows(2))
                .filter(|pair| pair[0] == flag)
                .map(|pair| pair[1].as_str())
                .collect()
        };
        assert_eq!(after("-T"), [forwarded]);
        assert_eq!(after("--connect"), connects);
        let env = wrap::env_read(&dir.join("env.0")).unwrap();
        let named = env.iter().find(|(name, _)| name == NODE);
        assert_eq!(named.and_then(|(_, at)| at.to_str()), url);
    }
}

#[test]
fn a_steps_env_names_its_tree_where_it_asks_and_a_toolchain_keeps_its_marks() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("rust");
    std::fs::create_dir_all(folder.join("bin")).unwrap();
    let lines = "CARGO_HOME=${CACHE}/cargo\nCARGO_TARGET_DIR=${TREE}/cache/target\n";
    std::fs::write(folder.join("env"), lines).unwrap();
    let mut machine = shell_machine(root.path());
    (machine.read.toolchains).insert("rust".into(), toolchain(folder.clone()));
    let dir = root.path().join("runs/r-1");
    let tree = dir.join(TREE);
    let mut cargo = step(&["cargo", "build"]);
    cargo.toolchain = Some("rust".into());
    cargo.env.push(("OUT".into(), "${TREE}/out".into()));
    cargo.workdir = Some("work/app".into());
    let run = steps(vec![cargo]);
    made(&tree, &run, &[], false).unwrap();
    assert!(
        tree.join("work/app").is_dir() && tree.join("tmp").is_dir() && tree.join("out").is_dir()
    );
    let runs = Run {
        machine: &machine,
        dir: &dir,
        tree: &tree,
        steps: &run,
        lines: &[],
        way: &Way::NOWHERE,
        lent: &[None],
        network: None,
    };
    let launched = launched(&runs, &Wrapping::Bare, |_, program, args| {
        let mut command = std::process::Command::new(program);
        command.args(args);
        Ok(command)
    })
    .unwrap();
    let env: BTreeMap<_, _> = launched[0].get_envs().collect();
    let value = |name: &str| env[OsStr::new(name)].map(PathBuf::from);
    assert_eq!(value("CARGO_HOME"), Some(tree.join("cache/cargo")));
    assert_eq!(value("CARGO_TARGET_DIR"), Some(tree.join("cache/target")));
    assert_eq!(value("OUT"), Some(tree.join("out")));
    assert_eq!(value("GREETING"), Some(PathBuf::from("hi")));
    assert_eq!(value("GIT_CONFIG_NOSYSTEM"), Some(PathBuf::from("1")));
    assert!(!env.contains_key(OsStr::new(NODE)));
    assert_eq!(
        launched[0].get_current_dir(),
        Some(tree.join("work/app").as_path())
    );
    let path = env[OsStr::new("PATH")].unwrap();
    assert_eq!(std::env::split_paths(path).next(), Some(folder.join("bin")));
}

#[test]
fn a_toolchain_whose_folder_holds_no_env_is_named_as_one_whose_tools_know_no_cache() {
    let root = tempfile::tempdir().unwrap();
    let mut machine = shell_machine(root.path());
    for named in ["installed", "hand-made"] {
        let folder = root.path().join(named);
        std::fs::create_dir_all(&folder).unwrap();
        (machine.read.toolchains).insert(named.into(), toolchain(folder));
    }
    std::fs::write(root.path().join("installed").join(ENV_FILE), "").unwrap();
    let with = |named: Option<&str>| Step {
        toolchain: named.map(str::to_owned),
        ..step(&["true"])
    };
    let steps = [with(Some("installed")), with(Some("hand-made")), with(None)];
    assert_eq!(
        toolchains_told_no_cache(&machine, &steps),
        BTreeSet::from(["hand-made"])
    );
}

#[test]
fn a_lent_helper_comes_before_the_toolchain_and_every_host_folder_on_a_steps_path() {
    let path = searched(
        Some(Path::new("/t/rust")),
        Some(Path::new("/halo/lent")),
        None,
    )
    .unwrap();
    let order: Vec<PathBuf> = std::env::split_paths(&path).collect();
    let first = [
        "/halo/lent",
        "/t/rust/bin",
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
    ];
    assert_eq!(order, first.map(PathBuf::from));
}

#[tokio::test]
async fn placed_files_land_inside_the_tree_as_given_with_their_exec_bit() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    let tree = root.path().join(TREE);
    let places = [
        Place {
            path: "tmp/.gitconfig".into(),
            content: Content::Bytes(b"[duck]\n".to_vec()),
            exec: false,
        },
        Place {
            path: "/work/bin/run".into(),
            content: Content::Bytes(b"#!/bin/sh\n".to_vec()),
            exec: true,
        },
    ];
    for place in &places {
        let at = inside(&tree, &place.path).unwrap();
        let Content::Bytes(bytes) = &place.content else {
            unreachable!()
        };
        let (bytes, exec) = (bytes.clone(), place.exec);
        blocking(move || written(&at, &bytes, exec)).await.unwrap();
    }
    assert_eq!(
        std::fs::read(tree.join("tmp/.gitconfig")).unwrap(),
        b"[duck]\n"
    );
    let mode = |path: &str| {
        std::fs::metadata(tree.join(path))
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(mode("work/bin/run"), 0o755);
    assert_eq!(mode("tmp/.gitconfig"), 0o644);
    assert!(inside(&tree, "../x").is_err());
}

#[test]
fn a_bare_run_sees_each_line_through_its_tree_and_reaches_only_the_lines_a_step_names() {
    let root = tempfile::tempdir().unwrap();
    let machine = shell_machine(root.path());
    let dir = root.path().join("runs/r-1");
    let tree = dir.join(TREE);
    let lines = [root.path().join("lines/b"), root.path().join("lines/o")];
    for line in &lines {
        std::fs::create_dir_all(line).unwrap();
    }
    let mut build = step(&["make"]);
    build.lines = vec![LineUse {
        line: 0,
        writes: false,
    }];
    let run = lined(steps(vec![build]));
    made(&tree, &run, &lines, false).unwrap();
    assert_eq!(std::fs::read_link(tree.join("cache")).unwrap(), lines[0]);
    assert_eq!(std::fs::read_link(tree.join("git")).unwrap(), lines[1]);
    let runs = Run {
        machine: &machine,
        dir: &dir,
        tree: &tree,
        steps: &run,
        lines: &lines,
        way: &Way::NOWHERE,
        lent: &[None],
        network: None,
    };
    launched(&runs, &Wrapping::Bare, ruled).unwrap();
    let (read, write) = RULED.with(|ruled| ruled.borrow_mut().pop().unwrap());
    assert!(
        write.contains(&lines[0]) && write.contains(&tree),
        "{write:?}"
    );
    assert!(!read.contains(&lines[1]) && !write.contains(&lines[1]));
}

#[test]
fn a_run_reads_the_folders_its_machine_shows_it_and_no_others() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("runs/r-1");
    let tree = dir.join(TREE);
    let run = steps(vec![step(&["make"])]);
    made(&tree, &run, &[], false).unwrap();
    let offered = root.path().join("toolchains");
    for shown in [Vec::new(), vec![offered.clone()]] {
        let machine = Machine {
            read: reading(shown.clone()),
            ..shell_machine(root.path())
        };
        let runs = Run {
            machine: &machine,
            dir: &dir,
            tree: &tree,
            steps: &run,
            lines: &[],
            way: &Way::NOWHERE,
            lent: &[None],
            network: None,
        };
        launched(&runs, &Wrapping::Bare, ruled).unwrap();
        let (mut read, _) = RULED.with(|ruled| ruled.borrow_mut().pop().unwrap());
        read.retain(|path| !path.starts_with("/dev"));
        assert_eq!(read, shown);
    }
}

#[test]
fn a_run_reads_the_developer_folder_its_env_names_whatever_its_machine_offers() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("runs/r-1");
    let tree = dir.join(TREE);
    let run = steps(vec![step(&["cc"])]);
    made(&tree, &run, &[], false).unwrap();
    let developer = root.path().join("CommandLineTools");
    let xcode = super::super::ready::Xcode {
        sdk: developer.join("SDKs/MacOSX.sdk"),
        bin: developer.join("usr/bin"),
        developer: developer.clone(),
    };
    for offered in [Vec::new(), vec![root.path().join("toolchains")]] {
        let machine = Machine {
            read: reading(offered),
            xcode: Some(xcode.clone()),
            ..shell_machine(root.path())
        };
        let runs = Run {
            machine: &machine,
            dir: &dir,
            tree: &tree,
            steps: &run,
            lines: &[],
            way: &Way::NOWHERE,
            lent: &[None],
            network: None,
        };
        let launched = launched(&runs, &Wrapping::Bare, ruled).unwrap();
        let named = (launched[0].get_envs())
            .find(|(name, _)| *name == "DEVELOPER_DIR")
            .and_then(|(_, value)| value);
        assert_eq!(named, Some(developer.as_os_str()));
        let (read, write) = RULED.with(|ruled| ruled.borrow_mut().pop().unwrap());
        assert!(read.contains(&developer), "{read:?}");
        assert!(!write.contains(&developer), "{write:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_tree_path_through_a_symlink_at_any_part_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let tree = root.path().join("tree");
    std::fs::create_dir_all(tree.join("b")).unwrap();
    std::os::unix::fs::symlink(root.path(), tree.join("a")).unwrap();
    std::os::unix::fs::symlink(root.path(), tree.join("b").join("last")).unwrap();
    for path in ["a/out", "a", "b/last", "./a/x/y"] {
        let refused = in_tree(&tree, path).unwrap_err();
        assert!(refused.contains("symlink"), "{path}: {refused}");
    }
    assert_eq!(in_tree(&tree, "b/new/x").unwrap(), tree.join("b/new/x"));
    assert!(in_tree(&tree, "b/../a").is_err());
}
