//! The adopted core's blob, fetched for a node that lacks it. A network lets go of a core once it
//! adopts another, so a node that waits at a height it does not run, and whose source serves the
//! core its own state names no more, takes the one the network runs now, which the source proves.
use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};

use abi::BlobId;
use blob::service::{Service, Source};
use halo::Class;
use halo_node::LightNode;
use node_home::adopted::{self, Role};
use tokio::sync::watch;

const LACKS_IT_YET: &str = "source_lacks_it_yet";
const PROVES_NO_CORE: &str = "source_proves_no_core";

/// A core by the protocol version it was adopted for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) version: u64,
    pub(crate) blob: BlobId,
}

/// What the network runs by now, where that is not the core a node waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Now {
    Named(Named),
    /// It adopted no node for this platform.
    Unreleased {
        version: u64,
    },
}

pub(crate) struct CoreSource<S, P> {
    source: S,
    /// Reads which core the network runs now. None for a node that runs the next height: the blocks
    /// it goes on applying tell it.
    runs_now: Option<P>,
    since: watch::Sender<Option<Now>>,
    unproven: AtomicU64,
}

impl<S, P> CoreSource<S, P> {
    pub(crate) fn new(source: S, runs_now: Option<P>) -> Self {
        CoreSource {
            source,
            runs_now,
            since: watch::Sender::new(None),
            unproven: AtomicU64::new(0),
        }
    }
}

impl<S, P, F> Source for CoreSource<S, P>
where
    S: Source + Sync,
    P: Fn() -> F + Sync,
    F: Future<Output = Result<Now, String>> + Send,
{
    /// None once the network no longer runs `id`, and `since` then says what it runs.
    async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        if let Some(framed) = self.source.blob(id).await? {
            return Ok(Some(framed));
        }
        let Some(runs_now) = &self.runs_now else {
            return Err(LACKS_IT_YET);
        };
        match runs_now().await {
            Ok(Now::Named(named)) if named.blob == id => Err(LACKS_IT_YET),
            Ok(now) => {
                self.since.send_replace(Some(now));
                Ok(None)
            }
            Err(why) => {
                let attempts = self.unproven.fetch_add(1, Ordering::Relaxed) + 1;
                let worth_a_line = attempts.is_power_of_two();
                if worth_a_line {
                    tracing::warn!(
                        target: "ducktape::node",
                        event = "core_unproven",
                        ?id,
                        attempts,
                        %why,
                        "the source serves the core this node waits for no more and did not prove which one the network runs now; the node asks again"
                    );
                }
                Err(PROVES_NO_CORE)
            }
        }
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.source.moves()
    }
}

/// Goes on until a core lands, and names it where it is not the one asked for, or until the network
/// proves that it runs none here.
pub(crate) async fn fetched<S, P, F>(
    blobs: &Service,
    asked: BlobId,
    source: &CoreSource<S, P>,
) -> Option<Now>
where
    S: Source + Sync,
    P: Fn() -> F + Sync,
    F: Future<Output = Result<Now, String>> + Send,
{
    let mut since = None;
    let mut told = source.since.subscribe();
    loop {
        let wanted = match since {
            None => asked,
            Some(Now::Named(named)) => named.blob,
            Some(Now::Unreleased { .. }) => return since,
        };
        let landing = blobs.fetch_or(wanted, Class::Critical, Some(source));
        tokio::select! {
            () = landing.landed() => return since,
            _ = told.changed() => since = *told.borrow_and_update(),
        }
    }
}

pub(crate) async fn going_on<A, F>(
    wake: impl Fn(),
    mut moves: watch::Receiver<u64>,
    mut past: u64,
    ahead: A,
) -> Infallible
where
    A: Fn(u64) -> F,
    F: Future<Output = Result<u64, String>>,
{
    loop {
        moves.borrow_and_update();
        let refused = match ahead(past).await {
            Ok(height) => {
                past = height;
                wake();
                continue;
            }
            Err(refused) => refused,
        };
        tracing::warn!(
            target: "ducktape::node",
            event = "core_source_unheard",
            past,
            error = %refused,
            "the source of a node that waits for its core does not say when it passes a block; the node listens again once a member links or one of its links ends"
        );
        let ended = moves.changed().await.is_err();
        if ended {
            return std::future::pending().await;
        }
    }
}

/// What the network runs now, as its validators' records prove it past `after`.
pub(crate) async fn runs_now(light: &LightNode, valset: &str, after: u64) -> Result<Now, String> {
    let (version, core) = halo_node::adopted_last(light, valset, after).await?;
    let node = adopted::blob_named(core.as_ref(), Role::Node, &adopted::platform());
    Ok(match node {
        Some(blob) => Now::Named(Named { version, blob }),
        None => Now::Unreleased { version },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Holds(Option<Vec<u8>>);

    impl Source for Holds {
        async fn blob(&self, _: BlobId) -> Result<Option<Vec<u8>>, &'static str> {
            Ok(self.0.clone())
        }

        fn moves(&self) -> watch::Receiver<u64> {
            watch::Sender::new(0).subscribe()
        }
    }

    fn core(byte: u8) -> BlobId {
        BlobId::Sha256([byte; 32])
    }

    fn lets_go(
        now: Result<Now, String>,
    ) -> CoreSource<Holds, impl Fn() -> std::future::Ready<Result<Now, String>>> {
        CoreSource::new(Holds(None), Some(move || std::future::ready(now.clone())))
    }

    #[tokio::test]
    async fn a_source_that_lacks_the_core_yet_is_a_miss_and_never_the_end_of_the_fetch() {
        let unread = |asks: bool| {
            asks.then_some(|| std::future::ready(Err::<Now, _>("never read".to_owned())))
        };
        let lacks = CoreSource::new(Holds(None), unread(false));
        assert_eq!(lacks.blob(core(3)).await, Err(LACKS_IT_YET));
        let still_adopted = Named {
            version: 4,
            blob: core(3),
        };
        let lacks = lets_go(Ok(Now::Named(still_adopted)));
        assert_eq!(lacks.blob(core(3)).await, Err(LACKS_IT_YET));
        let unproven = lets_go(Err("no close yet".to_owned()));
        assert_eq!(unproven.blob(core(3)).await, Err(PROVES_NO_CORE));
        assert_eq!(*unproven.since.borrow(), None);
        let holds = CoreSource::new(Holds(Some(vec![1])), unread(true));
        assert_eq!(holds.blob(core(3)).await, Ok(Some(vec![1])));
    }

    #[tokio::test]
    async fn a_node_away_through_two_cores_is_told_the_one_its_network_runs_now() {
        let named = Now::Named(Named {
            version: 5,
            blob: core(8),
        });
        for now in [named, Now::Unreleased { version: 5 }] {
            let passed_on = lets_go(Ok(now));
            assert_eq!(passed_on.blob(core(3)).await, Ok(None));
            assert_eq!(*passed_on.since.borrow(), Some(now));
        }
    }

    #[tokio::test]
    async fn a_node_that_stands_still_asks_again_at_each_block_its_source_passes() {
        let passed = watch::Sender::new(7);
        let links = watch::Sender::new(0);
        let refuses = watch::Sender::new(true);
        let (woken, mut wakes) = tokio::sync::mpsc::unbounded_channel();
        let ahead = |past: u64| {
            let mut heights = passed.subscribe();
            let refused = *refuses.borrow();
            async move {
                if refused {
                    return Err("another contract".to_owned());
                }
                let above = heights.wait_for(|height| *height > past).await;
                above.map(|height| *height).map_err(|_| "gone".to_owned())
            }
        };
        let wake = || woken.send(()).unwrap();
        let going_on = going_on(wake, links.subscribe(), 7, ahead);
        tokio::pin!(going_on);
        passed.send_replace(8);
        assert!(futures::poll!(going_on.as_mut()).is_pending());
        assert!(
            wakes.try_recv().is_err(),
            "a source that refuses passes nothing"
        );
        refuses.send_replace(false);
        links.send_replace(1);
        assert!(futures::poll!(going_on.as_mut()).is_pending());
        assert!(
            wakes.try_recv().is_ok(),
            "the member that linked is past it"
        );
        assert!(wakes.try_recv().is_err(), "one block wakes once");
        passed.send_replace(9);
        assert!(futures::poll!(going_on.as_mut()).is_pending());
        assert!(wakes.try_recv().is_ok());
    }
}
