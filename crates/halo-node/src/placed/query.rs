//! What `QUERY` answers a placed program, asked as the halo or as a key it keeps: a program's query
//! answered whole by the node, or, where this halo's light node verifies, run here as the kernel runs
//! it, under the id it runs under now, its code and every row it reads proven at the head it pins.
//! What `QUERY_HERE` answers is the named code's own, run here with nothing of the network to read.
#[cfg(test)]
pub(super) mod tests;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{MutexGuard, PoisonError};

use abi::chain::Layer;
use abi::kernel::programs;
use abi::role::halo::{QueryAs, QueryAsk, QueryAt, QueryHere, Row};
use abi::session::Replay;
use abi::stowed::{Readers, Stowage, Stowed};
use abi::{
    Blob, BlobHeader, BlobId, Entry, Env, HostOp, Invocation, Origin, ProgramCall, ProgramId,
    Refusal, Root, Scan, reason,
};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::future::BoxFuture;
use host::PROGRAMS;
use host::query::{Answer, At, Reads, Rows, alone, begun};
use node_client::wire::Head;
use runtime::Code;
use tokio::sync::{Mutex, watch};

use super::run::{AtPin, LetGo, Served, Since, fetched, fetched_from, pinned_env};
use super::tenancy::Tenancy;
use crate::{Seek, Sought};

type Read<T> = Answer<T, Infallible>;

#[derive(Default)]
pub(crate) struct Compiled(std::sync::Mutex<BTreeMap<ProgramId, (BlobId, Code)>>);

impl Compiled {
    fn held(&self) -> MutexGuard<'_, BTreeMap<ProgramId, (BlobId, Code)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn running(&self, program: &str, id: &BlobId) -> Option<Code> {
        let held = self.held();
        let (_, code) = held.get(program).filter(|(held, _)| held == id)?;
        Some(code.clone())
    }

    fn keep(&self, program: &str, id: BlobId, code: Code) {
        self.held().insert(program.to_owned(), (id, code));
    }

    fn forget(&self, program: &str) {
        self.held().remove(program);
    }
}

/// Who asks: the halo's side of the node, and the tenancy the asked programs compute in.
#[derive(Clone, Copy)]
pub(crate) struct Reader<'a> {
    pub(crate) served: &'a Served,
    pub(crate) tenancy: &'a Tenancy,
}

pub(crate) async fn asked(
    reader: Reader<'_>,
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
    answered(reader, at, let_go, asking).await
}

pub(crate) async fn asked_as(
    reader: Reader<'_>,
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
    answered(reader, at, let_go, asking).await
}

pub(crate) async fn asked_at(
    reader: Reader<'_>,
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
    answered(reader, at, let_go, asking).await
}

pub(crate) async fn asked_here(
    reader: Reader<'_>,
    node: &node_client::Client,
    at: &Env,
    payload: &[u8],
) -> Result<Vec<u8>, Refusal> {
    let QueryHere {
        program,
        code,
        query,
    } = abi::decode(payload)?;
    let code = loaded(reader, node, &program, code).await?;
    let (_, env) = begun(as_of(at), &[], Origin::Program(at.me.clone()), program)?;
    alone(&reader.tenancy.runtime, &code, env, query).await
}

struct Asking<'a> {
    floor: u64,
    key: &'a PrivateKey,
    program: ProgramId,
    query: Vec<u8>,
}

async fn answered(
    reader: Reader<'_>,
    at: &Env,
    let_go: &LetGo,
    asking: Asking<'_>,
) -> Result<Vec<u8>, Refusal> {
    let served = reader.served;
    let pinned = served.pinned(Since::Heard, asking.floor).await?;
    let read_at = pinned.at(let_go);
    if !served.light.verifies() {
        let whole = served.asked("query", || whole(read_at.node, &asking)).await;
        return whole.map_err(unanswered);
    }
    let env = pinned_env(at, &read_at.pinned);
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

async fn whole(node: &node_client::Client, asking: &Asking<'_>) -> node_client::Result<Vec<u8>> {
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
    close: Option<impl Fn(u64) -> G>,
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
    reaching(newest, floor, || close(floor), pinned_at).await
}

pub(super) async fn reaching<T, F>(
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
        let (stack, env) = begun(as_of(at), &stack, origin, program)?;
        let reading = Reading {
            reader,
            at,
            pinned,
            me: env.me.clone(),
            stack,
            last: LastBlob::default(),
        };
        let runtime = &reader.tenancy.runtime;
        let invocation = Invocation { env, call };
        let Ok(answer) =
            host::query::answered(&reading, runtime, &code, invocation, &mut None).await;
        answer
    })
}

fn as_of(at: &Env) -> At<'_> {
    At {
        network: &at.network,
        height: at.height,
        time: at.time,
        roles: &at.roles,
    }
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
    let row = Seek {
        key: program.as_bytes().to_vec(),
        value: None,
    };
    let sought = reader.served.sought_at(pinned, PROGRAMS, &[row]).await?;
    let Some(Sought::Written(value)) = sought.first() else {
        reader.tenancy.compiled.forget(program);
        return Ok(None);
    };
    let id: BlobId = abi::decode(value)?;
    loaded(reader, pinned.node, program, id).await.map(Some)
}

async fn loaded(
    reader: Reader<'_>,
    node: &node_client::Client,
    program: &str,
    id: BlobId,
) -> Result<Code, Refusal> {
    let unread = |why: String| Refusal::new(reason::WRONG_STATE, why);
    let compiled = &reader.tenancy.compiled;
    if let Some(code) = compiled.running(program, &id) {
        return Ok(code);
    }
    let mut read = fetched_from(reader.served, node, &[id]).await?;
    let module = (read.pop().flatten())
        .ok_or_else(|| unread(format!("the node does not hold {program}'s code")))?;
    let code =
        (reader.tenancy.runtime.load(&module.body)).map_err(|fault| unread(fault.to_string()))?;
    compiled.keep(program, id, code.clone());
    Ok(code)
}

#[derive(Default)]
struct LastBlob(Mutex<Option<(BlobId, Blob)>>);

impl LastBlob {
    async fn read<F, T>(
        &self,
        id: &BlobId,
        fetch: impl FnOnce() -> F,
        read: impl FnOnce(&Blob) -> T,
    ) -> Result<Option<T>, Refusal>
    where
        F: Future<Output = Result<Option<Blob>, Refusal>>,
    {
        let mut last = self.0.lock().await;
        let held = last.as_ref().is_some_and(|(held, _)| held == id);
        if !held {
            *last = fetch().await?.map(|blob| (*id, blob));
        }
        Ok(last.as_ref().map(|(_, blob)| read(blob)))
    }
}

struct Reading<'a> {
    reader: Reader<'a>,
    at: &'a Env,
    pinned: AtPin<'a>,
    me: ProgramId,
    stack: Vec<ProgramId>,
    last: LastBlob,
}

impl Reading<'_> {
    async fn got(&self, program: &str, key: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
        let row = Seek {
            key: key.to_vec(),
            value: None,
        };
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

    async fn scanned(&self, scan: &Scan) -> Result<Vec<Entry>, Refusal> {
        let entries = self
            .reader
            .served
            .scan_at(self.pinned, &self.me, scan)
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

    async fn stowed(&self, id: &BlobId) -> Result<Option<Stowed>, Refusal> {
        let roster = self.got(host::BLOBS, &abi::encode(id)).await?;
        host::stowed::told(roster.as_deref())
            .map_err(|error| Refusal::new(reason::CORRUPT, error.to_string()))
    }

    async fn of_blob<T>(
        &self,
        id: &BlobId,
        read: impl FnOnce(&Blob) -> T + Send,
    ) -> Result<Option<T>, Refusal> {
        let fetch = || fetched(self.reader.served, self.pinned, *id);
        self.last.read(id, fetch, read).await
    }
}

fn header(blob: &Blob) -> BlobHeader {
    BlobHeader {
        kind: blob.kind.clone(),
        len: blob.body.len() as u64,
    }
}

fn sliced(blob: &Blob, offset: u64, len: u64) -> Vec<u8> {
    let (start, end) = blob::window(blob.body.len() as u64, offset, len);
    blob.body[start as usize..end as usize].to_vec()
}

fn unserved(what: &str) -> Refusal {
    Refusal::new(reason::UNSUPPORTED, format!("a halo serves no {what}"))
}

impl Reads for Reading<'_> {
    type Fault = Infallible;
    type Waiting = ();

    fn version(&self) -> u64 {
        host::protocol::CURRENT
    }

    fn waiting(&self, _op: &HostOp) {}

    async fn get(&self, _rows: Rows, key: &[u8]) -> Read<Option<Vec<u8>>> {
        Ok(self.got(&self.me, key).await)
    }

    async fn scan(&self, _rows: Rows, scan: &Scan, _fuel: &mut Option<u64>) -> Read<Vec<Entry>> {
        Ok(self.scanned(scan).await)
    }

    async fn blob_header(&self, id: &BlobId, _fuel: &mut Option<u64>) -> Read<Option<BlobHeader>> {
        Ok(self.of_blob(id, header).await)
    }

    async fn blob(&self, id: &BlobId, _fuel: &mut Option<u64>) -> Read<Option<Blob>> {
        Ok(self.of_blob(id, Blob::clone).await)
    }

    async fn blob_range(
        &self,
        id: &BlobId,
        offset: u64,
        len: u64,
        _fuel: &mut Option<u64>,
    ) -> Read<Option<Vec<u8>>> {
        let slice = |blob: &Blob| sliced(blob, offset, len);
        Ok(self.of_blob(id, slice).await)
    }

    async fn blob_stowed(&self, id: &BlobId) -> Read<Option<Stowed>> {
        Ok(self.stowed(id).await)
    }

    async fn blob_stowage(&self) -> Read<Stowage> {
        Ok(Err(unserved("word on the bodies no block reads")))
    }

    async fn blob_readers(&self) -> Read<Readers> {
        Ok(Err(unserved("list of the programs that read such a body")))
    }

    async fn root(&self, _program: &str) -> Read<Option<Root>> {
        Ok(Err(unserved("program's root")))
    }

    async fn ask(
        &self,
        program: ProgramId,
        call: ProgramCall,
        _fuel: &mut Option<u64>,
    ) -> Read<Vec<u8>> {
        let origin = Origin::Program(self.me.clone());
        let asked = read(
            self.reader,
            self.at,
            self.pinned,
            self.stack.clone(),
            origin,
            program,
            call,
        );
        Ok(asked.await)
    }

    async fn replay(&self, _replay: Replay, _fuel: &mut Option<u64>) -> Read<Root> {
        Ok(Err(unserved("replay of a session's tick")))
    }
}
