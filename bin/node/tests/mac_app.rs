//! The app a Mac's node runs under, as each later core finds it, and a node that finds itself under it. Here `sh` turns
//! into the app, as a node's own process does on a Mac.
use std::io::{BufRead, BufReader, Read as _};
use std::net::TcpListener;
use std::os::fd::OwnedFd;
use std::process::{Child, ChildStdout, Command, Stdio};

use abi::BlobId;
use node_home::adopted::{self, Role};
use node_home::{Holder, Keeping, Record, Workspace};
use rustix::process::{Pid, Signal, kill_process};

const DUCKTAPE: &str = env!("CARGO_BIN_EXE_ducktape");

fn app_of(script: &str) -> Command {
    let mut app = Command::new(DUCKTAPE);
    app.args(["answer-for", "sh", "-c", script]);
    app
}

/// The app of a node in `workspace`, handed `http` as what turned into it was, and left what that was left: by `keeper`
/// where one runs that again, else by a service manager, which names nobody.
fn app_of_a_node(workspace: &Workspace, http: impl Into<OwnedFd>, keeper: Option<u32>) -> Command {
    let turns = "export DUCKTAPE_ANSWERED_BY=$$ LISTEN_PID=$$ LISTEN_FDS=1\n\
                 exec \"$0\" answer-for \"$0\" --workspace \"$1\" run 3<&0 0</dev/null";
    let mut app = Command::new("sh");
    app.args(["-c", turns, DUCKTAPE])
        .arg(workspace.dir())
        .stdin(http.into());
    if let Some(keeper) = keeper {
        app.env("DUCKTAPE_KEEPER", keeper.to_string());
    }
    app
}

fn said(app: &mut Child) -> BufReader<ChildStdout> {
    BufReader::new(app.stdout.take().unwrap())
}

fn next(said: &mut impl BufRead) -> String {
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    line.trim_end().to_owned()
}

fn sends(app: &Child, signal: Signal) {
    kill_process(Pid::from_child(app), signal).unwrap();
}

#[test]
fn the_app_ends_as_what_it_runs_ends() {
    let code = |mut app: Command| app.status().unwrap().code();
    assert_eq!(code(app_of("exit 0")), Some(0));
    assert_eq!(code(app_of("exit 7")), Some(7));
    assert_eq!(code(app_of("kill -KILL $$")), Some(137));
    let mut nowhere = Command::new(DUCKTAPE);
    nowhere.args(["answer-for", "/nowhere/ducktape", "run"]);
    assert_eq!(code(nowhere), Some(1));
}

#[test]
fn a_stop_the_app_is_sent_is_for_what_it_runs_which_alone_has_what_the_app_was_handed() {
    // `sh` can forget a stop that comes while it ends the trap of the one before, so the trap only counts.
    let runs = "exec 3<&-\n\
                stops=0\n\
                trap 'stops=$((stops + 1))' TERM\n\
                echo runs\n\
                until [ $stops -ge 1 ]; do sleep 0.01; done\n\
                echo asked\n\
                until [ $stops -ge 2 ]; do sleep 0.01; done\n\
                exit 3";
    let (mut reads, handed) = std::io::pipe().unwrap();
    let mut app = Command::new("sh");
    app.args(["-c", "exec \"$0\" answer-for sh -c \"$1\" 3<&0 0</dev/null"])
        .args([DUCKTAPE, runs])
        .stdin(handed)
        .stdout(Stdio::piped());
    let mut running = app.spawn().unwrap();
    drop(app);
    let mut said = said(&mut running);
    assert_eq!(next(&mut said), "runs");
    sends(&running, Signal::TERM);
    assert_eq!(next(&mut said), "asked");
    rustix::io::ioctl_fionbio(&reads, true).unwrap();
    let nobody_else_has_it = reads.read(&mut [0]);
    assert_eq!(nobody_else_has_it.unwrap(), 0);
    sends(&running, Signal::TERM);
    assert_eq!(running.wait().unwrap().code(), Some(3));
}

#[test]
fn a_node_under_the_app_leaves_the_next_core_all_the_app_was_left() {
    let dir = tempfile::tempdir().unwrap();
    let core = "#!/bin/sh\n\
                echo \"$LISTEN_PID $DUCKTAPE_KEEPER $DUCKTAPE_APP_KEEPER $DUCKTAPE_ANSWERED_BY\"\n\
                echo \"$$ $PPID $PPID:9 $$:$PPID\"\n";
    let voted = BlobId::Sha256([1; 32]);
    adopted::take(dir.path(), Role::Node, 1, &voted, core.as_bytes()).unwrap();
    let http = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut app = app_of_a_node(&Workspace::at(dir.path()), http, Some(9));
    let mut app = app.stdout(Stdio::piped()).spawn().unwrap();
    let mut said = said(&mut app);
    let left = next(&mut said);
    assert_eq!(left, next(&mut said));
    assert!(left.contains(&format!(" {} ", app.id())), "{left}");
    assert_eq!(app.wait().unwrap().code(), Some(0));
}

/// The record of the node `app` runs, once that has taken the workspace.
fn taken(workspace: &Workspace, app: &mut Child) -> Record {
    loop {
        assert_eq!(app.try_wait().unwrap(), None);
        match workspace.keeping().unwrap() {
            Keeping::Kept(Some(record)) if record.holder == Holder::Run && record.end.is_none() => {
                return record;
            }
            _ => std::thread::yield_now(),
        }
    }
}

#[test]
fn a_node_names_who_keeps_it_over_the_app_and_ends_with_the_app() {
    for keeper in [None, Some(std::process::id())] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut app = app_of_a_node(&workspace, http, keeper).spawn().unwrap();
        let record = taken(&workspace, &mut app);
        assert_ne!(record.pid, app.id());
        assert_eq!(record.keeper, keeper.or(Some(app.id())));
        app.kill().unwrap();
        app.wait().unwrap();
        let record = workspace.let_go().unwrap().unwrap();
        assert_eq!(record.end, None);
    }
}
