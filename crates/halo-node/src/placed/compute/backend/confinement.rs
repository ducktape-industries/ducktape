//! What the bare launcher hands the confiner and its keeper, without starting a process.
use std::process::Command;

use super::tests::{shell_machine, workload};
use super::*;

#[test]
fn bare_launch_keeps_the_confined_command_and_grants_only_the_runs_own_writes() {
    let root = tempfile::tempdir().unwrap();
    let machine = shell_machine(root.path());
    let run = &root.path().join("build");
    let cache = Path::new("/cache/entry");
    let task = workload(&["/bin/sh", "-c", "true"]);
    let wrapping = Wrapping::Bare { cache: Some(cache) };
    let command = launch(&machine, run, &task, wrapping, |rules, program, args| {
        for path in rules.read.iter().chain(&rules.write) {
            for outside in ["/private/var/folders", "/var/folders", "/runs/other"] {
                assert!(!Path::new(outside).starts_with(path), "{path:?}");
            }
        }
        for folder in ["work", "tmp", "out"] {
            let path = Path::new("build").join(folder);
            assert!(rules.write.iter().any(|granted| granted.ends_with(&path)));
        }
        assert!(rules.write.contains(&PathBuf::from("/cache/entry")));
        let mut confined = Command::new("confiner");
        confined.arg(program).args(args);
        Ok(confined)
    })
    .unwrap();
    assert_eq!(command.get_program(), "confiner");
    assert!(command.get_args().eq(["/bin/sh", "-c", "true"]));
    assert_eq!(command.get_current_dir(), Some(run.join("work").as_path()));
    let env: BTreeMap<_, _> = command.get_envs().collect();
    let tmp = run.join("tmp");
    for name in ["HOME", "TMPDIR"] {
        assert_eq!(env[std::ffi::OsStr::new(name)], Some(tmp.as_os_str()));
    }
    assert!(!env.contains_key(std::ffi::OsStr::new("DIRHELPER_USER_DIR_SUFFIX")));
    assert_eq!(env[std::ffi::OsStr::new("CACHE")], Some(cache.as_os_str()));
}

#[test]
fn bare_launch_grants_the_folders_the_computers_operator_opens_to_read_and_write() {
    const OPENED: &str = "/private/var/folders/ab/cdef";
    let root = tempfile::tempdir().unwrap();
    let machine = Machine {
        opened: vec![PathBuf::from(OPENED)],
        ..shell_machine(root.path())
    };
    let run = &root.path().join("build");
    let cache = Path::new("/cache/entry");
    let task = workload(&["/bin/sh", "-c", "true"]);
    let wrapping = Wrapping::Bare { cache: Some(cache) };
    launch(&machine, run, &task, wrapping, |rules, program, args| {
        assert!(rules.read.contains(&PathBuf::from(OPENED)));
        assert!(rules.write.contains(&PathBuf::from(OPENED)));
        let mut confined = Command::new("confiner");
        confined.arg(program).args(args);
        Ok(confined)
    })
    .unwrap();
}
