//! The adopted core's blob, fetched for a node that lacks it. A network lets go of a core once it
//! adopts another, so a node that waits at a height it does not run, and whose source serves the
//! core its own state names no more, takes the one the network runs now, which the source proves.
use std::convert::Infallible;
use std::future::Future;

use abi::BlobId;
use blob::service::{Service, Source};
use halo::Class;
use halo_node::LightNode;
use node_home::adopted::{self, Role};
use tokio::sync::watch;

const LACKS_IT_YET: &str = "source_lacks_it_yet";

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

/// The source of a core, which tells `fetched` each time it lacks the core it is asked for.
struct CoreSource<S> {
    source: S,
    lacks: watch::Sender<()>,
}

impl<S> CoreSource<S> {
    fn new(source: S) -> Self {
        CoreSource {
            source,
            lacks: watch::Sender::new(()),
        }
    }
}

impl<S: Source + Sync> Source for CoreSource<S> {
    async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>, &'static str> {
        if let Some(framed) = self.source.blob(id).await? {
            return Ok(Some(framed));
        }
        self.lacks.send_replace(());
        Err(LACKS_IT_YET)
    }

    fn moves(&self) -> watch::Receiver<u64> {
        self.source.moves()
    }
}

/// Goes on until a core lands, and names it where it is not the one asked for, or until the network
/// proves that it runs none here. `runs_now` reads which core the network runs now, none for a node
/// that runs the next height: the blocks it goes on applying tell it.
pub(crate) async fn fetched<S, P, F>(
    blobs: &Service,
    asked: BlobId,
    source: S,
    runs_now: Option<P>,
) -> Option<Now>
where
    S: Source + Sync,
    P: Fn() -> F,
    F: Future<Output = Result<Now, String>>,
{
    let source = CoreSource::new(source);
    let mut since = None;
    loop {
        let wanted = match since {
            None => asked,
            Some(Now::Named(named)) => named.blob,
            Some(Now::Unreleased { .. }) => return since,
        };
        let lacks = source.lacks.subscribe();
        let landing = blobs.fetch_or(wanted, Class::Critical, Some(&source));
        tokio::select! {
            () = landing.landed() => return since,
            now = in_place_of(wanted, lacks, runs_now.as_ref()) => since = Some(now),
        }
    }
}

/// What the network runs now, once that is proven not to be `wanted`. It is read each time the source
/// lacks `wanted`, beside the fetch, which goes on meanwhile: a close proves it, and a network that
/// stands still makes none.
async fn in_place_of<P, F>(
    wanted: BlobId,
    mut lacks: watch::Receiver<()>,
    runs_now: Option<&P>,
) -> Now
where
    P: Fn() -> F,
    F: Future<Output = Result<Now, String>>,
{
    let mut unproven = 0u64;
    while let (Some(runs_now), Ok(())) = (runs_now, lacks.changed().await) {
        let why = match runs_now().await {
            Ok(Now::Named(named)) if named.blob == wanted => continue,
            Ok(now) => return now,
            Err(why) => why,
        };
        unproven += 1;
        let worth_a_line = unproven.is_power_of_two();
        if worth_a_line {
            tracing::warn!(
                target: "ducktape::node",
                event = "core_unproven",
                id = ?wanted,
                attempts = unproven,
                %why,
                "the source serves the core this node waits for no more and did not prove which one the network runs now; the node asks again"
            );
        }
    }
    std::future::pending().await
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
    use std::sync::Arc;

    use blob::contract::{Entry, LANE};
    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;
    use commonware_runtime::{Runner as _, tokio as runtime};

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

    #[tokio::test]
    async fn a_source_that_lacks_the_core_yet_is_a_miss_and_never_the_end_of_the_fetch() {
        let lacks = CoreSource::new(Holds(None));
        let told = lacks.lacks.subscribe();
        assert_eq!(lacks.blob(core(3)).await, Err(LACKS_IT_YET));
        assert!(
            told.has_changed().unwrap(),
            "what the network runs now is wanted"
        );
        let holds = CoreSource::new(Holds(Some(vec![1])));
        let told = holds.lacks.subscribe();
        assert_eq!(holds.blob(core(3)).await, Ok(Some(vec![1])));
        assert!(!told.has_changed().unwrap());
    }

    #[tokio::test]
    async fn a_node_away_through_two_cores_is_told_the_one_its_network_runs_now() {
        let named = |version, byte| {
            let blob = core(byte);
            Now::Named(Named { version, blob })
        };
        for passed_on in [named(5, 8), Now::Unreleased { version: 5 }] {
            let answers = [
                Err("no close yet".to_owned()),
                Ok(named(4, 3)),
                Ok(passed_on),
            ];
            let answers = std::sync::Mutex::new(answers.into_iter());
            let runs_now = || std::future::ready(answers.lock().unwrap().next().unwrap());
            let lacks = watch::Sender::new(());
            let told = in_place_of(core(3), lacks.subscribe(), Some(&runs_now));
            tokio::pin!(told);
            assert!(
                futures::poll!(told.as_mut()).is_pending(),
                "it holds the core so far"
            );
            for proves_nothing_new in ["no proof", "the core the node waits for"] {
                lacks.send_replace(());
                let told = futures::poll!(told.as_mut());
                assert!(told.is_pending(), "{proves_nothing_new}");
            }
            lacks.send_replace(());
            assert_eq!(told.await, passed_on);
        }
    }

    #[tokio::test]
    async fn a_node_that_runs_the_next_height_reads_no_other_core() {
        type Answered = std::future::Ready<Result<Now, String>>;
        let runs_now = None::<&fn() -> Answered>;
        let lacks = watch::Sender::new(());
        let told = in_place_of(core(3), lacks.subscribe(), runs_now);
        tokio::pin!(told);
        lacks.send_replace(());
        assert!(futures::poll!(told.as_mut()).is_pending());
    }

    #[test]
    fn a_core_given_to_a_node_lands_though_its_network_stands_still_and_proves_no_close() {
        runtime::Runner::default().start(|context| async move {
            let config = halo::Config {
                egress_bytes_per_sec: None,
                udp: std::net::UdpSocket::bind("127.0.0.1:0").unwrap().into(),
                door: None,
                reach: halo::Https::shared(),
                queues: halo::Queues::default(),
                admission: None,
                connections: Arc::default(),
                lanes: Some(vec![halo::Lane {
                    name: LANE.into(),
                    id: 0,
                    cap: Class::Critical,
                    enabled: true,
                    pinned: false,
                    since: 0,
                }]),
            };
            let identity = PrivateKey::from_seed(1);
            let itself = halo::Seat {
                key: identity.public_key(),
                halo: None,
                https: None,
                validator: true,
            };
            let alone = halo::Halo::start(&context, identity, config).unwrap();
            alone.seat(vec![itself]);
            let dir = tempfile::tempdir().unwrap();
            let store = blob::Blobs::open(dir.path()).unwrap();
            let config = blob::service::Config::default();
            let blobs = Service::start(Arc::new(alone), store, Vec::new(), config).unwrap();
            let framed = blob::frame("core", b"a core").unwrap();
            let entry = Entry::of(&framed).unwrap();
            let asked = tokio::sync::Notify::new();
            let proves_none = || {
                asked.notify_one();
                std::future::pending::<Result<Now, String>>()
            };
            let fetched = fetched(&blobs, entry.id, Holds(None), Some(proves_none));
            tokio::pin!(fetched);
            tokio::select! {
                landed = &mut fetched => panic!("nobody holds it: {landed:?}"),
                () = asked.notified() => {}
            }
            let entries = [entry];
            let mut uploaded = framed.as_slice();
            let staged = blobs.stage(&entries, &mut uploaded, u64::MAX);
            let (staged, landed) = tokio::join!(staged, fetched);
            staged.unwrap();
            assert_eq!(landed, None);
        });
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
