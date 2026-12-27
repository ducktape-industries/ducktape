use super::super::stores::archive_config;
use super::*;
use crate::chain::Chain;
use crate::{Ancestry, SimMesh};
use chain_frame::block::Load;
use commonware_cryptography::certificate::Verifier as _;
use commonware_cryptography::{Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{
    Blob as _, IoBuf, Quota, ReadOptions, Runner as _, Storage as _, Supervisor as _, WriteOptions,
    deterministic,
};
use commonware_storage::archive::immutable;
use commonware_utils::acknowledgement::Acknowledgement as _;
use commonware_utils::{NZU32, NZUsize};
use std::time::Duration;

const CERTIFICATES: &str = "close-certificates-table";
const BLOCKS: &str = "close-blocks-z-table";
const MARK: [u8; 8] = [0xff; 8];

#[derive(Clone)]
struct Idle;

impl Chain for Idle {
    async fn supports(&self, _: u64) -> bool {
        true
    }

    async fn propose(
        &mut self,
        _: Arc<Block>,
        _: impl Ancestry<Block>,
        _: u64,
        _: Load,
    ) -> Option<Block> {
        None
    }

    fn deliver(&mut self, _: Arc<Block>, ack: Exact) {
        ack.acknowledge();
    }
}

async fn table_len(context: &deterministic::Context, partition: &str) -> u64 {
    context.open(partition, b"table").await.unwrap().1
}

async fn mark(context: &deterministic::Context) {
    let (table, _) = context.open(CERTIFICATES, b"table").await.unwrap();
    table
        .write_at(0, IoBuf::from(&MARK), WriteOptions::SYNC)
        .await
        .unwrap();
}

async fn head(context: &deterministic::Context) -> Vec<u8> {
    let (table, _) = context.open(CERTIFICATES, b"table").await.unwrap();
    let read = table
        .read_at(0, MARK.len(), ReadOptions::default())
        .await
        .unwrap();
    read.coalesce().as_ref().to_vec()
}

async fn certificates(
    context: &deterministic::Context,
    label: &'static str,
) -> immutable::Archive<deterministic::Context, Digest, Certificate> {
    immutable::Archive::init(
        context.child(label),
        archive_config(
            "close-certificates",
            page_cache(),
            Scheme::certificate_codec_config_unbounded(),
            None,
        ),
    )
    .await
    .unwrap()
}

#[test]
fn a_stopped_marshal_closes_its_archives_and_their_next_open_consumes_the_record() {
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
        let marshal = Marshal::start(
            context.child("marshal"),
            Stores::alone("close", 0),
            &network,
            Roster::new(b"close".to_vec(), Some(key.clone()), |_| None),
            Anchor::Genesis(Block::genesis(b"close", 0)),
            Transport {
                me: key.public_key(),
                provider: mesh.provider(),
                blocker: mesh.blocker(),
                lanes: mesh.marshal_lanes().await,
                arrived: Arrived::default(),
            },
            Idle,
        )
        .await
        .unwrap();
        marshal.stop().await;
        let closed = table_len(&context, CERTIFICATES).await;
        mark(&context).await;

        drop(certificates(&context, "reopened").await);
        let recordless = table_len(&context, CERTIFICATES).await;
        assert!(recordless < closed);
        assert_eq!(head(&context).await, MARK);
        assert_eq!(table_len(&context, BLOCKS).await, closed);

        drop(certificates(&context, "recovered").await);
        assert_eq!(table_len(&context, CERTIFICATES).await, recordless);
        assert_eq!(head(&context).await, [0; 8]);

        certificates(&context, "again").await.close().await.unwrap();
        assert_eq!(table_len(&context, CERTIFICATES).await, closed);
    });
}
