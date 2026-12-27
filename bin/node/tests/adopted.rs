//! `ducktape run`, `watch` and `founded` as processes, over a workspace that holds an adopted core,
//! which a script plays: whoever starts the node, that core is what runs.
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use abi::BlobId;
use node_home::adopted::Role;
use node_home::{Holder, Workspace, adopted};

const DUCKTAPE: &str = env!("CARGO_BIN_EXE_ducktape");

fn adopts(workspace: &Path, version: u64, blob: u8, script: &str) {
    let script = format!("#!/bin/sh\n{script}\n");
    let blob = BlobId::Sha256([blob; 32]);
    adopted::take(workspace, Role::Node, version, &blob, script.as_bytes()).unwrap();
}

fn ducktape(workspace: &Path, verb: &str) -> Command {
    let mut command = Command::new(DUCKTAPE);
    command.arg("--workspace").arg(workspace).arg(verb);
    command.stdin(Stdio::null());
    command
}

fn printed(workspace: &Path, verb: &str) -> serde_json::Value {
    let output = ducktape(workspace, verb).output().unwrap();
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{verb}: {said}");
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn a_run_becomes_the_newest_core_its_workspace_adopted_as_the_same_process() {
    let dir = tempfile::tempdir().unwrap();
    adopts(dir.path(), 3, 3, "echo older");
    adopts(
        dir.path(),
        10,
        10,
        r#"echo "$$ $DUCKTAPE_CORE $DUCKTAPE_STARTED_WITH $*""#,
    );
    std::fs::create_dir_all(dir.path().join("core").join(format!("{:020}", 11))).unwrap();
    let mut run = ducktape(dir.path(), "run");
    let mut run = run.stdout(Stdio::piped()).spawn().unwrap();
    let mut said = String::new();
    let pid = run.id();
    run.stdout
        .take()
        .unwrap()
        .read_to_string(&mut said)
        .unwrap();
    assert!(run.wait().unwrap().success());
    let blob = hex::encode(abi::encode(&BlobId::Sha256([10; 32])));
    let workspace = dir.path().display();
    let started = std::fs::canonicalize(DUCKTAPE).unwrap();
    let started = started.display();
    assert_eq!(
        said,
        format!("{pid} {pid}:{blob} {pid}:{started} --workspace {workspace} run\n")
    );
}

#[test]
fn an_adopted_core_that_does_not_start_is_said_and_nothing_older_runs() {
    let dir = tempfile::tempdir().unwrap();
    adopts(dir.path(), 3, 3, "echo older");
    adopts(dir.path(), 4, 4, "echo newer");
    let newer = dir.path().join("core").join(format!("{:020}", 4));
    let unstarting = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(newer.join("ducktape"), unstarting).unwrap();
    let output = ducktape(dir.path(), "run").output().unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains("does not start"), "{said}");
}

#[test]
fn a_watch_ends_with_whoever_asked_it() {
    let dir = tempfile::tempdir().unwrap();
    let held = Workspace::at(dir.path()).hold(Holder::Run).unwrap();
    let mut watch = ducktape(dir.path(), "watch");
    let mut watch = watch.stdin(Stdio::piped()).spawn().unwrap();
    drop(watch.stdin.take());
    assert!(watch.wait().unwrap().success());
    drop(held);
}

#[test]
fn founded_says_the_network_a_workspace_holds_and_nothing_where_none() {
    let dir = tempfile::tempdir().unwrap();
    let none = printed(dir.path(), "founded");
    assert_eq!(none, serde_json::json!({ "network": null, "time": null }));
}
