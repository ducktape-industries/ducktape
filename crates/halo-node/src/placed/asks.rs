//! A kept command's asks, both ends: `ducktape` in the command writes an ask into its asks folder,
//! wakes the halo through the folder's FIFO and waits on a FIFO of its own until the command ends;
//! the halo answers the whole asks there, first asked first, and takes a file one copied in as a blob.
mod left;
#[cfg(test)]
mod tests;

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Read as _, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;

use abi::role::halo::{ApprovedAsk, AskedPut};
use abi::{Refusal, reason};
use node_client::Upload;
use rustix::fs::FlockOperation;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::net::unix::pipe;

use crate::verb::NoVerb;

use super::compute::Talk;
use super::compute::keep::{self, Image, Within};
use super::process::BLOBS;
pub(crate) use left::{End, OfHalo, earlier, logged};

pub const NAME: &str = "ducktape";
const LENT: [&str; 2] = [NAME, "git-remote-duck"];
const ENV: &str = "DUCKTAPE_WORKSPACE";
const WAKE: &str = "asks";
const ASK: &str = "ask";
const ANSWER: &str = "answer";
const PUT: &str = "put";
const WRITING: &str = "new";
const FOLDER: &str = "asks";
const SEAL: &str = "seal";
const RELAY: &str = "relay";
const RUNNING: &str = "running";
const PLACE_DIGITS: usize = 16;
const USAGE: &str = "ducktape call <program> <op as JSON> | ducktape query <program> <query as JSON> | ducktape blob put <kind> <path> | ducktape seal <program> <node> [<for>] < <the value> | ducktape relay < <lines> | ducktape left | ducktape end <pid> [--now] | ducktape logs [<how many lines>]";
const LOG_LINES: usize = 200;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Answered(Value),
    Refused(String),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Carrying {
    Nothing,
    Asks,
}

pub(crate) struct Asking {
    at: PathBuf,
    image: Image,
}

/// One ask, by who answers it.
pub(crate) enum Heard {
    OfProgram(ApprovedAsk),
    OfHalo { ask: String, asked: OfHalo },
}

pub(crate) enum Hearing {
    Not,
    Heard(Asks),
    Unheard(String),
}

pub(crate) struct Asks {
    at: PathBuf,
    woken: tokio::sync::Mutex<pipe::Receiver>,
}

enum Asked {
    Call { program: String, op: Value },
    Query { program: String, query: Value },
    Put { kind: String, path: PathBuf },
    Line(String),
    OfHalo(OfHalo),
}

/// An ask its command has made and waits on.
struct Sent {
    at: PathBuf,
    token: String,
    waiting: Waiting,
}

struct Waiting(File);

enum Over {
    Answered(io::Result<Vec<u8>>),
    CommandEnded(io::Result<()>),
}

fn plain(token: &str) -> bool {
    let hex = token.bytes().all(|byte| byte.is_ascii_hexdigit());
    !token.is_empty() && hex
}

fn named(token: &str, end: &str) -> String {
    format!("{token}.{end}")
}

fn invalid(ask: &str) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, format!("{ask:?} names no ask"))
}

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

pub(super) fn fifo(path: &Path) -> io::Result<()> {
    let named = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: named is a NUL-terminated path that outlives the call.
    let made = unsafe { libc::mkfifo(named.as_ptr(), 0o600) };
    match made {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

pub(crate) fn folder_made(at: &Path) -> io::Result<()> {
    std::fs::create_dir(at)?;
    fifo(&at.join(WAKE))
}

pub(crate) fn heard_while_running(folder: &Path) -> io::Result<Option<File>> {
    let at = folder.join(FOLDER);
    if !at.is_dir() {
        return Ok(None);
    }
    let running = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(at.join(RUNNING))?;
    rustix::fs::flock(&running, FlockOperation::NonBlockingLockExclusive)?;
    Ok(Some(running))
}

impl Asking {
    pub(crate) fn made(root: &Path, folder: &Path) -> Result<Asking, String> {
        let at = folder.join(FOLDER);
        let image = keep::image_kept(root, folder)?;
        let linked = |name| std::os::unix::fs::symlink(&image.program, at.join(name));
        let made = folder_made(&at).and_then(|()| LENT.into_iter().try_for_each(linked));
        made.map_err(|error| format!("the command's asks folder was not made: {error}"))?;
        Ok(Asking { at, image })
    }

    pub(crate) fn at(&self) -> &Path {
        &self.at
    }

    pub(crate) fn told(&self, keeper: &mut std::process::Command) {
        keeper.envs(self.env());
    }

    pub(crate) fn env(&self) -> Vec<(String, std::ffi::OsString)> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let paths = std::iter::once(self.at.clone()).chain(std::env::split_paths(&path));
        let mut env = Vec::new();
        if let Ok(joined) = std::env::join_paths(paths) {
            env.push(("PATH".to_owned(), joined));
        }
        env.push((ENV.to_owned(), self.at.clone().into_os_string()));
        env
    }

    pub(crate) fn opened(&self, mut within: Within) -> Within {
        within.read.push(self.image.read.clone());
        within.write.push(self.at.clone());
        within
    }
}

pub(crate) fn hearing(at: Option<&Path>) -> Hearing {
    let Some(at) = at else {
        return Hearing::Not;
    };
    match Asks::opened(at) {
        Ok(asks) => Hearing::Heard(asks),
        Err(error) => Hearing::Unheard(format!("{} is not heard: {error}", at.display())),
    }
}

impl Hearing {
    pub(crate) async fn asked(&self, held: &[String]) -> Result<Heard, String> {
        match self {
            Hearing::Not => std::future::pending().await,
            Hearing::Heard(asks) => asks.next(held).await.map_err(|error| error.to_string()),
            Hearing::Unheard(why) => Err(why.clone()),
        }
    }

    pub(crate) fn at(&self, id: u64) -> Result<&Path, Refusal> {
        match self {
            Hearing::Not => Err(Refusal::new(
                reason::INVALID_INPUT,
                format!("command {id} takes no asks"),
            )),
            Hearing::Heard(asks) => Ok(&asks.at),
            Hearing::Unheard(why) => Err(failed(why.clone())),
        }
    }
}

impl Asks {
    fn opened(at: &Path) -> io::Result<Asks> {
        let wake = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(at.join(WAKE))?;
        Ok(Asks {
            at: at.to_owned(),
            woken: tokio::sync::Mutex::new(pipe::Receiver::from_file(wake)?),
        })
    }

    async fn next(&self, held: &[String]) -> io::Result<Heard> {
        let woken = self.woken.lock().await;
        loop {
            drained(&woken)?;
            let (at, held) = (self.at.clone(), held.to_vec());
            let found = tokio::task::spawn_blocking(move || pending(&at, &held)).await;
            let Some((ask, body)) = found.map_err(io::Error::other)?? else {
                woken.readable().await?;
                continue;
            };
            return Ok(match serde_json::from_slice(&body) {
                Ok(asked) => Heard::OfHalo { ask, asked },
                Err(_) => Heard::OfProgram(ApprovedAsk { ask, body }),
            });
        }
    }
}

pub(super) fn drained(woken: &pipe::Receiver) -> io::Result<()> {
    let mut wakes = [0; 512];
    loop {
        match woken.try_read(&mut wakes) {
            Ok(0) => return Ok(()),
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) => return Err(error),
        }
    }
}

fn pending(at: &Path, held: &[String]) -> io::Result<Option<(String, Vec<u8>)>> {
    let end = format!(".{ASK}");
    let mut tokens = Vec::new();
    for entry in std::fs::read_dir(at)? {
        let name = entry?.file_name();
        let token = name
            .to_str()
            .and_then(|name| name.strip_suffix(end.as_str()));
        let Some(token) = token.filter(|token| plain(token)) else {
            continue;
        };
        let is_held = held.iter().any(|held| held == token);
        if !is_held {
            tokens.push(token.to_owned());
        }
    }
    tokens.sort();
    for token in tokens {
        let ask = at.join(named(&token, ASK));
        match read_plain(&ask) {
            Ok(body) => return Ok(Some((token, body))),
            Err(_) => drop(std::fs::remove_file(&ask)),
        }
    }
    Ok(None)
}

fn read_plain(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let plain_file = file.metadata()?.is_file();
    if !plain_file {
        return Err(io::Error::other("an ask is a plain file"));
    }
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    Ok(body)
}

pub(crate) async fn answered_here(
    at: &Path,
    ask: &str,
    answer: Result<Value, String>,
) -> Result<(), Refusal> {
    let said = match answer {
        Ok(value) => Said::Answered(value),
        Err(why) => Said::Refused(why),
    };
    answered(at, ask, json!(said).to_string().as_bytes()).await
}

pub(crate) async fn answered(at: &Path, ask: &str, answer: &[u8]) -> Result<(), Refusal> {
    if !plain(ask) {
        return Err(invalid(ask));
    }
    let waiting = OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(at.join(named(ask, ANSWER)))
        .and_then(pipe::Sender::from_file);
    let said = match waiting {
        Ok(mut waiting) => framed(&mut waiting, answer).await.or_else(unheard),
        Err(error) => unheard(error),
    };
    forgotten(at, ask);
    said.map_err(|error| failed(format!("ask {ask} was not answered: {error}")))
}

fn unheard(error: io::Error) -> io::Result<()> {
    let never_opened = error.raw_os_error() == Some(libc::ENXIO);
    let closed_midway = error.kind() == io::ErrorKind::BrokenPipe;
    let wait_gone = error.kind() == io::ErrorKind::NotFound;
    match never_opened || closed_midway || wait_gone {
        true => Ok(()),
        false => Err(error),
    }
}

fn forgotten(at: &Path, ask: &str) {
    for end in [ASK, PUT] {
        let _ = std::fs::remove_file(at.join(named(ask, end)));
    }
}

async fn framed(waiting: &mut pipe::Sender, answer: &[u8]) -> io::Result<()> {
    let length = u64::try_from(answer.len()).map_err(io::Error::other)?;
    waiting.write_all(&length.to_le_bytes()).await?;
    waiting.write_all(answer).await
}

pub(crate) async fn put(
    talk: &Talk,
    at: &Path,
    ask: &str,
    kind: String,
    dir: &Path,
) -> Result<AskedPut, Refusal> {
    if !plain(ask) {
        return Err(invalid(ask));
    }
    let staged = at.join(named(ask, PUT));
    let into = dir
        .join(BLOBS)
        .join(format!("{}.{ask}", std::process::id()));
    let entry_kind = kind.clone();
    let taking = tokio::task::spawn_blocking(move || taken(&staged, &into, &entry_kind)).await;
    let (entry, size, path) =
        (taking.map_err(|error| failed(error.to_string()))?).map_err(failed)?;
    let (blob, len) = (entry.id, entry.len);
    let upload = Upload {
        kind,
        path: path.clone(),
    };
    let handed = super::compute::handed::Handed::default();
    let put = super::compute::out::put(talk, &[entry], &[upload], &handed).await;
    let _ = std::fs::remove_file(&path);
    let bundle = put.map_err(|unsaid| failed(unsaid.why()))?;
    Ok(AskedPut {
        bundle,
        blob,
        len,
        size,
    })
}

fn taken(
    staged: &Path,
    into: &Path,
    kind: &str,
) -> Result<(blob::contract::Entry, u64, PathBuf), String> {
    let said = |error: io::Error| format!("the file asked to be put was not taken: {error}");
    if let Some(parent) = into.parent() {
        std::fs::create_dir_all(parent).map_err(said)?;
    }
    let _ = std::fs::remove_file(into);
    std::fs::hard_link(staged, into).map_err(said)?;
    let kept = std::fs::symlink_metadata(into).map_err(said)?;
    let plain_file = kept.is_file();
    if !plain_file {
        let _ = std::fs::remove_file(into);
        return Err("the file asked to be put is not a plain file".to_owned());
    }
    let entry = blob::file_entry(kind, into).map_err(|refusal| {
        let _ = std::fs::remove_file(into);
        refusal.sentence
    })?;
    Ok((entry, kept.len(), into.to_owned()))
}

fn is_lent(called: &Path, asks: &Path) -> bool {
    [Path::new(NAME), asks.join(NAME).as_path()].contains(&called)
}

pub(crate) fn ducktape(_: NoVerb) -> Option<ExitCode> {
    let at = PathBuf::from(std::env::var_os(ENV)?);
    let called = PathBuf::from(std::env::args_os().next()?);
    if !is_lent(&called, &at) {
        return None;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let printed = |answer: String| println!("{answer}");
    let done = match args.split_first() {
        Some((verb, of)) if verb == SEAL => sealed(of, io::stdin().lock()).map(printed),
        Some((verb, [])) if verb == RELAY => relay(&at),
        _ => told(&at, &args).map(printed),
    };
    match done {
        Ok(()) => Some(ExitCode::SUCCESS),
        Err(why) => {
            eprintln!("{NAME}: {why}");
            Some(ExitCode::FAILURE)
        }
    }
}

fn sealed(words: &[String], value: impl io::Read) -> Result<String, String> {
    let (program, node, to) = match words {
        [program, node] => (program, node, None),
        [program, node, to] => (program, node, Some(to.as_str())),
        _ => return Err(USAGE.to_owned()),
    };
    let value = super::sealing::value_given(value)?;
    super::sealing::sealed_for(node, program, to, value).map(hex::encode)
}

pub(super) fn told(at: &Path, words: &[String]) -> Result<String, String> {
    let asked = Asked::read(words)?;
    asked_at(at, &asked).map(|answer| asked.printed(answer))
}

/// Its input's lines, each an ask of its own, for as long as the command runs, and their answers.
fn relay(at: &Path) -> Result<(), String> {
    let running = running(at)?;
    std::thread::spawn(move || {
        let _ = keep::gone(&running);
        std::process::exit(1)
    });
    relayed(at, io::stdin().lock(), |answer| {
        let _ = writeln!(io::stdout(), "{answer}");
    })
}

/// Each line is asked as it comes and none waits for the answer to one before it. An answer is told as
/// it comes, one that is null not at all.
fn relayed(at: &Path, lines: impl BufRead, told: impl Fn(Value) + Sync) -> Result<(), String> {
    std::thread::scope(|waiting| {
        for line in lines.lines() {
            let line = line.map_err(|error| format!("a line was not read: {error}"))?;
            if line.trim().is_empty() {
                continue;
            }
            let sent = sent(at, &Asked::Line(line))?;
            let told = &told;
            waiting.spawn(move || match sent.answer() {
                Ok(Value::Null) => {}
                Ok(answer) => told(answer),
                Err(why) => eprintln!("{NAME}: {why}"),
            });
        }
        Ok(())
    })
}

fn running(at: &Path) -> Result<File, String> {
    File::open(at.join(RUNNING))
        .map_err(|error| format!("the command's end cannot be waited on: {error}"))
}

fn asked_at(at: &Path, asked: &Asked) -> Result<Value, String> {
    let running = running(at)?;
    sent(at, asked)?.answer_while(running)
}

fn sent(at: &Path, asked: &Asked) -> Result<Sent, String> {
    let token = after_every_ask(at).map_err(|error| format!("the ask has no place: {error}"))?;
    let waiting = Waiting::opened(&at.join(named(&token, ANSWER)))
        .map_err(|error| format!("the answer cannot be waited on: {error}"))?;
    (asked.staged(at, &token)).map_err(|error| format!("the file was not copied in: {error}"))?;
    (written(at, &token, &asked.body()))
        .map_err(|error| format!("the ask was not written: {error}"))?;
    woke(at, &token).map_err(|error| format!("the halo was not woken: {error}"))?;
    Ok(Sent {
        at: at.to_owned(),
        token,
        waiting,
    })
}

fn after_every_ask(at: &Path) -> io::Result<String> {
    let mut last = 0;
    for entry in std::fs::read_dir(at)? {
        let name = entry?.file_name();
        let digits = name.to_str().and_then(|name| name.get(..PLACE_DIGITS));
        let place = digits.and_then(|digits| u64::from_str_radix(digits, 16).ok());
        last = last.max(place.unwrap_or_default());
    }
    let place = last.saturating_add(1);
    Ok(format!("{place:016x}{:016x}", rand::random::<u64>()))
}

impl Asked {
    fn read(args: &[String]) -> Result<Asked, String> {
        let words: Vec<&str> = args.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["call", program, op] => Ok(Asked::Call {
                program: (*program).to_owned(),
                op: json_of(op)?,
            }),
            ["query", program, query] => Ok(Asked::Query {
                program: (*program).to_owned(),
                query: json_of(query)?,
            }),
            ["blob", "put", kind, path] => Ok(Asked::Put {
                kind: (*kind).to_owned(),
                path: PathBuf::from(path),
            }),
            ["left"] => Ok(Asked::OfHalo(OfHalo::Left)),
            ["end", pid] => Ok(Asked::OfHalo(OfHalo::End(End {
                pid: pid_of(pid)?,
                now: false,
            }))),
            ["end", pid, "--now"] => Ok(Asked::OfHalo(OfHalo::End(End {
                pid: pid_of(pid)?,
                now: true,
            }))),
            ["logs"] => Ok(Asked::OfHalo(OfHalo::Logs { newest: LOG_LINES })),
            ["logs", newest] => Ok(Asked::OfHalo(OfHalo::Logs {
                newest: lines_of(newest)?,
            })),
            _ => Err(USAGE.to_owned()),
        }
    }

    /// A log is lines to read and search; every other answer is JSON.
    fn printed(&self, answer: Value) -> String {
        match (self, answer) {
            (Asked::OfHalo(OfHalo::Logs { .. }), Value::String(lines)) => lines,
            (_, answer) => answer.to_string(),
        }
    }

    fn body(&self) -> Value {
        match self {
            Asked::Call { program, op } => json!({ "call": { "program": program, "op": op } }),
            Asked::Query { program, query } => {
                json!({ "query": { "program": program, "query": query } })
            }
            Asked::Line(line) => json!({ "line": line }),
            Asked::Put { kind, .. } => json!({ "blob_put": { "kind": kind } }),
            Asked::OfHalo(asked) => json!(asked),
        }
    }

    fn staged(&self, at: &Path, token: &str) -> io::Result<()> {
        match self {
            Asked::Put { path, .. } => std::fs::copy(path, at.join(named(token, PUT))).map(drop),
            Asked::Call { .. } | Asked::Query { .. } | Asked::Line(_) | Asked::OfHalo(_) => Ok(()),
        }
    }
}

fn pid_of(text: &str) -> Result<u32, String> {
    text.parse()
        .map_err(|_| format!("{text:?} is no process id"))
}

fn lines_of(text: &str) -> Result<usize, String> {
    text.parse()
        .map_err(|_| format!("{text:?} is no number of lines"))
}

fn json_of(text: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|error| format!("{text} is not JSON: {error}"))
}

fn written(at: &Path, token: &str, body: &Value) -> io::Result<()> {
    let writing = at.join(format!("{token}.{ASK}.{WRITING}"));
    std::fs::write(&writing, body.to_string())?;
    std::fs::rename(writing, at.join(named(token, ASK)))
}

fn woke(at: &Path, token: &str) -> io::Result<()> {
    let mut wake = OpenOptions::new().write(true).open(at.join(WAKE))?;
    wake.write_all(format!("{token}\n").as_bytes())
}

impl Sent {
    fn answer(self) -> Result<Value, String> {
        let answer = self.waiting.answer().map_err(unread);
        over(&self.at, &self.token, answer)
    }

    fn answer_while(self, running: File) -> Result<Value, String> {
        let answer = self.waiting.answer_while(running);
        over(&self.at, &self.token, answer)
    }
}

fn over(at: &Path, token: &str, answer: Result<Vec<u8>, String>) -> Result<Value, String> {
    let _ = std::fs::remove_file(at.join(named(token, ANSWER)));
    if answer.is_err() {
        forgotten(at, token);
    }
    said(&answer?)
}

fn unread(error: io::Error) -> String {
    format!("the answer was not read: {error}")
}

impl Waiting {
    fn opened(path: &Path) -> io::Result<Waiting> {
        fifo(path)?;
        let waiting = OpenOptions::new().read(true).write(true).open(path)?;
        Ok(Waiting(waiting))
    }

    fn answer_while(self, running: File) -> Result<Vec<u8>, String> {
        let (over, heard) = mpsc::channel();
        let ended = over.clone();
        std::thread::spawn(move || over.send(Over::Answered(self.answer())));
        std::thread::spawn(move || ended.send(Over::CommandEnded(keep::gone(&running))));
        match heard.recv() {
            Ok(Over::Answered(answer)) => answer.map_err(unread),
            Ok(Over::CommandEnded(Ok(()))) => {
                Err("the command this was asked in has ended, so nobody answers it".to_owned())
            }
            Ok(Over::CommandEnded(Err(error))) => {
                Err(format!("the command's end cannot be waited on: {error}"))
            }
            Err(error) => Err(format!("the answer cannot be waited on: {error}")),
        }
    }

    fn answer(mut self) -> io::Result<Vec<u8>> {
        let mut length = [0; 8];
        self.0.read_exact(&mut length)?;
        let length = usize::try_from(u64::from_le_bytes(length)).map_err(io::Error::other)?;
        let mut answer = vec![0; length];
        self.0.read_exact(&mut answer)?;
        Ok(answer)
    }
}

fn said(answer: &[u8]) -> Result<Value, String> {
    let said: Said = serde_json::from_slice(answer)
        .map_err(|error| format!("the answer does not read: {error}"))?;
    match said {
        Said::Answered(value) => Ok(value),
        Said::Refused(why) => Err(why),
    }
}
