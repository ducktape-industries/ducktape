//! Which state a join takes: one whose root the trusted validators settled, or whose tip they
//! signed. A state carries its own validators and certificate, so it never vouches for itself.
use abi::Root;
use light::Accepted;

use super::*;

async fn joining(
    context: &Ctx,
    exchange: impl Exchange,
) -> Result<(Node<Ctx>, tempfile::TempDir), Error> {
    let dir = tempfile::tempdir().unwrap();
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
    for (height, epoch) in [(0, 0), (1, 0), (EPOCH_LENGTH, 1)] {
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
fn a_source_that_stays_behind_what_the_joiner_trusts_ends_the_join() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        network.followed_to(1, None);
        let refused = joining(&context, network.exchange()).await.err();
        assert!(
            matches!(refused, Some(Error::Untrusted { epoch: 0 })),
            "{refused:?}"
        );
    });
}

/// Serves from the source, which opens the next epoch while the join asks what it stands on.
#[derive(Clone)]
struct Opening {
    source: Loopback,
    keys: Vec<ed25519::PrivateKey>,
    members: Vec<validators::Member>,
}

impl Exchange for Opening {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        self.source.exchange(request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Infallible> {
        self.source.hold(past).await
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        let mut tip = self.source.0.node.lock().await.tip().unwrap();
        while tip.height < EPOCH_LENGTH {
            tip = advance(&self.source.0, &self.keys, &self.members, Vec::new()).await;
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
fn a_join_whose_trust_passed_the_state_it_adopted_adopts_the_sources_next_one() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance_to(1).await;
        network.followed_to(1, None);
        let opening = Opening {
            source: network.exchange(),
            keys: network.keys.clone(),
            members: network.members.clone(),
        };
        let (joined, _dir) = joining(&context, opening).await.unwrap();
        assert_eq!(joined.tip().unwrap().height, EPOCH_LENGTH);
        assert_eq!(joined.host().root().unwrap(), network.root().await);
    });
}
