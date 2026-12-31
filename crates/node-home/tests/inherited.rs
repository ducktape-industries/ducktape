// What a program started before another took its place in the same process: this test, started again by itself, which then
// becomes itself once more.
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};

use node_home::Workspace;
use node_home::adopted::{Role, become_at_start};
use rustix::io::Errno;
use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};

const STARTS: &str = "INHERITED_STARTS";
const STARTED: &str = "INHERITED_STARTED";
const TEST: &str = "a_child_the_program_before_started_is_reaped_by_the_one_that_took_its_place";

fn itself() -> Command {
    let mut itself = Command::new(std::env::current_exe().unwrap());
    itself.args(["--exact", TEST]);
    itself
}

fn becomes_the_next_program_which_closes_the_input_of(child: Child) {
    let mut next = itself();
    next.env_remove(STARTS).env(STARTED, child.id().to_string());
    panic!("{}", next.exec());
}

fn reaps(child: Pid) {
    let ended = || {
        let left = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
        waitid(WaitId::Pid(child), left)
    };
    assert!(ended().unwrap().is_some());
    let dir = tempfile::tempdir().unwrap();
    become_at_start(&Workspace::at(dir.path()), Role::Node, 1).unwrap();
    assert_eq!(ended().err(), Some(Errno::CHILD));
}

#[test]
fn a_child_the_program_before_started_is_reaped_by_the_one_that_took_its_place() {
    if std::env::var_os(STARTS).is_some() {
        let mut reads_until_closed = Command::new("cat");
        let child = reads_until_closed.stdin(Stdio::piped()).spawn().unwrap();
        return becomes_the_next_program_which_closes_the_input_of(child);
    }
    if let Ok(child) = std::env::var(STARTED) {
        return reaps(Pid::from_raw(child.parse().unwrap()).unwrap());
    }
    let ran = itself().env(STARTS, "").output().unwrap();
    let said = String::from_utf8_lossy(&ran.stdout);
    assert!(ran.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
}
