//! `ducktape mcp`: the Model Context Protocol over stdin and stdout, one JSON-RPC message a line,
//! serving borsh-json's network tools in its own words plus files_read and files_write, every op
//! and query signed by the active wallet key; `live.rs` is the node it speaks to.
mod live;
#[cfg(test)]
mod tests;

use abi::{AccountNumber, BlobId, Outcome};
use borsh_json::Interface;
use borsh_json::discover::{self, Ask};
use borsh_json::spoken;
use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use noded::wire::TxEnd;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWrite, AsyncWriteExt as _};

pub use live::Live;

use crate::told::{self, Codes, one};
use crate::under_way;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

const REVISIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
const LATEST: &str = "2025-06-18";

const AGENTS_ONLY: &str =
    "ducktape mcp signs only as an agent account, so a model never holds a person's key";

const FILES: &str = "ducktape-industries/files";
const READ: &str = "files_read";
const WRITE: &str = "files_write";
const ENDED: &str = "network_ended";

const ENDED_DESCRIPTION: &str = "How an op stands that network_call answered under_way: one that goes on past its block, because it waits for another program or for a file's bytes, and can still be refused. Answers under_way while it does, then the block it ended in and what it returned; one that was refused is an error with the reason.";

const READ_DESCRIPTION: &str = "Read a file of the network's filesystem as text, from an offset, as much as files answers in one read; `eof` says whether the file goes on. The answer names the snapshot it read, which files_write can take as its base.";

const WRITE_DESCRIPTION: &str = "Write a text file to the network's filesystem as your own account, creating its directories, in one commit: its bytes go up through the node as chunk blobs, then files commits them. A file already there keeps its meta, and its mode unless executable is given. Anyone writes a path that no write list covers; where the path or a folder above it carries a write list, the nearest list decides, and a refusal names it. /home, /shared and each /home/<name> folder itself are the network's; write inside them. Answers the new snapshot and the block that carried it.";

/// An op that a block carried. `end` is what became of it past that block, where `outcome` was not all.
pub(crate) struct Landed {
    pub id: String,
    pub height: u64,
    pub outcome: Outcome,
    pub end: Option<TxEnd>,
}

impl Landed {
    /// What the op returned, or none while it goes on.
    fn output(&self) -> Result<Option<Vec<u8>>, String> {
        match &self.end {
            None => applied(&self.outcome).map(Some),
            Some(TxEnd::Ended { outcome, .. }) => applied(outcome).map(Some),
            Some(TxEnd::Waits) => Ok(None),
        }
    }

    fn under_way(&self) -> Value {
        json!({ "landed": self.height, "id": self.id, "under_way": asking() })
    }
}

fn asking() -> String {
    under_way::said(&format!("{ENDED} with its id"))
}

#[derive(Debug)]
pub(crate) struct Profile {
    pub number: AccountNumber,
    pub name: String,
}

const ACTING: &str = "this workspace's active wallet key acts as";

pub(crate) fn agent(profile: Option<Value>) -> Result<(Profile, AccountNumber), String> {
    let Some(profile) = profile else {
        return Err(format!(
            "{ACTING} no account. {AGENTS_ONLY}: make one with identity's create_agent from your own account, give it this key (`ducktape wallet list` prints it) with identity's add_key (`ducktape wallet consent --account <agent>` with this key active signs its consent), then start ducktape mcp again"
        ));
    };
    let (Some(number), Some(name)) = (profile["number"].as_u64(), profile["name"].as_str()) else {
        return Err(format!(
            "identity answered the profile of this workspace's active wallet key as {profile}"
        ));
    };
    let name = name.to_owned();
    let kind = &profile["kind"];
    if let Some(manager) = kind["program"]["manager"].as_u64() {
        return Ok((Profile { number, name }, manager));
    }
    Err(
        match (kind.as_str(), kind.get("system"), kind.get("foreign")) {
            (Some("user"), _, _) => format!(
                "{ACTING} account {number} ({name}), a person's own account. {AGENTS_ONLY}: make an agent with identity's create_agent and give it a key of its own with add_key"
            ),
            (_, Some(program), _) => format!(
                "{ACTING} account {number}, program {}'s own account. {AGENTS_ONLY}",
                program.as_str().unwrap_or_default()
            ),
            (_, _, Some(foreign)) => format!(
                "{ACTING} account {number} ({name}), a user of the network over link {}. {AGENTS_ONLY}",
                foreign["link"]
            ),
            _ => format!(
                "{ACTING} account {number} ({name}), whose kind identity answers as {kind}. {AGENTS_ONLY}"
            ),
        },
    )
}

pub(crate) trait Network: Codes {
    async fn whom(&self) -> String;
    async fn query(&self, program: &str, request: Vec<u8>) -> Result<Vec<u8>, String>;
    async fn send(&self, program: &str, payload: Vec<u8>) -> Result<Landed, String>;
    async fn ended(&self, id: &str, said: String) -> Result<Value, String>;
    async fn put(&self, kind: &str, bodies: Vec<Vec<u8>>) -> Result<Vec<BlobId>, String>;
}

pub(crate) async fn serve<N: Network>(
    network: &N,
    input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut lines = input.lines();
    let mut pending = FuturesUnordered::new();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Some(line) = line? else {
                    break;
                };
                pending.push(answer(network, line));
            }
            Some(answered) = pending.next() => written(&mut output, answered).await?,
        }
    }
    while let Some(answered) = pending.next().await {
        written(&mut output, answered).await?;
    }
    Ok(())
}

async fn written(
    output: &mut (impl AsyncWrite + Unpin),
    answered: Option<Value>,
) -> std::io::Result<()> {
    let Some(answered) = answered else {
        return Ok(());
    };
    let mut line = answered.to_string();
    line.push('\n');
    output.write_all(line.as_bytes()).await?;
    output.flush().await
}

async fn answer<N: Network>(network: &N, line: String) -> Option<Value> {
    if line.trim().is_empty() {
        return None;
    }
    let message: Value = match serde_json::from_str(&line) {
        Ok(message) => message,
        Err(fault) => {
            let why = format!("the message is no JSON: {fault}");
            return Some(error(Value::Null, PARSE_ERROR, why));
        }
    };
    let id = message.get("id").cloned()?;
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        let a_response = message.get("result").is_some() || message.get("error").is_some();
        return match a_response {
            true => None,
            false => Some(error(
                id,
                INVALID_REQUEST,
                "a request names its method".into(),
            )),
        };
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let answered = match method {
        "initialize" => Ok(initialize(network, &params).await),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools() })),
        "tools/call" => call(network, params).await,
        other => Err((METHOD_NOT_FOUND, format!("there is no method {other}"))),
    };
    Some(match answered {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, why)) => error(id, code, why),
    })
}

fn error(id: Value, code: i64, why: String) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": why } })
}

async fn initialize<N: Network>(network: &N, params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let revision = asked
        .filter(|asked| REVISIONS.contains(asked))
        .unwrap_or(LATEST);
    json!({
        "protocolVersion": revision,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "ducktape", "version": env!("CARGO_PKG_VERSION") },
        "instructions": network.whom().await,
    })
}

fn tools() -> Vec<Value> {
    vec![
        tool(
            discover::SCHEMA,
            discover::SCHEMA_DESCRIPTION,
            discover::schema_input(),
        ),
        tool(
            discover::QUERY,
            discover::QUERY_DESCRIPTION,
            discover::query_input(),
        ),
        tool(
            discover::CALL,
            discover::CALL_DESCRIPTION,
            discover::call_input(),
        ),
        tool(ENDED, ENDED_DESCRIPTION, ended_input()),
        tool(READ, READ_DESCRIPTION, read_input()),
        tool(WRITE, WRITE_DESCRIPTION, write_input()),
    ]
}

fn tool(name: &str, description: &str, input: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input })
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

fn snapshot_input() -> Value {
    json!({ "type": "string", "description": "a snapshot id (64 hex digits) to read at; omitted, the newest" })
}

fn ended_input() -> Value {
    object(
        json!({ "id": { "type": "string", "description": "the op's id, which network_call answered beside under_way" } }),
        &["id"],
    )
}

fn read_input() -> Value {
    object(
        json!({
            "path": { "type": "string", "description": "an absolute file path" },
            "snapshot": snapshot_input(),
            "offset": { "type": "integer", "minimum": 0, "description": "the first byte to read; 0 if omitted" },
            "length": { "type": "integer", "minimum": 1, "description": "how many bytes; the rest of the file if omitted" },
        }),
        &["path"],
    )
}

fn write_input() -> Value {
    object(
        json!({
            "path": { "type": "string", "description": "an absolute file path" },
            "content": { "type": "string", "description": "the whole file" },
            "executable": { "type": "boolean", "description": "whether the file is executable; omitted, a file already there keeps its mode and a new one is not" },
            "base": { "type": "string", "description": "the snapshot your edit is based on, from a read; the edit is refused if a path it touches changed since. Omitted, it applies over the newest" },
            "message": { "type": "string", "description": "the commit message" },
        }),
        &["path", "content"],
    )
}

fn nothing() -> Value {
    json!({})
}

#[derive(Deserialize)]
struct Called {
    name: String,
    #[serde(default = "nothing")]
    arguments: Value,
}

async fn call<N: Network>(network: &N, params: Value) -> Result<Value, (i64, String)> {
    let called: Called = serde_json::from_value(params).map_err(|fault| {
        let why = format!("tools/call takes a tool's name and its arguments: {fault}");
        (INVALID_PARAMS, why)
    })?;
    let arguments = called.arguments;
    let ran = match called.name.as_str() {
        discover::SCHEMA => schema(network, arguments).await,
        discover::QUERY => query(network, arguments).await,
        discover::CALL => send(network, arguments).await,
        ENDED => ended(network, arguments).await,
        READ => read(network, arguments).await,
        WRITE => write(network, arguments).await,
        other => {
            let names: Vec<Value> = tools()
                .into_iter()
                .map(|tool| tool["name"].clone())
                .collect();
            let names: Vec<&str> = names.iter().filter_map(Value::as_str).collect();
            let why = format!(
                "there is no tool {other}; the tools are {}",
                names.join(", ")
            );
            return Err((INVALID_PARAMS, why));
        }
    };
    Ok(match ran {
        Ok(value) => json!({ "content": [{ "type": "text", "text": value.to_string() }] }),
        Err(why) => json!({ "content": [{ "type": "text", "text": why }], "isError": true }),
    })
}

fn args<T: DeserializeOwned>(tool: &str, arguments: Value) -> Result<T, String> {
    serde_json::from_value(arguments)
        .map_err(|fault| format!("{tool}'s arguments do not read: {fault}"))
}

#[derive(Deserialize)]
struct SchemaArgs {
    program: Option<String>,
    op: Option<String>,
    query: Option<String>,
    whole: Option<bool>,
    guide: Option<bool>,
    heading: Option<String>,
}

async fn schema<N: Network>(network: &N, arguments: Value) -> Result<Value, String> {
    let asked: SchemaArgs = args(discover::SCHEMA, arguments)?;
    let ask = Ask::of(
        asked.program,
        asked.op,
        asked.query,
        asked.whole,
        asked.guide,
        asked.heading,
    )?;
    told::answer(network, ask).await
}

#[derive(Deserialize)]
struct QueryArgs {
    program: String,
    query: Value,
}

async fn query<N: Network>(network: &N, arguments: Value) -> Result<Value, String> {
    let asked: QueryArgs = args(discover::QUERY, arguments)?;
    let interface = one(network, &asked.program).await?.interface?;
    let request = interface
        .encode_query(&spoken(&asked.query))
        .map_err(|fault| fault.to_string())?;
    let answer = network.query(&asked.program, request).await?;
    Ok(discover::replied(&interface, &answer))
}

#[derive(Deserialize)]
struct CallArgs {
    program: String,
    op: Value,
}

async fn send<N: Network>(network: &N, arguments: Value) -> Result<Value, String> {
    let asked: CallArgs = args(discover::CALL, arguments)?;
    let interface = one(network, &asked.program).await?.interface?;
    let payload = interface
        .encode_op(&spoken(&asked.op))
        .map_err(|fault| fault.to_string())?;
    let landed = network.send(&asked.program, payload.clone()).await?;
    let Some(output) = landed.output()? else {
        return Ok(landed.under_way());
    };
    let mut answer = interface.returned(&asked.program, &payload, &output);
    if let Value::Object(answer) = &mut answer {
        answer.insert("landed".into(), json!(landed.height));
    }
    Ok(answer)
}

#[derive(Deserialize)]
struct EndedArgs {
    id: String,
}

async fn ended<N: Network>(network: &N, arguments: Value) -> Result<Value, String> {
    let asked: EndedArgs = args(ENDED, arguments)?;
    network.ended(&asked.id, asking()).await
}

fn applied(outcome: &Outcome) -> Result<Vec<u8>, String> {
    match outcome {
        Outcome::Applied { output } => Ok(output.clone()),
        Outcome::Rejected(refusal) => {
            Err(format!("rejected {}: {}", refusal.reason, refusal.sentence))
        }
    }
}

fn snapshot(text: Option<&str>) -> Result<Value, String> {
    let Some(text) = text else {
        return Ok(Value::Null);
    };
    let digest: [u8; 32] = abi::unhex(text)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or("a snapshot is 64 hex digits")?;
    Ok(named(&BlobId::Sha256(digest)))
}

fn named(id: &BlobId) -> Value {
    let hash = match id {
        BlobId::Sha1(_) => "sha1",
        BlobId::Sha256(_) => "sha256",
    };
    json!({ hash: abi::hex(id.digest()) })
}

fn shown(id: &Value) -> Value {
    id["sha256"].clone()
}

fn told<'a>(reply: &'a Value, named: &str) -> Result<&'a Value, String> {
    reply
        .get(named)
        .ok_or_else(|| format!("program {FILES} answered {named} with something else"))
}

async fn ask<N: Network>(network: &N, files: &Interface, query: Value) -> Result<Value, String> {
    let request = files
        .encode_query(&query)
        .map_err(|fault| fault.to_string())?;
    let answer = network.query(FILES, request).await?;
    files
        .decode_reply(&answer)
        .map_err(|fault| format!("program {FILES} answered no reply: {fault}"))
}

#[derive(Deserialize)]
struct ReadArgs {
    path: String,
    snapshot: Option<String>,
    offset: Option<u64>,
    length: Option<u64>,
}

async fn read<N: Network>(network: &N, arguments: Value) -> Result<Value, String> {
    let asked: ReadArgs = args(READ, arguments)?;
    let files = one(network, FILES).await?.interface?;
    let query = json!({ "read": {
        "path": asked.path,
        "at": snapshot(asked.snapshot.as_deref())?,
        "offset": asked.offset.unwrap_or(0),
        "len": asked.length.unwrap_or(u64::MAX),
    }});
    let reply = ask(network, &files, query).await?;
    let contents = told(&reply, "contents")?;
    let bytes = contents["bytes"]
        .as_str()
        .and_then(abi::unhex)
        .ok_or_else(|| format!("program {FILES} answered a read without its bytes"))?;
    let mut value = json!({
        "snapshot": shown(&contents["snapshot"]),
        "size": contents["size"],
        "offset": contents["offset"],
        "eof": contents["eof"],
    });
    match String::from_utf8(bytes) {
        Ok(text) => value["text"] = json!(text),
        Err(bytes) => value["binary_bytes"] = json!(bytes.into_bytes().len()),
    }
    Ok(value)
}

#[derive(Deserialize)]
struct WriteArgs {
    path: String,
    content: String,
    executable: Option<bool>,
    base: Option<String>,
    message: Option<String>,
}

async fn write<N: Network>(network: &N, arguments: Value) -> Result<Value, String> {
    let asked: WriteArgs = args(WRITE, arguments)?;
    let files = one(network, FILES).await?.interface?;
    let base = match snapshot(asked.base.as_deref())? {
        Value::Null => head(network, &files).await?,
        base => base,
    };
    let (exec, meta) = kept(network, &files, &asked.path, &base).await?;
    let bytes = asked.content.into_bytes();
    let bodies: Vec<Vec<u8>> = bytes
        .chunks(blob::parts::SIZE as usize)
        .map(<[u8]>::to_vec)
        .collect();
    let chunks = match bodies.is_empty() {
        true => Vec::new(),
        false => network.put(blob::parts::KIND, bodies).await?,
    };
    let chunks: Vec<Value> = chunks.iter().map(named).collect();
    let message = asked
        .message
        .unwrap_or_else(|| format!("ducktape mcp writes {}", asked.path));
    let commit = json!({ "commit": {
        "base": base,
        "message": message,
        "changes": [{ "put": {
            "path": asked.path,
            "exec": asked.executable.unwrap_or(exec),
            "meta": meta,
            "content": { "chunks": { "size": bytes.len(), "chunks": chunks } },
        }}],
    }});
    let payload = files
        .encode_op(&commit)
        .map_err(|fault| fault.to_string())?;
    let landed = network.send(FILES, payload.clone()).await?;
    let Some(output) = landed.output()? else {
        return Ok(landed.under_way());
    };
    let returned = files.returned(FILES, &payload, &output);
    let snapshot = shown(told(&returned, "returned")?);
    Ok(json!({ "snapshot": snapshot, "landed": landed.height }))
}

async fn head<N: Network>(network: &N, files: &Interface) -> Result<Value, String> {
    let reply = ask(network, files, json!("head")).await?;
    Ok(told(&reply, "head")?["id"].clone())
}

async fn kept<N: Network>(
    network: &N,
    files: &Interface,
    path: &str,
    at: &Value,
) -> Result<(bool, Value), String> {
    let query = json!({ "stat": { "path": path, "at": at } });
    let reply = ask(network, files, query).await?;
    let entry = &told(&reply, "stat")?["entry"];
    Ok(match entry["node"]["file"]["exec"].as_bool() {
        Some(exec) => (exec, entry["meta"].clone()),
        None => (false, json!([])),
    })
}
