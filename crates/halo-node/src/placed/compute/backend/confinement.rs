//! What the bare launcher hands the confiner and its keeper, without starting a process.
use std::collections::BTreeMap;
use std::process::Command;

use super::tests::{shell_machine, step, steps};
use super::*;

fn confining(rules: &sandbox::Rules, program: &Path, args: &[String]) -> Result<Command, String> {
    let mut confined = Command::new("confiner");
    confined.arg(program).args(args);
    for path in rules.read.iter().chain(&rules.write) {
        for outside in ["/private/var/folders", "/var/folders", "/runs/other"] {
            assert!(!Path::new(outside).starts_with(path), "{path:?}");
        }
    }
    Ok(confined)
}

#[test]
fn bare_launch_keeps_the_confined_command_and_grants_only_the_runs_own_writes() {
    let root = tempfile::tempdir().unwrap();
    let machine = shell_machine(root.path());
    let dir = root.path().join("build");
    let tree = dir.join(TREE);
    let run = steps(vec![step(&["/bin/sh", "-c", "true"])]);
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
    let launched = launched(&runs, &Wrapping::Bare, |rules, program, args| {
        let own: Vec<_> = (rules.write.iter())
            .filter(|path| !path.starts_with("/dev"))
            .collect();
        assert!(
            own.len() == 1 && own[0].ends_with("build/tree"),
            "{:?}",
            rules.write
        );
        confining(rules, program, args)
    })
    .unwrap();
    let command = &launched[0];
    assert_eq!(command.get_program(), "confiner");
    assert!(command.get_args().eq(["/bin/sh", "-c", "true"]));
    assert_eq!(command.get_current_dir(), Some(tree.as_path()));
    let env: BTreeMap<_, _> = command.get_envs().collect();
    let tmp = tree.join("tmp");
    for name in ["HOME", "TMPDIR"] {
        assert_eq!(env[std::ffi::OsStr::new(name)], Some(tmp.as_os_str()));
    }
    assert!(!env.contains_key(std::ffi::OsStr::new("DIRHELPER_USER_DIR_SUFFIX")));
}

#[test]
fn bare_launch_grants_the_folders_the_computers_operator_opens_to_read_and_write() {
    const OPENED: &str = "/private/var/folders/ab/cdef";
    let root = tempfile::tempdir().unwrap();
    let machine = Machine {
        opened: vec![PathBuf::from(OPENED)],
        ..shell_machine(root.path())
    };
    let dir = root.path().join("build");
    let tree = dir.join(TREE);
    let run = steps(vec![step(&["/bin/sh", "-c", "true"])]);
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
    launched(&runs, &Wrapping::Bare, |rules, program, args| {
        assert!(rules.read.contains(&PathBuf::from(OPENED)));
        assert!(rules.write.contains(&PathBuf::from(OPENED)));
        let mut confined = Command::new("confiner");
        confined.arg(program).args(args);
        Ok(confined)
    })
    .unwrap();
}
