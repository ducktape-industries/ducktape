//! A placement's follows: the writes under a program's key prefixes, seeded first from where the
//! placement it replaced was last handed them, then in block order, each block once; a cut stream
//! is handed as Cut and opened again, and an open the node refuses is told once and asked again at
//! each head.
use std::sync::Arc;

use abi::ProgramId;
use abi::role::halo::{Event, FollowAsk, Seeding};
use futures::{Stream, StreamExt as _};
use node_client::wire::Pushed;
use tokio::sync::watch;

use super::run::{Placed, Served, Window};
use super::state;

#[cfg(test)]
mod tests;

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// The rows a follow hands, the same whichever code asks it and under whatever number.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Follow {
    program: ProgramId,
    prefixes: Vec<Vec<u8>>,
}

impl Follow {
    pub(crate) fn of(ask: &FollowAsk) -> Follow {
        Follow {
            program: ask.program.clone(),
            prefixes: ask.prefixes.clone(),
        }
    }
}

pub(crate) async fn followed(served: Arc<Served>, placed: Arc<Placed>, ask: FollowAsk) {
    let start = placed.handing.window(&ask);
    let (mut since, mut after) = (start.since, start.after);
    loop {
        let mut heads = served.newest.subscribe();
        let open = || served.client.follow(&ask.program, &ask.prefixes);
        let refused = |why| hand(&served, &placed, &ask, Event::Cut { id: ask.id, why });
        let Some(stream) = opened(&mut heads, open, refused).await else {
            return;
        };
        let why = carried(&served, &placed, &ask, stream, &mut since, after).await;
        hand(&served, &placed, &ask, Event::Cut { id: ask.id, why }).await;
        after = Seeding::Cut;
    }
}

pub(super) async fn opened<T, H, F, G>(
    heads: &mut watch::Receiver<H>,
    open: impl Fn() -> F,
    refused: impl Fn(String) -> G,
) -> Option<T>
where
    F: Future<Output = node_client::Result<T>>,
    G: Future<Output = ()>,
{
    let mut told = false;
    loop {
        heads.borrow_and_update();
        let error = match state::asked(&open, heads, "follow").await {
            Ok(stream) => return Some(stream),
            Err(error) => error,
        };
        if !told {
            refused(format!("the node refused the follow: {error}")).await;
            told = true;
        }
        if heads.changed().await.is_err() {
            return None;
        }
    }
}

async fn carried(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    ask: &FollowAsk,
    mut stream: impl Stream<Item = node_client::Result<Pushed>> + Unpin,
    since: &mut u64,
    after: Seeding,
) -> String {
    let mut entries = Vec::new();
    loop {
        let pushed = match stream.next().await {
            Some(Ok(pushed)) => pushed,
            Some(Err(error)) => return error.to_string(),
            None => return "the node ended the follow".to_owned(),
        };
        let Some(event) = told(pushed, ask.id, *since, after, &mut entries) else {
            continue;
        };
        *since = handed_height(&event).unwrap_or(*since);
        hand(served, placed, ask, event).await;
    }
}

fn told(
    pushed: Pushed,
    id: u32,
    since: u64,
    after: Seeding,
    entries: &mut Entries,
) -> Option<Event> {
    match pushed {
        Pushed::Seed { entries: page, .. } => {
            entries.extend(page);
            None
        }
        Pushed::Seeded { height } => Some(Event::Seeded {
            id,
            since,
            height,
            entries: std::mem::take(entries),
            after,
        }),
        Pushed::Block { height, writes, .. } => changed(id, since, height, writes),
        Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    }
}

fn changed(
    id: u32,
    since: u64,
    height: u64,
    writes: Vec<(Vec<u8>, Option<Vec<u8>>)>,
) -> Option<Event> {
    let wrote = !writes.is_empty();
    wrote.then_some(Event::Changed {
        id,
        since,
        height,
        writes,
    })
}

fn handed_height(event: &Event) -> Option<u64> {
    match event {
        Event::Seeded { height, .. } | Event::Changed { height, .. } => Some(*height),
        Event::Placed { .. }
        | Event::Head { .. }
        | Event::Lane { .. }
        | Event::Unfinished { .. }
        | Event::Cut { .. }
        | Event::Unanswered { .. } => None,
    }
}

fn passed(event: &Event) -> Option<Window> {
    handed_height(event).map(|since| Window {
        since,
        after: Seeding::Cut,
    })
}

async fn hand(served: &Arc<Served>, placed: &Arc<Placed>, ask: &FollowAsk, event: Event) {
    let at = handed_height(&event).unwrap_or(0);
    let mut newest = served.newest.subscribe();
    let reached = newest.wait_for(|head| head.is_some_and(|head| head.height >= at));
    let Ok(head) = reached.await.map(|head| *head) else {
        return;
    };
    let Some(head) = head else {
        return;
    };
    placed.handing.free().await;
    placed.hand_followed(served, ask, passed(&event), event, head);
}
