//! `ducktape join` on a computer whose service manager answers nobody: the node runs on as `ducktape start` runs it. The
//! node is a core the workspace adopted, which this test's own program plays.
#![cfg(unix)]
use std::io::{BufRead as _, BufReader, Write as _};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use abi::BlobId;
use halo_node::HaloStands;
use node_home::adopted::{self, Role};
use node_home::{Descriptor, NodeEnded, Workspace, lifetime, service};

const DUCKTAPE: &str = env!("CARGO_BIN_EXE_ducktape");
const PLAYS: &str = "PLAYS_A_NODE";
const KEY: [u8; 32] = [0xab; 32];

/// The program as a shell of a computer with this home and no service manager runs it, and what it said.
fn said(home: &Path, program: &str, words: &[&str]) -> String {
    let ran = Command::new(program)
        .args(words)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("PATH", home.join("no-programs"))
        .env_remove("DUCKTAPE_HOME")
        .env_remove(PLAYS)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let why = String::from_utf8_lossy(&ran.stderr);
    assert!(ran.status.success(), "{why}");
    String::from_utf8(ran.stdout).unwrap()
}

/// The node that the test below runs, and no test of its own.
#[test]
fn plays_a_node() {
    if std::env::var_os(PLAYS).is_none() {
        return;
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let workspace = Workspace::at(home.join(".ducktape"));
    let handed = service::handed().unwrap();
    let hold = workspace.handed_hold(handed.hold.unwrap()).unwrap();
    let http = handed.http.unwrap();
    let halo = workspace.halo();
    std::fs::create_dir_all(halo.dir()).unwrap();
    halo.write_http(http.local_addr().unwrap()).unwrap();
    hold.serving().unwrap();
    for asked in http.incoming() {
        answered(asked.unwrap());
    }
}

fn answered(mut asked: TcpStream) {
    let mut lines = BufReader::new(&asked).lines().map(Result::unwrap);
    let route = lines.next().unwrap();
    lines.find(String::is_empty).unwrap();
    let body = match route.contains(halo_node::LISTED) {
        true => abi::hex(&KEY).into_bytes(),
        false => abi::encode(&HaloStands {
            key: KEY.to_vec(),
            owned: true,
            lacks: Vec::new(),
        }),
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
        body.len()
    );
    asked.write_all(head.as_bytes()).unwrap();
    asked.write_all(&body).unwrap();
}

#[test]
fn the_line_leaves_its_node_running_where_nothing_starts_it_and_says_what_starts_it_again() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let workspace = Workspace::at(home.join(".ducktape"));
    std::fs::create_dir(workspace.dir()).unwrap();
    let network = Descriptor {
        network: "home".to_owned(),
        time: 0,
        block_time_ms: 1000,
    };
    let no_anchor = None::<&Descriptor>;
    workspace.mark_founded(&network, no_anchor).unwrap();
    let plays = std::env::current_exe().unwrap();
    let script = format!(
        "#!/bin/sh\n[ \"$1\" != takes-over ] || exit 0\nexport {PLAYS}=1\nexec \"{}\" --exact plays_a_node --nocapture\n",
        plays.display()
    );
    let core = BlobId::Sha256([1; 32]);
    adopted::take(workspace.dir(), Role::Node, 1, &core, script.as_bytes()).unwrap();

    let joined = said(home, DUCKTAPE, &["join", "an invite", "00"]);
    let lines: Vec<&str> = joined.lines().collect();
    let [starts, started, _, whose, listed, _, nothing, _, again] = lines.as_slice() else {
        panic!("{joined}");
    };
    assert_eq!(
        *starts,
        "This computer keeps a copy of home already, so its node starts afresh."
    );
    assert!(started.starts_with("Started, "), "{started}");
    assert!(whose.ends_with(" is in home."), "{whose}");
    assert_eq!(*listed, "home lists whose it is and what runs on it.");
    assert!(nothing.ends_with(" To start it again:"), "{nothing}");
    let ended = || lifetime::stop(&workspace).unwrap().node;
    assert_eq!(ended(), NodeEnded::Asked);

    let running = said(home, "/bin/sh", &["-c", again]);
    assert!(running.contains(r#""started":true"#), "{running}");
    assert_eq!(ended(), NodeEnded::Asked);
}
