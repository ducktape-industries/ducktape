//! The adopted core's blob, fetched for a node that lacks it. A network lets go of a core once it
//! adopts another, so a node that waits at a height it does not run, and whose source serves the
//! core its own state names no more, takes the one the network runs now, which the source proves.
use std::future::Future;
use std::sync::{Mutex, PoisonError};

use abi::BlobId;
use blob::service::{Fetched, Service, Source};
use halo::Class;
use halo_node::LightNode;
use node_home::adopted::{self, Role};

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
    since: Mutex<Option<Now>>,
}

impl<S, P> CoreSource<S, P> {
    pub(crate) fn new(source: S, runs_now: Option<P>) -> Self {
        CoreSource {
            source,
            runs_now,
            since: Mutex::new(None),
        }
    }

    fn since(&self) -> Option<Now> {
        *self.since.lock().unwrap_or_else(PoisonError::into_inner)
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
                *self.since.lock().unwrap_or_else(PoisonError::into_inner) = Some(now);
                Ok(None)
            }
            Err(why) => {
                tracing::warn!(
                    target: "ducktape::node",
                    event = "core_unproven",
                    ?id,
                    %why,
                    "the source serves the core this node waits for no more and did not prove which one the network runs now; the node asks again"
                );
                Err(PROVES_NO_CORE)
            }
        }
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
    loop {
        let wanted = match since {
            None => asked,
            Some(Now::Named(named)) => named.blob,
            Some(Now::Unreleased { .. }) => return since,
        };
        match blobs.fetch_or(wanted, Class::Critical, source).await {
            Fetched::Landed => return since,
            Fetched::Unheld => since = source.since(),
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
        assert_eq!(unproven.since(), None);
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
            assert_eq!(passed_on.since(), Some(now));
        }
    }
}
