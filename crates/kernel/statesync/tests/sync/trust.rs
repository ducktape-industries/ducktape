//! Which state a join takes: one whose root the trusted validators settled, or whose tip they
//! signed. A state carries its own validators and certificate, so it never vouches for itself.
use abi::Root;
use light::Accepted;

use super::placed::snapshot_of;
use super::*;

async fn joining(
    context: &Ctx,
    exchange: impl Exchange,
) -> Result<(Node<Ctx>, fixture_wasm::Home), Error> {
    let dir = fixture_wasm::home();
    let joined = join(
        context.child("joiner"),
        "joiner",
        dir.path(),
        NETWORK.to_vec(),
        PAUSE,
        exchange,
    );
    Ok((joined.await?.node, dir))
}

impl Network {
    async fn advance_to(&mut self, height: u64) -> Tip {
        let mut tip = self.source.node.lock().await.tip().unwrap();
        while tip.height < height {
            tip = self.advance(Vec::new()).await;
        }
        tip
    }

    pub(super) fn followed_to(&self, epoch: u64, settled: Option<(u64, Root)>) {
        let mut followed = self.source.followed.lock().unwrap();
        followed.trust.epoch = epoch;
        followed.close = settled.map(|(height, root)| Accepted {
            epoch,
            height,
            block: epoch * EPOCH_LENGTH,
            time: 0,
            settled: root.0,
            roots: Vec::new(),
        });
    }
}

#[test]
fn a_state_certified_only_by_the_validators_it_names_itself_is_refused_at_any_tip() {
    for (height, epoch) in [(0, 0), (1, 0), (EPOCH_LENGTH - 1, 0), (EPOCH_LENGTH, 1)] {
        deterministic::Runner::default().start(|context| async move {
            let strangers = (21..=23).map(key).collect();
            let bounds = statesync::AnswerBounds::default();
            let mut invented = found_by(&context, "invented", bounds, strangers).await;
            invented.advance_to(height).await;
            let trusted: Vec<_> = (1..=3).map(|seed| member(&key(seed))).collect();
            *invented.source.followed.lock().unwrap() = founding(&trusted);

            let refused = joining(&context, invented.exchange()).await.err();
            assert!(
                matches!(refused, Some(Error::Untrusted { epoch: named }) if named == epoch),
                "at {height}: {refused:?}"
            );
        });
    }
}

#[test]
fn a_state_at_the_height_a_trusted_close_settled_is_held_to_the_root_it_settled() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let last = EPOCH_LENGTH - 1;
        let tip = network.advance_to(last).await;
        let root = network.root().await;

        network.followed_to(1, Some((last, root)));
        let (joined, dir) = joining(&context, network.exchange()).await.unwrap();
        assert_eq!(joined.tip().unwrap(), tip);
        drop((joined, dir));

        let another = Root([7; 32]);
        network.followed_to(1, Some((last, another)));
        let refused = joining(&context, network.exchange()).await.err();
        assert!(
            matches!(refused, Some(Error::Root { expected, actual }) if (expected, actual) == (another, root)),
            "{refused:?}"
        );
    });
}

#[test]
fn a_state_at_an_epochs_last_block_stands_under_the_validators_that_signed_it() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let tip = network.advance_to(EPOCH_LENGTH - 1).await;
        let (joined, _dir) = joining(&context, network.exchange()).await.unwrap();
        assert_eq!(joined.tip().unwrap(), tip);
    });
}

#[test]
fn a_source_that_stays_behind_what_the_joiner_trusts_ends_the_join() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        network.followed_to(1, None);
        let refused = joining(&context, network.exchange()).await.err();
        assert!(
            matches!(
                refused,
                Some(Error::Behind {
                    epoch: 0,
                    trusted: 1
                })
            ),
            "{refused:?}"
        );
    });
}

impl Loopback {
    async fn close_an_epoch(&self, keys: &[ed25519::PrivateKey], members: &[validators::Member]) {
        let tip = self.0.node.lock().await.tip().unwrap();
        let closes_at = (tip.height / EPOCH_LENGTH + 1) * EPOCH_LENGTH;
        let mut height = tip.height;
        while height < closes_at {
            let step = set(b"moving", &height.to_le_bytes());
            let frames = vec![frame(&key(11), vec![step])];
            height = advance(&self.0, keys, members, frames).await.height;
        }
        self.0.followed.lock().unwrap().trust.epoch = closes_at / EPOCH_LENGTH;
    }
}

/// Serves from the source, which opens the next epoch while the join asks what it trusts.
#[derive(Clone)]
struct Opening {
    source: Loopback,
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
    opened: Arc<AtomicUsize>,
    state: std::path::PathBuf,
}

impl Opening {
    fn of(network: &Network, joiner: &Path) -> Opening {
        Opening {
            source: network.exchange(),
            keys: network.keys.clone(),
            members: network.members.clone(),
            opened: Arc::default(),
            state: joiner.join(host::STATE_DIR),
        }
    }
}

impl Exchange for Opening {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        self.source.exchange(request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        assert!(!self.state.exists(), "the join adopted a state it left");
        self.source.hold(past).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        let is_first = self.opened.fetch_add(1, Ordering::SeqCst) == 0;
        if is_first {
            self.source.close_an_epoch(&self.keys, &self.members).await;
        }
        self.source.trusted().await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

#[test]
fn a_join_whose_trust_is_past_the_head_it_read_reads_the_next_one_before_it_adopts_any() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        let dir = fixture_wasm::home();
        let joined = join(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Opening::of(&network, dir.path()),
        );
        let node = joined.await.unwrap().node;
        assert_eq!(node.tip().unwrap().height, EPOCH_LENGTH);
        assert_eq!(node.host().root().unwrap(), network.root().await);
    });
}

#[test]
fn a_join_whose_trust_is_past_its_snapshot_syncs_what_changed_since_before_it_adopts_any() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        let snapshot = snapshot_of(&context, &network).await;
        let discards = snapshot.discards.clone();
        let dir = fixture_wasm::home();
        let joined = join_with(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Opening::of(&network, dir.path()),
            snapshot,
        );
        let node = joined.await.unwrap().node;
        assert_eq!(node.tip().unwrap().height, EPOCH_LENGTH);
        assert_eq!(node.host().root().unwrap(), network.root().await);
        assert_eq!(discards.load(Ordering::SeqCst), 0);
    });
}

/// Serves from the source, which closes so many epochs during each of the first syncs it answers.
#[derive(Clone)]
pub(super) struct Closing {
    source: Loopback,
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
    closes: Vec<usize>,
    holds: Arc<AtomicUsize>,
    closed: Arc<AtomicUsize>,
}

impl Closing {
    pub(super) fn of(network: &Network, closes: &[usize]) -> Closing {
        Closing {
            source: network.exchange(),
            keys: network.keys.clone(),
            members: network.members.clone(),
            closes: closes.to_vec(),
            holds: Arc::default(),
            closed: Arc::default(),
        }
    }
}

impl Exchange for Closing {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let sync = self.holds.load(Ordering::SeqCst);
        let is_the_first_of_its_sync =
            probe_sync(Asked::Request(&request)) && self.closed.swap(sync, Ordering::SeqCst) < sync;
        let closes = self.closes.get(sync.wrapping_sub(1)).copied().unwrap_or(0);
        for _ in 0..closes {
            if is_the_first_of_its_sync {
                self.source.close_an_epoch(&self.keys, &self.members).await;
            }
        }
        self.source.exchange(request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        self.holds.fetch_add(1, Ordering::SeqCst);
        self.source.hold(past).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        self.source.trusted().await
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        self.source.stream_blobs(ids)
    }
}

#[test]
fn a_join_that_outlasts_epochs_takes_what_changed_since_until_none_closes() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        let closing = Closing::of(&network, &[2, 1]);
        let (node, _dir) = joining(&context, closing.clone()).await.unwrap();
        let tip = network.source.node.lock().await.tip().unwrap();
        assert_eq!(tip.height, 3 * EPOCH_LENGTH);
        assert_eq!(node.tip().unwrap(), tip);
        assert_eq!(node.host().root().unwrap(), network.root().await);
        assert_eq!(closing.holds.load(Ordering::SeqCst), 3);
    });
}

#[test]
fn a_join_that_every_pass_leaves_as_far_behind_starts_from_the_last_head_and_follows() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        let closing = Closing::of(&network, &[1; 9]);
        let (mut node, _dir) = joining(&context, closing.clone()).await.unwrap();
        assert_eq!(node.tip().unwrap().height, EPOCH_LENGTH);
        assert_eq!(closing.holds.load(Ordering::SeqCst), 2);

        caught_up(&mut node, &network.source).await;
        assert_eq!(node.host().root().unwrap(), network.root().await);
    });
}

#[test]
fn a_join_whose_source_falls_silent_once_the_state_is_written_starts_from_it() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance_to(1).await;
        let silent = Silent(Closing::of(&network, &[1]));
        let (node, _dir) = joining(&context, silent).await.unwrap();
        assert_eq!(node.tip().unwrap(), first);
    });
}

#[test]
fn a_node_whose_readoption_outlasts_an_epoch_takes_what_changed_since() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let mut read = Read::joined(&context, &mut network).await;
        let began = network.source.node.lock().await.tip().unwrap();
        let closing = Closing::of(&network, &[1; 9]);
        read.readopt(&context, closing.clone()).await;
        let next_epoch = (began.height / EPOCH_LENGTH + 1) * EPOCH_LENGTH;
        assert_eq!(read.node.tip().unwrap().height, next_epoch);
        assert_eq!(closing.holds.load(Ordering::SeqCst), 2);

        caught_up(&mut read.node, &network.source).await;
        assert_eq!(read.node.host().root().unwrap(), network.root().await);
    });
}
