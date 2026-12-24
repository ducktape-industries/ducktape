//! A process whose files strangers' connections would use up, run as one of its own so its limit is.

#![cfg(unix)]

use std::fs::File;
use std::io::{BufRead as _, BufReader};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};

use axum::Router;
use axum::routing::get;
use connections::http::{Caller, Listening, Port};
use connections::{Connections, Sizes};
use rustix::process::{Resource, Rlimit, setrlimit};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// What this process may open, what of it its own work opens meanwhile, and how many strangers come.
const LIMIT: u64 = 128;
const OWN: usize = 64;
const STRANGERS: u64 = 200;
const SIZES: Sizes = Sizes {
    idle: 1 << 10,
    largest: 1 << 20,
};
const FLOODED: &str = "FLOODED";
const CLOSED: &str = "closed";

/// Strangers who each send half a head and stop, from a process of their own, since what they hold open
/// is theirs.
struct Flood {
    strangers: Child,
    heard: mpsc::UnboundedReceiver<()>,
    closed: u64,
}

impl Flood {
    fn of(at: SocketAddr) -> Flood {
        let mut strangers = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "strangers", "--nocapture"])
            .env(FLOODED, at.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let said = BufReader::new(strangers.stdout.take().unwrap());
        let (tell, heard) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let lines = said.lines().map_while(Result::ok);
            for _ in lines.filter(|line| line.ends_with(CLOSED)) {
                let _ = tell.send(());
            }
        });
        Flood {
            strangers,
            heard,
            closed: 0,
        }
    }

    /// Runs the server until every stranger it does not count any more saw its connection closed.
    async fn settled(&mut self, connections: &Connections) {
        while self.closed + held(connections) < STRANGERS {
            tokio::select! {
                closed = self.heard.recv() => {
                    closed.expect("the strangers are there");
                    self.closed += 1;
                }
                () = tokio::task::yield_now() => {}
            }
        }
    }
}

impl Drop for Flood {
    fn drop(&mut self) {
        let _ = self.strangers.kill();
        let _ = self.strangers.wait();
    }
}

/// The files connections hold, which are never more than half of what this process may open.
fn held(connections: &Connections) -> u64 {
    let (_, files) = connections.held();
    assert!(files <= LIMIT / 2, "{files} of {LIMIT} files are held");
    files
}

/// Holds this process to so many files for good: measuring its memory raises a limit it may raise.
fn may_open(files: u64) {
    let held_to = Rlimit {
        current: Some(files),
        maximum: Some(files),
    };
    setrlimit(Resource::Nofile, held_to).unwrap();
}

async fn answered(at: SocketAddr) -> bool {
    let mut asker = TcpStream::connect(at).await.unwrap();
    let ask = b"GET / HTTP/1.1\r\nhost: node\r\nconnection: close\r\n\r\n";
    asker.write_all(ask).await.unwrap();
    let mut answer = String::new();
    asker.read_to_string(&mut answer).await.unwrap();
    answer.ends_with("served")
}

#[tokio::test]
async fn a_process_goes_on_opening_files_of_its_own_and_answers_while_strangers_pile_up() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let mut flood = Flood::of(at);
    may_open(LIMIT);
    let connections = Connections::here(SIZES);
    let port = Port {
        listener,
        connections: connections.clone(),
    };
    let app = Router::new().route("/", get(|| async { "served" }));
    let app = app.into_make_service_with_connect_info::<Caller>();
    tokio::spawn(async move { axum::serve(Listening(port), app).await });

    flood.settled(&connections).await;
    let mut own = Vec::new();
    for _ in 0..OWN {
        own.push(File::open("/dev/null").expect("its own work opens another file"));
        connections.measure();
        flood.settled(&connections).await;
        assert!(answered(at).await, "a newcomer is answered");
    }
}

/// The other process, which does nothing as a test of its own.
#[tokio::test]
async fn strangers() {
    let Ok(at) = std::env::var(FLOODED) else {
        return;
    };
    let mut open = JoinSet::new();
    for _ in 0..STRANGERS {
        let mut stranger = TcpStream::connect(&at).await.unwrap();
        open.spawn(async move {
            let _ = stranger.write_all(b"GET / HTTP/1.1\r\n").await;
            let _ = stranger.read_to_end(&mut Vec::new()).await;
        });
    }
    while open.join_next().await.is_some() {
        println!("{CLOSED}");
    }
}
