//! A halo on its own over a workspace that holds an adopted core, which a script plays.
use std::process::Command;

use abi::BlobId;
use node_home::adopted::{self, Role};

#[test]
fn a_halo_becomes_the_newest_halo_its_workspace_adopted_with_the_line_it_was_started_with() {
    let dir = tempfile::tempdir().unwrap();
    let script = b"#!/bin/sh\necho \"$$ $DUCKTAPE_CORE $*\"\n";
    let blob = BlobId::Sha256([7; 32]);
    adopted::take(dir.path(), Role::Halo, 3, &blob, script).unwrap();
    let node = b"#!/bin/sh\necho a node\n";
    adopted::take(dir.path(), Role::Node, 4, &blob, node).unwrap();
    let mut halo = Command::new(env!("CARGO_BIN_EXE_halo"));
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
