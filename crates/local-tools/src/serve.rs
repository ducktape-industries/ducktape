//! Each call: the chain check, then its route, run once per request id and only while egress holds it
//! open; a repeat gets the answer kept for it until a later call reads the request closed. A `bash`
//! with `every` streams `alive` beats until `ended`; a refused call with `every` hears `refused`.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, BufReader, BufWriter, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::chain::{Checked, EVERY, Node};
use crate::fence::Tools;
use crate::http::{self, write_chunk, write_end, write_head, write_whole};
use crate::runs::{Pace, Run, Runs, Waited};
use crate::{files, search};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub status: u16,
    pub error: String,
}

#[derive(Clone, Debug)]
pub struct Whole {
    pub status: u16,
    pub media: String,
    pub body: Vec<u8>,
}

impl Whole {
    pub fn text(text: String) -> Whole {
        Whole::bytes("text/plain; charset=utf-8", text.into_bytes())
    }

    pub fn bytes(media: &str, body: Vec<u8>) -> Whole {
        Whole {
            status: 200,
            media: media.to_owned(),
            body,
        }
    }

    pub fn json(value: &Value) -> Whole {
        Whole::bytes("application/json", value.to_string().into_bytes())
    }

    pub fn refused(refused: &Refused) -> Whole {
        Whole {
            status: refused.status,
            ..Whole::json(&json!({ "error": refused.error }))
        }
    }

    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[derive(Clone)]
enum Outcome {
    Whole(Whole),
    Stream(Arc<Run>),
}

enum Call {
    Pending,
    Ready(Outcome),
}

struct Kept {
    call: Call,
    node: Vec<u8>,
    claimed_in_sweep_round: u64,
}

#[derive(Default)]
struct Calls {
    kept: BTreeMap<u64, Kept>,
    sweep_round: u64,
    file: Option<PathBuf>,
    before: BTreeSet<u64>,
}

impl Calls {
    fn keep(&self) -> io::Result<()> {
        let Some(file) = &self.file else {
            return Ok(());
        };
        let ids: BTreeSet<u64> = self.kept.keys().chain(&self.before).copied().collect();
        let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
        let fresh = file.with_extension("new");
        fs::write(&fresh, text)?;
        fs::rename(fresh, file)
    }
}

fn taken_before(file: &Path) -> io::Result<BTreeSet<u64>> {
    let text = match fs::read_to_string(file) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error),
    };
    let id = |line: &str| {
        line.parse::<u64>().map_err(|error| {
            let said = format!("{}: {line:?} is no request id: {error}", file.display());
            io::Error::new(io::ErrorKind::InvalidData, said)
        })
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(id)
        .collect()
}

pub struct Service {
    node: Node,
    tools: Tools,
    pub runs: Runs,
    pace: Pace,
    calls: Mutex<Calls>,
    readied: Condvar,
}

fn event(name: &str, data: &Value) -> String {
    format!("event: {name}\ndata: {data}\n\n")
}

fn streamed_head(out: &mut impl Write) -> io::Result<()> {
    let headers = [
        ("content-type".to_owned(), "text/event-stream".to_owned()),
        ("cache-control".to_owned(), "no-cache".to_owned()),
    ];
    write_head(out, 200, &headers)
}

fn write_answer(out: &mut impl Write, whole: &Whole, streamed: bool) -> io::Result<()> {
    if !streamed {
        let headers = [("content-type".to_owned(), whole.media.clone())];
        return write_whole(out, whole.status, &headers, &whole.body);
    }
    let said = match whole.ok() {
        true => {
            let body = serde_json::from_slice(&whole.body);
            let body = body.unwrap_or_else(|_| json!(String::from_utf8_lossy(&whole.body)));
            event("ended", &body)
        }
        false => {
            let body: Value = serde_json::from_slice(&whole.body).unwrap_or(Value::Null);
            let error = body.get("error").cloned().unwrap_or(Value::Null);
            event(
                "refused",
                &json!({ "status": whole.status, "error": error }),
            )
        }
    };
    streamed_head(out)?;
    write_chunk(out, said.as_bytes())?;
    write_end(out)
}

fn args<T: DeserializeOwned>(body: &[u8]) -> Result<T, Refused> {
    serde_json::from_slice(body).map_err(|error| Refused {
        status: 400,
        error: format!("the body does not read: {error}"),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashArgs {
    command: String,
    background: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopArgs {
    id: u64,
}

impl Service {
    pub fn new(
        node: Node,
        tools: Tools,
        pace: Pace,
        taken: Option<PathBuf>,
    ) -> io::Result<Service> {
        let before = match &taken {
            Some(file) => taken_before(file)?,
            None => BTreeSet::new(),
        };
        let calls = Calls {
            file: taken,
            before,
            ..Calls::default()
        };
        Ok(Service {
            node,
            tools,
            runs: Runs::default(),
            pace,
            calls: Mutex::new(calls),
            readied: Condvar::new(),
        })
    }

    pub fn stop(&self, drain: &Drain) {
        self.runs.stop_all();
        drain.stop();
    }

    fn calls(&self) -> MutexGuard<'_, Calls> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn claim(&self, checked: &Checked) -> Result<Option<Outcome>, Refused> {
        let id = checked.id;
        let mut calls = self.calls();
        let round = calls.sweep_round;
        if !calls.kept.contains_key(&id) {
            if calls.before.contains(&id) {
                return Err(Refused {
                    status: 409,
                    error: format!(
                        "request {id} was taken before this node restarted, so it does not run again"
                    ),
                });
            }
            let kept = Kept {
                call: Call::Pending,
                node: checked.node.clone(),
                claimed_in_sweep_round: round,
            };
            calls.kept.insert(id, kept);
            if let Err(error) = calls.keep() {
                calls.kept.remove(&id);
                return Err(Refused {
                    status: 503,
                    error: format!(
                        "request {id} did not run: that it was taken could not be kept: {error}"
                    ),
                });
            }
            return Ok(None);
        }
        let pending = |calls: &mut Calls| {
            let call = calls.kept.get(&id).map(|kept| &kept.call);
            matches!(call, Some(Call::Pending))
        };
        let calls = self
            .readied
            .wait_while(calls, pending)
            .unwrap_or_else(PoisonError::into_inner);
        match calls.kept.get(&id).map(|kept| &kept.call) {
            Some(Call::Ready(outcome)) => Ok(Some(outcome.clone())),
            _ => Err(Refused {
                status: 403,
                error: format!(
                    "request {id} did not run: the call that claimed it read it no longer open, or could not read it"
                ),
            }),
        }
    }

    fn ready(&self, id: u64, outcome: Outcome) {
        if let Some(kept) = self.calls().kept.get_mut(&id) {
            kept.call = Call::Ready(outcome);
        }
        self.readied.notify_all();
    }

    fn unclaim(&self, id: u64) {
        let mut calls = self.calls();
        calls.kept.remove(&id);
        if let Err(error) = calls.keep() {
            eprintln!("local-harness could not keep that request {id} was let go: {error}");
        }
        drop(calls);
        self.readied.notify_all();
    }

    fn sweep_round_for(&self, node: &[u8]) -> Option<u64> {
        let mut calls = self.calls();
        let answered_on_this_node = |kept: &Kept| {
            let answered = matches!(kept.call, Call::Ready(_));
            answered && kept.node == node
        };
        if !calls.kept.values().any(answered_on_this_node) {
            return None;
        }
        let round = calls.sweep_round;
        calls.sweep_round += 1;
        Some(round)
    }

    fn drop_closed(&self, node: &[u8], round: u64, open: &BTreeSet<u64>) {
        let mut calls = self.calls();
        calls.kept.retain(|id, kept| {
            let is_answered = matches!(kept.call, Call::Ready(_));
            let claimed_before_the_read = kept.claimed_in_sweep_round <= round;
            let closed = kept.node == node && !open.contains(id);
            !(is_answered && claimed_before_the_read && closed)
        });
        calls.before.retain(|id| open.contains(id));
        if let Err(error) = calls.keep() {
            eprintln!("local-harness could not keep which requests it took: {error}");
        }
    }

    fn sweep_closed(&self, node: &[u8]) {
        let Some(round) = self.sweep_round_for(node) else {
            return;
        };
        match self.node.open_on(node) {
            Ok(open) => self.drop_closed(node, round, &open),
            Err(refused) => eprintln!("local-harness keeps its answers for now: {}", refused.error),
        }
    }

    fn bash(&self, checked: &Checked, args: BashArgs) -> Result<Outcome, Refused> {
        let background = args.background.unwrap_or(false);
        let shell = self.tools.command("bash");
        let started = self.runs.start(
            checked.id,
            shell,
            &args.command,
            self.tools.logs(),
            background,
        );
        let run = started.map_err(|error| Refused {
            status: 500,
            error: format!("bash could not start: {error}"),
        })?;
        if background {
            let said = json!({ "id": run.id, "pid": run.pid, "log": run.log });
            return Ok(Outcome::Whole(Whole::json(&said)));
        }
        match checked.every {
            Some(_) => Ok(Outcome::Stream(run)),
            None => Ok(Outcome::Whole(Whole::json(&run.wait().said(run.id)))),
        }
    }

    fn routed(&self, request: &http::Request, checked: &Checked) -> Result<Outcome, Refused> {
        let (id, body) = (checked.id, &request.body);
        let whole = match (request.method.as_str(), request.path()) {
            ("POST", "/v1/bash") => return self.bash(checked, args(body)?),
            ("POST", "/v1/stop") => {
                let StopArgs { id } = args(body)?;
                let stopped = self.runs.stop(id).ok_or_else(|| Refused {
                    status: 404,
                    error: format!("no command {id} on this computer"),
                })?;
                Whole::json(&stopped)
            }
            ("POST", route) => self.tools.call(route, body, id)?,
            (method, path) => {
                return Err(Refused {
                    status: 404,
                    error: format!("nothing answers {method} {path}"),
                });
            }
        };
        Ok(Outcome::Whole(whole))
    }

    fn stream(&self, out: &mut impl Write, run: &Run, every: u64) -> io::Result<()> {
        streamed_head(out)?;
        let every = Duration::from_secs(every);
        let mut seen = 0;
        loop {
            match run.next(self.pace, every, &mut seen) {
                Waited::Beat => {
                    let alive = event("alive", &json!({ "id": run.id }));
                    write_chunk(out, alive.as_bytes())?;
                }
                Waited::Ended(ended) => {
                    write_chunk(out, event("ended", &ended.said(run.id)).as_bytes())?;
                    return write_end(out);
                }
            }
        }
    }

    pub fn answer(&self, request: &http::Request, out: &mut impl Write) -> io::Result<()> {
        match self.node.check(request) {
            Ok(checked) => self.answer_checked(request, checked, out),
            Err(refused) => {
                let streamed = request.header(EVERY).is_some();
                write_answer(out, &Whole::refused(&refused), streamed)
            }
        }
    }

    fn answer_checked(
        &self,
        request: &http::Request,
        checked: Checked,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let streamed = request.header(EVERY).is_some();
        let claimed = self.claim(&checked);
        self.sweep_closed(&checked.node);
        let outcome = match claimed {
            Ok(Some(outcome)) => outcome,
            Ok(None) => {
                if let Err(refused) = self.node.still_open(checked.id) {
                    self.unclaim(checked.id);
                    return write_answer(out, &Whole::refused(&refused), streamed);
                }
                let outcome = self
                    .routed(request, &checked)
                    .unwrap_or_else(|refused| Outcome::Whole(Whole::refused(&refused)));
                self.ready(checked.id, outcome.clone());
                outcome
            }
            Err(refused) => return write_answer(out, &Whole::refused(&refused), streamed),
        };
        match (&outcome, checked.every) {
            (Outcome::Stream(run), Some(every)) => self.stream(out, run, every),
            (Outcome::Stream(run), None) => {
                let said = Whole::json(&run.wait().said(run.id));
                write_answer(out, &said, false)
            }
            (Outcome::Whole(whole), every) => write_answer(out, whole, every.is_some()),
        }
    }
}

struct Held {
    stream: TcpStream,
    busy: bool,
}

#[derive(Default)]
struct Open {
    address: Option<SocketAddr>,
    accepting: bool,
    stopping: bool,
    next: u64,
    connections: BTreeMap<u64, Held>,
}

#[derive(Clone, Default)]
pub struct Drain(Arc<(Mutex<Open>, Condvar)>);

pub struct Joined {
    drain: Drain,
    id: u64,
}

impl Joined {
    fn busy(&self, busy: bool) -> bool {
        let mut open = self.drain.open();
        if let Some(held) = open.connections.get_mut(&self.id) {
            held.busy = busy;
        }
        open.stopping
    }
}

impl Drop for Joined {
    fn drop(&mut self) {
        self.drain.open().connections.remove(&self.id);
        self.drain.changed();
    }
}

fn reachable(mut address: SocketAddr) -> SocketAddr {
    let loopback = match address.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    if address.ip().is_unspecified() {
        address.set_ip(loopback);
    }
    address
}

impl Drain {
    fn open(&self) -> MutexGuard<'_, Open> {
        self.0.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn changed(&self) {
        self.0.1.notify_all();
    }

    fn wait(&self, pending: impl FnMut(&mut Open) -> bool) {
        let open = self.open();
        drop(self.0.1.wait_while(open, pending));
    }

    fn opened(&self, address: Option<SocketAddr>) -> bool {
        let mut open = self.open();
        open.address = address.map(reachable);
        open.accepting = !open.stopping;
        open.accepting
    }

    fn closed(&self) {
        self.open().accepting = false;
        self.changed();
        self.wait(|open| !open.connections.is_empty());
    }

    fn joined(&self, stream: &TcpStream) -> Option<Joined> {
        let held = stream.try_clone().ok()?;
        let mut open = self.open();
        if open.stopping {
            return None;
        }
        let id = open.next;
        open.next += 1;
        let held = Held {
            stream: held,
            busy: false,
        };
        open.connections.insert(id, held);
        let drain = self.clone();
        Some(Joined { drain, id })
    }

    pub fn stop(&self) {
        let waking = {
            let mut open = self.open();
            open.stopping = true;
            let idle = open.connections.values().filter(|held| !held.busy);
            for held in idle {
                let _ = held.stream.shutdown(Shutdown::Both);
            }
            open.address.filter(|_| open.accepting)
        };
        if let Some(address) = waking {
            let _ = TcpStream::connect(address);
        }
        self.wait(|open| open.accepting);
    }
}

pub fn serve(listener: TcpListener, service: Arc<Service>, drain: &Drain) {
    if drain.opened(listener.local_addr().ok()) {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let Some(joined) = drain.joined(&stream) else {
                break;
            };
            let service = Arc::clone(&service);
            thread::spawn(move || connection(stream, &service, &joined));
        }
    }
    drop(listener);
    drain.closed();
}

fn connection(stream: TcpStream, service: &Service, joined: &Joined) {
    let Ok(read_end) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_end);
    let mut out = BufWriter::new(stream);
    loop {
        let request = match http::read_request(&mut reader) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(error) => {
                let refused = Refused {
                    status: 400,
                    error: format!("{error:#}"),
                };
                let _ = write_answer(&mut out, &Whole::refused(&refused), false);
                return;
            }
        };
        if joined.busy(true) {
            return;
        }
        if service.answer(&request, &mut out).is_err() {
            return;
        }
        let stopping = joined.busy(false);
        let close = request.header("connection");
        if stopping || close.is_some_and(|value| value.eq_ignore_ascii_case("close")) {
            return;
        }
    }
}

pub fn tool(dir: &Path, route: &str, body: &[u8], id: u64) -> Result<Whole, Refused> {
    match route {
        "/v1/read" => files::read(dir, args(body)?, id),
        "/v1/write" => files::write(dir, args(body)?, id),
        "/v1/edit" => files::edit(dir, args(body)?, id),
        "/v1/grep" => search::grep(dir, args(body)?),
        "/v1/glob" => search::glob(dir, args(body)?),
        other => Err(Refused {
            status: 404,
            error: format!("nothing answers POST {other}"),
        }),
    }
}

#[cfg(test)]
mod tests;
