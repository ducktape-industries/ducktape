// Signed and unsigned queries and scans, judged at the newest applied view their anchor names
// and by what their signer may read, then read from a layer of the node or a pinned view in their
// asker's turn.

use abi::{Entry, Origin, ProgramId, Refusal, Scan, reason};
use host::{Layer, Source, Submission, Tip};
use tokio::sync::watch;

use crate::Context;
use crate::readers::{Admitted, Read, Whom};
use crate::turns::Asker;
use crate::view::{Current, Newest, Reading, View};
use crate::wire::MOST_LISTED;
use crate::wire::health::Way;

#[derive(Clone)]
pub(crate) enum VerifiedAsk {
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
    judging: Newest<E>,
    asking: VerifiedAsk,
    layer: Layer,
    time: u64,
}

pub(crate) struct Chain<'a, E: Context> {
    pub(crate) current: &'a Current<E>,
    pub(crate) tips: watch::Receiver<u64>,
    pub(crate) finalized: &'a watch::Receiver<u64>,
}

pub(crate) enum At<'a, E: Context> {
    Newest(Chain<'a, E>),
    Pinned {
        chain: Chain<'a, E>,
        view: std::sync::Arc<View<E>>,
    },
}

type Viewed<E> = (Newest<E>, Reading<E>);

async fn prepared<E: Context>(
    at: At<'_, E>,
    layer: Layer,
    asking: VerifiedAsk,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<Prepared<E>, Refusal>> {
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
                Layer::Confirmed => Reading::Confirmed(judging.view.clone()),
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
) -> crate::Result<Newest<E>> {
    match asking {
        VerifiedAsk::Signed(submission) => judged_at(chain, submission.anchor).await,
        VerifiedAsk::Unsigned { .. } => chain.current.newest(),
    }
}

/// What judges a frame anchored at `anchor`: the newest applied view, once that block is applied. A layer over
/// the applied blocks may be read a block behind them, and knows nothing yet of the head this node tells.
pub(crate) async fn judged_at<E: Context>(
    chain: Chain<'_, E>,
    anchor: Tip,
) -> crate::Result<Newest<E>> {
    let current = chain.current;
    let applied = current.for_anchor(chain.tips, chain.finalized, anchor.height);
    Ok(current.foreseeing(applied.await?))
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
    blobs: &impl crate::placing::Gives,
    chain: Chain<'_, E>,
    layer: Layer,
    ask: VerifiedAsk,
    asker: &Asker,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<(ProgramId, host::Queried), Refusal>> {
    let prepared = match prepared(At::Newest(chain), layer, ask, now).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let hears = prepared.judging.asking.of(asker.by(), Way::Once);
    let introduced = asker.introduced();
    let prepared = std::sync::Arc::new(prepared);
    let in_turn = |asking| asker.offload(asking);
    let answered = crate::placing::with_bodies(blobs, in_turn, |lent| {
        let (prepared, hears) = (prepared.clone(), hears.clone());
        move || {
            tokio::runtime::Handle::current().block_on(asked(&prepared, &lent, &hears, introduced))
        }
    });
    Ok(answered.await?.and_then(|answer| answer))
}

pub(crate) async fn scan<E: Context>(
    at: At<'_, E>,
    layer: Layer,
    ask: VerifiedAsk,
    asker: &Asker,
    now: impl FnOnce() -> u64 + Send,
) -> crate::Result<Result<Vec<Entry>, Refusal>> {
    let prepared = match prepared(at, layer, ask, now).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let introduced = asker.introduced();
    let scanning = asker.offload(move || {
        let Prepared {
            reading,
            judging,
            asking,
            layer,
            time,
        } = prepared;
        let source = reading.source();
        tokio::runtime::Handle::current()
            .block_on(scanned(&source, &judging, layer, asking, time, introduced))
    });
    scanning.await?.map_err(crate::Error::from)
}

async fn asking_of<E: Context>(
    judging: &Newest<E>,
    ask: VerifiedAsk,
    time: u64,
) -> host::Result<Result<Asking, Refusal>> {
    let (target, payload) = match ask {
        VerifiedAsk::Signed(submission) => return signed_query(&judging.source(), submission),
        VerifiedAsk::Unsigned { target, payload } => (target, payload),
    };
    let readers = match judging.readers(time).await? {
        Ok(readers) => readers,
        Err(refusal) => return Ok(Err(refusal)),
    };
    Ok(readers.unsigned().map(|()| Asking {
        reader: Vec::new(),
        target,
        payload,
    }))
}

async fn asked<E: Context>(
    prepared: &Prepared<E>,
    lent: &blob::Stage,
    hears: &crate::census::Asking,
    introduced: bool,
) -> host::Result<Result<(ProgramId, host::Queried), Refusal>> {
    let Prepared {
        reading,
        judging,
        asking,
        layer,
        time,
    } = prepared;
    let (source, layer, time) = (&reading.source().heard_by(hears), *layer, *time);
    let Asking {
        reader,
        target,
        payload,
    } = match asking_of(judging, asking.clone(), time).await? {
        Ok(asking) => asking,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let reached = match source.reached(&target, &payload) {
        Ok(reached) => reached,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let read = Read::asked(&reached, &payload);
    let whom = Whom {
        key: &reader,
        introduced,
    };
    match crate::readers::admitted(judging, whom, time, &read).await? {
        Ok(Admitted::Whole) => {}
        Ok(Admitted::KeysAlone(answer)) => {
            let queried = host::Queried {
                answer: Ok(answer),
                fuel: 0,
                ran_out: false,
            };
            return Ok(Ok((target, queried)));
        }
        Err(refusal) => return Ok(Err(refusal)),
    }
    let origin = Origin::External(reader);
    let queried = source
        .queried_with(lent, layer, time, origin, &target, payload)
        .await?;
    Ok(Ok((target, queried)))
}

async fn scanned<E: Context>(
    source: &Source<'_, E>,
    judging: &Newest<E>,
    layer: Layer,
    ask: VerifiedAsk,
    time: u64,
    introduced: bool,
) -> host::Result<Result<Vec<Entry>, Refusal>> {
    let Asking {
        reader,
        target,
        payload,
    } = match asking_of(judging, ask, time).await? {
        Ok(asking) => asking,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let asked: Scan = match abi::decode(&payload) {
        Ok(asked) => asked,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let read = Read::Scan {
        program: &target,
        scan: &asked,
    };
    let whom = Whom {
        key: &reader,
        introduced,
    };
    if let Err(refusal) = crate::readers::admitted(judging, whom, time, &read).await? {
        return Ok(Err(refusal));
    }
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
    if let Err(refusal) = source.fresh(submission.anchor, &submission.id())? {
        return Ok(Err(refusal));
    }
    Ok(Ok(Asking {
        reader: submission.signer,
        target: submission.target,
        payload: submission.payload,
    }))
}

#[cfg(test)]
mod tests;
