//! A network an earlier release founded, before a founding recorded its protocol version: `older/`
//! holds the folder that release's node left at block 6, then each block it applied after it and the
//! root it gave. Core b4176debb72eef269ce8b60c969f40dc7b92a01e wrote them, and nothing writes them again.
use std::convert::Infallible;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use abi::protocol::{
    Activation, Adoption, Founding, History, Import, LATEST, START, Start, Upgrade, after_opening,
    change_key,
};
use abi::{BlobId, Refusal, Root, reason};
use chain_frame::finalized::validators_of;
use commonware_codec::{Copying, Decode as _};
use commonware_consensus::simplex::scheme::ed25519::Scheme;
use commonware_consensus::simplex::types::{Finalization, Finalize, Proposal};
use commonware_consensus::types::{Epoch, Round, View};
use commonware_cryptography::{Signer as _, ed25519, sha256};
use commonware_parallel::Sequential;
use commonware_runtime::{Runner as _, Supervisor as _, tokio};
use commonware_utils::iter::NonEmpty;
use fixture_valset::{Motion, Op};
use futures::lock::Mutex;
use futures::{Stream, StreamExt as _};
use host::Tip;
use host::protocol::{CURRENT, OLDEST, Recovery};
use light::{Followed, Trust};
use node::{Block, Frame, Load, Node, Preconfirm, Signing as _, Steady};
use statesync::{Anchor, Error, Exchange, Request, Response, join, rejoin};

const WEIGHTS: node::pool::Weights = node::pool::Weights {
    each: 0,
    largest: node::BLOCK_BYTES,
};
const LEDGER: &[u8] = include_bytes!("older/ledger.tar.zst");
const BLOCKS: &str = include_str!("older/blocks");
const NETWORK: &str = "tls";
const TIME: u64 = 1_700_000_000;
const EPOCH_LENGTH: u64 = 4;
const KEPT: u64 = 6;
const IMPORTS: u64 = 7;
const UPGRADES: u64 = 10;
const PAUSE: Duration = Duration::from_millis(1);

type Ctx = Steady<tokio::Context>;

fn older() -> fixture_wasm::Home {
    let home = fixture_wasm::home();
    let packed = zstd::decode_all(LEDGER).unwrap();
    let mut ledger = tar::Archive::new(packed.as_slice());
    ledger.unpack(home.path()).unwrap();
    home
}

fn root(text: &str) -> Root {
    Root(hex::decode(text).unwrap().try_into().unwrap())
}

fn blocks() -> (Root, Vec<(Block, Root)>) {
    let mut lines = BLOCKS.lines().map(|line| line.split_once(' ').unwrap());
    let (height, kept) = lines.next().unwrap();
    assert_eq!(height.parse(), Ok(KEPT));
    let blocks = lines.map(|(block, given)| {
        let block = hex::decode(block).unwrap();
        let block = Block::decode_cfg(Copying(block.as_slice()), &()).unwrap();
        (block, root(given))
    });
    (root(kept), blocks.collect())
}

fn running<F: Future>(home: &Path, run: impl FnOnce(Ctx) -> F) -> F::Output {
    let config = tokio::Config::new().with_storage_directory(home.join("runtime"));
    tokio::Runner::new(config).start(|context| run(Steady::new(context)))
}

async fn opened(context: &Ctx, home: &Path) -> node::Result<Node<Ctx>> {
    Node::open(context.child("node"), NETWORK, home, TIME).await
}

fn key() -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(1)
}

fn genesis() -> Tip {
    Block::genesis(NETWORK.as_bytes(), TIME).tip()
}

fn writes(height: u64, rows: Vec<(Vec<u8>, Vec<u8>)>) -> Vec<Vec<u8>> {
    let vote = abi::encode(&Op::Vote(Motion::Write { rows }));
    let network = NETWORK.as_bytes();
    let frame = Frame::sign(&key(), network, genesis(), Some(height), "valset", vote);
    vec![frame.encode()]
}

fn start(history: &History) -> Start {
    Start::Imported {
        at: IMPORTS,
        proposal: Box::new(Import {
            network: NETWORK.as_bytes().to_vec(),
            founding: Founding {
                genesis: genesis().id,
                epoch_length: EPOCH_LENGTH,
                version: OLDEST,
            },
            history: history.clone(),
            requested: IMPORTS + 1,
        }),
    }
}

fn upgrade() -> Upgrade {
    Upgrade {
        previous: start(&History::FROM_THE_FIRST_BLOCK).first().unwrap(),
        next: Activation {
            version: CURRENT,
            from: after_opening(UPGRADES, EPOCH_LENGTH).unwrap(),
        },
    }
}

fn voted(height: u64, history: &History) -> Vec<Vec<u8>> {
    let from = upgrade().next.from;
    let adoption = Adoption {
        at: UPGRADES,
        upgrade: upgrade(),
    };
    match height {
        IMPORTS => {
            let row = (START.as_bytes().to_vec(), abi::encode(&start(history)));
            writes(height, vec![row])
        }
        UPGRADES => writes(
            height,
            vec![
                (change_key(from), abi::encode(&adoption)),
                (LATEST.as_bytes().to_vec(), abi::encode(&from)),
            ],
        ),
        _ => Vec::new(),
    }
}

async fn sealed(context: &Ctx, node: &mut Node<Ctx>, frames: Vec<Vec<u8>>) -> (Block, Root) {
    let snapshot = node.snapshot().unwrap();
    let (pooled, verified) = (context.child("pool"), node.verified());
    let mut pool = node::Mempool::new(pooled, verified, WEIGHTS, snapshot).unwrap();
    for frame in frames {
        let taken = pool.submit(frame, (), node::Source::Client, Preconfirm::On);
        let taken = taken.await.unwrap().unwrap();
        let receipt = taken.into_prediction().unwrap();
        let applies = matches!(receipt.outcome, abi::Outcome::Applied { .. });
        assert!(applies, "{receipt:?}");
    }
    let tip = node.tip().unwrap();
    let time = TIME + (tip.height + 1) * 1000;
    let block = pool.build(tip, std::iter::empty(), time, Load::WHOLE);
    drop(pool);
    node.apply(&block).await.unwrap();
    (block, node.host().root().unwrap())
}

fn upgraded(home: &Path, history: &History) -> Vec<(Block, Root)> {
    running(home, |context| async move {
        let mut node = opened(&context, home).await.unwrap();
        let mut blocks = Vec::new();
        for height in KEPT + 1..=upgrade().next.from + EPOCH_LENGTH {
            blocks.push(sealed(&context, &mut node, voted(height, history)).await);
            let version = node.host().schedule().version(height);
            let upgraded = height >= upgrade().next.from;
            let expected = if upgraded { CURRENT } else { OLDEST };
            assert_eq!(version, expected, "at {height}");
        }
        blocks
    })
}

fn unimported() -> [History; 2] {
    let later = History {
        reads: Some(IMPORTS),
        ..History::FROM_THE_FIRST_BLOCK
    };
    [History::default(), later]
}

#[test]
fn a_ledger_an_earlier_release_founded_opens_and_gives_the_roots_that_release_gave() {
    let home = older();
    let home = home.path();
    let (kept, blocks) = blocks();
    let mut stands = (KEPT, kept);
    for blocks in blocks.chunks(blocks.len() / 2) {
        stands = running(home, |context| async move {
            let mut node = opened(&context, home).await.unwrap();
            assert_eq!(node.tip().unwrap().height, stands.0);
            assert_eq!(node.host().root().unwrap(), stands.1);
            assert!(Recovery::read(home).unwrap().unrecorded().unwrap());
            for (block, root) in blocks {
                node.apply(block).await.unwrap();
                assert_eq!(node.host().root().unwrap(), *root, "at {}", block.height);
                stands = (block.height, *root);
            }
            stands
        });
    }
    assert!(stands.0 > KEPT);
}

#[test]
fn it_goes_on_over_any_import_and_an_upgrade_alike_whether_or_not_it_restarts() {
    let [odd, later] = unimported();
    for history in [History::FROM_THE_FIRST_BLOCK, odd, later] {
        let blocks = upgraded(older().path(), &history);
        let restarted = older();
        let home = restarted.path();
        for (block, root) in &blocks {
            running(home, |context| async move {
                let mut node = opened(&context, home).await.unwrap();
                node.apply(block).await.unwrap();
                assert_eq!(node.host().root().unwrap(), *root, "at {}", block.height);
            });
        }
    }
}

#[test]
fn a_ledger_without_a_record_opens_only_under_an_import_of_the_history_it_ran() {
    let reopens = |history: &History| {
        let home = older();
        let home = home.path();
        upgraded(home, history);
        std::fs::remove_file(home.join(Recovery::FILE)).unwrap();
        running(home, |context| async move {
            match opened(&context, home).await {
                Ok(_) => true,
                Err(node::Error::Host(host::Error::ProtocolHistory)) => false,
                Err(error) => panic!("{error}"),
            }
        })
    };
    assert!(reopens(&History::FROM_THE_FIRST_BLOCK));
    for history in unimported() {
        assert!(!reopens(&history), "{history:?}");
    }
}

#[test]
fn a_fork_of_it_opens_by_its_own_record_alone() {
    let home = older();
    let home = home.path();
    let child = fixture_wasm::home();
    let child = child.path();
    running(home, |context| async move {
        let node = opened(&context, home).await.unwrap();
        let record = Recovery::read(home).unwrap();
        let parent = node.host().fork_parent(record).unwrap();
        let copying = context.child("copy");
        parent.branch(copying, child, "child", TIME).await.unwrap();
        let open = || Node::open(context.child("child"), "child", child, TIME);
        let forked = open().await.unwrap();
        assert_eq!(forked.tip().unwrap(), node.tip().unwrap());
        let bears_out = |record: &Recovery| {
            let rows = forked.host().store().view(Vec::new());
            record.borne_out(&rows).unwrap()
        };
        assert!(bears_out(forked.recovery()));
        assert!(!bears_out(node.recovery()));
        drop(forked);
        std::fs::remove_file(child.join(Recovery::FILE)).unwrap();
        assert!(matches!(
            open().await.err(),
            Some(node::Error::Host(host::Error::ProtocolHistory))
        ));
    });
}

fn certify(tip: Tip) -> Anchor {
    let validators = validators_of(&[key().public_key().as_ref().to_vec()]).unwrap();
    let proposal = Proposal::new(
        Round::new(Epoch::new(tip.height / EPOCH_LENGTH), View::new(tip.height)),
        View::new(tip.height - 1),
        sha256::Digest(tip.id),
    );
    let network = NETWORK.as_bytes();
    let scheme = Scheme::signer(network, validators.clone(), key()).unwrap();
    let finalize = Finalize::sign(&scheme, proposal).unwrap();
    let verifier = Scheme::verifier(network, validators);
    let signed = NonEmpty::new(finalize, std::iter::empty());
    Anchor::Finalized(Finalization::from_owned_finalizes(&verifier, signed, &Sequential).unwrap())
}

#[derive(Clone)]
struct Source {
    node: Arc<Mutex<Node<Ctx>>>,
    published: Arc<statesync::Published<Ctx>>,
    holds: Arc<statesync::Holds<Ctx>>,
    knows_rules: bool,
    founded: Option<u64>,
}

impl Source {
    async fn at_the_tip(node: Arc<Mutex<Node<Ctx>>>, knows_rules: bool) -> Source {
        let running = node.lock().await;
        let anchor = certify(running.tip().unwrap());
        let published = statesync::Published::of(&running, Some(anchor)).unwrap();
        drop(running);
        Source {
            node,
            published: Arc::new(published),
            holds: Arc::default(),
            knows_rules,
            founded: Some(TIME),
        }
    }
}

impl Exchange for Source {
    type Error = Infallible;

    async fn exchange(&self, request: Request) -> Result<Response, Infallible> {
        let unknown = matches!(request, Request::Rules { .. }) && !self.knows_rules;
        if unknown {
            let refusal = Refusal::new(reason::PROTOCOL, "the request does not decode");
            return Ok(Response::Refused(refusal));
        }
        let bounds = statesync::AnswerBounds::default();
        let served = statesync::serve(&self.published, &self.holds, request, bounds).await;
        Ok(statesync::anchored(served, &*self.published).await)
    }

    async fn hold(&self, _: Option<u64>) -> Result<statesync::Held, Infallible> {
        Ok(statesync::Held::unheld(self.exchange(Request::Head).await?))
    }

    async fn trusted(&self) -> Result<Followed, Infallible> {
        let trust = Trust {
            network: NETWORK.to_owned(),
            epoch_length: EPOCH_LENGTH,
            epoch: self.published.tip().height / EPOCH_LENGTH,
            validators: vec![key().public_key().as_ref().to_vec()],
        };
        Ok(Followed { trust, close: None })
    }

    fn founded(&self) -> Option<u64> {
        self.founded
    }

    fn stream_blobs(
        &self,
        ids: Vec<BlobId>,
    ) -> impl Stream<Item = Result<Option<Vec<u8>>, Infallible>> + Send {
        let node = self.node.clone();
        futures::stream::iter(ids).then(move |id| {
            let node = node.clone();
            async move {
                let node = node.lock().await;
                Ok(node.host().blob(&id, node.now()).await.unwrap())
            }
        })
    }
}

#[test]
fn a_node_joins_it_before_and_after_its_import_through_a_member_of_either_release() {
    let home = older();
    let home = home.path();
    running(home, |context| async move {
        let node = Arc::new(Mutex::new(opened(&context, home).await.unwrap()));
        let history = History::FROM_THE_FIRST_BLOCK;
        let names = [["a", "b"], ["c", "d"], ["e", "f"]];
        for (height, names) in (KEPT..).zip(names) {
            for (knows_rules, name) in [true, false].into_iter().zip(names) {
                let source = Source::at_the_tip(node.clone(), knows_rules).await;
                let joiner = fixture_wasm::home();
                let network = NETWORK.as_bytes().to_vec();
                let joining = context.child(name);
                let joined = join(joining, name, joiner.path(), network, PAUSE, source).await;
                let joined = joined.unwrap().node;
                let running = node.lock().await;
                assert_eq!(joined.tip().unwrap().height, height);
                assert_eq!(
                    joined.host().root().unwrap(),
                    running.host().root().unwrap()
                );
                assert_eq!(joined.host().schedule(), running.host().schedule());
                assert!(joined.recovery().unrecorded().unwrap());
                drop(joined);
                let reopening = context.child("reopened");
                let reopened = Node::open(reopening, name, joiner.path(), TIME)
                    .await
                    .unwrap();
                assert_eq!(reopened.tip().unwrap(), running.tip().unwrap());
            }
            let mut running = node.lock().await;
            sealed(&context, &mut running, voted(height + 1, &history)).await;
        }
    });
}

#[test]
fn a_member_that_does_not_know_the_rules_nor_when_the_network_was_founded_refuses_a_join() {
    let home = older();
    let home = home.path();
    running(home, |context| async move {
        let node = Arc::new(Mutex::new(opened(&context, home).await.unwrap()));
        let mut source = Source::at_the_tip(node, false).await;
        source.founded = None;
        let joiner = fixture_wasm::home();
        let network = NETWORK.as_bytes().to_vec();
        let joining = context.child("joiner");
        let joined = join(joining, "joiner", joiner.path(), network, PAUSE, source).await;
        assert!(matches!(joined.err(), Some(Error::Refused(_))));
    });
}

#[test]
fn a_member_that_says_its_ledger_recorded_nothing_is_not_believed_over_an_import() {
    for history in unimported() {
        let home = older();
        let home = home.path();
        running(home, |context| async move {
            let mut node = opened(&context, home).await.unwrap();
            sealed(&context, &mut node, voted(IMPORTS, &history)).await;
            let said = node.recovery().clone();
            assert!(said.unrecorded().unwrap());
            let source = Source::at_the_tip(Arc::new(Mutex::new(node)), true).await;
            let network = NETWORK.as_bytes().to_vec();

            let joiner = fixture_wasm::home();
            let (joining, asked) = (context.child("joiner"), source.clone());
            let joined = join(
                joining,
                "joiner",
                joiner.path(),
                network.clone(),
                PAUSE,
                asked,
            );
            assert!(matches!(
                joined.await.err(),
                Some(Error::Node(node::Error::Host(host::Error::ProtocolHistory)))
            ));
            assert!(!Recovery::installed(joiner.path()));

            let member = fixture_wasm::home();
            said.install(member.path()).unwrap();
            let again = context.child("member");
            let joined = rejoin(again, "member", member.path(), network, PAUSE, source, None);
            assert_eq!(joined.await.unwrap().node.recovery(), &said);
        });
    }
}

#[test]
fn a_record_made_from_a_ledgers_rows_gives_way_to_the_one_a_member_answers() {
    let home = older();
    let home = home.path();
    running(home, |context| async move {
        let node = opened(&context, home).await.unwrap();
        let own = node.recovery().clone();
        drop(node);
        let mut node = opened(&context, home).await.unwrap();
        while node.tip().unwrap().height < KEPT + EPOCH_LENGTH {
            sealed(&context, &mut node, Vec::new()).await;
        }
        drop(node);
        std::fs::remove_file(home.join(Recovery::FILE)).unwrap();
        let node = opened(&context, home).await.unwrap();
        let theirs = node.recovery().clone();
        assert_ne!(own, theirs);
        let node = Arc::new(Mutex::new(node));
        for (knows_rules, name, expected) in [(true, "asked", &theirs), (false, "kept", &own)] {
            let source = Source::at_the_tip(node.clone(), knows_rules).await;
            let member = fixture_wasm::home();
            own.install(member.path()).unwrap();
            let network = NETWORK.as_bytes().to_vec();
            let joining = context.child(name);
            let joined = rejoin(joining, name, member.path(), network, PAUSE, source, None).await;
            assert_eq!(joined.unwrap().node.recovery(), expected);
        }
    });
}
