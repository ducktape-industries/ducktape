// Signed and unsigned queries and scans, judged at the newest applied view their anchor names
// and by what their signer may read, then read from a layer of the node or a pinned view.

use abi::carrier::{self, valset};
use abi::kernel::validators::QueryPolicy;
use abi::{Entry, Origin, ProgramId, Refusal, Scan, reason};
use host::{Layer, Source, Submission};
use tokio::sync::watch;

use crate::readers::Read;
use crate::view::{Current, Reading, View};
use crate::wire::{Ask, MOST_LISTED, Query};
use crate::{Context, offload};

enum VerifiedAsk {
    Signed(Submission),
    Unsigned { target: ProgramId, payload: Vec<u8> },
}

struct Asking {
    reader: Vec<u8>,
    target: ProgramId,
    payload: Vec<u8>,
}

struct Prepared<E: Context> {
    reading: Reading<E>,
    judging: std::sync::Arc<View<E>>,
    asking: VerifiedAsk,
    layer: Layer,
    time: u64,
}

struct Chain<'a, E: Context> {
    current: &'a Current<E>,
    tips: watch::Receiver<u64>,
    finalized: &'a watch::Receiver<u64>,
}

enum At<'a, E: Context> {
    Newest(Chain<'a, E>),
    Pinned {
        chain: Chain<'a, E>,
        view: std::sync::Arc<View<E>>,
    },
}

type Viewed<E> = (std::sync::Arc<View<E>>, Reading<E>);

async fn prepared<E: Context>(
    at: At<'_, E>,
    query: Query,
    network: Vec<u8>,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<Prepared<E>, Refusal>> {
    let layer = query.layer;
    let asking = match query.ask {
        Ask::Signed(frame) => {
            let submission = match offload(move || node::verify_query(&frame, &network)).await? {
                Ok(submission) => submission,
                Err(refusal) => return Ok(Err(refusal)),
            };
            VerifiedAsk::Signed(submission)
        }
        Ask::Unsigned { target, payload } => VerifiedAsk::Unsigned { target, payload },
    };
    let (judging, reading) = match viewed(at, &asking, layer).await? {
        Ok(viewed) => viewed,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(Ok(Prepared {
        reading,
        judging,
        asking,
        layer,
        time: now(),
    }))
}

async fn viewed<E: Context>(
    at: At<'_, E>,
    asking: &VerifiedAsk,
    layer: Layer,
) -> crate::Result<Result<Viewed<E>, Refusal>> {
    match at {
        At::Newest(chain) => {
            let current = chain.current;
            let judging = judging(chain, asking).await?;
            let reading = match layer {
                Layer::Confirmed => Reading::Confirmed(judging.clone()),
                Layer::Preconfirmed | Layer::Flushed => current.reading(layer)?,
            };
            Ok(Ok((judging, reading)))
        }
        At::Pinned { chain, view } => {
            let reading = match pinned(view, layer) {
                Ok(reading) => reading,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let judging = judging(chain, asking).await?;
            Ok(Ok((judging, reading)))
        }
    }
}

async fn judging<E: Context>(
    chain: Chain<'_, E>,
    asking: &VerifiedAsk,
) -> crate::Result<std::sync::Arc<View<E>>> {
    match asking {
        VerifiedAsk::Signed(submission) => {
            (chain.current)
                .for_anchor(chain.tips, chain.finalized, submission.anchor.height)
                .await
        }
        VerifiedAsk::Unsigned { .. } => chain.current.view(),
    }
}

fn pinned<E: Context>(view: std::sync::Arc<View<E>>, layer: Layer) -> Result<Reading<E>, Refusal> {
    match layer {
        Layer::Confirmed => Ok(Reading::Confirmed(view)),
        Layer::Preconfirmed | Layer::Flushed => Err(Refusal::new(
            reason::INVALID_INPUT,
            "a pinned read reads the confirmed state of the head it pins",
        )),
    }
}

pub(crate) async fn answer<E: Context>(
    current: &Current<E>,
    tips: watch::Receiver<u64>,
    finalized: &watch::Receiver<u64>,
    query: Query,
    network: Vec<u8>,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<(ProgramId, host::Queried), Refusal>> {
    let chain = Chain {
        current,
        tips,
        finalized,
    };
    let prepared = match prepared(At::Newest(chain), query, network, now).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Err(refusal)),
    };
    offload(move || {
        let Prepared {
            reading,
            judging,
            asking,
            layer,
            time,
        } = prepared;
        let source = reading.source();
        tokio::runtime::Handle::current().block_on(asked(&source, &judging, layer, asking, time))
    })
    .await?
    .map_err(crate::Error::from)
}

pub(crate) async fn scan<E: Context>(
    current: &Current<E>,
    tips: watch::Receiver<u64>,
    finalized: &watch::Receiver<u64>,
    query: Query,
    network: Vec<u8>,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<Vec<Entry>, Refusal>> {
    let chain = Chain {
        current,
        tips,
        finalized,
    };
    scan_at(At::Newest(chain), query, network, now).await
}

pub(crate) async fn scan_pinned<E: Context>(
    current: &Current<E>,
    tips: watch::Receiver<u64>,
    finalized: &watch::Receiver<u64>,
    view: std::sync::Arc<View<E>>,
    query: Query,
    network: Vec<u8>,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<Vec<Entry>, Refusal>> {
    let chain = Chain {
        current,
        tips,
        finalized,
    };
    scan_at(At::Pinned { chain, view }, query, network, now).await
}

async fn scan_at<E: Context>(
    at: At<'_, E>,
    query: Query,
    network: Vec<u8>,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<Vec<Entry>, Refusal>> {
    let prepared = match prepared(at, query, network, now).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Err(refusal)),
    };
    offload(move || {
        let Prepared {
            reading,
            judging,
            asking,
            layer,
            time,
        } = prepared;
        let source = reading.source();
        tokio::runtime::Handle::current().block_on(scanned(&source, &judging, layer, asking, time))
    })
    .await?
    .map_err(crate::Error::from)
}

async fn admitted<E: Context>(
    source: &Source<'_, E>,
    judging: &View<E>,
    layer: Layer,
    ask: VerifiedAsk,
    time: u64,
    reads: impl FnOnce(&Asking) -> Result<ProgramId, Refusal>,
) -> host::Result<Result<Asking, Refusal>> {
    let asking = match ask {
        VerifiedAsk::Signed(submission) => signed_query(&judging.source(), submission)?,
        VerifiedAsk::Unsigned { target, payload } => {
            unsigned_query(source, layer, time, target, payload).await?
        }
    };
    let asking = match asking {
        Ok(asking) => asking,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let admitted = match crate::readers::judged(judging, &asking.reader, time).await? {
        Ok(judged) => reads(&asking).and_then(|program| judged.admitted(&Read::Program(&program))),
        Err(refusal) => Err(refusal),
    };
    Ok(admitted.map(|()| asking))
}

async fn asked<E: Context>(
    source: &Source<'_, E>,
    judging: &View<E>,
    layer: Layer,
    ask: VerifiedAsk,
    time: u64,
) -> host::Result<Result<(ProgramId, host::Queried), Refusal>> {
    let Asking {
        reader,
        target,
        payload,
    } = match admitted(source, judging, layer, ask, time, |asking| {
        let reached = source.reached(&asking.target, &asking.payload)?;
        Ok(reached.program().to_owned())
    })
    .await?
    {
        Ok(asking) => asking,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let origin = Origin::External(reader);
    let queried = source
        .queried(layer, time, origin, &target, payload)
        .await?;
    Ok(Ok((target, queried)))
}

async fn scanned<E: Context>(
    source: &Source<'_, E>,
    judging: &View<E>,
    layer: Layer,
    ask: VerifiedAsk,
    time: u64,
) -> host::Result<Result<Vec<Entry>, Refusal>> {
    let Asking {
        target, payload, ..
    } = match admitted(source, judging, layer, ask, time, |asking| {
        Ok(asking.target.clone())
    })
    .await?
    {
        Ok(asking) => asking,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let asked: Scan = match abi::decode(&payload) {
        Ok(asked) => asked,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let scan = listed(asked);
    Ok(Ok(source.scan(layer, &target, &scan)?))
}

fn listed(asked: Scan) -> Scan {
    let most = u64::from(MOST_LISTED);
    let limit = asked.limit.map_or(most, |limit| limit.min(most));
    Scan {
        limit: Some(limit),
        ..asked
    }
}

fn signed_query<E: Context>(
    source: &Source<'_, E>,
    submission: Submission,
) -> host::Result<Result<Asking, Refusal>> {
    if let Err(refusal) = source.fresh(&submission)? {
        return Ok(Err(refusal));
    }
    Ok(Ok(Asking {
        reader: submission.signer,
        target: submission.target,
        payload: submission.payload,
    }))
}

async fn unsigned_query<E: Context>(
    source: &Source<'_, E>,
    layer: Layer,
    time: u64,
    target: ProgramId,
    payload: Vec<u8>,
) -> host::Result<Result<Asking, Refusal>> {
    let policy = match query_policy(source, layer, time).await? {
        Ok(policy) => policy,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(unsigned_asking(policy, target, payload))
}

fn unsigned_asking(
    policy: QueryPolicy,
    target: ProgramId,
    payload: Vec<u8>,
) -> Result<Asking, Refusal> {
    match policy {
        QueryPolicy::Open => Ok(Asking {
            reader: Vec::new(),
            target,
            payload,
        }),
        QueryPolicy::Signed => Err(Refusal::new(
            reason::UNAUTHORIZED,
            "this network answers only signed queries",
        )),
    }
}

fn unanswered(refusal: Refusal) -> Refusal {
    Refusal::new(
        reason::UNAUTHORIZED,
        format!(
            "the validators program does not answer QueryPolicy, so this network answers only \
             signed queries: {}: {}",
            refusal.reason, refusal.sentence
        ),
    )
}

pub(crate) async fn carried<E: Context>(
    current: &Current<E>,
    read: carrier::Read,
    time: u64,
) -> Option<carrier::Answer> {
    let view = current.view().ok()?;
    let asked = abi::encode(&read);
    let answered = crate::offload(move || {
        let source = view.source();
        let program = carrier::PROGRAM;
        let asking = source.query(Layer::Confirmed, time, Origin::System, program, asked);
        tokio::runtime::Handle::current().block_on(asking)
    })
    .await;
    let bytes = answered.ok()?.ok()?.ok()?;
    abi::decode(&bytes).ok()
}

async fn query_policy<E: Context>(
    source: &Source<'_, E>,
    layer: Layer,
    time: u64,
) -> host::Result<Result<QueryPolicy, Refusal>> {
    let asked = abi::encode(&carrier::Read::Valset(valset::Read::QueryPolicy));
    let answer = source
        .query(layer, time, Origin::System, carrier::PROGRAM, asked)
        .await?;
    Ok(answer
        .map_err(unanswered)
        .and_then(|bytes| match abi::decode(&bytes)? {
            carrier::Answer::Valset(valset::Answer::QueryPolicy(policy)) => Ok(policy),
            _ => Err(Refusal::new(
                reason::INVALID_INPUT,
                "the validators program answered QueryPolicy with another answer",
            )),
        }))
}

#[cfg(test)]
mod tests;
