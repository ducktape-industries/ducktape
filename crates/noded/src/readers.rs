// Who reads what this node answers: every read names what it reads and is judged here, by the
// names the program bound to the access role lists and the account the reader's key acts as.

use std::sync::Arc;

use abi::carrier;
use abi::carrier::access::{Readable, Reader};
use abi::{Origin, ProgramId, Refusal, reason, role};
use axum::extract::FromRequestParts;
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use host::{Layer, Source};

use crate::server::{Reply as Answer, failed};
use crate::turns::Asker;
use crate::view::View;
use crate::wire::{READ_HEADER, read_pass};
use crate::{Context, Daemon};

pub(crate) enum Read<'a> {
    Program(&'a str),
    Chain,
    Blob,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Lists {
    listed: Vec<ProgramId>,
    members: Vec<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub(crate) enum Judged {
    Open,
    Listed { readable: Readable, member: bool },
}

impl Judged {
    pub(crate) fn admitted(&self, read: &Read<'_>) -> Result<(), Refusal> {
        let Judged::Listed { readable, member } = self else {
            return Ok(());
        };
        let admitted = match read {
            Read::Program(program) => !readable.unread.iter().any(|unread| unread == program),
            Read::Chain => *member || readable.unread.is_empty(),
            Read::Blob => *member || readable.account.is_some(),
        };
        match admitted {
            true => Ok(()),
            false => Err(refused(read)),
        }
    }

    pub(crate) fn unread(&self) -> &[ProgramId] {
        match self {
            Judged::Open => &[],
            Judged::Listed { readable, .. } => &readable.unread,
        }
    }
}

fn refused(read: &Read<'_>) -> Refusal {
    let sentence = match read {
        Read::Program(program) => {
            format!("{program} is read only by the readers its read list admits")
        }
        Read::Chain => "blocks, transactions, proofs and the node's records are read only by a member or by a reader every read list admits".to_owned(),
        Read::Blob => "blobs are read only by a member or by a reader whose key acts as an account".to_owned(),
    };
    Refusal::new(reason::UNAUTHORIZED, sentence)
}

pub(crate) async fn judged<E: Context>(
    view: &View<E>,
    key: &[u8],
    time: u64,
) -> host::Result<Result<Judged, Refusal>> {
    let lists = match view.read_lists(time).await? {
        Ok(lists) => lists,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if lists.listed.is_empty() {
        return Ok(Ok(Judged::Open));
    }
    let member = lists.members.iter().any(|member| member == key);
    let unsigned = key.is_empty();
    let readable = match unsigned {
        true => Readable {
            account: None,
            unread: lists.listed.clone(),
        },
        false => match readable(&view.source(), time, Reader::Key(key.to_vec())).await? {
            Ok(readable) => readable,
            Err(refusal) => return Ok(Err(refusal)),
        },
    };
    Ok(Ok(Judged::Listed { readable, member }))
}

pub(crate) async fn judge<E: Context>(
    asker: &Asker,
    view: Arc<View<E>>,
    key: Vec<u8>,
    time: u64,
) -> crate::Result<Result<Judged, Refusal>> {
    let judging = move || tokio::runtime::Handle::current().block_on(judged(&view, &key, time));
    asker.offload(judging).await?.map_err(crate::Error::from)
}

pub(crate) async fn lists<E: Context>(
    source: &Source<'_, E>,
    time: u64,
) -> host::Result<Result<Lists, Refusal>> {
    let unsigned = match readable(source, time, Reader::Key(Vec::new())).await? {
        Ok(unsigned) => unsigned,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if unsigned.unread.is_empty() {
        return Ok(Ok(Lists::default()));
    }
    let members = match members(source, time).await? {
        Ok(members) => members,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(Ok(Lists {
        listed: unsigned.unread,
        members,
    }))
}

async fn readable<E: Context>(
    source: &Source<'_, E>,
    time: u64,
    reader: Reader,
) -> host::Result<Result<Readable, Refusal>> {
    if source.roles().get(role::ACCESS).is_none() {
        return Ok(Ok(Readable {
            account: None,
            unread: Vec::new(),
        }));
    }
    let asked = carrier::Read::Access(carrier::access::Read::Readable { reader });
    let answer = source
        .query(
            Layer::Confirmed,
            time,
            Origin::System,
            carrier::PROGRAM,
            abi::encode(&asked),
        )
        .await?;
    Ok(answer.and_then(|bytes| match abi::decode(&bytes)? {
        carrier::Answer::Access(carrier::access::Answer::Readable(readable)) => Ok(readable),
        _ => Err(Refusal::new(
            reason::INVALID_INPUT,
            "the access program answered Readable with another answer",
        )),
    }))
}

async fn members<E: Context>(
    source: &Source<'_, E>,
    time: u64,
) -> host::Result<Result<Vec<Vec<u8>>, Refusal>> {
    let asked = carrier::Read::Valset(carrier::valset::Read::Members);
    let answer = source
        .query(
            Layer::Confirmed,
            time,
            Origin::System,
            carrier::PROGRAM,
            abi::encode(&asked),
        )
        .await?;
    Ok(answer.and_then(|bytes| match abi::decode(&bytes)? {
        carrier::Answer::Valset(carrier::valset::Answer::Members(members)) => {
            Ok(members.into_iter().map(|member| member.key).collect())
        }
        _ => Err(Refusal::new(
            reason::INVALID_INPUT,
            "the validators program answered Members with another answer",
        )),
    }))
}

/// Who reads, by the key their pass proves (none for a request without one), and in whose turns.
pub(crate) struct Pass {
    pub(crate) reader: Vec<u8>,
    pub(crate) asker: Asker,
}

impl<E: Context> FromRequestParts<Arc<Daemon<E>>> for Pass {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut Parts,
        daemon: &Arc<Daemon<E>>,
    ) -> Result<Pass, Response> {
        let asker = crate::turns::asker(parts, &daemon.turns);
        Pass::checked(daemon, asker, carried(parts)).await
    }
}

impl Pass {
    pub(crate) async fn checked<E: Context>(
        daemon: &Arc<Daemon<E>>,
        asker: Asker,
        carried: Option<String>,
    ) -> Result<Pass, Response> {
        let Some(carried) = carried else {
            let reader = Vec::new();
            return Ok(Pass { reader, asker });
        };
        match passed(daemon, &asker, &carried).await {
            Ok(Ok(pass)) => Ok(pass),
            Ok(Err(refusal)) => Err(Answer::<()>::Refused(refusal).into_response()),
            Err(error) => Err(failed::<()>(error).into_response()),
        }
    }
}

fn carried(parts: &Parts) -> Option<String> {
    let said = |name: &str| parts.headers.get(name)?.to_str().ok();
    let protocols = said(SEC_WEBSOCKET_PROTOCOL.as_str());
    read_pass(said(READ_HEADER), protocols, parts.uri.query()).map(str::to_owned)
}

fn framed(carried: &str) -> Result<Bytes, Refusal> {
    let refused = |_| {
        let why = "a read pass is a frame signed under ducktape:read, in hex";
        Refusal::new(reason::INVALID_INPUT, why)
    };
    hex::decode(carried).map(Bytes::from).map_err(refused)
}

async fn passed<E: Context>(
    daemon: &Daemon<E>,
    asker: &Asker,
    carried: &str,
) -> crate::Result<Result<Pass, Refusal>> {
    let frame = match framed(carried) {
        Ok(frame) => frame,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let check = |frame: Bytes, network: &[u8]| node::verify_read(&frame, network);
    let (submission, asker) = match daemon.proven(asker, frame, check).await? {
        Ok(proven) => proven,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let fresh = daemon.view()?.source().fresh(&submission)?;
    if let Err(refusal) = fresh {
        return Ok(Err(refusal));
    }
    asker.recognised();
    Ok(Ok(Pass {
        reader: submission.signer,
        asker,
    }))
}

#[cfg(test)]
mod tests;
