// A core that does not start, tried in a process that runs this test alone: while an exec fails, std
// has the process's environment replaced and then frees that one, under every thread that reads it.
use std::os::unix::fs::PermissionsExt as _;

use abi::BlobId;
use node_home::Workspace;
use node_home::adopted::{Role, become_at_start, newest, take};

#[test]
fn a_core_that_does_not_start_is_named_in_what_the_process_answers() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let blob = BlobId::Sha256([1; 32]);
    take(dir.path(), Role::Node, 3, &blob, b"one").unwrap();
    let program = newest(dir.path(), Role::Node).unwrap().unwrap().program;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o644)).unwrap();
    let unstarted = become_at_start(&workspace, Role::Node, 3).unwrap_err();
    assert!(
        unstarted.contains(&program.display().to_string()),
        "{unstarted}"
    );
    assert!(unstarted.contains("does not start"), "{unstarted}");
}
