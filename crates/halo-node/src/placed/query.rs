//! What `QUERY` answers a placed program: a program's query run on this halo as the kernel runs
//! it, its code the roster's at the run's head and every row it reads proven there.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::chain::Layer;
use abi::role::halo::{QueryAsk, QueryAt, Row};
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

use super::run::{Served, fetched, proven_rows, unserved};
use crate::mesh::vouched::joined;
use crate::{Patience, Seek, Sought};

pub(crate) const ROSTER: &str = "$programs";

pub(crate) type Compiled = Mutex<BTreeMap<BlobId, Code>>;

pub(crate) async fn asked(served: &Served, at: &Env, payload: &[u8]) -> Result<Vec<u8>, Refusal> {
    let QueryAsk {
        program,
        query: request,
    } = abi::decode(payload)?;
    let call = ProgramCall::Query(request);
    let asked = read(served, at, Vec::new(), asker(&served.key), program, call);
    served.reading(at.height, asked).await
}

pub(crate) async fn asked_at(
    served: &Served,
    at: &Env,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let QueryAt {
        height,
        program,
        query,
    } = abi::decode(payload)?;
    let mut newest = served.newest.subscribe();
    let at = reached(&mut newest, at, height).await?;
    let call = ProgramCall::Query(query);
    let asked = read(served, &at, Vec::new(), asker(&served.key), program, call);
    served.reading(at.height, asked).await
}

async fn reached(
    newest: &mut watch::Receiver<Option<Head>>,
    at: &Env,
    height: u64,
) -> Result<Env, Refusal> {
    if at.height >= height {
        return Ok(at.clone());
    }
    let past = |told: &Option<Head>| told.is_some_and(|told| told.height >= height);
    let told = match newest.wait_for(past).await {
        Ok(told) => *told,
        Err(_) => None,
    };
    match told {
        Some(head) => Ok(Env {
            height: head.height,
            time: head.time,
            ..at.clone()
        }),
        None => Err(Refusal::new(
            reason::WRONG_STATE,
            format!("this halo hears no more heads, and none reached {height}"),
        )),
    }
}

fn asker(key: &PrivateKey) -> Origin {
    Origin::External(key.public_key().as_ref().to_vec())
}

fn read<'a>(
    served: &'a Served,
    at: &'a Env,
    stack: Vec<ProgramId>,
    origin: Origin,
    program: ProgramId,
    call: ProgramCall,
) -> BoxFuture<'a, Result<Vec<u8>, Refusal>> {
    Box::pin(async move {
        let cycles = stack.contains(&program);
        if cycles {
            return Err(Refusal::new(
                reason::PROTOCOL,
                format!("{program} is already answering a query on this stack"),
            ));
        }
        let code = code_of(served, &program, at.height).await?;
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
            served,
            at,
            me: env.me.clone(),
            stack,
            response: Vec::new(),
        };
        let invocation = Invocation { env, call };
        let mut fuel = None;
        let ran = (served.runtime)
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

fn compiled(served: &Served) -> MutexGuard<'_, BTreeMap<BlobId, Code>> {
    served
        .compiled
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

async fn code_of(served: &Served, program: &str, head: u64) -> Result<Code, Refusal> {
    let unread = |why: String| Refusal::new(reason::WRONG_STATE, why);
    let row = Seek {
        key: program.as_bytes().to_vec(),
        value: None,
    };
    let sought = (served.light)
        .seek(ROSTER, &[row], head, Patience::Waits)
        .await
        .map_err(unread)?;
    let Some(Sought::Written(value)) = sought.first() else {
        return Err(Refusal::new(
            reason::NOT_FOUND,
            format!("no program {program} runs at {head}"),
        ));
    };
    let id: BlobId = abi::decode(value)?;
    let held = compiled(served).get(&id).cloned();
    if let Some(code) = held {
        return Ok(code);
    }
    let ids = [id];
    let framed = (served.asked("blobs", || served.client.blobs(&ids)).await)
        .map_err(|error| unread(error.to_string()))?
        .into_iter()
        .map(node_client::wire::Served::held)
        .collect::<Result<Vec<_>, Refusal>>()?;
    let module = joined(&ids, framed).map_err(unread)?;
    let code = (served.runtime.load(&module)).map_err(|fault| unread(fault.to_string()))?;
    compiled(served).insert(id, code.clone());
    Ok(code)
}

struct Reading<'a> {
    served: &'a Served,
    at: &'a Env,
    me: ProgramId,
    stack: Vec<ProgramId>,
    response: Vec<u8>,
}

impl Reading<'_> {
    async fn got(&self, key: Vec<u8>) -> Result<Option<Vec<u8>>, Refusal> {
        let row = Seek { key, value: None };
        let sought = (self.served.light)
            .seek(&self.me, &[row], self.at.height, Patience::Waits)
            .await
            .map_err(|why| Refusal::new(reason::WRONG_STATE, why))?;
        Ok(match sought.into_iter().next() {
            Some(Sought::Written(value)) => Some(value),
            Some(Sought::Missing) | None => None,
        })
    }

    async fn scanned(&self, scan: Scan) -> Result<Vec<Entry>, Refusal> {
        let unread = |why: String| Refusal::new(reason::WRONG_STATE, why);
        let read = || self.served.client.scan(Layer::Confirmed, &self.me, &scan);
        let entries =
            (self.served.asked("scan", read).await).map_err(|error| unread(error.to_string()))?;
        let limit = scan.limit.map_or(usize::MAX, |limit| limit as usize);
        let rows: Vec<Row> = (entries.into_iter())
            .filter(|entry| scan.admits(&entry.key))
            .take(limit)
            .map(|Entry { key, value }| Row { key, value })
            .collect();
        let rows = proven_rows(&self.served.light, &self.me, rows, self.at.height)
            .await
            .map_err(unread)?;
        Ok(rows
            .into_iter()
            .map(|Row { key, value }| Entry { key, value })
            .collect())
    }

    async fn nested(&self, program: ProgramId, call: ProgramCall) -> Result<Vec<u8>, Refusal> {
        let origin = Origin::Program(self.me.clone());
        read(
            self.served,
            self.at,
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
    async fn call(&mut self, op: HostOp, _fuel: &mut Option<u64>) -> HostReply {
        match op {
            HostOp::Respond(bytes) => {
                self.response.extend(bytes);
                HostReply::Done
            }
            HostOp::Get(key) | HostOp::CommittedGet(key) => {
                replied(self.got(key).await, HostReply::Value)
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
            HostOp::BlobGet(id) => replied(fetched(self.served, id).await, HostReply::Blob),
            HostOp::BlobStat(id) => replied(fetched(self.served, id).await, |blob| {
                HostReply::BlobHeader(header(blob))
            }),
            HostOp::BlobRead { id, offset, len } => {
                replied(fetched(self.served, id).await, |blob| {
                    HostReply::Value(sliced(blob, offset, len))
                })
            }
            HostOp::Client => HostReply::Client(None),
            HostOp::Crypto(op) => host::serve_crypto(op),
            other => HostReply::Refused(unserved(&other)),
        }
    }
}
