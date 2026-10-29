//! A fake chain holds egress's rows and who sent them; each test calls the service over its port
//! as the node it is embedded in would, and reads what came back.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use abi::BlobId;
use abi::role::egress::http::{Head, Method};
use abi::role::egress::{Delivery, Request as Asked, RequestRow};
use abi::role::identity::{Category, Kind, Standing};
use serde_json::{Value, json};

use super::*;
use crate::chain::{Chain, Expect};
use crate::http::{Request, Splitter, read_chunk, read_chunked};

const CHAIN: &str = "testpond-1";
const SERVICE: &str = "local-harness";
const AGENT: u64 = 41;
const MOVED_IN: u64 = 42;
const MANAGER: u64 = 7;

#[derive(Default)]
struct Held {
    rows: BTreeMap<u64, RequestRow>,
    senders: BTreeMap<u64, u64>,
    no_sender: bool,
    parts: BTreeMap<[u8; 32], Vec<u8>>,
    asked: Vec<String>,
}

#[derive(Default)]
struct Fake {
    chain: Mutex<Held>,
}

impl Fake {
    fn chain(&self) -> std::sync::MutexGuard<'_, Held> {
        self.chain.lock().unwrap()
    }
}

impl Chain for Arc<Fake> {
    fn row(&self, id: u64) -> Result<Option<RequestRow>, String> {
        let mut chain = self.chain();
        chain.asked.push(format!("Request {id}"));
        Ok(chain.rows.get(&id).cloned())
    }

    fn sender(&self, id: u64) -> Result<Option<u64>, String> {
        let mut chain = self.chain();
        chain.asked.push(format!("Sender {id}"));
        match chain.no_sender {
            true => Err("egress answers no Sender query".to_owned()),
            false => Ok(chain.senders.get(&id).copied()),
        }
    }

    fn kind(&self, account: u64) -> Result<Option<Kind>, String> {
        let agent = Kind::Program {
            manager: MANAGER,
            category: Category::Agent,
            standing: Standing::Active,
            script: None,
        };
        Ok((account == AGENT || account == MOVED_IN).then_some(agent))
    }

    fn body(&self, parts: &[BlobId]) -> Result<Option<Vec<u8>>, String> {
        let mut chain = self.chain();
        chain.asked.push(format!("blobs {}", parts.len()));
        let mut body = Vec::new();
        for part in parts {
            let BlobId::Sha256(digest) = part else {
                return Ok(None);
            };
            let Some(held) = chain.parts.get(digest) else {
                return Ok(None);
            };
            body.extend(held);
        }
        Ok(Some(body))
    }

    fn open_on(&self, node: &[u8]) -> Result<BTreeSet<u64>, String> {
        let mut chain = self.chain();
        chain.asked.push("Assigned".to_owned());
        let open = chain.rows.values().filter(|row| row.node == node);
        Ok(open.map(|row| row.id).collect())
    }
}

struct Rig {
    fake: Arc<Fake>,
    address: SocketAddr,
    service: Arc<Service>,
    drain: Drain,
    dir: tempfile::TempDir,
    state: tempfile::TempDir,
    server: thread::JoinHandle<()>,
}

fn expect() -> Expect {
    Expect {
        chain: CHAIN.into(),
        service: SERVICE.into(),
        manager: MANAGER,
        agents: BTreeSet::from([AGENT]),
    }
}

fn rig() -> Rig {
    let fake = Arc::new(Fake::default());
    let dir = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let node = Node::new(Box::new(Arc::clone(&fake)), expect());
    let tools = crate::fence::Tools::open_in_the_tests(dir.path().to_owned());
    let taken = Some(state.path().join("taken"));
    let service = Arc::new(Service::new(node, tools, Pace::Heard, taken).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let drain = Drain::default();
    let (serving, draining) = (Arc::clone(&service), drain.clone());
    let server = thread::spawn(move || serve(listener, serving, &draining));
    Rig {
        fake,
        address,
        service,
        drain,
        dir,
        state,
        server,
    }
}

fn row(id: u64, target: &str, headers: Vec<(String, String)>, part: [u8; 32]) -> RequestRow {
    RequestRow {
        id,
        requester: crate::chain::PROGRAM.into(),
        request: Asked::Http {
            service: SERVICE.into(),
            head: Head {
                method: Method::Post,
                target: target.into(),
                headers,
            },
            body: vec![BlobId::Sha256(part)],
        },
        delivery: Delivery::Whole,
        node: Vec::new(),
        made: 1,
        expiry: 1,
    }
}

impl Rig {
    fn asked(&self, id: u64, target: &str, body: &Value, every: Option<u64>) -> Request {
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        if let Some(every) = every {
            headers.push((crate::chain::EVERY.to_owned(), every.to_string()));
        }
        let part = [id as u8; 32];
        let body = body.to_string().into_bytes();
        let mut chain = self.fake.chain();
        chain
            .rows
            .insert(id, row(id, target, headers.clone(), part));
        chain.senders.insert(id, AGENT);
        chain.parts.insert(part, body.clone());
        headers.extend([
            ("ducktape-chain".to_owned(), CHAIN.to_owned()),
            ("ducktape-program".to_owned(), "harness".to_owned()),
            ("ducktape-request".to_owned(), id.to_string()),
        ]);
        Request {
            method: "POST".into(),
            target: target.into(),
            headers,
            body,
        }
    }

    fn sent(&self, request: &Request) -> BufReader<TcpStream> {
        let mut stream = TcpStream::connect(self.address).unwrap();
        let mut head = format!("{} {} HTTP/1.1\r\n", request.method, request.target);
        for (name, value) in &request.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!("content-length: {}\r\n\r\n", request.body.len()));
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&request.body).unwrap();
        BufReader::new(stream)
    }

    fn whole(&self, request: &Request) -> (u16, String, Vec<u8>) {
        let mut answer = self.sent(request);
        let (status, media) = head(&mut answer);
        (status, media, read_chunked(&mut answer).unwrap())
    }

    fn json(&self, id: u64, target: &str, body: Value) -> (u16, Value) {
        let (status, media, bytes) = self.whole(&self.asked(id, target, &body, None));
        assert_eq!(
            media,
            "application/json",
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    fn text(&self, id: u64, target: &str, body: Value) -> String {
        let (status, media, bytes) = self.whole(&self.asked(id, target, &body, None));
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(
            (status, media.as_str()),
            (200, "text/plain; charset=utf-8"),
            "{text}"
        );
        text
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).display().to_string()
    }

    fn restarted(&self) -> Service {
        let node = Node::new(Box::new(Arc::clone(&self.fake)), expect());
        let tools = crate::fence::Tools::open_in_the_tests(self.dir.path().to_owned());
        let taken = Some(self.state.path().join("taken"));
        Service::new(node, tools, Pace::Heard, taken).unwrap()
    }

    fn asked_of(&self) -> Vec<String> {
        std::mem::take(&mut self.fake.chain().asked)
    }
}

fn head(answer: &mut BufReader<TcpStream>) -> (u16, String) {
    let mut line = String::new();
    answer.read_line(&mut line).unwrap();
    let status = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    let mut media = String::new();
    loop {
        let mut line = String::new();
        answer.read_line(&mut line).unwrap();
        let line = line.trim_end();
        if line.is_empty() {
            return (status, media);
        }
        if let Some(value) = line.strip_prefix("content-type: ") {
            media = value.to_owned();
        }
    }
}

struct Events {
    answer: BufReader<TcpStream>,
    splitter: Splitter,
    heard: std::collections::VecDeque<(String, Value)>,
}

impl Events {
    fn of(mut answer: BufReader<TcpStream>) -> Events {
        assert_eq!(head(&mut answer), (200, "text/event-stream".to_owned()));
        Events {
            answer,
            splitter: Splitter::default(),
            heard: Default::default(),
        }
    }

    fn next(&mut self) -> Option<(String, Value)> {
        while self.heard.is_empty() {
            let chunk = read_chunk(&mut self.answer).unwrap()?;
            for event in self.splitter.push(&chunk) {
                let text = String::from_utf8(event).unwrap();
                let name = text.lines().find_map(|line| line.strip_prefix("event: "));
                let data = text.lines().find_map(|line| line.strip_prefix("data: "));
                let data = serde_json::from_str(data.unwrap()).unwrap();
                self.heard.push_back((name.unwrap().to_owned(), data));
            }
        }
        self.heard.pop_front()
    }
}

fn fifo(path: &Path) {
    let named = CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(named.as_ptr(), 0o600) }, 0);
}

fn gone(pid: u64) -> bool {
    let probed = unsafe { libc::kill(pid as libc::pid_t, 0) };
    probed == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
}

#[test]
fn write_read_edit_grep_and_glob_act_on_the_computer_after_the_chain_check() {
    let rig = rig();
    let file = rig.path("notes/a.txt");
    let (status, wrote) = rig.json(
        1,
        "/v1/write",
        json!({ "path": file, "content": "one\ntwo\ntwo\n" }),
    );
    assert_eq!((status, wrote), (200, json!({ "path": file, "size": 12 })));
    assert_eq!(
        rig.asked_of(),
        ["Request 1", "Sender 1", "blobs 1", "Request 1"]
    );
    let read = rig.text(2, "/v1/read", json!({ "path": "notes/a.txt" }));
    assert_eq!(read, "     1\tone\n     2\ttwo\n     3\ttwo\n");
    let read = rig.text(
        3,
        "/v1/read",
        json!({ "path": file, "offset": 2, "limit": 1 }),
    );
    assert_eq!(read, "     2\ttwo\n");
    let (status, refused) = rig.json(
        4,
        "/v1/edit",
        json!({ "path": file, "old": "two", "new": "2" }),
    );
    assert_eq!(status, 409, "{refused}");
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("occurs 2 times"),
        "{refused}"
    );
    let (status, edited) = rig.json(
        5,
        "/v1/edit",
        json!({ "path": file, "old": "one", "new": "1" }),
    );
    assert_eq!(
        (status, edited),
        (200, json!({ "path": file, "replaced": 1 }))
    );
    let (status, edited) = rig.json(
        6,
        "/v1/edit",
        json!({ "path": file, "old": "two", "new": "2", "all": true }),
    );
    assert_eq!(
        (status, edited),
        (200, json!({ "path": file, "replaced": 2 }))
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "1\n2\n2\n");
    let (status, missing) = rig.json(7, "/v1/read", json!({ "path": "nope" }));
    assert_eq!(status, 404, "{missing}");
    let found = rig.text(
        8,
        "/v1/grep",
        json!({ "pattern": "^2$", "output_mode": "content" }),
    );
    assert_eq!(found, format!("{file}:2:2\n{file}:3:2\n"));
    let listed = rig.text(9, "/v1/grep", json!({ "pattern": "1" }));
    assert_eq!(listed, format!("{file}\n"));
    let globbed = rig.text(10, "/v1/glob", json!({ "pattern": "**/*.txt" }));
    assert_eq!(globbed, file);
    let none = rig.text(11, "/v1/glob", json!({ "pattern": "*.rs" }));
    assert_eq!(none, "no files");
}

#[test]
fn an_image_answers_as_its_own_bytes() {
    let rig = rig();
    let png = [b"\x89PNG\r\n\x1a\n".to_vec(), vec![7; 24]].concat();
    fs::write(rig.path("shot.png"), &png).unwrap();
    let asked = rig.asked(1, "/v1/read", &json!({ "path": "shot.png" }), None);
    assert_eq!(rig.whole(&asked), (200, "image/png".to_owned(), png));
}

#[test]
fn a_call_another_account_sent_is_refused_and_runs_nothing() {
    let rig = rig();
    let file = rig.path("never");
    let asked = rig.asked(
        3,
        "/v1/write",
        &json!({ "path": file, "content": "x" }),
        None,
    );
    rig.fake.chain().senders.insert(3, 99);
    let (status, _, said) = rig.whole(&asked);
    let said: Value = serde_json::from_slice(&said).unwrap();
    assert_eq!(status, 403);
    assert_eq!(
        said["error"],
        "request 3 was sent by account 99; this computer works for the active agents account 7 manages and named: 41"
    );
    assert!(!Path::new(&file).exists());
}

#[test]
fn an_agent_moved_to_the_founder_but_never_named_is_refused_and_runs_nothing() {
    let rig = rig();
    let file = rig.path("never");
    let asked = rig.asked(
        4,
        "/v1/write",
        &json!({ "path": file, "content": "x" }),
        None,
    );
    rig.fake.chain().senders.insert(4, MOVED_IN);
    let (status, _, said) = rig.whole(&asked);
    let said: Value = serde_json::from_slice(&said).unwrap();
    assert_eq!(status, 403);
    assert_eq!(
        said["error"],
        "request 4 was sent by account 42; this computer works for the active agents account 7 manages and named: 41"
    );
    assert!(!Path::new(&file).exists());
}

#[test]
fn a_request_taken_before_a_restart_does_not_run_again() {
    let rig = rig();
    let checked = |id| Checked {
        id,
        every: None,
        node: Vec::new(),
    };
    assert!(rig.service.claim(&checked(16)).unwrap().is_none());
    let restarted = rig.restarted();
    let Err(refused) = restarted.claim(&checked(16)) else {
        panic!("request 16 ran again after the restart");
    };
    assert_eq!(
        (refused.status, refused.error.as_str()),
        (
            409,
            "request 16 was taken before this node restarted, so it does not run again"
        )
    );
    assert!(restarted.claim(&checked(17)).unwrap().is_none());
    let taken = fs::read_to_string(rig.state.path().join("taken")).unwrap();
    assert_eq!(taken, "16\n17\n");
    restarted.ready(17, Outcome::Whole(Whole::text("done".into())));
    let round = restarted.sweep_round_for(&[]).unwrap();
    restarted.drop_closed(&[], round, &BTreeSet::new());
    let taken = fs::read_to_string(rig.state.path().join("taken")).unwrap();
    assert_eq!(taken, "");
}

#[test]
fn a_body_that_is_not_the_requests_is_refused() {
    let rig = rig();
    let file = rig.path("never");
    let mut asked = rig.asked(
        4,
        "/v1/write",
        &json!({ "path": file, "content": "x" }),
        None,
    );
    asked.body = json!({ "path": file, "content": "forged" })
        .to_string()
        .into_bytes();
    let (status, _, said) = rig.whole(&asked);
    let said: Value = serde_json::from_slice(&said).unwrap();
    assert_eq!(
        (status, &said["error"]),
        (403, &json!("the call's body is not request 4's"))
    );
    assert!(!Path::new(&file).exists());
}

#[test]
fn a_request_egress_no_longer_holds_is_refused() {
    let rig = rig();
    let asked = rig.asked(5, "/v1/read", &json!({ "path": "x" }), None);
    rig.fake.chain().rows.remove(&5);
    let (status, _, said) = rig.whole(&asked);
    let said: Value = serde_json::from_slice(&said).unwrap();
    assert_eq!(
        (status, &said["error"]),
        (403, &json!("request 5 is not open on testpond-1"))
    );
}

#[test]
fn a_node_whose_egress_answers_no_sender_is_named_and_runs_nothing() {
    let rig = rig();
    let file = rig.path("never");
    let asked = rig.asked(
        6,
        "/v1/write",
        &json!({ "path": file, "content": "x" }),
        None,
    );
    rig.fake.chain().no_sender = true;
    let (status, _, said) = rig.whole(&asked);
    let said: Value = serde_json::from_slice(&said).unwrap();
    assert_eq!(status, 503);
    let error = said["error"].as_str().unwrap();
    assert!(error.contains("answers no Sender query"), "{error}");
    assert!(!Path::new(&file).exists());
}

#[test]
fn a_streamed_command_beats_until_it_ends_and_a_repeat_runs_it_once() {
    for delivery in [
        Delivery::Whole,
        Delivery::Events { deliver: vec![] },
        Delivery::Batches { deliver: vec![] },
    ] {
        let rig = rig();
        let gate = rig.dir.path().join("gate");
        fifo(&gate);
        let command = format!("echo ran >> {}; cat {}", rig.path("count"), gate.display());
        let asked = rig.asked(7, "/v1/bash", &json!({ "command": command }), Some(20));
        rig.fake.chain().rows.get_mut(&7).unwrap().delivery = delivery;
        let mut first = Events::of(rig.sent(&asked));
        let mut again = Events::of(rig.sent(&asked));
        rig.service.runs.beat();
        assert_eq!(first.next(), Some(("alive".into(), json!({ "id": 7 }))));
        assert_eq!(again.next(), Some(("alive".into(), json!({ "id": 7 }))));
        fs::write(&gate, "done\n").unwrap();
        let ended = json!({ "id": 7, "exit_code": 0, "stdout": "done\n", "stderr": "" });
        for events in [&mut first, &mut again] {
            assert_eq!(events.next(), Some(("ended".into(), ended.clone())));
            assert_eq!(events.next(), None);
        }
        assert_eq!(fs::read_to_string(rig.path("count")).unwrap(), "ran\n");
        rig.fake.chain().rows.remove(&7);
        let mut closed = Events::of(rig.sent(&asked));
        let refused = json!({ "status": 403, "error": "request 7 is not open on testpond-1" });
        assert_eq!(closed.next(), Some(("refused".into(), refused)));
    }
}

#[test]
fn stop_kills_a_background_command_and_reaps_it() {
    let rig = rig();
    let gate = rig.dir.path().join("held");
    fifo(&gate);
    let command = format!("echo started; cat {}", gate.display());
    let (status, started) = rig.json(
        8,
        "/v1/bash",
        json!({ "command": command, "background": true }),
    );
    assert_eq!(status, 200, "{started}");
    assert_eq!(started["id"], 8);
    let pid = started["pid"].as_u64().unwrap();
    let held = fs::OpenOptions::new().write(true).open(&gate).unwrap();
    assert!(!gone(pid));
    let (status, stopped) = rig.json(9, "/v1/stop", json!({ "id": 8 }));
    drop(held);
    assert_eq!(status, 200, "{stopped}");
    let killed = json!({ "id": 8, "stopped": true, "exit_code": null, "signal": libc::SIGKILL });
    assert_eq!(stopped, killed);
    assert!(gone(pid));
    let log = started["log"].as_str().unwrap();
    assert_eq!(fs::read_to_string(log).unwrap(), "started\n");
    let (status, unknown) = rig.json(10, "/v1/stop", json!({ "id": 99 }));
    assert_eq!(
        (status, &unknown["error"]),
        (404, &json!("no command 99 on this computer"))
    );
}

#[test]
fn stopping_kills_every_command_then_the_port_closes() {
    let rig = rig();
    let gate = rig.dir.path().join("held");
    fifo(&gate);
    let command = format!("cat {}", gate.display());
    let (_, started) = rig.json(
        1,
        "/v1/bash",
        json!({ "command": command, "background": true }),
    );
    let pid = started["pid"].as_u64().unwrap();
    let (stopping, draining) = (Arc::clone(&rig.service), rig.drain.clone());
    stopping.stop(&draining);
    rig.server.join().unwrap();
    assert!(gone(pid));
    let open = rig.drain.open();
    let closed = (open.stopping, open.accepting, open.connections.len());
    assert_eq!(closed, (true, false, 0));
}

#[test]
fn a_replay_while_the_request_is_open_answers_what_it_answered_and_runs_nothing() {
    let rig = rig();
    let command = format!("echo ran >> {}; echo once", rig.path("count"));
    let asked = rig.asked(12, "/v1/bash", &json!({ "command": command }), None);
    let first = rig.whole(&asked);
    assert_eq!(first.0, 200, "{}", String::from_utf8_lossy(&first.2));
    let replayed = rig.whole(&asked);
    assert_eq!(fs::read_to_string(rig.path("count")).unwrap(), "ran\n");
    assert_eq!(replayed, first);
    rig.asked_of();
    rig.fake.chain().rows.remove(&12);
    let read = rig.text(13, "/v1/read", json!({ "path": "count" }));
    assert_eq!(read, "     1\tran\n");
    let asked_of_the_node = rig.asked_of();
    assert_eq!(
        asked_of_the_node,
        [
            "Request 13",
            "Sender 13",
            "blobs 1",
            "Assigned",
            "Request 13"
        ]
    );
    let kept: Vec<u64> = rig.service.calls().kept.keys().copied().collect();
    assert_eq!(kept, [13]);
    let (status, _, said) = rig.whole(&asked);
    let said: Value = serde_json::from_slice(&said).unwrap();
    assert_eq!(
        (status, &said["error"]),
        (403, &json!("request 12 is not open on testpond-1"))
    );
}

#[test]
fn a_sweep_lets_go_only_of_answers_claimed_before_its_read_began() {
    let rig = rig();
    let node: Vec<u8> = Vec::new();
    let checked = |id| Checked {
        id,
        every: None,
        node: Vec::new(),
    };
    let answered = || Outcome::Whole(Whole::text("done".into()));
    assert!(rig.service.claim(&checked(19)).unwrap().is_none());
    assert!(rig.service.claim(&checked(20)).unwrap().is_none());
    rig.service.ready(20, answered());
    let round = rig.service.sweep_round_for(&node).unwrap();
    assert!(rig.service.claim(&checked(21)).unwrap().is_none());
    rig.service.ready(21, answered());
    rig.service.drop_closed(&node, round, &BTreeSet::new());
    let kept: Vec<u64> = rig.service.calls().kept.keys().copied().collect();
    assert_eq!(kept, [19, 21]);
}

#[test]
fn a_copy_checked_before_its_request_closed_and_claimed_after_a_sweep_runs_nothing() {
    let rig = rig();
    let command = format!("echo ran >> {}", rig.path("count"));
    let asked = rig.asked(14, "/v1/bash", &json!({ "command": command }), None);
    let (status, _, said) = rig.whole(&asked);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&said));
    let copy = rig.service.node.check(&asked).unwrap();
    rig.fake.chain().rows.remove(&14);
    rig.text(15, "/v1/read", json!({ "path": "count" }));
    let kept: Vec<u64> = rig.service.calls().kept.keys().copied().collect();
    assert_eq!(kept, [15]);
    let mut out = Vec::new();
    rig.service.answer_checked(&asked, copy, &mut out).unwrap();
    let out = String::from_utf8_lossy(&out);
    assert_eq!(
        fs::read_to_string(rig.path("count")).unwrap(),
        "ran\n",
        "{out}"
    );
    assert!(out.starts_with("HTTP/1.1 403 "), "{out}");
    assert!(
        out.contains("request 14 is not open on testpond-1"),
        "{out}"
    );
    let kept: Vec<u64> = rig.service.calls().kept.keys().copied().collect();
    assert_eq!(kept, [15]);
}
