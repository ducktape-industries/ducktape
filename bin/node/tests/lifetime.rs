//! A node from `start` to its end, over a workspace that adopted a core a script plays: `ducktape` keeps it running,
//! and whoever stops or watches it hears one end.
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};

use abi::BlobId;
use node_home::adopted::moves::{Moves, Step, Try};
use node_home::adopted::{self, Role, moves};
use node_home::{NodeEnded, Workspace, lifetime};

const DUCKTAPE: &str = env!("CARGO_BIN_EXE_ducktape");
/// `$2` is the workspace; each node a script plays keeps its process in `ran` and says how far it is in the record.
const SAYS: &str = r#"
echo $$ >> "$2/ran"
ran=$(($(wc -l < "$2/ran")))
says() {
  printf 'holder = "run"\npid = %s\nphase = "serving"\n' $$ > "$1/hold.toml"
  over_the_app=${DUCKTAPE_APP_KEEPER#*:}
  keeper=${over_the_app:-$DUCKTAPE_KEEPER}
  [ -z "$keeper" ] || echo "keeper = $keeper" >> "$1/hold.toml"
  [ -z "$2" ] || printf '[end]\nas = "%s"\nsaid = "%s"\n' "$2" "$3" >> "$1/hold.toml"
}
"#;
/// Serves until it is stopped, and says so to whoever reads `serves`.
const SERVES: &str = r#"
trap 'kill $sleeps $tells; says "$2" asked; exit 0' TERM
sleep 1000 3>&- 4>&- &
sleeps=$!
says "$2"
echo serves 3>&- 4>&- > "$2/serves" &
tells=$!
wait
"#;

/// Starts and never comes to serve, which it says to whoever reads `serves`, until it is stopped.
const HANGS: &str = r#"
trap 'kill $sleeps $tells; exit 1' TERM
sleep 1000 3>&- 4>&- &
sleeps=$!
echo hangs 3>&- 4>&- > "$2/serves" &
tells=$!
wait
"#;

/// Held as a test starts a process: one forked beside it has a copy of the address being handed on until it execs.
static STARTS: Mutex<()> = Mutex::new(());

const WORKED: BlobId = BlobId::Sha256([1; 32]);
const VOTED: BlobId = BlobId::Sha256([2; 32]);

/// Serves as one that goes at a stop without a word, as a node does while another core takes its place.
const GOES: &str = r#"
says "$2"
echo serves 3>&- 4>&- > "$2/serves"
exec sleep 1000 3>&- 4>&-
"#;

/// The script `node` as the child of the app that a Mac's node turns into as it starts: elsewhere its process turns into
/// that here.
fn under_the_app(node: &str) -> String {
    format!(
        r#"case "$DUCKTAPE_ANSWERED_BY" in
"$$":*) ;;
*)
  unset DUCKTAPE_CORE
  export DUCKTAPE_ANSWERED_BY=$$
  exec "{DUCKTAPE}" answer-for "{DUCKTAPE}" "$@"
  ;;
esac
{node}"#
    )
}

fn alone<T>(starts: impl FnOnce() -> T) -> T {
    let _held = STARTS.lock().unwrap_or_else(PoisonError::into_inner);
    starts()
}

struct Home {
    dir: tempfile::TempDir,
    workspace: Workspace,
}

fn script(node: &str, says_it_began: bool) -> String {
    let refused = u8::from(!says_it_began);
    format!("#!/bin/sh\n[ \"$1\" != takes-over ] || exit {refused}\n{SAYS}\n{node}\n")
}

fn home(node: &str) -> Home {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::at(dir.path());
    let script = script(node, false);
    adopted::take(dir.path(), Role::Node, 1, &WORKED, script.as_bytes()).unwrap();
    let serves = alone(|| {
        Command::new("mkfifo")
            .arg(dir.path().join("serves"))
            .status()
    });
    assert!(serves.unwrap().success());
    Home { dir, workspace }
}

impl Home {
    fn start(&self) -> lifetime::Running {
        alone(|| lifetime::start(&self.workspace, Path::new(DUCKTAPE))).unwrap()
    }

    fn start_anew(&self) -> lifetime::Running {
        alone(|| lifetime::start_anew(&self.workspace, Path::new(DUCKTAPE))).unwrap()
    }

    /// Has the workspace's next start try a core its network voted for, after the one it runs.
    fn votes_for(&self, node: &str, says_it_began: bool) {
        let (dir, script) = (self.dir.path(), script(node, says_it_began));
        adopted::take(dir, Role::Node, 2, &VOTED, script.as_bytes()).unwrap();
        let moves = Moves {
            worked: Some(WORKED),
            tries: Some(Try {
                core: VOTED,
                decision: Some(4),
                executes_before: 1,
                step: Step::Next,
            }),
        };
        std::fs::write(dir.join("core").join("node.moves"), stored::encode(&moves)).unwrap();
    }

    /// Gives the workspace a program of its own, of a build that keeps no node running.
    fn is_given(&self, node: &str) {
        let own: PathBuf = self.workspace.programs_dir().join("ducktape");
        std::fs::create_dir(self.workspace.programs_dir()).unwrap();
        std::fs::write(&own, script(node, false)).unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn said(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("serves")).unwrap()
    }

    fn serves(&self) {
        assert_eq!(self.said(), "serves\n", "{}", self.log());
    }

    fn ran(&self) -> Vec<i32> {
        let ran = std::fs::read_to_string(self.dir.path().join("ran")).unwrap_or_default();
        ran.lines().map(|pid| pid.parse().unwrap()).collect()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("service.log")).unwrap()
    }
}

fn is_there(pid: i32) -> bool {
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    rustix::process::test_kill_process(pid).is_ok()
}

#[test]
fn a_node_that_goes_away_or_is_lost_runs_again_until_it_fails() {
    let node = r#"case $ran in
1) says "$2"; kill -9 $$ ;;
2) says "$2" lost "the endpoint stopped" ;;
3) says "$2" outdated; echo 'version = 2' >> "$2/hold.toml" ;;
4) says "$2" failed "the disk is full" ;;
esac"#;
    let home = home(node);
    let running = home.start();
    assert!(running.started);
    assert!(running.setup_code.is_some());
    let ended = lifetime::watch(&home.workspace).unwrap();
    let said = NodeEnded::Failed("the disk is full".to_owned());
    assert_eq!(ended.node, said, "{}", home.log());
    assert_eq!(home.ran().len(), 4);
    assert!(!home.workspace.stays_stopped());
}

#[test]
fn a_voted_core_that_fails_gives_way_to_the_one_that_worked_until_that_fails_too() {
    let silent = "exit 1";
    let said = r#"says "$2" failed "it does not start""#;
    for voted in [silent, said] {
        let home = home(r#"says "$2" failed "the disk is full""#);
        home.votes_for(voted, false);
        home.start();
        let ended = lifetime::watch(&home.workspace).unwrap();
        let said = NodeEnded::Failed("the disk is full".to_owned());
        assert_eq!(ended.node, said, "{}", home.log());
        assert_eq!(home.ran().len(), 2, "{}", home.log());
        let went_back = moves::went_back(home.dir.path(), Role::Node).unwrap();
        assert_eq!(went_back.unwrap().core, VOTED);
    }
}

#[test]
fn a_voted_core_stopped_before_it_said_that_it_began_runs_at_the_next_start() {
    let home = home(SERVES);
    home.votes_for(GOES, true);
    for _start in 1..=2 {
        home.start();
        home.serves();
        lifetime::stop(&home.workspace).unwrap();
        let left = moves::read(home.dir.path(), Role::Node).unwrap().unwrap();
        assert_eq!(left.tries.unwrap().step, Step::Next, "{}", home.log());
    }
}

#[test]
fn a_node_that_does_not_serve_makes_way_for_the_program_its_workspace_is_given() {
    let home = home(HANGS);
    let hung = home.start();
    assert_eq!(home.said(), "hangs\n", "{}", home.log());
    home.is_given(SERVES);
    let left = home.start();
    assert_eq!((left.pid, left.started), (hung.pid, false));
    let anew = home.start_anew();
    assert_eq!((anew.address, anew.started), (hung.address, true));
    home.serves();
    let ran = home.ran();
    assert_eq!(ran.len(), 2, "{}", home.log());
    assert!(!is_there(ran[0]));
    let serves = home.start_anew();
    assert_eq!((serves.pid, serves.started), (anew.pid, false));
    lifetime::stop(&home.workspace).unwrap();
}

#[test]
fn a_stop_ends_the_node_and_its_keeper_and_frees_its_address() {
    let home = home(SERVES);
    let running = home.start();
    home.serves();
    let ended = lifetime::stop(&home.workspace).unwrap();
    assert_eq!(ended.node, NodeEnded::Asked, "{}", home.log());
    assert!(home.workspace.stays_stopped());
    let ran = home.ran();
    assert_eq!(ran.len(), 1, "it was not run again");
    assert!(!is_there(ran[0]));
    drop(std::net::TcpListener::bind(running.address).unwrap());
    let again = home.start();
    assert_eq!((again.address, again.started), (running.address, true));
    assert!(!home.workspace.stays_stopped());
    home.serves();
    lifetime::stop(&home.workspace).unwrap();
}

#[test]
fn a_node_that_goes_at_a_stop_without_a_word_is_not_run_again() {
    for node in [GOES.to_owned(), under_the_app(GOES)] {
        let home = home(&node);
        home.start();
        home.serves();
        let ran = home.ran();
        let ended = lifetime::stop(&home.workspace).unwrap();
        assert_eq!(ended.node, NodeEnded::Asked, "{}", home.log());
        assert_eq!(home.ran(), ran, "{}", home.log());
    }
}

#[test]
fn a_node_stopped_as_it_starts_is_stopped() {
    let home = home(SERVES);
    home.start();
    let ended = lifetime::stop(&home.workspace).unwrap();
    assert_eq!(ended.node, NodeEnded::Asked, "{}", home.log());
    assert!(home.workspace.stays_stopped());
}

#[test]
fn starts_at_once_start_one_node_and_a_later_one_finds_it() {
    let home = home(SERVES);
    let start = || lifetime::start(&home.workspace, Path::new(DUCKTAPE)).unwrap();
    let both = alone(|| {
        std::thread::scope(|scope| {
            let starts = [(); 2].map(|()| scope.spawn(start));
            starts.map(|start| start.join().unwrap())
        })
    });
    home.serves();
    let later = home.start();
    let started = both.iter().filter(|running| running.started).count();
    assert_eq!((started, later.started), (1, false));
    for running in both {
        assert_eq!((running.address, running.pid), (later.address, later.pid));
    }
    lifetime::stop(&home.workspace).unwrap();
    assert_eq!(home.ran().len(), 1);
}

#[test]
fn a_node_of_a_build_that_keeps_none_runs_and_stops_as_it_did() {
    let home = home("exit 1");
    assert_eq!(home.workspace.own_program(), None);
    home.is_given(SERVES);
    let running = home.start();
    home.serves();
    assert_eq!(home.ran(), [i32::try_from(running.pid).unwrap()]);
    let ended = lifetime::stop(&home.workspace).unwrap();
    assert_eq!(ended.node, NodeEnded::Asked, "{}", home.log());
}
