//! A halo on its own, or a coordinator, over a workspace that holds an adopted core, which a script plays.
use std::fs::File;
use std::io::{BufRead as _, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use abi::BlobId;
use node_home::adopted::moves::{self, Step};
use node_home::adopted::{self, Role};

const HALO: &str = env!("CARGO_BIN_EXE_halo");

#[test]
fn a_halo_becomes_the_newest_halo_its_workspace_adopted_with_the_line_it_was_started_with() {
    let dir = tempfile::tempdir().unwrap();
    let script = b"#!/bin/sh\necho \"$$ $DUCKTAPE_CORE $*\"\n";
    let blob = BlobId::Sha256([7; 32]);
    adopted::take(dir.path(), Role::Halo, 3, &blob, script).unwrap();
    let node = b"#!/bin/sh\necho a node\n";
    adopted::take(dir.path(), Role::Node, 4, &blob, node).unwrap();
    let mut halo = Command::new(HALO);
    halo.arg("--workspace").arg(dir.path());
    let output = halo.args(["--log", "info"]).output().unwrap();
    let said = String::from_utf8(output.stdout).unwrap();
    let words: Vec<&str> = said.split_whitespace().collect();
    let workspace = dir.path().display().to_string();
    assert_eq!(
        words[2..],
        ["--workspace", workspace.as_str(), "--log", "info"]
    );
    let claims = format!("{}:{}", words[0], hex::encode(abi::encode(&blob)));
    assert_eq!(words[1], claims);
}

#[test]
fn a_voted_halo_stopped_as_it_starts_runs_at_the_next_start_and_one_that_is_lost_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let blob = BlobId::Sha256([7; 32]);
    let script = format!("#!/bin/sh\nexec '{HALO}' \"$@\"\n");
    adopted::take(dir, Role::Halo, 3, &blob, script.as_bytes()).unwrap();
    moves::choose(dir, Role::Halo, blob, Some(4), 1).unwrap();
    let settings_nobody_tells = dir.join("halo-node.toml");
    let made = Command::new("mkfifo").arg(&settings_nobody_tells).status();
    assert!(made.unwrap().success());
    let tried = || moves::read(dir, Role::Halo).unwrap().unwrap().tries;
    let step = || tried().unwrap().step;
    let ended_by = |signal: &str| {
        let mut run = Command::new(HALO)
            .arg("--workspace")
            .arg(dir)
            .spawn()
            .unwrap();
        let _it_reads_them = File::options()
            .write(true)
            .open(&settings_nobody_tells)
            .unwrap();
        let began = step();
        let sent = Command::new("kill")
            .args([signal, &run.id().to_string()])
            .status();
        assert!(sent.unwrap().success());
        run.wait().unwrap();
        (began, step())
    };
    assert_eq!(ended_by("-TERM"), (Step::Started, Step::Next));
    assert_eq!(ended_by("-KILL"), (Step::Started, Step::Started));
    let (went_back, _) = ended_by("-KILL");
    assert!(matches!(went_back, Step::Failed { .. }), "{went_back:?}");
}

/// The line of a coordinator that looks for no later release while a test runs.
fn coordinates(workspace: &Path) -> Vec<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let far_off = (now.as_secs() / 60 + 12 * 60) % (24 * 60);
    let at = format!("{:02}:{:02}", far_off / 60, far_off % 60);
    let workspace = workspace.display().to_string();
    let line = ["--workspace", &workspace, "--halo", "127.0.0.1:0"];
    let verb = ["coordinate", "--keeps", "4", "--updates-at", &at];
    line.into_iter().chain(verb).map(str::to_owned).collect()
}

#[test]
fn a_release_a_coordinator_moved_to_runs_after_a_stop_and_gives_way_once_it_is_lost() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let blob = BlobId::Sha256([7; 32]);
    let script = format!("#!/bin/sh\nexec '{HALO}' \"$@\"\n");
    adopted::take(dir, Role::Halo, 3, &blob, script.as_bytes()).unwrap();
    moves::choose(dir, Role::Halo, blob, Some(3), 1).unwrap();
    let step = || {
        let tried = moves::read(dir, Role::Halo).unwrap().unwrap().tries;
        tried.unwrap().step
    };
    let mut keys = Vec::new();
    let mut ended_by = |signal: &str| {
        let mut run = Command::new(HALO)
            .args(coordinates(dir))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(run.stdout.take().unwrap()).lines();
        keys.push(said.next().unwrap().unwrap());
        let serves = said.next().unwrap().unwrap();
        assert!(serves.starts_with("halo 127.0.0.1:"), "{serves}");
        let began = step();
        let sent = Command::new("kill")
            .args([signal, &run.id().to_string()])
            .status();
        assert!(sent.unwrap().success());
        run.wait().unwrap();
        (began, step())
    };
    assert_eq!(ended_by("-TERM"), (Step::Started, Step::Next));
    assert_eq!(ended_by("-KILL"), (Step::Started, Step::Started));
    let (went_back, _) = ended_by("-TERM");
    assert!(matches!(went_back, Step::Failed { .. }), "{went_back:?}");
    assert!(keys[0].starts_with("key ") && keys.iter().all(|key| *key == keys[0]));
}

#[test]
fn a_halo_tries_the_line_of_a_coordinator_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    std::fs::write(dir.join("identity.key"), "07".repeat(32)).unwrap();
    let tries = |line: &[String]| {
        let mut tries = Command::new(HALO);
        let tries = tries.args(["tries", "--in"]).arg(dir).arg("--").args(line);
        tries.output().unwrap()
    };
    let ran = tries(&coordinates(Path::new("/nowhere")));
    let why = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{why}");
    assert!(!tries(&[]).status.success());
}

#[cfg(target_os = "linux")]
#[test]
fn a_halo_keeps_the_numbers_it_hands_on_at_from_its_start_on() {
    let dir = tempfile::tempdir().unwrap();
    let settings_nobody_tells = dir.path().join("halo-node.toml");
    let made = Command::new("mkfifo").arg(&settings_nobody_tells).status();
    assert!(made.unwrap().success());
    let handed_nothing = "exec \"$0\" --workspace \"$1\" 3>&- 4>&-";
    let mut run = Command::new("sh")
        .args(["-c", handed_nothing, HALO])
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
