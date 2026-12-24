//! What `QUERY` answers a placed program, asked as the halo or as a key it keeps: a program's query
//! answered whole by the node, or, where this halo's light node verifies, run here as the kernel runs
//! it, under the id it runs under now, its code and every row it reads proven at the head it pins.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::chain::Layer;
use abi::kernel::programs;
use abi::open::Open;
use abi::role::halo::{QueryAs, QueryAsk, QueryAt, Row};
use abi::{
    Blob, BlobHeader, BlobId, Cause, Entry, Env, HostOp, HostReply, Invocation, Origin,
    ProgramCall, ProgramId, Refusal, Scan, reason,
};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::future::BoxFuture;
use node_client::wire::Head;
use runtime::{Code, Host, Ran};
use tokio::sync::watch;

use super::run::{AtPin, LetGo, Served, fetched, pinned_env, unserved};
use super::tenancy::Tenancy;
use crate::mesh::vouched::joined;
use crate::{Seek, Sought};

pub(crate) const ROSTER: &str = "$programs";

pub(crate) type Compiled = Mutex<BTreeMap<BlobId, Code>>;

/// Who asks: the halo's side of the node, and the tenancy the asked programs compute in.
#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    pub(crate) served: &'a Served,
    pub(crate) tenancy: &'a Tenancy,
}

pub(crate) async fn asked(
    reader: Reader<'_>,
    node: &node_client::Client,
    at: &Env,
    let_go: &LetGo,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let QueryAsk { program, query } = abi::decode(payload)?;
    let asking = Asking {
        floor: at.height,
        key: &reader.served.key,
        program,
        query,
    };
    answered(reader, node, at, let_go, asking).await
}

pub(crate) async fn asked_as(
    reader: Reader<'_>,
    node: &node_client::Client,
    at: &Env,
    let_go: &LetGo,
    folder: PathBuf,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let QueryAs {
        key,
        program,
        query,
    } = abi::decode(payload)?;
    let key = super::secrets::key_of(folder, key).await?;
    let asking = Asking {
        floor: at.height,
        key: &key,
        program,
        query,
    };
    answered(reader, node, at, let_go, asking).await
}

pub(crate) async fn asked_at(
    reader: Reader<'_>,
    node: &node_client::Client,
    at: &Env,
    let_go: &LetGo,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let QueryAt {
        height,
        program,
        query,
    } = abi::decode(payload)?;
    let asking = Asking {
        floor: height,
        key: &reader.served.key,
        program,
        query,
    };
    answered(reader, node, at, let_go, asking).await
}

struct Asking<'a> {
    floor: u64,
    key: &'a PrivateKey,
    program: ProgramId,
    query: Vec<u8>,
}

async fn answered(
    reader: Reader<'_>,
    node: &node_client::Client,
    at: &Env,
    let_go: &LetGo,
    asking: Asking<'_>,
) -> Result<Vec<u8>, Refusal> {
    let served = reader.served;
    let pinned = served.pinned(node, asking.floor).await?;
    if !served.light.verifies() {
        let whole = served.asked("query", || whole(node, &asking)).await;
        return whole.map_err(unanswered);
    }
    let env = pinned_env(at, &pinned.pinned);
    let read_at = AtPin {
        pinned: pinned.pinned,
        trust: &pinned.trust,
        let_go,
        node,
    };
    let origin = asker(asking.key);
    let call = ProgramCall::Query(asking.query);
    let asked = read(
        reader,
        &env,
        read_at,
        Vec::new(),
        origin,
        asking.program,
        call,
    );
    served.reading(env.height, asked).await
}

async fn whole(
    node: &node_client::Client,
    asking: &Asking<'_>,
) -> node_client::Result<Vec<u8>> {
    let query = asking.query.clone();
    node.ask_as(asking.key, Layer::Confirmed, &asking.program, query)
        .await
}

fn unanswered(error: node_client::Error) -> Refusal {
    match error {
        node_client::Error::Refused(refusal) => refusal,
        away => Refusal::new(
            reason::WRONG_STATE,
            format!("the halo's node answered no query: {away}"),
        ),
    }
}

pub(super) async fn floored<T, F, G>(
    newest: &mut watch::Receiver<Option<Head>>,
    floor: u64,
    head: impl Fn() -> F,
    close: Option<impl Fn() -> G>,
    pinned_at: impl Fn(&T) -> u64 + Copy,
) -> Result<T, Refusal>
where
    F: std::future::Future<Output = Result<T, Refusal>>,
    G: std::future::Future<Output = Result<T, Refusal>>,
{
    let pinned = reaching(newest, floor, head, pinned_at).await?;
    let Some(close) = close else {
        return Ok(pinned);
    };
    let floor = pinned_at(&pinned);
    drop(pinned);
    reaching(newest, floor, close, pinned_at).await
}

async fn reaching<T, F>(
    newest: &mut watch::Receiver<Option<Head>>,
    height: u64,
    pin: impl Fn() -> F,
    pinned_at: impl Fn(&T) -> u64,
) -> Result<T, Refusal>
where
    F: std::future::Future<Output = Result<T, Refusal>>,
{
    loop {
        newest.borrow_and_update();
        let pinned = pin().await?;
        let reaches = pinned_at(&pinned) >= height;
        if reaches {
            return Ok(pinned);
        }
        drop(pinned);
        if newest.changed().await.is_err() {
            return Err(Refusal::new(
                reason::WRONG_STATE,
                format!("this halo hears no more heads, and no pin reached {height}"),
            ));
        }
    }
}

fn asker(key: &PrivateKey) -> Origin {
    Origin::External(key.public_key().as_ref().to_vec())
}

fn read<'a>(
    reader: Reader<'a>,
    at: &'a Env,
    pinned: AtPin<'a>,
    stack: Vec<ProgramId>,
    origin: Origin,
    program: ProgramId,
    call: ProgramCall,
) -> BoxFuture<'a, Result<Vec<u8>, Refusal>> {
    Box::pin(async move {
        let (program, code) = running(reader, at, pinned, &origin, program).await?;
        let cycles = stack.contains(&program);
        if cycles {
            return Err(Refusal::new(
                reason::PROTOCOL,
                format!("{program} is already answering a query on this stack"),
            ));
        }
        let env = Env {
            network: at.network.clone(),
            height: at.height,
            time: at.time,
            me: program.clone(),
            origin,
            sender: None,
            roles: at.roles.clone(),
            cause: Cause::Direct,
        };
        let mut stack = stack;
        stack.push(program);
        let mut reading = Reading {
            reader,
            at,
            pinned,
            me: env.me.clone(),
            stack,
            response: Vec::new(),
        };
        let invocation = Invocation { env, call };
        let mut fuel = None;
        let ran = (reader.tenancy.runtime)
            .start(&code, invocation, &mut reading, &mut fuel)
            .await;
        match ran {
            Ok(Ran::Done(Ok(()))) => Ok(reading.response),
            Ok(Ran::Done(Err(refusal))) => Err(refusal),
            Ok(Ran::Parked(_)) => Err(Refusal::new(reason::PROTOCOL, "a query awaits nothing")),
            Err(fault) => Err(Refusal::new(reason::WRONG_STATE, fault.to_string())),
        }
    })
}

fn compiled(tenancy: &Tenancy) -> MutexGuard<'_, BTreeMap<BlobId, Code>> {
    tenancy
        .compiled
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

async fn running(
    reader: Reader<'_>,
    at: &Env,
    pinned: AtPin<'_>,
    origin: &Origin,
    program: ProgramId,
) -> Result<(ProgramId, Code), Refusal> {
    if let Some(code) = code_of(reader, pinned, &program).await? {
        return Ok((program, code));
    }
    let found = match renamed(reader, at, pinned, origin, &program).await? {
        Some(now) => code_of(reader, pinned, &now).await?.map(|code| (now, code)),
        None => None,
    };
    found.ok_or_else(|| {
        let head = pinned.pinned.head.height;
        Refusal::new(
            reason::NOT_FOUND,
            format!("no program {program} runs at {head}"),
        )
    })
}

async fn renamed(
    reader: Reader<'_>,
    at: &Env,
    pinned: AtPin<'_>,
    origin: &Origin,
    program: &str,
) -> Result<Option<ProgramId>, Refusal> {
    let Some(role) = at.roles.get(abi::role::PROGRAMS).cloned() else {
        return Ok(None);
    };
    if role == program {
        return Ok(None);
    }
    let call = ProgramCall::Query(abi::encode(&programs::Read::Renames(at.height)));
    let answer = read(reader, at, pinned, Vec::new(), origin.clone(), role, call).await?;
    match abi::decode(&answer)? {
        programs::Reply::Renames(renames) => Ok(now_of(renames, program)),
        _ => Err(Refusal::new(
            reason::PROTOCOL,
            "the programs role answered Renames with another reply",
        )),
    }
}

fn now_of(renames: Vec<(ProgramId, ProgramId)>, program: &str) -> Option<ProgramId> {
    super::followed(renames).remove(program)
}

async fn code_of(
    reader: Reader<'_>,
    pinned: AtPin<'_>,
    program: &str,
) -> Result<Option<Code>, Refusal> {
    let unread = |why: String| Refusal::new(reason::WRONG_STATE, why);
    let row = Seek {
        key: program.as_bytes().to_vec(),
        value: None,
    };
    let sought = reader.served.sought_at(pinned, ROSTER, &[row]).await?;
    let Some(Sought::Written(value)) = sought.first() else {
        return Ok(None);
    };
    let id: BlobId = abi::decode(value)?;
    let held = compiled(reader.tenancy).get(&id).cloned();
    if let Some(code) = held {
        return Ok(Some(code));
    }
    let ids = [id];
    let framed = (reader
        .served
        .asked("blobs", || pinned.node.blobs(&ids))
        .await)
        .map_err(|error| unread(error.to_string()))?
        .into_iter()
        .map(node_client::wire::Served::held)
        .collect::<Result<Vec<_>, Refusal>>()?;
    let module = joined(&ids, framed).map_err(unread)?;
    let code = (reader.tenancy.runtime.load(&module)).map_err(|fault| unread(fault.to_string()))?;
    compiled(reader.tenancy).insert(id, code.clone());
    Ok(Some(code))
}

struct Reading<'a> {
    reader: Reader<'a>,
    at: &'a Env,
    pinned: AtPin<'a>,
    me: ProgramId,
    stack: Vec<ProgramId>,
    response: Vec<u8>,
}

impl Reading<'_> {
    async fn got(&self, program: &str, key: Vec<u8>) -> Result<Option<Vec<u8>>, Refusal> {
        let row = Seek { key, value: None };
        let sought = self
            .reader
            .served
            .sought_at(self.pinned, program, &[row])
            .await?;
        Ok(match sought.into_iter().next() {
            Some(Sought::Written(value)) => Some(value),
            Some(Sought::Missing) | None => None,
        })
    }

    async fn scanned(&self, scan: Scan) -> Result<Vec<Entry>, Refusal> {
        let entries = self
            .reader
            .served
            .scan_at(self.pinned, &self.me, &scan)
            .await?;
        let limit = scan.limit.map_or(usize::MAX, |limit| limit as usize);
        let rows: Vec<Row> = (entries.into_iter())
            .filter(|entry| scan.admits(&entry.key))
            .take(limit)
            .map(|Entry { key, value }| Row { key, value })
            .collect();
        let rows = self
            .reader
            .served
            .proven_at(self.pinned, &self.me, rows)
            .await?;
        Ok(rows
            .into_iter()
            .map(|Row { key, value }| Entry { key, value })
            .collect())
    }

    async fn stowed(&self, id: &BlobId) -> Result<Option<Vec<u8>>, Refusal> {
        let roster = self.got(host::BLOBS, abi::encode(id)).await?;
        let stowed = host::stowed::told(roster.as_deref())
            .map_err(|error| Refusal::new(reason::CORRUPT, error.to_string()))?;
        Ok(stowed.map(|stowed| abi::encode(&Open::of(&stowed))))
    }

    async fn nested(&self, program: ProgramId, call: ProgramCall) -> Result<Vec<u8>, Refusal> {
        let origin = Origin::Program(self.me.clone());
        read(
            self.reader,
            self.at,
            self.pinned,
            self.stack.clone(),
            origin,
            program,
            call,
        )
        .await
    }
}

fn header(blob: Option<Blob>) -> Option<BlobHeader> {
    blob.map(|blob| BlobHeader {
        kind: blob.kind,
        len: blob.body.len() as u64,
    })
}

fn sliced(blob: Option<Blob>, offset: u64, len: u64) -> Option<Vec<u8>> {
    let body = blob?.body;
    let (start, end) = blob::window(body.len() as u64, offset, len);
    Some(body[start as usize..end as usize].to_vec())
}

fn replied<T>(answer: Result<T, Refusal>, reply: impl FnOnce(T) -> HostReply) -> HostReply {
    match answer {
        Ok(value) => reply(value),
        Err(refusal) => HostReply::Refused(refusal),
    }
}

#[async_trait::async_trait]
impl Host for Reading<'_> {
    fn version(&self) -> u64 {
        host::protocol::CURRENT
    }

    async fn call(&mut self, op: HostOp, _fuel: &mut Option<u64>) -> HostReply {
        let (served, pinned) = (self.reader.served, self.pinned);
        match op {
            HostOp::Respond(bytes) => {
                self.response.extend(bytes);
                HostReply::Done
            }
            HostOp::Get(key) | HostOp::CommittedGet(key) => {
                replied(self.got(&self.me, key).await, HostReply::Value)
            }
            HostOp::Scan(scan) | HostOp::CommittedScan(scan) => {
                replied(self.scanned(scan).await, HostReply::Entries)
            }
            HostOp::Query { program, request } => {
                HostReply::Query(self.nested(program, ProgramCall::Query(request)).await)
            }
            HostOp::Resource { program, key } => {
                HostReply::Query(self.nested(program, ProgramCall::Resource(key)).await)
            }
            HostOp::BlobGet(id) => replied(fetched(served, pinned, id).await, HostReply::Blob),
            HostOp::BlobStat(id) => replied(fetched(served, pinned, id).await, |blob| {
                HostReply::BlobHeader(header(blob))
            }),
            HostOp::BlobRead { id, offset, len } => {
                replied(fetched(served, pinned, id).await, |blob| {
                    HostReply::Value(sliced(blob, offset, len))
                })
            }
            HostOp::BlobStowed(id) => replied(self.stowed(&id).await, HostReply::Value),
            HostOp::Client => HostReply::Client(None),
            HostOp::Crypto(op) => host::serve_crypto(op),
            other => HostReply::Refused(unserved(&other)),
        }
    }
}
