//! `ducktape run`, `watch` and `founded` as processes, over a workspace that holds an adopted core,
//! which a script plays: whoever starts the node, that core is what runs.
use std::fs::File;
use std::io::Read as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::{Command, Stdio};

use abi::BlobId;
use node_home::adopted::Role;
use node_home::adopted::moves::{self, Step};
use node_home::{Holder, Workspace, adopted};
use rustix::process::{Pid, Signal, kill_process};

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

fn under_the_app(workspace: &Path) -> Command {
    let turns =
        "export DUCKTAPE_ANSWERED_BY=$$; exec \"$0\" answer-for \"$0\" --workspace \"$1\" run";
    let mut app = Command::new("sh");
    app.args(["-c", turns, DUCKTAPE]).arg(workspace);
    app
}

#[test]
fn a_voted_core_stopped_as_it_starts_runs_at_the_next_start_and_one_that_is_lost_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    adopts(dir, 3, 3, &format!("exec '{DUCKTAPE}' \"$@\""));
    moves::choose(dir, Role::Node, BlobId::Sha256([3; 32]), Some(4), 1).unwrap();
    let settings_nobody_tells = dir.join("node.toml");
    let made = Command::new("mkfifo").arg(&settings_nobody_tells).status();
    assert!(made.unwrap().success());
    let tried = || moves::read(dir, Role::Node).unwrap().unwrap().tries;
    let step = || tried().unwrap().step;
    let ended_by = |signal, mut run: Command| {
        let mut run = run.spawn().unwrap();
        let _it_reads_them = File::options()
            .write(true)
            .open(&settings_nobody_tells)
            .unwrap();
        let began = step();
        kill_process(Pid::from_child(&run), signal).unwrap();
        run.wait().unwrap();
        (began, step())
    };
    let node = || ducktape(dir, "run");
    let stopped = (Step::Started, Step::Next);
    assert_eq!(ended_by(Signal::TERM, node()), stopped);
    assert_eq!(ended_by(Signal::INT, node()), stopped);
    assert_eq!(ended_by(Signal::TERM, under_the_app(dir)), stopped);
    let lost = (Step::Started, Step::Started);
    assert_eq!(ended_by(Signal::KILL, node()), lost);
    let (went_back, _) = ended_by(Signal::KILL, node());
    assert!(matches!(went_back, Step::Failed { .. }), "{went_back:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_node_keeps_the_numbers_it_hands_on_at_from_its_start_on() {
    let dir = tempfile::tempdir().unwrap();
    let settings_nobody_tells = dir.path().join("node.toml");
    let made = Command::new("mkfifo").arg(&settings_nobody_tells).status();
    assert!(made.unwrap().success());
    let handed_nothing = "exec \"$0\" --workspace \"$1\" run 3>&- 4>&-";
    let mut run = Command::new("sh")
        .args(["-c", handed_nothing, DUCKTAPE])
        .arg(dir.path())
        .spawn()
        .unwrap();
    let _it_reads_them = File::options()
        .write(true)
        .open(&settings_nobody_tells)
        .unwrap();
    let held = [3, 4].map(|at| std::fs::read_link(format!("/proc/{}/fd/{at}", run.id())));
    run.kill().unwrap();
    run.wait().unwrap();
    let held = held.map(|at| at.unwrap().display().to_string());
    assert_eq!(held, ["/dev/null"; 2]);
}

#[test]
fn a_core_takes_over_a_line_that_runs_a_node_and_no_other() {
    let takes_over = |line: &[&str]| {
        let mut asked = Command::new(DUCKTAPE);
        asked.args([adopted::TAKES_OVER, "--"]).args(line);
        asked.output().unwrap().status.success()
    };
    assert!(takes_over(&["--workspace", "/nowhere", "run"]));
    assert!(!takes_over(&["run", "--of-a-later-core"]));
    assert!(!takes_over(&["version"]));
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
