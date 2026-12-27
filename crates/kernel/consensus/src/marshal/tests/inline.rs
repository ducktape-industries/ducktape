use super::*;
use crate::chain::{App, Chain, Opening};
use crate::{Ancestry, Cadence, Line, Pace, SimMesh, Timeouts, Votes};
use chain_frame::block::Load;
use commonware_consensus::marshal::standard::Inline;
use commonware_consensus::simplex::types::{
    Activity, Context as Proposing, Finalization, Finalize, Proposal,
};
use commonware_consensus::{Automaton as _, Reporter as _};
use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{Metrics as _, Quota, Runner as _, Supervisor as _, deterministic};
use commonware_utils::acknowledgement::Acknowledgement as _;
use commonware_utils::iter::NonEmpty;
use commonware_utils::ordered::Set;
use commonware_utils::{NZU32, NZUsize};
use futures::StreamExt as _;
use futures::channel::mpsc;
use std::time::Duration;

#[derive(Clone)]
struct Building(mpsc::UnboundedSender<()>);

impl Drop for Building {
    fn drop(&mut self) {
        let _ = self.0.unbounded_send(());
    }
}

impl Chain for Building {
    async fn supports(&self, _: u64) -> bool {
        true
    }

    async fn propose(
        &mut self,
        parent: Arc<Block>,
        _: impl Ancestry<Block>,
        time: u64,
        _: Load,
    ) -> Option<Block> {
        Some(Block::next(parent.tip(), time, Vec::new()))
    }

    fn deliver(&mut self, _: Arc<Block>, ack: Exact) {
        ack.acknowledge();
    }
}

#[test]
fn a_finalization_the_engine_reports_releases_a_staged_proposal_without_a_broadcast() {
    deterministic::Runner::timed(Duration::from_secs(30)).start(|context| async move {
        let key = ed25519::PrivateKey::from_seed(1);
        let (network, oracle) = simulated::Network::new_with_peers(
            context.child("network"),
            simulated::Config {
                max_size: 1 << 20,
                disconnect_on_block: true,
                max_peers_per_set: NZUsize!(1),
                tracked_peer_sets: NZUsize!(1),
            },
            vec![key.public_key()],
        )
        .await;
        network.start();
        let mesh = SimMesh::new(oracle, key.public_key(), Quota::per_second(NZU32!(1024)));
        let network = Network { epoch_length: 64 };
        let opening = Opening {
            first: 1,
            settled: None,
        };
        let cadence = Cadence::new(Duration::from_millis(1000), Timeouts::default()).unwrap();
        let genesis = Block::genesis(b"inline-report", 0);
        let (dropped, mut drops) = mpsc::unbounded();
        let chain = Building(dropped);
        let marshal = Marshal::start(
            context.child("marshal"),
            Stores::alone("inline-report", 0),
            &network,
            Roster::new(b"inline-report".to_vec(), Some(key.clone()), |_| None),
            Anchor::Genesis(genesis.clone()),
            Transport {
                me: key.public_key(),
                provider: mesh.provider(),
                blocker: mesh.blocker(),
                lanes: mesh.marshal_lanes().await,
                arrived: Arrived::default(),
            },
            chain.clone(),
        )
        .await
        .unwrap();
        let mut inline = Inline::new(
            context.child("staged"),
            App::<deterministic::Context, _>::new(
                chain.clone(),
                Pace::new(cadence),
                Line::new(cadence),
                opening,
                Votes::default(),
            ),
            marshal.mailbox().clone(),
            FixedEpocher::new(NonZeroU64::new(network.epoch_length).unwrap()),
        );
        let seats = Set::try_from(vec![key.public_key()]).unwrap();
        let mut reporter = Votes::default().recorder(inline.clone(), seats.clone());
        let round = Round::new(Epoch::new(0), View::new(1));
        let digest = inline
            .propose(Proposing {
                round,
                leader: key.public_key(),
                parent: (View::new(0), genesis.digest()),
            })
            .await
            .await
            .unwrap();
        let active = || {
            context.encode().lines().any(|line| {
                line.starts_with("runtime_tasks_running{")
                    && line.contains("staged_propose")
                    && !line.ends_with(" 0")
            })
        };
        assert!(active());
        let scheme = Scheme::signer(b"inline-report", seats, key.clone()).unwrap();
        let proposal = Proposal::new(round, View::new(0), digest);
        let vote = Finalize::sign(&scheme, proposal).unwrap();
        let votes = NonEmpty::try_new([vote].into_iter()).unwrap();
        let finalization = Finalization::from_owned_finalizes(&scheme, votes, &Sequential).unwrap();
        let _ = reporter.report(Activity::Finalization(finalization));
        while active() {
            drops.next().await.unwrap();
        }
        drop(reporter);
        drop(inline);
        marshal.stop().await;
    });
}
