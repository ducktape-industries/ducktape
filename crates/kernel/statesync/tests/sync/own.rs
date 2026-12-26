//! What a node's own finalized blocks let it take: a state its disk took back a few blocks, and one
//! from a source that is behind what the node trusts. Neither is taken past a root they carry.
use consensus::Finalized;
use node::Settled;
use statesync::{rejoin, taken_back};

use super::*;

const LONE: &str = "lone";

struct Lone {
    dir: fixture_wasm::Home,
    blocks: Vec<Block>,
    roots: Vec<abi::Root>,
}

impl Lone {
    async fn opened(&self, context: &Ctx, label: &'static str) -> node::Result<Node<Ctx>> {
        Node::open(context.child(label), LONE, self.dir.path(), TIME).await
    }

    async fn behind(&self, context: &Ctx, label: &'static str) -> state::Behind {
        match self.opened(context, label).await.err() {
            Some(node::Error::Host(host::Error::State(state::Error::Behind(behind)))) => behind,
            other => panic!("the node opened behind its op logs: {other:?}"),
        }
    }
}

fn copied(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let from = entry.unwrap().path();
        let to = to.join(from.file_name().unwrap());
        match from.is_dir() {
            true => copied(&from, &to),
            false => assert!(std::fs::copy(&from, &to).is_ok()),
        }
    }
}

async fn taken_back_by_its_disk(context: &Ctx) -> Lone {
    let members: Vec<_> = (1..=3).map(|seed| member(&key(seed))).collect();
    let mut lone = Lone {
        dir: fixture_wasm::home(),
        blocks: Vec::new(),
        roots: Vec::new(),
    };
    let founded = Node::found(
        context.child("founds"),
        LONE,
        lone.dir.path(),
        genesis(&members),
    );
    let (mut node, _, _) = founded.await.unwrap();
    let earlier = tempfile::tempdir().unwrap();
    let database = lone.dir.path().join(host::STATE_DIR);
    for (value, label) in [(b"1", "second"), (b"2", "third"), (b"3", "fourth")] {
        let steps = vec![set(b"a", value)];
        let frames = vec![frame(&key(11), steps)];
        let block = seal(context, &mut node, frames, node::Preconfirm::On).await;
        lone.blocks.push(block);
        lone.roots.push(node.host().root().unwrap());
        drop(node);
        if lone.blocks.len() == 1 {
            copied(&database, earlier.path());
        }
        node = lone.opened(context, label).await.unwrap();
    }
    drop(node);
    std::fs::remove_dir_all(&database).unwrap();
    copied(earlier.path(), &database);
    lone
}

async fn own(context: &Ctx, label: &'static str, blocks: &[Block]) -> Finalized<Ctx> {
    let runtime = Path::new("no mark");
    let own = Finalized::open(&context.child(label), label, runtime).await;
    own.unwrap().keep(blocks).await
}

fn carrying(mut blocks: Vec<Block>, settled: abi::Root) -> Vec<Block> {
    let height = blocks[0].height;
    let root = settled.0;
    blocks[1].settle(Settled { height, root });
    blocks
}

#[test]
fn a_state_its_disk_took_back_goes_on_with_the_nodes_own_blocks() {
    deterministic::Runner::default().start(|context| async move {
        let lone = taken_back_by_its_disk(&context).await;
        let dir = lone.dir.path();
        let behind = lone.behind(&context, "refused").await;
        assert_eq!((behind.at, behind.reached), (1, 3));

        let short = own(&context, "short", &lone.blocks[..2]).await;
        let taken = taken_back(context.child("unled"), LONE, dir, TIME, &behind, &short).await;
        let refused = taken.err();
        assert!(
            matches!(refused, Some(Error::State(state::Error::Behind(_)))),
            "{refused:?}"
        );
        assert_eq!(lone.behind(&context, "uncut").await, behind);

        let blocks = carrying(lone.blocks.clone(), lone.roots[0]);
        let whole = own(&context, "whole", &blocks).await;
        let taken = taken_back(context.child("led"), LONE, dir, TIME, &behind, &whole).await;
        let mut node = taken.unwrap();
        assert_eq!(node.tip().unwrap(), lone.blocks[0].tip());
        assert_eq!(node.host().root().unwrap(), lone.roots[0]);
        for (block, root) in lone.blocks.iter().zip(&lone.roots).skip(1) {
            let sequenced = node.apply(block).await.unwrap();
            assert!(matches!(sequenced, Sequenced::Applied { .. }));
            assert_eq!(node.host().root().unwrap(), *root);
        }
    });
}

#[test]
fn a_state_its_disk_took_back_to_another_root_than_its_blocks_carry_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let lone = taken_back_by_its_disk(&context).await;
        let behind = lone.behind(&context, "refused").await;
        let another = abi::Root([7; 32]);
        let blocks = carrying(lone.blocks.clone(), another);
        let own = own(&context, "own", &blocks).await;
        let state = context.child("led");
        let taken = taken_back(state, LONE, lone.dir.path(), TIME, &behind, &own).await;
        let refused = taken.err();
        let expected = (another, lone.roots[0]);
        assert!(
            matches!(refused, Some(Error::Root { expected: carried, actual }) if (carried, actual) == expected),
            "{refused:?}"
        );
    });
}

#[test]
fn a_state_older_than_the_node_trusts_is_taken_only_at_a_block_the_node_itself_finalized() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(Vec::new()).await;
        let root = network.root().await;
        network.followed_to(1, None);
        let mut blocks = network.source.blocks.lock().unwrap().clone();
        blocks.push(Block::next(first, TIME + 9, Vec::new()));
        let another = abi::Root([7; 32]);
        let kept = [
            own(&context, "without", &[]).await,
            own(&context, "another", &carrying(blocks.clone(), another)).await,
            own(&context, "with", &carrying(blocks, root)).await,
        ];
        let dir = fixture_wasm::home();
        let mut taken = Vec::new();
        for own in &kept {
            let joined = rejoin(
                context.child("joiner"),
                "joiner",
                dir.path(),
                NETWORK.to_vec(),
                PAUSE,
                network.exchange(),
                Some(own),
            )
            .await;
            taken.push(joined.map(|joined| joined.node.tip().unwrap()));
        }
        let [without, another_root, with] = &taken[..] else {
            panic!("three joins were asked");
        };
        assert!(matches!(
            without,
            Err(Error::Behind {
                epoch: 0,
                trusted: 1
            })
        ));
        assert!(matches!(another_root, Err(Error::Root { .. })));
        assert_eq!(*with.as_ref().unwrap(), first);
    });
}

/// Serves from the source and proves nothing of whom to trust.
#[derive(Clone)]
struct Unproving<X>(X);

impl<X: Exchange<Error = Infallible>> Exchange for Unproving<X> {
    type Error = Outage;

    async fn exchange(&self, request: Request) -> Result<Response, Outage> {
        let Ok(response) = self.0.exchange(request).await;
        Ok(response)
    }

    async fn hold(&self, past: Option<u64>) -> Result<statesync::Held, Outage> {
        let Ok(held) = self.0.hold(past).await;
        Ok(held)
    }

    async fn trusted(&self) -> Result<Followed, Outage> {
        Err(Outage(Failure::Definite))
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Outage>> + Send {
        self.0.stream_blobs(ids).map(|answer| {
            let Ok(framed) = answer;
            Ok(framed)
        })
    }
}

#[test]
fn a_state_the_nodes_own_blocks_vouch_for_is_taken_from_a_source_that_proves_no_trust() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(Vec::new()).await;
        let root = network.root().await;
        let mut blocks = network.source.blocks.lock().unwrap().clone();
        blocks.push(Block::next(first, TIME + 9, Vec::new()));
        let kept = own(&context, "with", &carrying(blocks, root)).await;
        let dir = fixture_wasm::home();
        let mut taken = Vec::new();
        for own in [None, Some(&kept as &dyn chain_frame::finalized::OwnBlocks)] {
            let joined = rejoin(
                context.child("joiner"),
                "joiner",
                dir.path(),
                NETWORK.to_vec(),
                PAUSE,
                Unproving(network.exchange()),
                own,
            )
            .await;
            let writes_its_state = dir.path().join(host::STATE_DIR).exists();
            taken.push((
                joined.map(|joined| joined.node.tip().unwrap()),
                writes_its_state,
            ));
        }
        assert!(matches!(taken[0], (Err(Error::Exchange(_)), false)));
        assert!(matches!(taken[1], (Ok(tip), true) if tip == first));
    });
}

#[test]
fn a_state_the_nodes_own_blocks_vouch_for_is_kept_though_the_source_went_on_past_its_epoch() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let first = network.advance(Vec::new()).await;
        let root = network.root().await;
        let mut blocks = network.source.blocks.lock().unwrap().clone();
        blocks.push(Block::next(first, TIME + 9, Vec::new()));
        let kept = own(&context, "with", &carrying(blocks, root)).await;
        let dir = fixture_wasm::home();
        let joined = rejoin(
            context.child("joiner"),
            "joiner",
            dir.path(),
            NETWORK.to_vec(),
            PAUSE,
            Unproving(trust::Closing::of(&network, &[2, 1])),
            Some(&kept as &dyn chain_frame::finalized::OwnBlocks),
        );
        let node = joined.await.unwrap().node;
        assert_eq!(node.tip().unwrap(), first);
    });
}
