//! How a query's host calls are served, whoever holds the rows and blobs it reads: the kernel over its
//! own store, a halo over the rows it has proven and the blobs it fetched. Each says only how it reads.
//! A query may also be put to code that has nothing to read (`alone`).
#[cfg(test)]
mod tests;

use std::future::Future;

use abi::open::Open;
use abi::session::Replay;
use abi::stowed::{Readers, Stowage, Stowed};
use abi::{
    Blob, BlobHeader, BlobId, Cause, Entry, Env, HostOp, HostReply, Invocation, Origin,
    ProgramCall, ProgramId, Refusal, Roles, Root, Scan, reason,
};
use borsh::BorshSerialize;
use runtime::{Code, Runtime};

use crate::unit::refusal_of;
use crate::{crypto, protocol};

pub type Answer<T, F> = std::result::Result<std::result::Result<T, Refusal>, F>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rows {
    Newest,
    Committed,
}

pub trait Reads: Send + Sync {
    type Fault: Send;
    type Waiting: Send;

    fn version(&self) -> u64;

    fn waiting(&self, op: &HostOp) -> Self::Waiting;

    fn making_or_dropping_the_instance(&self) {}

    fn made_or_dropped_the_instance(&self) {}

    fn held(&self, _bytes: u64) {}

    fn get(
        &self,
        rows: Rows,
        key: &[u8],
    ) -> impl Future<Output = Answer<Option<Vec<u8>>, Self::Fault>> + Send;

    fn scan(
        &self,
        rows: Rows,
        scan: &Scan,
        fuel: &mut Option<u64>,
    ) -> impl Future<Output = Answer<Vec<Entry>, Self::Fault>> + Send;

    fn blob_header(
        &self,
        id: &BlobId,
        fuel: &mut Option<u64>,
    ) -> impl Future<Output = Answer<Option<BlobHeader>, Self::Fault>> + Send;

    fn blob(
        &self,
        id: &BlobId,
        fuel: &mut Option<u64>,
    ) -> impl Future<Output = Answer<Option<Blob>, Self::Fault>> + Send;

    fn blob_range(
        &self,
        id: &BlobId,
        offset: u64,
        len: u64,
        fuel: &mut Option<u64>,
    ) -> impl Future<Output = Answer<Option<Vec<u8>>, Self::Fault>> + Send;

    fn blob_stowed(
        &self,
        id: &BlobId,
    ) -> impl Future<Output = Answer<Option<Stowed>, Self::Fault>> + Send;

    fn blob_stowage(&self) -> impl Future<Output = Answer<Stowage, Self::Fault>> + Send;

    fn blob_readers(&self) -> impl Future<Output = Answer<Readers, Self::Fault>> + Send;

    fn root(&self, program: &str)
    -> impl Future<Output = Answer<Option<Root>, Self::Fault>> + Send;

    fn ask(
        &self,
        program: ProgramId,
        call: ProgramCall,
        fuel: &mut Option<u64>,
    ) -> impl Future<Output = Answer<Vec<u8>, Self::Fault>> + Send;

    fn replay(
        &self,
        replay: Replay,
        fuel: &mut Option<u64>,
    ) -> impl Future<Output = Answer<Root, Self::Fault>> + Send;
}

#[derive(Clone, Copy)]
pub struct At<'a> {
    pub network: &'a [u8],
    pub height: u64,
    pub time: u64,
    pub roles: &'a Roles,
}

pub fn begun(
    at: At<'_>,
    stack: &[ProgramId],
    origin: Origin,
    program: ProgramId,
) -> std::result::Result<(Vec<ProgramId>, Env), Refusal> {
    let cycles = stack.contains(&program);
    if cycles {
        return Err(Refusal::new(
            reason::PROTOCOL,
            format!("{program} is already answering a query on this stack"),
        ));
    }
    let stack = [stack, std::slice::from_ref(&program)].concat();
    let env = Env {
        network: at.network.to_vec(),
        height: at.height,
        time: at.time,
        me: program,
        origin,
        sender: None,
        roles: at.roles.clone(),
        cause: Cause::Direct,
    };
    Ok((stack, env))
}

pub async fn answered<R: Reads>(
    reads: &R,
    runtime: &Runtime,
    code: &Code,
    invocation: Invocation,
    fuel: &mut Option<u64>,
) -> Answer<Vec<u8>, R::Fault> {
    let mut answering = Answering {
        reads,
        response: Vec::new(),
        fault: None,
    };
    let verdict = runtime.run(code, invocation, &mut answering, fuel).await;
    if let Some(fault) = answering.fault {
        return Err(fault);
    }
    Ok(match verdict {
        Ok(Ok(())) => Ok(answering.response),
        Ok(Err(refusal)) => Err(refusal),
        Err(fault) => Err(refusal_of(fault)),
    })
}

/// What code answers with nothing of a chain to read: it has the query, and its own sums.
pub async fn alone(
    runtime: &Runtime,
    code: &Code,
    env: Env,
    query: Vec<u8>,
) -> std::result::Result<Vec<u8>, Refusal> {
    let mut alone = Alone::default();
    let call = ProgramCall::Query(query);
    let invocation = Invocation { env, call };
    let verdict = runtime.run(code, invocation, &mut alone, &mut None).await;
    verdict.map_err(refusal_of)??;
    Ok(alone.response)
}

#[derive(Default)]
struct Alone {
    response: Vec<u8>,
}

#[async_trait::async_trait]
impl runtime::Host for Alone {
    fn version(&self) -> u64 {
        protocol::CURRENT
    }

    async fn call(&mut self, op: HostOp, _fuel: &mut Option<u64>) -> HostReply {
        let unread = || Refusal::new(reason::UNSUPPORTED, "code run alone has nothing to read");
        match op {
            HostOp::Respond(bytes) => {
                self.response.extend(bytes);
                HostReply::Done
            }
            HostOp::Crypto(op) => crypto::serve(op),
            HostOp::Client => HostReply::Client(None),
            HostOp::Query { .. } | HostOp::Resource { .. } => HostReply::Query(Err(unread())),
            _ => HostReply::Refused(unread()),
        }
    }
}

struct Answering<'a, R: Reads> {
    reads: &'a R,
    response: Vec<u8>,
    fault: Option<R::Fault>,
}

#[async_trait::async_trait]
impl<R: Reads> runtime::Host for Answering<'_, R> {
    fn version(&self) -> u64 {
        self.reads.version()
    }

    fn making_or_dropping_the_instance(&self) {
        self.reads.making_or_dropping_the_instance();
    }

    fn made_or_dropped_the_instance(&self) {
        self.reads.made_or_dropped_the_instance();
    }

    fn held(&self, bytes: u64) {
        self.reads.held(bytes);
    }

    async fn call(&mut self, op: HostOp, fuel: &mut Option<u64>) -> HostReply {
        let _waiting = self.reads.waiting(&op);
        let served = match op {
            HostOp::Respond(bytes) => {
                self.response.extend(bytes);
                return HostReply::Done;
            }
            read => served(self.reads, read, fuel).await,
        };
        served.unwrap_or_else(|fault| {
            self.fault = Some(fault);
            unserved()
        })
    }
}

pub(crate) fn unserved() -> HostReply {
    HostReply::Refused(Refusal::new(
        reason::UNSUPPORTED,
        "this node cannot serve the request",
    ))
}

pub(crate) async fn served<R: Reads>(
    reads: &R,
    op: HostOp,
    fuel: &mut Option<u64>,
) -> std::result::Result<HostReply, R::Fault> {
    let reply = match op {
        HostOp::Get(key) => replied(reads.get(Rows::Newest, &key).await?, HostReply::Value),
        HostOp::CommittedGet(key) => {
            replied(reads.get(Rows::Committed, &key).await?, HostReply::Value)
        }
        HostOp::Scan(scan) => {
            let entries = reads.scan(Rows::Newest, &scan, fuel).await?;
            replied(entries, HostReply::Entries)
        }
        HostOp::CommittedScan(scan) => {
            let entries = reads.scan(Rows::Committed, &scan, fuel).await?;
            replied(entries, HostReply::Entries)
        }
        HostOp::BlobGet(id) => replied(reads.blob(&id, fuel).await?, HostReply::Blob),
        HostOp::BlobStat(id) => {
            let header = reads.blob_header(&id, fuel).await?;
            replied(header, HostReply::BlobHeader)
        }
        HostOp::BlobRead { id, offset, len } => {
            let bytes = reads.blob_range(&id, offset, len, fuel).await?;
            replied(bytes, HostReply::Value)
        }
        HostOp::BlobStowed(id) => replied(reads.blob_stowed(&id).await?, |stowed| {
            HostReply::Value(stowed.as_ref().map(opened))
        }),
        HostOp::BlobStowage => replied(reads.blob_stowage().await?, |stowage| {
            HostReply::Value(Some(opened(&stowage)))
        }),
        HostOp::BlobReaders => replied(reads.blob_readers().await?, |readers| {
            HostReply::Value(Some(opened(&readers)))
        }),
        HostOp::Root(program) => replied(reads.root(&program).await?, HostReply::Root),
        HostOp::Query { program, request } => HostReply::Query(
            reads
                .ask(program, ProgramCall::Query(request), fuel)
                .await?,
        ),
        HostOp::Resource { program, key } => {
            HostReply::Query(reads.ask(program, ProgramCall::Resource(key), fuel).await?)
        }
        HostOp::Crypto(op) => crypto::serve(op),
        HostOp::Replay(replay) => replied(reads.replay(replay, fuel).await?, |root| {
            HostReply::Root(Some(root))
        }),
        HostOp::Client => HostReply::Client(None),
        HostOp::Await { .. } | HostOp::Carry { .. } | HostOp::Defer | HostOp::Resume { .. } => {
            HostReply::Refused(Refusal::new(reason::UNSUPPORTED, "a query does not await"))
        }
        HostOp::Set { .. }
        | HostOp::SetOwned { .. }
        | HostOp::Delete(_)
        | HostOp::BlobPutAlone { .. }
        | HostOp::BlobRelease(_)
        | HostOp::BlobPut { .. }
        | HostOp::BlobReleaseLines { .. }
        | HostOp::BlobHold { .. }
        | HostOp::BlobUnread { .. }
        | HostOp::BlobStow { .. }
        | HostOp::Emit(_)
        | HostOp::Event(_)
        | HostOp::Output(_)
        | HostOp::Respond(_) => {
            HostReply::Refused(Refusal::new(reason::UNSUPPORTED, "a query does not write"))
        }
    };
    Ok(reply)
}

fn opened<T: BorshSerialize>(value: &T) -> Vec<u8> {
    abi::encode(&Open::of(value))
}

fn replied<T>(
    read: std::result::Result<T, Refusal>,
    reply: impl FnOnce(T) -> HostReply,
) -> HostReply {
    match read {
        Ok(value) => reply(value),
        Err(refusal) => HostReply::Refused(refusal),
    }
}
