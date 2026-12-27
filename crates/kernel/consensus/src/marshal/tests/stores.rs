use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use abi::Root;
use chain_frame::block::{Load, Settled};
use chain_frame::finalized::{OwnBlocks as _, Vouched};
use clock::Steady;
use commonware_codec::varint::UInt;
use commonware_consensus::Reporter as _;
use commonware_consensus::marshal::store::Blocks;
use commonware_consensus::simplex::types::{
    Activity, Finalization, Finalize, Notarization, Notarize, Proposal,
};
use commonware_cryptography::{Digested, Digestible as _, Signer as _, ed25519};
use commonware_p2p::simulated;
use commonware_runtime::{Quota, Runner as _, Supervisor as _, deterministic, tokio as runtime};
use commonware_storage::archive::{Archive as _, Identifier, prunable};
use commonware_storage::metadata::{self, Metadata};
use commonware_storage::translator::TwoCap;
use commonware_utils::acknowledgement::Acknowledgement as _;
use commonware_utils::iter::NonEmpty;
use commonware_utils::ordered::Set;
use commonware_utils::sequence::U64;
use commonware_utils::{NZU32, NZUsize};
use futures::StreamExt as _;
use futures::channel::mpsc;

use super::super::stores::{Finalized, Left, Opened, Rounds};
use super::*;
use crate::{Ancestry, SimMesh};

const NAME: &str = "pond";

#[derive(Clone)]
struct Told(mpsc::UnboundedSender<u64>);

impl Chain for Told {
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

    fn deliver(&mut self, block: Arc<Block>, ack: Exact) {
        ack.acknowledge();
        let _ = self.0.unbounded_send(block.height);
    }
}

fn genesis() -> Block {
    Block::genesis(NAME.as_bytes(), 0)
}

fn first() -> Block {
    Block::next(genesis().tip(), 1, Vec::new())
}

fn anchor() -> Anchor {
    Anchor::Genesis(genesis())
}

fn network() -> Network {
    Network { epoch_length: 64 }
}

fn rounds(read_through: bool) -> Rounds {
    Rounds {
        epochs: BTreeSet::from([0]),
        read_through,
    }
}

#[test]
fn the_stores_a_marshal_wrote_open_with_the_types_they_are_checked_with() {
    deterministic::Runner::timed(Duration::from_secs(30)).start(|context| async move {
        let key = ed25519::PrivateKey::from_seed(1);
        let (simulated, oracle) = simulated::Network::new_with_peers(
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
        simulated.start();
        let mesh = SimMesh::new(oracle, key.public_key(), Quota::per_second(NZU32!(1024)));
        let (told, mut delivered) = mpsc::unbounded();
        let marshal = Marshal::start(
            context.child("marshal"),
            Stores::alone(NAME, 0),
            &network(),
            Roster::new(NAME.as_bytes().to_vec(), Some(key.clone()), |_| None),
            anchor(),
            Transport {
                me: key.public_key(),
                provider: mesh.provider(),
                blocker: mesh.blocker(),
                lanes: mesh.marshal_lanes().await,
                arrived: Arrived::default(),
            },
            Told(told),
        )
        .await
        .unwrap();
        let round = Round::new(Epoch::new(0), View::new(1));
        let mut mailbox = marshal.mailbox().clone();
        let block = Digested::precomputed(first(), first().digest());
        assert!(mailbox.verified(round, block.clone()).await);
        assert!(mailbox.certified(round, block).await);
        let seats = Set::try_from(vec![key.public_key()]).unwrap();
        let scheme = Scheme::signer(NAME.as_bytes(), seats, key.clone()).unwrap();
        let proposal = Proposal::new(round, View::new(0), first().digest());
        let vote = Notarize::sign(&scheme, proposal.clone()).unwrap();
        let votes = NonEmpty::try_new([vote].into_iter()).unwrap();
        let notarized = Notarization::from_owned_notarizes(&scheme, votes, &Sequential).unwrap();
        let _ = mailbox.report(Activity::Notarization(notarized));
        let vote = Finalize::sign(&scheme, proposal).unwrap();
        let votes = NonEmpty::try_new([vote].into_iter()).unwrap();
        let finalized = Finalization::from_owned_finalizes(&scheme, votes, &Sequential).unwrap();
        let _ = mailbox.report(Activity::Finalization(finalized));
        while delivered.next().await != Some(1) {}
        marshal.stop().await;

        let stores = Stores::alone(NAME, 1);
        let again = context.child("again");
        let opened = stores
            .open(&again, &network(), &anchor(), &page_cache(), &rounds(true))
            .await;
        let Opened {
            certificates,
            blocks,
            ..
        } = opened.unwrap();
        let block = Blocks::get(&blocks, Identifier::Index(1)).await.unwrap();
        assert_eq!(*block.unwrap(), first());
        let certificate = certificates.get(Identifier::Index(1)).await.unwrap();
        assert_eq!(certificate.unwrap().proposal.payload, first().digest());
    });
}

fn over(dir: &Path, test: impl AsyncFnOnce(Steady<runtime::Context>)) {
    let config = runtime::Config::new().with_storage_directory(dir);
    runtime::Runner::new(config).start(|context| async move { test(Steady::new(context)).await });
}

async fn open(
    stores: &Stores,
    context: Steady<runtime::Context>,
) -> Opened<Steady<runtime::Context>> {
    let (network, anchor, pages) = (network(), anchor(), page_cache());
    let opened = stores.opened(&context, &network, &anchor, &pages);
    opened.await.unwrap()
}

async fn verified(context: &Steady<runtime::Context>, blocks: &[Block]) {
    let round = format!("{NAME}-marshal-cache-cache-0-verified");
    let round = prunable::Config {
        translator: TwoCap,
        metadata_partition: format!("{round}-metadata"),
        key_partition: format!("{round}-key"),
        key_page_cache: page_cache(),
        value_partition: format!("{round}-value"),
        items_per_section: ITEMS_PER_SECTION,
        compression: None,
        codec_config: (),
        replay_buffer: BUFFER,
        key_write_buffer: BUFFER,
        value_write_buffer: BUFFER,
    };
    let round =
        prunable::Archive::<TwoCap, _, Digest, Arc<Block>>::init(context.child("round"), round);
    let mut round = round.await.unwrap();
    for (view, block) in (1..).zip(blocks) {
        let block = Arc::new(block.clone());
        round = round.put_sync(view, block.digest(), &block).await.unwrap();
    }
    drop(Blocks::sync(round).await.unwrap());
}

async fn left_behind(context: &Steady<runtime::Context>, stores: &Stores) -> Mark {
    let Opened { blocks, mark, .. } = open(stores, context.child("opened")).await;
    let blocks = Blocks::put(blocks, first().digest(), &Arc::new(first())).await;
    blocks.unwrap().close().await.unwrap();
    let progress = metadata::Config {
        partition: format!("{NAME}-marshal-application-metadata"),
        codec_config: (),
    };
    let progress = Metadata::<_, U64, UInt<u64>>::init(context.child("got_to"), progress).await;
    let mut progress = progress.unwrap();
    for height in 0..2 {
        let kept = progress.put_sync(U64::new(0xff), UInt(height)).await;
        progress = kept.unwrap();
    }
    verified(context, &[first()]).await;
    mark.unwrap()
}

fn damaged(dir: &Path, partition: &str) {
    let header = 4096;
    for file in fs::read_dir(dir.join(format!("{NAME}-{partition}"))).unwrap() {
        let file = file.unwrap().path();
        let mut bytes = fs::read(&file).unwrap();
        bytes.iter_mut().skip(header).for_each(|byte| *byte ^= 0xff);
        fs::write(file, bytes).unwrap();
    }
}

async fn held<E: Context>(opened: &Opened<E>) -> bool {
    let block = Blocks::get(&opened.blocks, Identifier::Index(1)).await;
    block.unwrap().is_some()
}

#[test]
fn a_block_that_no_longer_reads_is_marked_and_the_next_start_begins_the_stores_again() {
    let dir = tempfile::tempdir().unwrap();
    let stores = Stores::given_again(NAME, 1, dir.path().to_owned());
    over(dir.path(), async |context| {
        let mark = left_behind(&context.child("first"), &stores).await;
        mark.ended();
        assert_eq!(mark.left(), Left::Whole);
        let opened = open(&stores, context.child("second")).await;
        assert!(held(&opened).await, "whole stores are kept");
        drop(opened.certificates);
        opened.blocks.close().await.unwrap();
        mark.ended();

        damaged(dir.path(), "blocks-z-values");
        let opened = open(&stores, context.child("third")).await;
        drop(opened.certificates);
        let (blocks, loan) = lend(opened.blocks, opened.mark, |_| async {});
        let read = Blocks::get(&blocks, Identifier::Index(1)).await;
        assert!(read.is_err());
        assert_eq!(mark.left(), Left::Damaged(disk::Damage::Found));
        drop(blocks);
        loan.end().await;
        mark.ended();

        let opened = open(&stores, context.child("fourth")).await;
        assert!(!held(&opened).await);
        assert_eq!(mark.left(), Left::CutOff);
    });
}

#[test]
fn a_store_that_does_not_open_is_given_again_and_stays_where_this_node_alone_holds_it() {
    let progress = "marshal-application-metadata";
    let epochs = "marshal-cache-metadata";
    let round = "marshal-cache-cache-0-verified-key";
    for partition in [progress, epochs, round, "blocks-z-metadata"] {
        let dir = tempfile::tempdir().unwrap();
        let stores = Stores::given_again(NAME, 1, dir.path().to_owned());
        over(dir.path(), async |context| {
            left_behind(&context.child("first"), &stores).await.ended();
            let file = fs::read_dir(dir.path().join(format!("{NAME}-{partition}")));
            for file in file.unwrap() {
                fs::write(
                    file.unwrap().path(),
                    b"CWIK\x00\x01\xff\xff\xff\xff\xff\xff",
                )
                .unwrap();
            }
            let alone = Stores::alone(NAME, 1);
            let own = context.child("alone");
            let opened = alone
                .open(&own, &network(), &anchor(), &page_cache(), &rounds(false))
                .await;
            assert!(opened.is_err(), "{partition}");
            let opened = open(&stores, context.child("second")).await;
            assert!(!held(&opened).await, "{partition}");
        });
    }
}

#[test]
fn a_nodes_own_blocks_are_its_rounds_too_where_the_archive_has_yet_to_reach_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    over(dir.path(), async |context| {
        let second = Block::next(first().tip(), 2, Vec::new());
        let mut third = Block::next(second.tip(), 3, Vec::new());
        let root = Root([7; 32]);
        third.settle(Settled {
            height: 2,
            root: root.0,
        });
        let another = Block::next(second.tip(), 4, Vec::new());
        let blocks = [first(), second.clone(), third.clone(), another];
        verified(&context, &blocks[..3]).await;

        let own = Finalized::open(&context.child("one"), NAME, dir.path()).await;
        let own = own.unwrap();
        assert!(own.holds(1, 3));
        assert!(!own.holds(1, 4));
        let apart = Root([8; 32]);
        let said = own.vouched(second.tip(), apart).await;
        assert_eq!(said, Vouched::Apart { expected: root });
        assert_eq!(own.vouched(third.tip(), apart).await, Vouched::Held);
        own.close().await;

        verified(&context.child("again"), &blocks).await;
        let own = Finalized::open(&context.child("two"), NAME, dir.path()).await;
        let own = own.unwrap();
        assert!(own.holds(1, 3));
        let said = own.vouched(third.tip(), apart).await;
        assert_eq!(said, Vouched::Unheld, "two blocks of one height");
        own.close().await;
    });
}

#[test]
fn a_round_that_no_longer_reads_is_looked_for_once_a_run_was_cut_off() {
    let dir = tempfile::tempdir().unwrap();
    let stores = Stores::given_again(NAME, 1, dir.path().to_owned());
    over(dir.path(), async |context| {
        let mark = left_behind(&context.child("first"), &stores).await;
        damaged(dir.path(), "marshal-cache-cache-0-verified-value");
        assert_eq!(mark.left(), Left::CutOff);
        let opened = open(&stores, context.child("second")).await;
        assert!(!held(&opened).await);
    });
}

#[test]
fn a_read_that_gave_nothing_back_throws_away_no_store_the_disk_still_reads() {
    let dir = tempfile::tempdir().unwrap();
    let stores = Stores::given_again(NAME, 1, dir.path().to_owned());
    over(dir.path(), async |context| {
        let mark = left_behind(&context.child("first"), &stores).await;
        let unread =
            commonware_storage::journal::Error::Runtime(commonware_runtime::Error::ReadFailed);
        mark.told(&unread.into());
        assert_eq!(mark.left(), Left::Damaged(disk::Damage::Suspected));
        let opened = open(&stores, context.child("second")).await;
        assert!(held(&opened).await);
    });
}
