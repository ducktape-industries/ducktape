// Who reads what this node answers, judged here for every read by the network's query policy, the read
// lists of the access role and the account the reader's key reads as. A network that answers its own
// alone tells anyone else what its programs let anyone ask, and those programs' code, which says how.
// Any network tells no more to whoever an introducer led here, over a link it carried or as a browser it
// brought, and not that code: such a link lets a key in and carries nothing else, so one the network knows
// is told there whose it is besides, which is how it learns that it is in. Nobody outside or led here so is
// told where the network's computers are: they are answered here with the keys of those alone.
// Under read lists anyone is still told what became of an op, the code of every program that declares
// something, since a list guards what its program answers and never its code, and the rows a program
// declares, unless its list keeps the reader from it.

use std::collections::BTreeMap;
use std::sync::Arc;

use abi::carrier;
use abi::carrier::access::Reader;
use abi::carrier::valset;
use abi::kernel::validators::{Member, QueryPolicy};
use abi::prove::Asked;
use abi::section::anyone::{Anyone, SECTION};
use abi::{AccountNumber, BlobId, Origin, ProgramId, Refusal, Root, Scan, prove, reason, role};
use arc_swap::ArcSwap;
use axum::extract::FromRequestParts;
use axum::http::header::SEC_WEBSOCKET_PROTOCOL;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use host::{Layer, Reached, ReadSet, Source, Submission};
use wasmparser::{Parser, Payload};

use crate::server::{Reply as Answer, failed};
use crate::turns::Asker;
use crate::view::{Newest, View};
use crate::wire::{READ_HEADER, read_pass};
use crate::{Context, Daemon};

#[derive(Clone, Copy)]
pub(crate) enum Read<'a> {
    Query {
        program: &'a str,
        request: &'a [u8],
    },
    Carried {
        program: &'a str,
        read: &'a carrier::Read,
    },
    /// All a program keeps, followed as it changes.
    Program(&'a str),
    /// The rows of a program in one range of keys.
    Scan {
        program: &'a str,
        scan: &'a Scan,
    },
    /// The rows of a program its caller names, proven.
    Rows {
        program: &'a str,
        rows: &'a [Asked],
    },
    /// What became of one frame, named by its hash.
    Frame,
    /// Another node's lane, dialed as this node.
    Lane,
    Chain,
    Blob,
    Blobs(&'a [BlobId]),
    /// A custom section of each, like the shapes a program is asked in.
    Sections(&'a [BlobId]),
}

/// Whoever asks for a read: the key it is signed by, empty where it is not, and whether an introducer
/// led it here.
#[derive(Clone, Copy)]
pub(crate) struct Whom<'a> {
    pub(crate) key: &'a [u8],
    pub(crate) introduced: bool,
}

/// Whose code says what anyone may ask of it: a program's, or this one where a program runs it.
#[derive(Clone, Copy)]
enum Of<'a> {
    Program(&'a str),
    Code(&'a BlobId),
}

impl<'a> Read<'a> {
    fn asks(&self, asked: &str) -> bool {
        match self {
            Read::Query { program, .. } | Read::Carried { program, .. } => *program == asked,
            _ => false,
        }
    }

    pub(crate) fn asked(reached: &'a Reached, request: &'a [u8]) -> Read<'a> {
        match reached {
            Reached::Program(program) => Read::Query { program, request },
            Reached::Carried { program, read } => Read::Carried { program, read },
        }
    }

    pub(crate) fn proven(asked: &'a light::Prove) -> Read<'a> {
        Read::Rows {
            program: &asked.program,
            rows: &asked.rows,
        }
    }

    /// The same read, of its program by the id that runs now: whoever asks by an id it had before is
    /// answered of the same program, so the same rules say who may.
    fn of_what_runs<E: Context>(self, source: &'a Source<'_, E>) -> Read<'a> {
        match self {
            Read::Query { program, request } => Read::Query {
                program: source.id_now(program),
                request,
            },
            Read::Carried { program, read } => Read::Carried {
                program: source.id_now(program),
                read,
            },
            Read::Program(program) => Read::Program(source.id_now(program)),
            Read::Scan { program, scan } => Read::Scan {
                program: source.id_now(program),
                scan,
            },
            Read::Rows { program, rows } => Read::Rows {
                program: source.id_now(program),
                rows,
            },
            Read::Frame
            | Read::Lane
            | Read::Chain
            | Read::Blob
            | Read::Blobs(_)
            | Read::Sections(_) => self,
        }
    }
}

/// Whom one state of the network lets read. A validators program that has no query policy answers
/// anyone; one that could not say is taken to answer its own alone.
#[derive(Clone, Debug)]
pub(crate) struct Readers {
    policy: Result<QueryPolicy, Refusal>,
    listed: Vec<ProgramId>,
    members: Vec<Vec<u8>>,
}

impl Readers {
    fn closed(&self) -> bool {
        match &self.policy {
            Ok(policy) => *policy == QueryPolicy::Closed,
            Err(refusal) => refusal.reason != reason::UNSUPPORTED,
        }
    }

    pub(crate) fn everyone(&self) -> bool {
        !self.closed() && self.listed.is_empty()
    }

    pub(crate) fn unsigned(&self) -> Result<(), Refusal> {
        match &self.policy {
            Ok(QueryPolicy::Open) => Ok(()),
            Ok(QueryPolicy::Signed | QueryPolicy::Closed) => Err(Refusal::new(
                reason::UNAUTHORIZED,
                "this network answers only signed queries",
            )),
            Err(refusal) => Err(unanswered(refusal)),
        }
    }
}

fn unanswered(refusal: &Refusal) -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        format!(
            "the validators program does not answer QueryPolicy, so this network answers only \
             signed queries: {}: {}",
            refusal.reason, refusal.sentence
        ),
    )
}

#[derive(Clone, Debug)]
pub(crate) enum Judged {
    Open,
    Listed {
        /// The programs whose read lists keep the reader out.
        unread: Vec<ProgramId>,
        /// An account's key or a member's.
        own: bool,
        member: bool,
    },
    /// Neither an account's key nor a member's, on a network that answers its own alone.
    Outside {
        members: Vec<Vec<u8>>,
    },
    /// Any key an introducer led here, on any network. The programs that keep where its
    /// computers are answer it nothing they are asked by name.
    Introduced {
        members: Vec<Vec<u8>>,
        keep_computers: Vec<ProgramId>,
        /// How the key is judged over a link of its own, where it is an account's or a member's: identity
        /// answers it so, which is how it learns that it was let in.
        itself: Option<Box<Judged>>,
        identity: Option<ProgramId>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Admitted {
    Whole,
    KeysAlone(Vec<u8>),
}

impl Judged {
    fn admitted(
        &self,
        read: &Read<'_>,
        declared: impl Fn(Of<'_>) -> host::Result<Arc<Anyone>>,
    ) -> host::Result<Result<Admitted, Refusal>> {
        let (admitted, refused) = match self {
            Judged::Open => return Ok(Ok(Admitted::Whole)),
            Judged::Listed {
                unread,
                own,
                member,
            } => {
                let keeps_out = |program: &str| unread.iter().any(|unread| unread == program);
                let admitted = match read {
                    Read::Query { program, .. }
                    | Read::Carried { program, .. }
                    | Read::Scan { program, .. }
                    | Read::Program(program) => !keeps_out(program),
                    Read::Chain => *member || unread.is_empty(),
                    Read::Rows { program, .. } => {
                        *member
                            || unread.is_empty()
                            || (!keeps_out(program) && for_anyone(read, declared)?)
                    }
                    Read::Blob | Read::Blobs(_) | Read::Sections(_) => {
                        *own || for_anyone(read, declared)?
                    }
                    Read::Frame | Read::Lane => true,
                };
                (admitted, unlisted(read))
            }
            Judged::Outside { .. } => (for_anyone(read, declared)?, outside()),
            Judged::Introduced {
                itself: Some(itself),
                identity: Some(identity),
                ..
            } if read.asks(identity) => return itself.admitted(read, declared),
            Judged::Introduced { keep_computers, .. } => {
                let told =
                    !names_its_computers(read, keep_computers) && for_anyone(read, declared)?;
                (told, introduced())
            }
        };
        match admitted {
            true => Ok(Ok(self.told(read))),
            false => Ok(Err(refused)),
        }
    }

    fn told(&self, read: &Read<'_>) -> Admitted {
        let answer = match self {
            Judged::Open | Judged::Listed { .. } => None,
            Judged::Outside { members } | Judged::Introduced { members, .. } => {
                keys_alone(read, members)
            }
        };
        match answer {
            Some(answer) => Admitted::KeysAlone(abi::encode(&carrier::Answer::Valset(answer))),
            None => Admitted::Whole,
        }
    }
}

/// The network's computers, each by its key and with no address. `HaloCleared` names the members that
/// are reached at no address of their own, so to whoever is told none it names them all.
fn keys_alone(read: &Read<'_>, members: &[Vec<u8>]) -> Option<valset::Answer> {
    let Read::Carried {
        read: carrier::Read::Valset(read),
        ..
    } = read
    else {
        return None;
    };
    match read {
        valset::Read::Members => {
            let unaddressed = |key: &Vec<u8>| Member {
                key: key.clone(),
                address: None,
                halo: String::new(),
            };
            let members = members.iter().map(unaddressed);
            Some(valset::Answer::Members(members.collect()))
        }
        valset::Read::HaloCleared => Some(valset::Answer::HaloCleared(members.to_vec())),
        _ => None,
    }
}

fn for_anyone(
    read: &Read<'_>,
    declared: impl Fn(Of<'_>) -> host::Result<Arc<Anyone>>,
) -> host::Result<bool> {
    Ok(match read {
        Read::Carried { read, .. } => read.for_anyone(),
        Read::Query { program, request } => match request.first() {
            Some(tag) => declared(Of::Program(program))?.queries.contains(tag),
            None => false,
        },
        Read::Rows { program, rows } => {
            let declared = declared(Of::Program(program))?;
            rows.iter().all(|row| declared.rows.contains(&row.key))
        }
        Read::Blobs(ids) | Read::Sections(ids) => {
            for id in *ids {
                let asked_by_nobody = *declared(Of::Code(id))? == Anyone::default();
                if asked_by_nobody {
                    return Ok(false);
                }
            }
            true
        }
        Read::Scan { program, scan } => {
            *program == prove::NETWORK && prove::scans_validators_alone(scan)
        }
        Read::Frame => true,
        Read::Program(_) | Read::Lane | Read::Chain | Read::Blob => false,
    })
}

/// Whether an answer may say which computers are the network's and whose, or is a program's code, which
/// is long. Neither is for whoever holds the network's link alone.
fn names_its_computers(read: &Read<'_>, keep_computers: &[ProgramId]) -> bool {
    match read {
        Read::Carried { read, .. } => {
            matches!(read, carrier::Read::Halo(carrier::halo::Read::Node { .. }))
        }
        Read::Rows { program, .. } => *program != prove::NETWORK,
        Read::Query { program, .. } => keep_computers.iter().any(|keeps| keeps == program),
        Read::Blobs(_) => true,
        Read::Scan { .. }
        | Read::Sections(_)
        | Read::Frame
        | Read::Program(_)
        | Read::Lane
        | Read::Chain
        | Read::Blob => false,
    }
}

pub(crate) fn introduced() -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        "this network answers whoever an introducer led here what its programs let anyone ask, takes what a device needs to be let in, and does more for one it let in once they are linked directly",
    )
}

fn outside() -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        "this network answers its own accounts and computers alone, and this key is none of theirs",
    )
}

fn unknown() -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        "a computer tells where it is only to its network's own accounts and computers, and this key \
         is none of theirs",
    )
}

fn unlisted(read: &Read<'_>) -> Refusal {
    let sentence = match read {
        Read::Query { program, .. }
        | Read::Carried { program, .. }
        | Read::Scan { program, .. }
        | Read::Program(program) => {
            format!("{program} is read only by the readers its read list admits")
        }
        Read::Rows { .. } | Read::Frame | Read::Lane | Read::Chain => "blocks, transactions, proofs and the node's records are read only by a member or by a reader every read list admits".to_owned(),
        Read::Blob | Read::Blobs(_) | Read::Sections(_) => "blobs are read only by a member or by a reader whose key acts as an account, save the code of a program that answers anyone".to_owned(),
    };
    Refusal::new(reason::UNAUTHORIZED, sentence)
}

/// Whether `key` reads as an account or is a member's.
async fn is_known<E: Context>(
    newest: &Newest<E>,
    key: &[u8],
    time: u64,
) -> host::Result<Result<bool, Refusal>> {
    if account(newest, key, time).await?.is_some() {
        return Ok(Ok(true));
    }
    let members = members(&newest.source(), time).await?;
    Ok(members.map(|members| members.iter().any(|member| member == key)))
}

/// How a key an introducer led here is judged.
async fn introduced_to<E: Context>(
    newest: &Newest<E>,
    key: &[u8],
    time: u64,
) -> host::Result<Result<Judged, Refusal>> {
    let source = newest.source();
    let members = match members(&source, time).await? {
        Ok(members) => members,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let member = members.iter().any(|member| member == key);
    let is_known = member || account(newest, key, time).await?.is_some();
    let itself = match is_known {
        true => match linked_as(newest, key, time).await? {
            Ok(itself) => Some(Box::new(itself)),
            Err(refusal) => return Ok(Err(refusal)),
        },
        false => None,
    };
    let keep = [role::VALIDATORS, role::HALO, role::CROSSPOND];
    let keep = keep.into_iter().filter_map(|role| source.role(role).ok());
    Ok(Ok(Judged::Introduced {
        members,
        keep_computers: keep.cloned().collect(),
        itself,
        identity: source.role(role::IDENTITY).ok().cloned(),
    }))
}

async fn judged<E: Context>(
    newest: &Newest<E>,
    whom: Whom<'_>,
    time: u64,
) -> host::Result<Result<Judged, Refusal>> {
    match whom.introduced {
        true => introduced_to(newest, whom.key, time).await,
        false => linked_as(newest, whom.key, time).await,
    }
}

/// How a key is judged over a link of its own.
async fn linked_as<E: Context>(
    newest: &Newest<E>,
    key: &[u8],
    time: u64,
) -> host::Result<Result<Judged, Refusal>> {
    let readers = match newest.readers(time).await? {
        Ok(readers) => readers,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if readers.everyone() {
        return Ok(Ok(Judged::Open));
    }
    let member = readers.members.iter().any(|member| member == key);
    let own = member || account(newest, key, time).await?.is_some();
    let outside = readers.closed() && !own;
    if outside {
        let members = readers.members.clone();
        return Ok(Ok(Judged::Outside { members }));
    }
    if readers.listed.is_empty() {
        return Ok(Ok(Judged::Open));
    }
    let unsigned = key.is_empty();
    let unread = match unsigned {
        true => readers.listed.clone(),
        false => match kept_from(&newest.source(), time, key).await? {
            Ok(unread) => unread,
            Err(refusal) => return Ok(Err(refusal)),
        },
    };
    Ok(Ok(Judged::Listed {
        unread,
        own,
        member,
    }))
}

pub(crate) async fn admitted<E: Context>(
    newest: &Newest<E>,
    whom: Whom<'_>,
    time: u64,
    read: &Read<'_>,
) -> host::Result<Result<Admitted, Refusal>> {
    let judged = match judged(newest, whom, time).await? {
        Ok(judged) => judged,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let source = newest.source();
    let read = read.of_what_runs(&source);
    judged.admitted(&read, |of| newest.recognised().declared(&source, of))
}

pub(crate) async fn judged_on<E: Context>(
    source: &Source<'_, E>,
    key: &[u8],
    time: u64,
) -> host::Result<ReadSet> {
    let reader = Reader::Key(key.to_vec());
    let asked = [
        carrier::Read::Valset(valset::Read::QueryPolicy),
        carrier::Read::Valset(valset::Read::Members),
        carrier::Read::Access(carrier::access::Read::Readable { reader }),
    ];
    let whom = whom_it_reads_as(key).map(carrier::Read::Identity);
    let mut stands_on = ReadSet::default();
    for read in asked.into_iter().chain(whom) {
        let unfilled = source.role(read.role()).is_err();
        if unfilled {
            continue;
        }
        let (_, reads) = source.carried(time, read).await?;
        stands_on.union(reads);
    }
    Ok(stands_on.as_of_the_last_block_too())
}

/// Lets a read that is no query, which nobody is told less of, or refuses it.
pub(crate) async fn admit<E: Context, T: Send + 'static>(
    asker: &Asker,
    newest: Newest<E>,
    key: Vec<u8>,
    time: u64,
    asked: T,
    read: impl for<'a> FnOnce(&'a T) -> Read<'a> + Send + 'static,
) -> crate::Result<Result<T, Refusal>> {
    let introduced = asker.introduced();
    let everyones = newest.read_by_everyone() && !introduced;
    if everyones {
        return Ok(Ok(asked));
    }
    let judging = move || {
        let whom = Whom {
            key: &key,
            introduced,
        };
        let judging = async { admitted(&newest, whom, time, &read(&asked)).await };
        let judged = tokio::runtime::Handle::current().block_on(judging)?;
        Ok::<_, host::Error>(judged.map(|_| asked))
    };
    asker.offload(judging).await?.map_err(crate::Error::from)
}

/// Lets a key that is a member's or reads as an account, whoever the network answers, or refuses it.
pub(crate) async fn known<E: Context>(
    asker: &Asker,
    newest: Newest<E>,
    key: Vec<u8>,
    time: u64,
) -> crate::Result<Result<(), Refusal>> {
    let judging = move || {
        let judging = is_known(&newest, &key, time);
        let judged = tokio::runtime::Handle::current().block_on(judging)?;
        Ok::<_, host::Error>(judged.and_then(|is_known| match is_known {
            true => Ok(()),
            false => Err(unknown()),
        }))
    };
    asker.offload(judging).await?.map_err(crate::Error::from)
}

pub(crate) async fn unread<E: Context>(
    asker: &Asker,
    newest: Newest<E>,
    key: Vec<u8>,
    time: u64,
) -> crate::Result<Result<Vec<ProgramId>, Refusal>> {
    let introduced = asker.introduced();
    let unread = move || {
        let whom = Whom {
            key: &key,
            introduced,
        };
        let judging = judged(&newest, whom, time);
        let judged = match tokio::runtime::Handle::current().block_on(judging)? {
            Ok(judged) => judged,
            Err(refusal) => return Ok(Err(refusal)),
        };
        Ok::<_, host::Error>(Ok(unread_by(&newest, judged)?))
    };
    asker.offload(unread).await?.map_err(crate::Error::from)
}

/// The programs whoever is judged so is not told of. A program that answers anyone is listed to whoever
/// asks, since a computer that joins reads there which of them to ask.
fn unread_by<E: Context>(view: &View<E>, judged: Judged) -> host::Result<Vec<ProgramId>> {
    match judged {
        Judged::Open => Ok(Vec::new()),
        Judged::Listed { unread, .. } => Ok(unread),
        Judged::Outside { .. } | Judged::Introduced { .. } => asked_by_nobody(view),
    }
}

/// Whether `key` is neither an account's nor a member's, on a network that answers its own alone or
/// where an introducer led it here. No key is where the network cannot say whom it answers: what a
/// frame may do is the programs' to say.
pub(crate) async fn is_outside<E: Context>(
    asker: &Asker,
    newest: Newest<E>,
    key: Vec<u8>,
    time: u64,
) -> crate::Result<bool> {
    let introduced = asker.introduced();
    let everyones = newest.read_by_everyone() && !introduced;
    if everyones {
        return Ok(false);
    }
    let judging = move || {
        let whom = Whom {
            key: &key,
            introduced,
        };
        let judging = stands_outside(&newest, whom, time);
        tokio::runtime::Handle::current().block_on(judging)
    };
    asker.offload(judging).await?.map_err(crate::Error::from)
}

async fn stands_outside<E: Context>(
    newest: &Newest<E>,
    whom: Whom<'_>,
    time: u64,
) -> host::Result<bool> {
    let judged = judged(newest, whom, time).await?;
    Ok(matches!(
        judged,
        Ok(Judged::Outside { .. } | Judged::Introduced { itself: None, .. })
    ))
}

/// Whether `asked` may let a key in: a frame to identity gives it an account or puts it on one, one to
/// halo registers a computer, and by one to the carrier a node asks to be enrolled. Of whoever an
/// introducer led here no other is taken.
pub(crate) fn lets_a_key_in<E: Context>(view: &View<E>, asked: &Submission) -> bool {
    if asked.target == carrier::PROGRAM {
        return enrolls(&asked.payload);
    }
    let source = view.source();
    let target = source.id_now(&asked.target);
    let mut let_in = [role::IDENTITY, role::HALO].into_iter();
    let_in.any(|role| source.role(role).is_ok_and(|program| program == target))
}

fn enrolls(act: &[u8]) -> bool {
    let act = abi::decode::<carrier::Act>(act);
    matches!(act, Ok(carrier::Act::Valset(valset::Act::Enroll { .. })))
}

fn asked_by_nobody<E: Context>(view: &View<E>) -> host::Result<Vec<ProgramId>> {
    let source = view.source();
    let mut unread = Vec::new();
    for program in source.programs()?.into_keys() {
        let declared = view.recognised().declared(&source, Of::Program(&program))?;
        let nobody = *declared == Anyone::default();
        if nobody {
            unread.push(program);
        }
    }
    Ok(unread)
}

pub(crate) async fn readers<E: Context>(
    source: &Source<'_, E>,
    time: u64,
) -> host::Result<Result<Readers, Refusal>> {
    let listed = match kept_from(source, time, &[]).await? {
        Ok(listed) => listed,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let mut readers = Readers {
        policy: policy(source, time).await?,
        listed,
        members: Vec::new(),
    };
    if readers.everyone() {
        return Ok(Ok(readers));
    }
    readers.members = match members(source, time).await? {
        Ok(members) => members,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(Ok(readers))
}

async fn carried_answer<E: Context>(
    source: &Source<'_, E>,
    layer: Layer,
    time: u64,
    read: carrier::Read,
) -> host::Result<Result<carrier::Answer, Refusal>> {
    let asked = abi::encode(&read);
    let origin = Origin::System;
    let answering = source.query(layer, time, origin, carrier::PROGRAM, asked);
    Ok(answering.await?.and_then(|bytes| abi::decode(&bytes)))
}

fn another(program: &str, read: &str) -> Refusal {
    Refusal::new(
        reason::INVALID_INPUT,
        format!("the {program} program answered {read} with another answer"),
    )
}

/// The programs whose read lists keep `key` out. Whether it reads as an account is [`account`]'s to
/// say, which also reads what no block holds yet.
async fn kept_from<E: Context>(
    source: &Source<'_, E>,
    time: u64,
    key: &[u8],
) -> host::Result<Result<Vec<ProgramId>, Refusal>> {
    if source.roles().get(role::ACCESS).is_none() {
        return Ok(Ok(Vec::new()));
    }
    let reader = Reader::Key(key.to_vec());
    let asked = carrier::Read::Access(carrier::access::Read::Readable { reader });
    let answer = carried_answer(source, Layer::Confirmed, time, asked).await?;
    Ok(answer.and_then(|answer| match answer {
        carrier::Answer::Access(carrier::access::Answer::Readable(readable)) => Ok(readable.unread),
        _ => Err(another("access", "Readable")),
    }))
}

async fn policy<E: Context>(
    source: &Source<'_, E>,
    time: u64,
) -> host::Result<Result<QueryPolicy, Refusal>> {
    let asked = carrier::Read::Valset(valset::Read::QueryPolicy);
    let answer = carried_answer(source, Layer::Confirmed, time, asked).await?;
    Ok(answer.and_then(|answer| match answer {
        carrier::Answer::Valset(valset::Answer::QueryPolicy(policy)) => Ok(policy),
        _ => Err(another("validators", "QueryPolicy")),
    }))
}

async fn members<E: Context>(
    source: &Source<'_, E>,
    time: u64,
) -> host::Result<Result<Vec<Vec<u8>>, Refusal>> {
    let asked = carrier::Read::Valset(valset::Read::Members);
    let answer = carried_answer(source, Layer::Confirmed, time, asked).await?;
    Ok(answer.and_then(|answer| match answer {
        carrier::Answer::Valset(valset::Answer::Members(members)) => {
            Ok(members.into_iter().map(|member| member.key).collect())
        }
        _ => Err(another("validators", "Members")),
    }))
}

async fn account<E: Context>(
    newest: &Newest<E>,
    key: &[u8],
    time: u64,
) -> host::Result<Option<AccountNumber>> {
    let unsigned = key.is_empty();
    if unsigned {
        return Ok(None);
    }
    let source = newest.source();
    let Some(state) = Identity::of(&source)? else {
        return Ok(None);
    };
    if let Some(account) = newest.recognised().account(&state, key) {
        return Ok(Some(account));
    }
    if let Some(account) = reads_as(&source, Layer::Confirmed, time, key).await? {
        newest.recognised().keep(state, key.to_vec(), account);
        return Ok(Some(account));
    }
    let Some(foreseen) = &newest.foreseen else {
        return Ok(None);
    };
    reads_as(&foreseen.source(), Layer::Preconfirmed, time, key).await
}

/// What asks identity whose reads `key` signs: the next is asked where one is refused.
pub(crate) fn whom_it_reads_as(key: &[u8]) -> [carrier::identity::Read; 2] {
    let reads_as = carrier::identity::Read::ReadsAs(key.to_vec());
    let acts_as_in_an_identity_that_reads_no_reader_keys =
        carrier::identity::Read::Account(key.to_vec());
    [reads_as, acts_as_in_an_identity_that_reads_no_reader_keys]
}

async fn reads_as<E: Context>(
    source: &Source<'_, E>,
    layer: Layer,
    time: u64,
    key: &[u8],
) -> host::Result<Option<AccountNumber>> {
    for asked in whom_it_reads_as(key) {
        let answer = carried_answer(source, layer, time, carrier::Read::Identity(asked)).await?;
        if let Ok(carrier::Answer::Identity(carrier::identity::Answer::Account(account))) = answer {
            return Ok(account);
        }
    }
    Ok(None)
}

/// The state whose answers of a key stand: identity's code and the root of what it keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Identity {
    code: Option<BlobId>,
    root: Option<Root>,
}

impl Identity {
    fn of<E: Context>(source: &Source<'_, E>) -> host::Result<Option<Identity>> {
        let Ok(program) = source.role(role::IDENTITY) else {
            return Ok(None);
        };
        Ok(Some(Identity {
            code: source.code(program),
            root: source.root_of(program)?,
        }))
    }
}

#[derive(Clone, Debug, Default)]
struct Accounts {
    state: Option<Identity>,
    by_key: BTreeMap<Vec<u8>, AccountNumber>,
}

/// What the judge has read, kept from one state to the next: the accounts keys read as, while
/// identity's state stands, and what each code this node ran lets anyone ask. A key with no account
/// is not kept, so asking with made-up keys fills nothing.
#[derive(Default)]
pub(crate) struct Recognised {
    accounts: ArcSwap<Accounts>,
    declared: ArcSwap<BTreeMap<BlobId, Arc<Anyone>>>,
}

impl Recognised {
    fn account(&self, state: &Identity, key: &[u8]) -> Option<AccountNumber> {
        let accounts = self.accounts.load();
        let stands = accounts.state.as_ref() == Some(state);
        accounts.by_key.get(key).copied().filter(|_| stands)
    }

    fn keep(&self, state: Identity, key: Vec<u8>, account: AccountNumber) {
        self.accounts.rcu(|kept| {
            let stands = kept.state.as_ref() == Some(&state);
            let mut by_key = match stands {
                true => kept.by_key.clone(),
                false => BTreeMap::new(),
            };
            by_key.insert(key.clone(), account);
            Accounts {
                state: Some(state.clone()),
                by_key,
            }
        });
    }

    fn declared<E: Context>(
        &self,
        source: &Source<'_, E>,
        of: Of<'_>,
    ) -> host::Result<Arc<Anyone>> {
        let code = match of {
            Of::Program(program) => source.code(program),
            Of::Code(code) => source.programs()?.into_values().find(|runs| runs == code),
        };
        let Some(code) = code else {
            return Ok(Arc::default());
        };
        if let Some(declared) = self.declared.load().get(&code) {
            return Ok(declared.clone());
        }
        let Some(module) = source.code_module(&code)? else {
            return Ok(Arc::default());
        };
        let declared = Arc::new(declared_in(&module));
        self.declared.rcu(|kept| {
            let mut kept = BTreeMap::clone(kept);
            kept.insert(code, declared.clone());
            kept
        });
        Ok(declared)
    }
}

fn declared_in(module: &[u8]) -> Anyone {
    let mut payloads = Parser::new(0).parse_all(module).map_while(Result::ok);
    let section = payloads.find_map(|payload| match payload {
        Payload::CustomSection(custom) if custom.name() == SECTION => Some(custom.data()),
        _ => None,
    });
    let declared = section.and_then(|section| abi::decode(section).ok());
    declared.unwrap_or_default()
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
    let fresh = daemon
        .view()?
        .source()
        .fresh(submission.anchor, &submission.id())?;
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
