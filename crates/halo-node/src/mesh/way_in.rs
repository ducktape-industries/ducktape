//! The member a halo goes through: of those it dials and holds a link to, the first whose node told
//! it a head at or past the height its light node trusts the chain to have passed. A node before that
//! height answers from the past, so it is passed over until its heads come that far.
use std::future::Future;
use std::sync::Arc;

use commonware_cryptography::ed25519::PublicKey;
use futures::stream::BoxStream;
use futures::{Stream, StreamExt as _, TryFutureExt as _};
use halo::{Class, Links, Plane};
use halo_lane::LANE as HALO_LANE;
use node_client::wire::Head;
use tokio::sync::{mpsc, watch};

use super::TARGET;
use crate::tunnel::{Guide, Unopened, Way};

#[cfg(test)]
mod tests;

/// Whether the halo has a member to go through.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WayIn {
    /// This one, whose node is at the chain's present.
    Through(Box<Way>),
    /// None yet: a linked member has still to tell how far its node has come.
    Asking,
    /// None, and why.
    Away(Why),
}

impl WayIn {
    pub(crate) fn through(&self) -> Option<&Way> {
        match self {
            WayIn::Through(way) => Some(way),
            WayIn::Asking | WayIn::Away(_) => None,
        }
    }
}

/// Why no member the halo dials is one to go through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum Why {
    /// None holds a link.
    #[error("the halo holds no link to any member of its network")]
    Unlinked,
    /// Every linked one's node is before the height the halo trusts.
    #[error(
        "the node of every member the halo is linked to is behind the chain it already followed"
    )]
    Behind,
    /// A linked one refused its heads, and asked again it may tell them.
    #[error("no member the halo is linked to told it where the chain is now")]
    Untold,
}

/// Takes a connection to the way in, and has the members asked again once where it was refused.
#[derive(Clone)]
pub(crate) struct Passing {
    way_in: watch::Receiver<WayIn>,
    at: WayIn,
    refused: Option<mpsc::UnboundedSender<WayIn>>,
}

impl Passing {
    pub(crate) fn to(
        way_in: watch::Receiver<WayIn>,
        refused: mpsc::UnboundedSender<WayIn>,
    ) -> Passing {
        Passing {
            way_in,
            at: WayIn::Asking,
            refused: Some(refused),
        }
    }

    async fn moved_past(&mut self, before: Unopened) -> Option<()> {
        match before {
            Unopened::Unlinked => {}
            Unopened::NoNode | Unopened::Refused => {
                self.refused.take()?.send(self.at.clone()).ok()?;
            }
        }
        self.way_in.changed().await.ok()
    }
}

impl Guide for Passing {
    async fn next(&mut self, mut before: Option<Unopened>) -> Option<PublicKey> {
        loop {
            if let Some(before) = before {
                self.moved_past(before).await?;
            }
            self.at = self.way_in.borrow_and_update().clone();
            before = Some(match &self.at {
                WayIn::Through(way) => return Some(way.member.clone()),
                WayIn::Asking | WayIn::Away(Why::Unlinked | Why::Behind) => Unopened::Unlinked,
                WayIn::Away(Why::Untold) => Unopened::Refused,
            });
        }
    }
}

/// What a candidate's node has told, in the order it comes nearer to being the way in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Standing {
    /// Only heads before the trusted height.
    Behind,
    /// No head: it refused them, or ended them first.
    Untold,
    /// Nothing yet.
    Asked,
    /// A head at or past the trusted height.
    Current,
}

/// A linked member asked for its heads.
struct Candidate {
    way: Way,
    heads: BoxStream<'static, node_client::Result<Head>>,
    standing: Standing,
}

/// What may move the way in.
enum Event {
    /// The members the halo dials, or their links, changed.
    Linked,
    /// The candidate at this place told a head.
    Told(usize, Head),
    /// The heads of the candidate at this place ended, or never opened.
    Ended(usize, node_client::Error),
    /// A connection was refused while the way in stood so.
    Refused(WayIn),
    /// The halo stopped.
    Stopped,
}

pub(crate) async fn heads_of(
    plane: Plane<Arc<Links>>,
    member: PublicKey,
) -> node_client::Result<impl Stream<Item = node_client::Result<Head>>> {
    let opened = plane.open(HALO_LANE, &member, Class::Member, &[]).await;
    let stream = opened.map_err(std::io::Error::other)?;
    node_client::heads_over(Box::pin(stream)).await
}

pub(crate) async fn chosen<F, S>(
    mut linked: watch::Receiver<Vec<Way>>,
    mut refused: mpsc::UnboundedReceiver<WayIn>,
    heads: impl Fn(PublicKey) -> F,
    trusted_height: impl Fn() -> u64,
    way_in: watch::Sender<WayIn>,
    moving: Arc<watch::Sender<u64>>,
) where
    F: Future<Output = node_client::Result<S>> + Send + 'static,
    S: Stream<Item = node_client::Result<Head>> + Send + 'static,
{
    let ask = |way: Way| Candidate {
        heads: heads(way.member.clone()).try_flatten_stream().boxed(),
        way,
        standing: Standing::Asked,
    };
    let mut candidates = Vec::new();
    loop {
        let links = linked.borrow_and_update().clone();
        candidates = up_to_the_first_current(candidates, links, &ask);
        moved_to(way_in_of(&candidates), &way_in, &moving);
        let event = tokio::select! {
            event = relinked(&mut linked) => event,
            event = told_by(&mut candidates) => event,
            Some(at) = refused.recv() => Event::Refused(at),
        };
        match event {
            Event::Linked => {}
            Event::Told(at, head) => candidates[at].heard(head.height, trusted_height()),
            Event::Ended(at, why) => ended(&mut candidates[at], &why, &ask),
            Event::Refused(at) => asked_again(&mut candidates, &at, &way_in.borrow(), &ask),
            Event::Stopped => return,
        }
    }
}

impl Candidate {
    fn heard(&mut self, height: u64, trusted_height: u64) {
        let came_so_far = height >= trusted_height;
        let now = match (self.standing, came_so_far) {
            (Standing::Current, _) | (_, true) => Standing::Current,
            (Standing::Behind | Standing::Untold | Standing::Asked, false) => Standing::Behind,
        };
        let found_behind = now == Standing::Behind && self.standing != now;
        if found_behind {
            tracing::info!(
                target: TARGET,
                event = "halo_member_behind",
                member = %self.way.member,
                height,
                trusted_height,
                "a linked member's node is behind the chain the halo already followed; the halo passes it over until its heads come that far"
            );
        }
        self.standing = now;
    }
}

fn up_to_the_first_current(
    mut held: Vec<Candidate>,
    linked: Vec<Way>,
    ask: &impl Fn(Way) -> Candidate,
) -> Vec<Candidate> {
    let mut candidates = Vec::with_capacity(linked.len());
    for way in linked {
        let asked = held.iter().position(|candidate| candidate.way == way);
        let candidate = match asked {
            Some(at) => held.swap_remove(at),
            None => ask(way),
        };
        let current = candidate.standing == Standing::Current;
        candidates.push(candidate);
        if current {
            break;
        }
    }
    candidates
}

fn way_in_of(candidates: &[Candidate]) -> WayIn {
    let nearest = candidates.iter().max_by_key(|asked| asked.standing);
    let Some(nearest) = nearest else {
        return WayIn::Away(Why::Unlinked);
    };
    match nearest.standing {
        Standing::Current => WayIn::Through(Box::new(nearest.way.clone())),
        Standing::Asked => WayIn::Asking,
        Standing::Untold => WayIn::Away(Why::Untold),
        Standing::Behind => WayIn::Away(Why::Behind),
    }
}

fn moved_to(now: WayIn, way_in: &watch::Sender<WayIn>, moving: &watch::Sender<u64>) {
    let through = now.through().map(|way| way.member.clone());
    let moved = way_in.send_if_modified(|held| {
        let moved = *held != now;
        if moved {
            *held = now;
        }
        moved
    });
    let Some(member) = through.filter(|_| moved) else {
        return;
    };
    tracing::info!(
        target: TARGET,
        event = "halo_goes_through",
        %member,
        "the halo goes through this member, whose node is at the chain's present"
    );
    moving.send_modify(|moves| *moves += 1);
}

async fn relinked(linked: &mut watch::Receiver<Vec<Way>>) -> Event {
    match linked.changed().await {
        Ok(()) => Event::Linked,
        Err(_) => Event::Stopped,
    }
}

async fn told_by(candidates: &mut [Candidate]) -> Event {
    if candidates.is_empty() {
        return std::future::pending().await;
    }
    let nexts = candidates.iter_mut().map(|asked| asked.heads.next());
    let (told, at, _) = futures::future::select_all(nexts).await;
    match told {
        Some(Ok(head)) => Event::Told(at, head),
        Some(Err(why)) => Event::Ended(at, why),
        None => Event::Ended(at, node_client::Error::Closed),
    }
}

fn ended(candidate: &mut Candidate, why: &node_client::Error, ask: &impl Fn(Way) -> Candidate) {
    tracing::debug!(
        target: TARGET,
        event = "halo_member_heads_ended",
        member = %candidate.way.member,
        %why,
        "a linked member's heads ended; one that told a head is asked for them again"
    );
    match candidate.standing {
        Standing::Current | Standing::Behind => *candidate = ask(candidate.way.clone()),
        Standing::Asked | Standing::Untold => {
            candidate.heads = futures::stream::pending().boxed();
            candidate.standing = Standing::Untold;
        }
    }
}

fn asked_again(
    candidates: &mut [Candidate],
    refused_at: &WayIn,
    now: &WayIn,
    ask: &impl Fn(Way) -> Candidate,
) {
    let moved_since = refused_at != now;
    if moved_since {
        return;
    }
    for candidate in candidates {
        match candidate.standing {
            Standing::Current | Standing::Untold => *candidate = ask(candidate.way.clone()),
            Standing::Asked | Standing::Behind => {}
        }
    }
}
