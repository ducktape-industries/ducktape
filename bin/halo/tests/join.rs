//! `halo join` on a computer whose service manager answers nobody: it runs the halo at its terminal. The halo is a core
//! the workspace adopted, which this test's own program plays.
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Mutex, PoisonError};

use abi::BlobId;
use halo_node::HaloStands;
use node_home::adopted::{self, Role, moves};
use node_home::{End, Holder, Workspace, lifetime, service};

const HALO: &str = env!("CARGO_BIN_EXE_halo");
const PLAYS: &str = "PLAYS_A_HALO";
const KEY: [u8; 32] = [0xab; 32];
const CORE: BlobId = BlobId::Sha256([7; 32]);
const VOTED: BlobId = BlobId::Sha256([8; 32]);
/// What ends the halo as it starts, where the workspace holds a file of that name: the network took this computer off, or
/// the halo cannot run, or, once, it goes away as the network names it another core, which cannot run.
const TAKEN_OFF: &str = "taken-off";
const FAILS: &str = "fails";
const VOTES: &str = "votes";
/// Hears the process of each halo once that serves, from whoever reads it.
const SERVES: &str = "serves";

/// Held while a test writes a program or starts one: a process forked beside it keeps what is being written open, and
/// nothing runs a program that somebody writes.
static STARTS: Mutex<()> = Mutex::new(());

fn alone<T>(starts: impl FnOnce() -> T) -> T {
    let _held = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    starts()
}

/// A core that plays a halo, in the part `plays`.
fn core(plays: &str) -> String {
    let program = std::env::current_exe().unwrap();
    format!(
        "#!/bin/sh\n[ \"$1\" != takes-over ] || exit 1\nexport {PLAYS}={plays}\nexec \"{}\" --exact plays_a_halo --nocapture\n",
        program.display()
    )
}

struct Server {
    home: tempfile::TempDir,
    workspace: Workspace,
}

/// What `halo join` said, and that it still runs.
struct Joined {
    line: Child,
    said: Vec<String>,
}

impl Server {
    /// A computer that is in the network `home` and has no service manager.
    fn new() -> Server {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path().join(".ducktape"));
        let dir = workspace.dir();
        std::fs::create_dir(dir).unwrap();
        std::fs::create_dir(home.path().join("no-programs")).unwrap();
        let kept = "chain_id = \"home\"\npeers = []\nowner = 1\n";
        std::fs::write(dir.join("halo-node.toml"), kept).unwrap();
        alone(|| {
            adopted::take(dir, Role::Halo, 3, &CORE, core("serves").as_bytes()).unwrap();
            let made = Command::new("mkfifo").arg(dir.join(SERVES)).status();
            assert!(made.unwrap().success());
        });
        Server { home, workspace }
    }

    /// The program as a shell of this computer runs it.
    fn run(&self, program: &str) -> Command {
        let home = self.home.path();
        let mut command = Command::new(program);
        command
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("PATH", home.join("no-programs"))
            .env_remove("DUCKTAPE_HOME")
            .env_remove(PLAYS)
            .stdin(Stdio::null());
        command
    }

    fn line(&self) -> Command {
        let mut line = self.run(HALO);
        line.args(["join", "home"]);
        line
    }

    /// Runs the line to its own end, and answers why that was not a good one.
    fn is_refused(&self) -> String {
        let ended = alone(|| self.line().output()).unwrap();
        assert!(!ended.status.success(), "{}", self.log());
        String::from_utf8(ended.stderr).unwrap()
    }

    /// Runs the line until the command that starts the halo again, the last it says.
    fn joins(&self) -> Joined {
        let mut line = self.line();
        let mut line = alone(|| line.stdout(Stdio::piped()).spawn()).unwrap();
        let mut said = Vec::new();
        let mut words = BufReader::new(line.stdout.take().unwrap()).lines();
        while !said
            .last()
            .is_some_and(|last: &String| last.starts_with("  "))
        {
            let word = words.next().unwrap_or_else(|| {
                panic!("it ended after {said:?}: {}", self.log());
            });
            said.push(word.unwrap());
        }
        Joined { line, said }
    }

    /// The process of the halo that serves next, or serves now and told nobody yet.
    fn serves(&self) -> u32 {
        let told = std::fs::read_to_string(self.workspace.dir().join(SERVES)).unwrap();
        told.trim().parse().unwrap()
    }

    fn answers(&self) -> SocketAddr {
        let at = self.workspace.http().unwrap();
        let mut asks = TcpStream::connect(at).unwrap();
        asks.write_all(b"GET /v1/listed HTTP/1.1\r\n\r\n").unwrap();
        let mut answer = String::new();
        asks.read_to_string(&mut answer).unwrap();
        assert!(answer.ends_with(&abi::hex(&KEY)), "{answer}");
        at
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.workspace.dir().join(service::LOG)).unwrap_or_default()
    }
}

fn is_sent(signal: &str, pid: u32) {
    let sent = alone(|| {
        Command::new("kill")
            .args([signal, &pid.to_string()])
            .status()
    });
    assert!(sent.unwrap().success());
}

/// Has a child of this test stop, as whoever closes its terminal or presses Ctrl-C there.
fn stopped(mut child: Child) -> ExitStatus {
    is_sent("-TERM", child.id());
    child.wait().unwrap()
}

/// The halo that the tests above run, and no test of its own.
#[test]
fn plays_a_halo() {
    let Some(plays) = std::env::var_os(PLAYS) else {
        return;
    };
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let workspace = Workspace::at(home.join(".ducktape"));
    let dir = workspace.dir().to_owned();
    let handed = service::handed().unwrap();
    let hold = match handed.hold {
        Some(hold) => workspace.handed_hold(hold).unwrap(),
        None => lifetime::hold_for_a_halo(&workspace).unwrap(),
    };
    moves::began(&dir, Role::Halo).unwrap();
    if dir.join(TAKEN_OFF).exists() {
        workspace.mark_unlisted("home took it off").unwrap();
        hold.ended(End::Asked).unwrap();
        std::process::exit(0);
    }
    if std::fs::remove_file(dir.join(VOTES)).is_ok() {
        adopted::take(&dir, Role::Halo, 5, &VOTED, core(FAILS).as_bytes()).unwrap();
        moves::choose(&dir, Role::Halo, VOTED, Some(4), 3).unwrap();
        std::process::exit(75);
    }
    let fails = plays == FAILS || dir.join(FAILS).exists();
    if fails {
        let said = "the disk is full".to_owned();
        hold.ended(End::Failed { said }).unwrap();
        std::process::exit(1);
    }
    let http = handed
        .http
        .unwrap_or_else(|| TcpListener::bind("127.0.0.1:0").unwrap());
    workspace.write_http(http.local_addr().unwrap()).unwrap();
    hold.serving().unwrap();
    std::thread::spawn(move || {
        std::fs::write(dir.join(SERVES), std::process::id().to_string()).unwrap();
    });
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
fn the_line_keeps_the_halo_running_where_nothing_else_does_and_says_until_when_and_what_starts_it_again()
 {
    let server = Server::new();
    let Joined { mut line, said } = server.joins();
    let [starts, _, whose, listed, _, until, _, again] = said.as_slice() else {
        panic!("{said:?}");
    };
    assert_eq!(
        starts,
        "This computer is in home already, so its halo starts afresh."
    );
    assert!(whose.ends_with(" is in home."), "{whose}");
    assert_eq!(listed, "home lists whose it is and what runs on it.");
    let runs = "home reaches this computer until you close this terminal or press Ctrl-C.";
    assert!(until.contains(runs), "{until}");
    assert!(until.ends_with("To start it again:"), "{until}");
    let halo = server.serves();
    server.answers();
    assert!(line.try_wait().unwrap().is_none(), "{}", server.log());
    assert!(stopped(line).success());
    let left = alone(|| {
        Command::new("kill")
            .args(["-0", &halo.to_string()])
            .stderr(Stdio::null())
            .status()
    });
    assert!(!left.unwrap().success(), "its halo stayed");

    let again = format!("exec {again}");
    let started_again = alone(|| server.run("/bin/sh").args(["-c", &again]).spawn()).unwrap();
    is_sent("-KILL", server.serves());
    server.serves();
    server.answers();
    assert!(stopped(started_again).success());
}

#[test]
fn a_halo_that_goes_away_before_the_network_lists_it_is_run_again_and_a_core_that_fails_gives_way()
{
    let server = Server::new();
    std::fs::write(server.workspace.dir().join(VOTES), b"").unwrap();
    let Joined { line, .. } = server.joins();
    server.serves();
    server.answers();
    let left = moves::read(server.workspace.dir(), Role::Halo).unwrap();
    let left = left.unwrap();
    assert_eq!(left.worked, Some(CORE));
    assert_eq!(left.tries.map(|tried| tried.core), Some(VOTED));
    assert!(stopped(line).success());
}

#[test]
fn a_halo_that_goes_away_runs_again_at_the_address_it_had() {
    let server = Server::new();
    let Joined { line, .. } = server.joins();
    let (first, at) = (server.serves(), server.answers());
    is_sent("-KILL", first);
    let next = server.serves();
    assert_ne!(first, next);
    assert_eq!(server.answers(), at);
    assert!(stopped(line).success());
}

#[test]
fn the_line_pasted_again_takes_over_from_the_halo_of_another_terminal() {
    let server = Server::new();
    let first = server.joins();
    let halo = server.serves();
    let second = server.joins();
    let mut line = first.line;
    assert!(line.wait().unwrap().success());
    assert_ne!(server.serves(), halo);
    assert!(stopped(second.line).success());

    let mut alone_there = server.run(HALO);
    let mut alone_there = alone(|| alone_there.spawn()).unwrap();
    server.serves();
    let third = server.joins();
    alone_there.wait().unwrap();
    server.answers();
    assert!(stopped(third.line).success());
}

#[test]
fn a_program_that_hosts_a_halo_is_left_running_and_named() {
    let server = Server::new();
    let _hosts = server.workspace.hold(Holder::Run).unwrap();
    let said = server.is_refused();
    let hosts = format!("process {} uses", std::process::id());
    assert!(said.contains(&hosts), "{said}");
}

#[test]
fn a_computer_the_network_took_off_joins_anew_by_the_line() {
    let server = Server::new();
    std::fs::write(server.workspace.dir().join(TAKEN_OFF), b"").unwrap();
    let said = server.is_refused();
    assert!(said.contains("that is no invite"), "{said}");
    assert!(server.workspace.unlisted().is_some());
}

#[test]
fn a_halo_that_cannot_run_is_told_why_and_leaves_the_workspace_free() {
    let server = Server::new();
    std::fs::write(server.workspace.dir().join(FAILS), b"").unwrap();
    let said = server.is_refused();
    assert!(
        said.contains("its halo stopped: the disk is full"),
        "{said}"
    );
    server.workspace.hold(Holder::Run).unwrap();
}
