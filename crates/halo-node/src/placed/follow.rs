//! A placement's follows: the writes under a program's key prefixes, seeded first, handed to it in
//! block order, each block once, over the window since the last one it was handed; a cut stream is
//! handed as Cut and opened again, and an open the node refuses ends the follow.
use std::sync::Arc;

use abi::role::halo::{Event, FollowAsk, Seeding};
use futures::{Stream, StreamExt as _};
use node_client::wire::Pushed;

use super::run::{self, Placed, Served};

#[cfg(test)]
mod tests;

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

pub(crate) async fn followed(served: Arc<Served>, placed: Arc<Placed>, ask: FollowAsk) {
    let mut since = placed.handing.loaded();
    let mut after = Seeding::Load;
    loop {
        let client = served.client.clone().patient();
        let opened = client.follow(&ask.program, &ask.prefixes).await;
        let stream = match opened {
            Ok(stream) => stream,
            Err(error) => {
                let why = format!("the node refused the follow: {error}");
                return hand(&served, &placed, Event::Cut { id: ask.id, why }).await;
            }
        };
        let why = carried(&served, &placed, ask.id, stream, &mut since, after).await;
        hand(&served, &placed, Event::Cut { id: ask.id, why }).await;
        after = Seeding::Cut;
    }
}

async fn carried(
    served: &Arc<Served>,
    placed: &Arc<Placed>,
    id: u32,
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
        let Some(event) = told(pushed, id, *since, after, &mut entries) else {
            continue;
        };
        *since = handed_height(&event).unwrap_or(*since);
        hand(served, placed, event).await;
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

async fn hand(served: &Arc<Served>, placed: &Arc<Placed>, event: Event) {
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
    run::spawn(served, placed, event, head);
}
