//! A placement's follows: the writes under a program's key prefixes, seeded first from where the
//! placement it replaced was last handed them, then in block order, each block once; a cut stream
//! is handed as Cut and opened again at the node's next head, and an open it refuses ends it.
use std::sync::Arc;

use abi::role::halo::{Event, FollowAsk, Seeding};
use futures::{Stream, StreamExt as _};
use node_client::wire::Pushed;

use super::run::{Placed, Served, Window};

#[cfg(test)]
mod tests;

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

pub(crate) async fn followed(served: Arc<Served>, placed: Arc<Placed>, ask: FollowAsk) {
    let start = placed.handing.window(&ask);
    let (mut since, mut after) = (start.since, start.after);
    loop {
        let open = || served.client.follow(&ask.program, &ask.prefixes);
        let stream = match served.asked("follow", open).await {
            Ok(stream) => stream,
            Err(error) => {
                let why = format!("the node refused the follow: {error}");
                return hand(&served, &placed, &ask, Event::Cut { id: ask.id, why }).await;
            }
        };
        let why = carried(&served, &placed, &ask, stream, &mut since, after).await;
        hand(&served, &placed, &ask, Event::Cut { id: ask.id, why }).await;
        after = Seeding::Cut;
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
