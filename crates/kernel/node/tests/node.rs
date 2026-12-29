use std::path::Path;

use abi::{HostOp, HostReply, Message, Outcome, Scheme, kernel::validators, reason, role};

use commonware_codec::{DecodeExt as _, Encode as _};
use commonware_cryptography::{Digestible as _, Signer as _, ed25519};
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use fixture_halo as halo;
use fixture_probe::{Reply, Step};
use fixture_wasm::{ACCESS, AWAITS, BLOBS, HALO, IDENTITY, PROBE, PROGRAMS, RELAY, VALSET};
use host::{ANCHOR_WINDOW, Founding, Genesis, Layer, Limits, Tip};
use node::pool::Weights;
use node::{
    BLOCK_BYTES, Block, Body, Error, FRAME_NAMESPACE, Frame, Mempool, Node, Preconfirm, Sequenced,
    Signing as _, Source, Taken, verify,
};

const NETWORK: &[u8] = b"net";
const TIME: u64 = 1_700_000_000;
const EPOCH_LENGTH: u64 = 2;

type Ctx = deterministic::Context;

/// Whoever a test's frames are from where it does not matter.
const SOMEBODY: &str = "somebody";
const WEIGHTS: Weights = Weights {
    each: 0,
    largest: BLOCK_BYTES,
};

struct TestNode {
    node: Node<Ctx>,
    mempool: Mempool<Ctx, &'static str>,
}

impl TestNode {
    fn over(context: Ctx, node: Node<Ctx>) -> TestNode {
        TestNode::weighing(context, node, WEIGHTS)
    }

    fn weighing(context: Ctx, node: Node<Ctx>, weights: Weights) -> TestNode {
        let (verified, applied) = (node.verified(), node.snapshot().unwrap());
        let mempool = Mempool::new(context, verified, weights, applied).unwrap();
        TestNode { node, mempool }
    }

    async fn submit(
        &mut self,
        frame: Vec<u8>,
        source: Source,
        preconfirm: Preconfirm,
    ) -> node::Result<Result<Taken, abi::Refusal>> {
        let taking = self.mempool.submit(frame, SOMEBODY, source, preconfirm);
        taking.await
    }

    /// Holds a frame of `party`, unpredicted if it is to be preconfirmed.
    fn take(
        &mut self,
        party: &'static str,
        frame: &[u8],
        preconfirm: Preconfirm,
    ) -> node::Result<Result<Taken, abi::Refusal>> {
        let checked = node::admissible(frame.to_vec(), NETWORK).unwrap();
        self.mempool
            .take(checked, party, Source::Client, preconfirm)
    }

    async fn apply(&mut self, block: &Block) -> node::Result<Sequenced> {
        let sequenced = self.node.apply(block).await?;
        self.mempool.rebase(self.node.snapshot()?)?;
        while let Some((_, predicted)) = self.mempool.predict_next().await {
            predicted?.ok();
        }
        Ok(sequenced)
    }

    fn build<'a>(
        &mut self,
        parent: Tip,
        unapplied: impl IntoIterator<Item = &'a Block>,
        time: u64,
    ) -> Block {
        self.mempool.build(parent, unapplied, time, |_| true)
    }

    fn tip(&self) -> node::Result<Tip> {
        self.node.tip()
    }

    fn view(&self, layer: Layer) -> state::View<'_> {
        match layer {
            Layer::Confirmed => self.node.view(layer),
            Layer::Preconfirmed | Layer::Flushed => self.mempool.speculative().source().view(layer),
        }
    }

    fn pending(&self) -> usize {
        self.mempool.len()
    }

    fn due(&self) -> bool {
        !self.mempool.is_empty()
    }

    fn epoch_length(&self) -> node::Result<u64> {
        self.node.epoch_length()
    }

    fn epoch_validators(&self, epoch: u64) -> node::Result<Option<Vec<Vec<u8>>>> {
        self.node.epoch_validators(epoch)
    }

    fn epoch_members(&self, epoch: u64) -> node::Result<Option<Vec<validators::Member>>> {
        self.node.epoch_members(epoch)
    }
}

fn key(seed: u64) -> ed25519::PrivateKey {
    ed25519::PrivateKey::from_seed(seed)
}

fn member(key: &ed25519::PrivateKey, address: &str) -> validators::Member {
    validators::Member {
        key: key.public_key().as_ref().to_vec(),
        address: Some(address.to_owned()),
        halo: address.to_owned(),
    }
}

fn founding(program: &str, code: &[u8], params: Vec<u8>) -> Founding {
    Founding {
        program: program.to_owned(),
        code: code.to_vec(),
        params,
        roles: roles_of(program),
    }
}

fn roles_of(program: &str) -> Vec<String> {
    let roles: &[&str] = match program {
        "programs" => &[role::PROGRAMS],
        "valset" => &[role::VALIDATORS],
        "identity" => &[role::IDENTITY],
        "blobs" => &[role::BLOBS],
        "awaits" => &[role::AWAITS],
        "halo" => &[role::HALO],
        "access" => &[role::ACCESS],
        _ => &[],
    };
    roles.iter().map(|role| (*role).to_owned()).collect()
}

fn genesis(validators: Vec<validators::Member>) -> Genesis {
    Genesis {
        network: NETWORK.to_vec(),
        validators,
        programs: vec![
            founding("programs", PROGRAMS, Vec::new()),
            founding("valset", VALSET, Vec::new()),
            founding(
                "identity",
                IDENTITY,
                abi::encode(&Vec::<(Vec<u8>, u64)>::new()),
            ),
            founding("blobs", BLOBS, Vec::new()),
            founding("ping", RELAY, Vec::new()),
            founding("pong", RELAY, Vec::new()),
            founding("probe", PROBE, abi::encode(&Vec::<Step>::new())),
            founding("awaits", AWAITS, Vec::new()),
            founding(
                "halo",
                HALO,
                abi::encode(&halo::Genesis { lanes: Vec::new() }),
            ),
            founding("access", ACCESS, Vec::new()),
        ],
        blobs: Vec::new(),
        hooks: Vec::new(),
        limits: Some(Limits::default()),
        epoch_length: EPOCH_LENGTH,
        time: TIME,
        member_cap: 16,
        block_time_ms: std::num::NonZeroU64::MIN,
        founder: None,
        queries: abi::kernel::validators::QueryPolicy::Signed,
    }
}

async fn found(context: Ctx, dir: &Path) -> (TestNode, Block) {
    let (node, block, _) = Node::found(
        context.child("node"),
        "net",
        dir,
        genesis(vec![member(&key(1), "v1:1")]),
    )
    .await
    .unwrap();
    (TestNode::over(context, node), block)
}

fn script(steps: Vec<Step>) -> Vec<u8> {
    abi::encode(&steps)
}

fn set(key: &[u8], value: &[u8]) -> Step {
    Step::Op(HostOp::Set {
        key: key.to_vec(),
        value: value.to_vec(),
    })
}

fn origin() -> Tip {
    let genesis = genesis(vec![member(&key(1), "v1:1")]);
    Block::founded(NETWORK, TIME, &genesis.beginning()).tip()
}

fn frame(key: &ed25519::PrivateKey, target: &str, payload: Vec<u8>) -> Vec<u8> {
    Frame::sign(key, NETWORK, origin(), None, target, payload).encode()
}

/// A relay payload that has `target` note `payload` in the frame.
fn message(target: &str, payload: &[u8], reply: bool) -> Vec<u8> {
    abi::encode(&fixture_relay::Script::Send(vec![Message {
        target: target.to_owned(),
        payload: abi::encode(&fixture_relay::Script::Note(payload.to_vec())),
        reply,
        acting: None,
    }]))
}

async fn seal(node: &mut TestNode) -> (Block, host::Applied) {
    let tip = node.tip().unwrap();
    let block = node.build(tip, std::iter::empty(), TIME + tip.height + 1);
    let Sequenced::Applied { applied, .. } = node.apply(&block).await.unwrap() else {
        panic!("block {} was already applied", block.height);
    };
    (block, *applied)
}

fn new(taken: Taken) -> abi::Receipt {
    match taken {
        Taken::New(Some(receipt)) => receipt,
        other => panic!("the pool did not take the frame as new and preconfirmed: {other:?}"),
    }
}

fn held(taken: Taken) -> abi::Receipt {
    match taken {
        Taken::Held(Some(receipt)) => receipt,
        other => panic!("the pool did not hold the frame preconfirmed: {other:?}"),
    }
}

fn rejected(receipt: &abi::Receipt) -> &str {
    match &receipt.outcome {
        Outcome::Rejected(refusal) => &refusal.reason,
        Outcome::Applied { .. } => panic!("{} was applied", receipt.program),
    }
}

#[test]
fn founding_seals_the_genesis_block_as_the_tip() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (node, block) = found(context, dir.path()).await;
        let other = genesis(vec![member(&key(2), "v1:1")]);
        let elsewhere = Block::founded(NETWORK, TIME, &other.beginning());
        assert_eq!(block.tip(), origin());
        assert_ne!(block.digest(), Block::genesis(NETWORK, TIME).digest());
        assert_ne!(
            block.digest(),
            elsewhere.digest(),
            "founded alike, by another validator"
        );
        assert_eq!(node.tip().unwrap(), block.tip());
        assert_eq!(node.tip().unwrap().height, 0);
        assert_eq!(node.epoch_length().unwrap(), EPOCH_LENGTH);
        assert_eq!(
            node.epoch_members(0).unwrap(),
            Some(vec![member(&key(1), "v1:1")])
        );
        assert!(!node.due());

        let decoded = Block::decode(block.encode()).unwrap();
        assert_eq!(decoded, block);
        assert_eq!(decoded.digest(), block.digest());
    });
}

#[test]
fn a_frame_is_preconfirmed_built_and_applied_once() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, genesis) = found(context, dir.path()).await;
        let signer = key(7);

        let receipt = new(node
            .submit(
                frame(&signer, "probe", script(vec![set(b"k", b"v")])),
                Source::Client,
                Preconfirm::On,
            )
            .await
            .unwrap()
            .unwrap());
        assert_eq!(
            receipt.outcome,
            Outcome::Applied {
                output: abi::encode(&vec![Reply::Host(HostReply::Done)])
            }
        );
        assert_eq!(node.pending(), 1);
        assert!(node.due());
        assert_eq!(
            node.view(Layer::Preconfirmed).get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            None
        );

        let again = held(
            node.submit(
                frame(&signer, "probe", script(vec![set(b"k", b"v")])),
                Source::Client,
                Preconfirm::On,
            )
            .await
            .unwrap()
            .unwrap(),
        );
        assert_eq!(again, receipt);
        assert_eq!(node.pending(), 1);

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.height, 1);
        assert_eq!(block.parent, genesis.digest());
        assert_eq!(
            block.frames,
            vec![frame(&signer, "probe", script(vec![set(b"k", b"v")]))]
        );
        assert_eq!(node.pending(), 0);
        assert_eq!(applied.height, 1);
        assert_eq!(applied.submissions.len(), 1);
        assert_eq!(node.tip().unwrap(), block.tip());
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
        let refusal = node
            .submit(
                frame(&signer, "probe", script(vec![set(b"k", b"v")])),
                Source::Client,
                Preconfirm::On,
            )
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::DUPLICATE);

        assert!(matches!(
            node.apply(&block).await.unwrap(),
            Sequenced::Replayed
        ));
        assert!(matches!(
            node.apply(&genesis).await.unwrap(),
            Sequenced::Replayed
        ));
        assert_eq!(node.tip().unwrap(), block.tip());
        assert!(!node.due());
    });
}

fn unseen(node: &TestNode, frame: &[u8]) -> bool {
    let submission = node::verify(frame, NETWORK).unwrap();
    let preconfirmed = node.view(Layer::Preconfirmed);
    let ran = preconfirmed
        .get(host::LOCAL, &submission.id())
        .unwrap()
        .is_some();
    let wrote = preconfirmed.get("probe", b"k").unwrap().is_some();
    !ran && !wrote
}

fn env_height(receipt: &abi::Receipt) -> u64 {
    let Outcome::Applied { output } = &receipt.outcome else {
        panic!("the probe runs: {receipt:?}");
    };
    let replies: Vec<Reply> = abi::decode(output).unwrap();
    let env = replies.iter().find_map(|reply| match reply {
        Reply::Env(env) => Some(env.height),
        Reply::Host(_) => None,
    });
    env.expect("the probe answers its env")
}

#[test]
fn a_frame_not_preconfirmed_first_runs_in_the_block_that_carries_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let pooled = frame(&key(7), "probe", script(vec![set(b"k", b"v")]));
        let taken = node
            .submit(pooled.clone(), Source::Client, Preconfirm::Off)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(taken, Taken::New(None));
        assert!(unseen(&node, &pooled));

        for height in 1..=3 {
            let empty = Block::next(node.tip().unwrap(), TIME + height, Vec::new());
            node.apply(&empty).await.unwrap();
            assert_eq!(node.pending(), 1);
            assert!(unseen(&node, &pooled));
        }
        let again = node
            .submit(pooled.clone(), Source::Client, Preconfirm::Off)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again, Taken::Held(None));

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames, vec![pooled]);
        assert!(matches!(
            applied.submissions[0].outcome,
            Outcome::Applied { .. }
        ));
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
    });
}

#[test]
fn a_heavy_frame_not_preconfirmed_waits_in_the_pool_unrun() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut metered = genesis(vec![member(&key(1), "v1:1")]);
        metered.limits = Some(Limits {
            fuel: 50_000_000,
            ..Limits::default()
        });
        let (node, _, _) = Node::found(context.child("node"), "net", dir.path(), metered)
            .await
            .unwrap();
        let mut node = TestNode::over(context, node);
        let spinning = frame(&key(7), "probe", script(vec![Step::Spin]));
        node.submit(spinning.clone(), Source::Client, Preconfirm::Off)
            .await
            .unwrap()
            .unwrap();

        for height in 1..=3 {
            let empty = Block::next(node.tip().unwrap(), TIME + height, Vec::new());
            node.apply(&empty).await.unwrap();
            assert!(unseen(&node, &spinning));
        }

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames, vec![spinning]);
        assert!(matches!(
            applied.submissions[0].outcome,
            Outcome::Rejected(_)
        ));
    });
}

#[test]
fn a_preconfirmed_frame_runs_at_submit_and_again_after_each_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let previewed = frame(&key(7), "probe", script(vec![Step::Env, set(b"k", b"v")]));
        let taken = node
            .submit(previewed.clone(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(env_height(&new(taken)), 1);
        assert!(!unseen(&node, &previewed));

        for height in 1..=2 {
            let empty = Block::next(node.tip().unwrap(), TIME + height, Vec::new());
            node.apply(&empty).await.unwrap();
            let again = node
                .submit(previewed.clone(), Source::Client, Preconfirm::Off)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(env_height(&held(again)), height + 1);
            assert!(!unseen(&node, &previewed));
        }
    });
}

#[test]
fn a_block_without_the_pending_frame_keeps_it_pending_and_preconfirmed() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        node.submit(
            frame(&signer, "probe", script(vec![set(b"k", b"v")])),
            Source::Client,
            Preconfirm::On,
        )
        .await
        .unwrap()
        .unwrap();

        let tip = node.tip().unwrap();
        let empty = Block::next(tip, TIME + 1, Vec::new());
        assert!(matches!(
            node.apply(&empty).await.unwrap(),
            Sequenced::Applied { .. }
        ));
        assert_eq!(node.pending(), 1);
        assert!(node.due());
        assert_eq!(
            node.view(Layer::Preconfirmed).get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            None
        );

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames.len(), 1);
        assert_eq!(applied.submissions.len(), 1);
        assert_eq!(node.pending(), 0);
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
    });
}

#[test]
fn a_rejected_frame_rides_the_block_and_never_runs_again() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        let failing = frame(&signer, "probe", script(vec![Step::Fail("no".into())]));

        let receipt = new(node
            .submit(failing.clone(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());
        assert_eq!(rejected(&receipt), "probe");
        assert_eq!(node.pending(), 1);
        let resubmitted = held(
            node.submit(failing.clone(), Source::Client, Preconfirm::On)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_eq!(resubmitted, receipt);
        assert_eq!(node.pending(), 1);

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames, vec![failing.clone()]);
        assert_eq!(rejected(&applied.submissions[0]), "probe");
        let refusal = node
            .submit(failing, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::DUPLICATE);
        assert_eq!(node.pending(), 0);
    });
}

#[test]
fn a_frame_from_outside_that_would_be_refused_goes_into_no_block_and_leaves_nothing() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let stranger = key(7);
        let failing = frame(&stranger, "probe", script(vec![Step::Fail("no".into())]));
        let fits = frame(&stranger, "probe", script(vec![set(b"k", b"v")]));
        let tip = node.tip().unwrap();
        for _again in 0..2 {
            let refusal = node
                .submit(failing.clone(), Source::Outside, Preconfirm::Off)
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(refusal.reason, "probe", "never as a duplicate of itself");
            assert_eq!(node.pending(), 0);
        }
        assert!(node.build(tip, [], TIME + 1).frames.is_empty());

        let taken = node.submit(fits.clone(), Source::Outside, Preconfirm::Off);
        let receipt = new(taken.await.unwrap().unwrap());
        assert!(matches!(receipt.outcome, Outcome::Applied { .. }));
        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames, vec![fits]);
        let landed = &applied.submissions[0].outcome;
        assert!(matches!(landed, Outcome::Applied { .. }));
        assert_eq!(node.pending(), 0);
    });
}

#[test]
fn a_frame_from_outside_waits_for_its_prediction_and_stays_once_it_applied() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let taken = |frame: &[u8]| node::admissible(frame.to_vec(), NETWORK).unwrap();
        let fits = frame(&key(7), "probe", script(vec![set(b"k", b"v")]));
        let (outside, off) = (Source::Outside, Preconfirm::Off);
        let held = node.mempool.take(taken(&fits), SOMEBODY, outside, off);
        assert_eq!(held.unwrap(), Ok(Taken::New(None)));
        let tip = node.tip().unwrap();
        assert!(node.build(tip, [], TIME + 1).frames.is_empty());
        let given = |node: &TestNode| node.mempool.pool().given_by_clients(0).count();
        assert_eq!(given(&node), 0, "no validator is handed it before");

        let (_, predicted) = node.mempool.predict_next().await.unwrap();
        assert!(predicted.unwrap().is_ok());
        assert_eq!(given(&node), 1);
        assert_eq!(node.build(tip, [], TIME + 1).frames, vec![fits]);
    });
}

#[test]
fn a_leader_leaves_out_what_the_blocks_it_has_not_applied_already_carry() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let alice = key(7);
        let bob = key(8);
        let alice_first = frame(&alice, "probe", script(vec![set(b"a", b"1")]));
        let bob_first = frame(&bob, "probe", script(vec![set(b"b", b"1")]));
        let alice_second = frame(&alice, "probe", script(vec![set(b"a", b"2")]));
        for frame in [&alice_first, &bob_first] {
            new(node
                .submit(frame.clone(), Source::Client, Preconfirm::On)
                .await
                .unwrap()
                .unwrap());
        }

        let tip = node.tip().unwrap();
        let parent = node.build(tip, std::iter::empty(), TIME + 1);
        assert_eq!(parent.frames, vec![alice_first.clone(), bob_first.clone()]);
        new(node
            .submit(alice_second.clone(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());

        let child = node.build(parent.tip(), [&parent], TIME + 2);
        assert_eq!(child.frames, vec![alice_second.clone()]);
        let again = node.build(parent.tip(), std::iter::empty(), TIME + 2);
        assert_eq!(again.frames, vec![alice_first, bob_first, alice_second]);

        for block in [&parent, &child] {
            let Sequenced::Applied { applied, .. } = node.apply(block).await.unwrap() else {
                panic!("block {} was already applied", block.height);
            };
            assert!(
                applied
                    .submissions
                    .iter()
                    .all(|receipt| matches!(receipt.outcome, Outcome::Applied { .. })),
                "{applied:?}"
            );
        }
        assert_eq!(node.pending(), 0);
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"a").unwrap(),
            Some(b"2".to_vec())
        );
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"b").unwrap(),
            Some(b"1".to_vec())
        );
    });
}

#[test]
fn a_relayed_frame_anchored_at_a_block_not_applied_here_yet_is_held_once_it_is() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let tip = node.tip().unwrap();
        let next = Block::next(tip, TIME + tip.height + 1, Vec::new());
        let relayed = Frame::sign(
            &key(8),
            NETWORK,
            next.tip(),
            None,
            "probe",
            script(vec![set(b"b", b"1")]),
        );
        let astray = Tip {
            height: next.height,
            id: [7; 32],
        };
        let elsewhere = Frame::sign(&key(8), NETWORK, astray, None, "probe", Vec::new());
        let member = Source::Peer(key(1).public_key());
        for frame in [&relayed, &elsewhere] {
            let taken = node.submit(frame.encode(), member.clone(), Preconfirm::Off);
            assert_eq!(taken.await.unwrap(), Ok(Taken::Unanchored));
            let again = node.submit(frame.encode(), member.clone(), Preconfirm::Off);
            assert_eq!(again.await.unwrap(), Ok(Taken::Held(None)));
        }
        assert_eq!(node.pending(), 2);
        let early = node.build(tip, std::iter::empty(), TIME + tip.height + 1);
        assert!(early.frames.is_empty(), "no block it applied anchors them");

        node.apply(&next).await.unwrap();
        assert_eq!(node.pending(), 1);
        let (block, _) = seal(&mut node).await;
        assert_eq!(block.frames, vec![relayed.encode()]);
    });
}

#[test]
fn a_second_proof_of_one_body_is_the_same_frame() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let passkey = keyscheme::testkit::passkey(5);
        let body = Body {
            scheme: Scheme::Secp256r1,
            signer: keyscheme::testkit::passkey_pubkey(&passkey),
            network: NETWORK.to_vec(),
            anchor: origin(),
            salt: None,
            target: "probe".into(),
            payload: script(vec![set(b"k", b"v")]),
            client: None,
        };
        let proven = |rp: &str| {
            let proof = keyscheme::testkit::passkey_proof(
                &passkey,
                rp,
                FRAME_NAMESPACE,
                &body.preimage(),
                true,
            );
            Frame {
                body: body.clone(),
                proof,
            }
            .encode()
        };
        let (one, two) = (proven("one.test"), proven("two.test"));
        assert_ne!(one, two);

        let receipt = new(node
            .submit(one.clone(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());
        assert_eq!(
            held(
                node.submit(two.clone(), Source::Client, Preconfirm::On)
                    .await
                    .unwrap()
                    .unwrap()
            ),
            receipt
        );
        assert_eq!(node.pending(), 1);
        let member = Source::Peer(key(1).public_key());
        let handed = node.submit(one.clone(), member.clone(), Preconfirm::Off);
        held(handed.await.unwrap().unwrap());
        let handed = node.submit(two.clone(), member, Preconfirm::Off).await;
        let not_here = "a member that hands it over reads that these bytes are not here";
        assert!(matches!(handed, Err(Error::Full)), "{not_here}");

        let block = Block::next(node.tip().unwrap(), TIME + 1, vec![two, one.clone()]);
        let Sequenced::Applied { applied, .. } = node.apply(&block).await.unwrap() else {
            panic!("the block was already applied");
        };
        assert!(matches!(
            applied.submissions[0].outcome,
            Outcome::Applied { .. }
        ));
        assert_eq!(rejected(&applied.submissions[1]), reason::DUPLICATE);
        assert_eq!(node.pending(), 0);
        assert!(!node.due());
        let refusal = node
            .submit(one, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::DUPLICATE);
    });
}

#[test]
fn a_salt_makes_a_repeated_body_another_frame() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        let salted = |salt| {
            let payload = script(vec![set(b"k", b"v")]);
            Frame::sign(&signer, NETWORK, origin(), salt, "probe", payload).encode()
        };
        for salt in [None, Some(1), Some(2)] {
            new(node
                .submit(salted(salt), Source::Client, Preconfirm::On)
                .await
                .unwrap()
                .unwrap());
        }
        assert_eq!(node.pending(), 3);

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames.len(), 3);
        let all_ran = applied
            .submissions
            .iter()
            .all(|receipt| matches!(receipt.outcome, Outcome::Applied { .. }));
        assert!(all_ran, "{:?}", applied.submissions);
        assert_eq!(node.pending(), 0);
    });
}

#[test]
fn a_node_refuses_a_frame_whose_anchor_is_not_a_recent_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        let anchored = |anchor: Tip| {
            Frame::sign(&signer, NETWORK, anchor, None, "probe", script(Vec::new())).encode()
        };
        let ahead = Tip {
            height: 1,
            ..origin()
        };
        let forged = Tip {
            id: [9; 32],
            ..origin()
        };
        for anchor in [ahead, forged] {
            let refusal = node
                .submit(anchored(anchor), Source::Client, Preconfirm::On)
                .await
                .unwrap()
                .unwrap_err();
            assert_eq!(refusal.reason, reason::ANCHOR);
        }
        assert_eq!(node.pending(), 0);
        new(node
            .submit(anchored(origin()), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());
    });
}

#[test]
fn only_a_frame_the_pool_takes_counts_as_verified_and_it_leaves_once_a_block_carries_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let verified = node.node.verified();
        let signer = key(7);
        let ahead = Tip {
            height: 1,
            ..origin()
        };
        let unanchored =
            Frame::sign(&signer, NETWORK, ahead, None, "probe", script(Vec::new())).encode();
        let refusal = node
            .submit(unanchored, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::ANCHOR);
        assert_eq!(verified.len(), 0, "a frame the pool refuses is not counted");

        let taken = frame(&signer, "probe", script(vec![set(b"k", b"v")]));
        new(node
            .submit(taken.clone(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());
        held(
            node.submit(taken.clone(), Source::Client, Preconfirm::On)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_eq!(verified.len(), 1, "a frame sent twice is counted once");

        let (block, _) = seal(&mut node).await;
        assert_eq!(block.frames, vec![taken.clone()]);
        assert_eq!(verified.len(), 0, "a carried frame leaves with the pool");

        let refusal = node
            .submit(taken, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::DUPLICATE);
        assert_eq!(verified.len(), 0, "a spent frame is not counted");
    });
}

#[test]
fn a_held_frame_leaves_the_pool_when_its_anchor_ages_out() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        let aging = frame(&signer, "probe", script(vec![set(b"k", b"v")]));
        new(node
            .submit(aging.clone(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());

        for height in 1..ANCHOR_WINDOW {
            let empty = Block::next(node.tip().unwrap(), TIME + height, Vec::new());
            node.apply(&empty).await.unwrap();
        }
        assert_eq!(node.pending(), 1);
        let tip = node.tip().unwrap();
        let last = node.build(tip, std::iter::empty(), TIME + ANCHOR_WINDOW);
        assert_eq!(last.frames, vec![aging.clone()]);
        let empty = Block::next(tip, TIME + ANCHOR_WINDOW, Vec::new());
        let past = node.build(empty.tip(), [&empty], TIME + ANCHOR_WINDOW + 1);
        assert_eq!(past.frames, Vec::<Vec<u8>>::new());

        node.apply(&empty).await.unwrap();
        assert_eq!(node.pending(), 0);
        assert!(!node.due());
        let refusal = node
            .submit(aging, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::ANCHOR);
    });
}

#[test]
fn a_frame_is_refused_when_it_names_another_network_lies_about_its_signer_or_outgrows_a_block() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);

        let foreign = Frame::sign(
            &signer,
            b"elsewhere",
            origin(),
            None,
            "probe",
            script(Vec::new()),
        )
        .encode();
        let refusal = node
            .submit(foreign, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::INVALID_INPUT);

        let mut forged = Frame::sign(
            &signer,
            NETWORK,
            origin(),
            None,
            "probe",
            script(Vec::new()),
        );
        forged.body.target = "ping".into();
        let refusal = node
            .submit(forged.encode(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::INVALID_INPUT);

        let refusal = node
            .submit(b"junk".to_vec(), Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::PROTOCOL);

        let uncarried = vec![0; BLOCK_BYTES + 1];
        let refusal = node
            .submit(uncarried, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::CAPACITY);
        assert_eq!(node.pending(), 0);
        assert!(!node.due());
    });
}

#[test]
fn a_frame_signs_the_client_it_names_and_its_submission_carries_it() {
    let signer = key(7);
    let named = Frame::sign_as(
        "ducktape-cli/1",
        &signer,
        NETWORK,
        origin(),
        None,
        "probe",
        vec![1],
    );
    let submission = node::verify(&named.encode(), NETWORK).unwrap();
    assert_eq!(submission.client.as_deref(), Some("ducktape-cli/1"));
    let unnamed = Frame::sign(&signer, NETWORK, origin(), None, "probe", vec![1]);
    assert_eq!(
        node::verify(&unnamed.encode(), NETWORK).unwrap().client,
        None
    );
    assert_ne!(submission.id(), unnamed.body.submission().id());
    let mut renamed = named.clone();
    renamed.body.client = Some("ducktape-app/1".into());
    let refusal = node::verify(&renamed.encode(), NETWORK).unwrap_err();
    assert_eq!(refusal.reason, reason::INVALID_INPUT);
    let query = Frame::sign_query_as(
        "ducktape-cli/1",
        &signer,
        NETWORK,
        origin(),
        "probe",
        vec![1],
    );
    let asked = node::verify_query(&query.encode(), NETWORK).unwrap();
    assert_eq!(asked.client.as_deref(), Some("ducktape-cli/1"));
}

#[test]
fn a_query_frame_is_refused_as_an_op_and_an_op_frame_as_a_query() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);

        let query = Frame::sign_query(&signer, NETWORK, origin(), "probe", script(Vec::new()));
        let query = query.encode();
        assert!(node::verify_query(&query, NETWORK).is_ok());
        let refusal = node
            .submit(query, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::INVALID_INPUT);
        assert_eq!(node.pending(), 0);

        let op = Frame::sign(
            &signer,
            NETWORK,
            origin(),
            None,
            "probe",
            script(Vec::new()),
        );
        let op = op.encode();
        assert!(node::verify(&op, NETWORK).is_ok());
        let refusal = node::verify_query(&op, NETWORK).unwrap_err();
        assert_eq!(refusal.reason, reason::INVALID_INPUT);
    });
}

#[test]
fn a_forward_frame_verifies_only_as_a_forward() {
    let signer = key(7);
    let forward = Frame::sign_forward(&signer, NETWORK, origin(), "builds", vec![1]).encode();
    assert!(node::verify_forward(&forward, NETWORK).is_ok());
    let as_op = node::verify(&forward, NETWORK).unwrap_err();
    assert_eq!(as_op.reason, reason::INVALID_INPUT);
    let as_query = node::verify_query(&forward, NETWORK).unwrap_err();
    assert_eq!(as_query.reason, reason::INVALID_INPUT);
    let query = Frame::sign_query(&signer, NETWORK, origin(), "builds", vec![1]).encode();
    let as_forward = node::verify_forward(&query, NETWORK).unwrap_err();
    assert_eq!(as_forward.reason, reason::INVALID_INPUT);
}

#[test]
fn a_hold_frame_verifies_only_as_a_hold() {
    let signer = key(7);
    let hold = Frame::sign_hold(&signer, NETWORK, origin(), vec![1]).encode();
    assert!(node::verify_hold(&hold, NETWORK).is_ok());
    let as_forward = node::verify_forward(&hold, NETWORK).unwrap_err();
    assert_eq!(as_forward.reason, reason::INVALID_INPUT);
    let as_op = node::verify(&hold, NETWORK).unwrap_err();
    assert_eq!(as_op.reason, reason::INVALID_INPUT);
    let forward = Frame::sign_forward(&signer, NETWORK, origin(), "", vec![1]).encode();
    let as_hold = node::verify_hold(&forward, NETWORK).unwrap_err();
    assert_eq!(as_hold.reason, reason::INVALID_INPUT);
}

#[test]
fn an_egress_read_frame_verifies_only_as_an_egress_read() {
    let signer = key(7);
    let read = Frame::sign_egress_read(&signer, NETWORK, origin(), "photos", vec![1]).encode();
    assert!(node::verify_egress_read(&read, NETWORK).is_ok());
    let as_forward = node::verify_forward(&read, NETWORK).unwrap_err();
    assert_eq!(as_forward.reason, reason::INVALID_INPUT);
    let as_query = node::verify_query(&read, NETWORK).unwrap_err();
    assert_eq!(as_query.reason, reason::INVALID_INPUT);
    let as_op = node::verify(&read, NETWORK).unwrap_err();
    assert_eq!(as_op.reason, reason::INVALID_INPUT);
    let forward = Frame::sign_forward(&signer, NETWORK, origin(), "photos", vec![1]).encode();
    let as_read = node::verify_egress_read(&forward, NETWORK).unwrap_err();
    assert_eq!(as_read.reason, reason::INVALID_INPUT);
}

#[test]
fn a_block_applies_only_the_frames_that_verify() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        let good = frame(&signer, "probe", script(vec![set(b"k", b"v")]));
        let mut forged = Frame::decode(&good).unwrap();
        forged.body.payload = script(vec![set(b"k", b"forged")]);
        let block = Block::next(
            node.tip().unwrap(),
            TIME + 1,
            vec![forged.encode(), b"junk".to_vec(), good],
        );

        let Sequenced::Applied { applied, .. } = node.apply(&block).await.unwrap() else {
            panic!("the block was already applied");
        };
        assert_eq!(applied.submissions.len(), 1);
        assert_eq!(
            node.view(Layer::Confirmed).get("probe", b"k").unwrap(),
            Some(b"v".to_vec())
        );
        assert_eq!(node.tip().unwrap(), block.tip());
    });
}

#[test]
fn a_block_must_link_to_the_tip() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, genesis) = found(context, dir.path()).await;
        let tip = node.tip().unwrap();

        let mut unlinked = Block::next(tip, TIME + 1, Vec::new());
        unlinked.parent = Block::genesis(b"elsewhere", TIME).digest();
        assert!(matches!(
            node.apply(&unlinked).await.unwrap_err(),
            Error::Link { height: 1, tip: 0 }
        ));

        let skipped = Block::next(
            Tip {
                height: 1,
                id: [1; 32],
            },
            TIME + 2,
            Vec::new(),
        );
        assert!(matches!(
            node.apply(&skipped).await.unwrap_err(),
            Error::Link { height: 2, tip: 0 }
        ));

        let mut other_genesis = genesis.clone();
        other_genesis.time += 1;
        assert!(matches!(
            node.apply(&other_genesis).await.unwrap_err(),
            Error::Link { height: 0, tip: 0 }
        ));
        assert_eq!(node.tip().unwrap(), tip);
    });
}

#[test]
fn a_message_lands_in_the_block_that_carries_its_frame() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        node.submit(
            frame(&signer, "ping", message("pong", b"hello", true)),
            Source::Client,
            Preconfirm::On,
        )
        .await
        .unwrap()
        .unwrap();
        assert!(node.due());

        let (_, applied) = seal(&mut node).await;
        assert_eq!(applied.height, 1);
        let ran: Vec<&str> = applied.submissions[0]
            .nested
            .iter()
            .map(|receipt| receipt.program.as_str())
            .collect();
        assert_eq!(ran, ["pong", "ping"]);
        assert!(!node.due());
    });
}

#[test]
fn a_frame_answered_while_a_block_applies_is_dropped_at_the_recheck_when_that_block_carries_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let given = frame(&key(7), "probe", script(vec![set(b"k", b"v")]));
        let block = Block::next(node.tip().unwrap(), TIME + 1, vec![given.clone()]);
        node.node.apply(&block).await.unwrap();

        let answered = new(node
            .mempool
            .submit(given.clone(), SOMEBODY, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap());
        assert!(matches!(answered.outcome, Outcome::Applied { .. }));
        assert_eq!(node.pending(), 1);

        let gone = node.mempool.rebase(node.node.snapshot().unwrap()).unwrap();
        let ids: Vec<_> = gone.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, [node::verify(&given, NETWORK).unwrap().id()]);
        assert_eq!(gone[0].1.reason, reason::DUPLICATE);
        assert_eq!(node.pending(), 0);
        let refusal = node
            .submit(given, Source::Client, Preconfirm::On)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(refusal.reason, reason::DUPLICATE);
    });
}

#[test]
fn a_branch_reopens_with_its_own_genesis_and_rejects_a_changed_parent_record() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let child = fixture_wasm::home();
        let (mut parent, _) = found(context.child("first"), dir.path()).await;
        let (block, _) = seal(&mut parent).await;
        let record = host::protocol::Recovery::read(dir.path()).unwrap();
        parent
            .node
            .host()
            .fork_parent(record)
            .unwrap()
            .branch(context.child("copy"), child.path(), "child", TIME)
            .await
            .unwrap();
        let node = Node::open(context.child("reopen"), "child", child.path(), TIME)
            .await
            .unwrap();
        assert_eq!(node.tip().unwrap(), block.tip());
        assert_eq!(node.network(), b"child");
        assert_ne!(node.host().genesis(), parent.node.host().genesis());
        let mut record = host::protocol::Recovery::read(child.path()).unwrap();
        let branch = record.fork.as_mut().unwrap();
        assert_eq!(node.host().genesis(), branch.hash);
        assert_eq!(parent.node.host().root().unwrap().0, branch.root);
        assert_ne!(node.host().root().unwrap().0, branch.root);
        branch.root[0] ^= 1;
        assert!(record.verify().is_err());
    });
}

#[test]
fn a_restart_reopens_at_the_tip() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let signer = key(7);
        let (mut node, _) = found(context.child("first"), dir.path()).await;
        node.submit(
            frame(&signer, "probe", script(vec![set(b"a", b"1")])),
            Source::Client,
            Preconfirm::On,
        )
        .await
        .unwrap()
        .unwrap();
        seal(&mut node).await;
        node.submit(
            frame(&signer, "probe", script(vec![set(b"b", b"2")])),
            Source::Client,
            Preconfirm::On,
        )
        .await
        .unwrap()
        .unwrap();
        let (second, _) = seal(&mut node).await;
        drop(node);

        let record = host::protocol::Recovery::read(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("protocol")).unwrap();
        assert!(
            Node::open(context.child("missing"), "net", dir.path(), TIME)
                .await
                .is_err()
        );
        let mut changed = record.clone();
        let host::protocol::RulesBundle::Created(founding) = &mut changed.bundle else {
            panic!()
        };
        founding.version += 1;
        assert!(changed.install(dir.path()).is_err());
        record.install(dir.path()).unwrap();
        let node = Node::open(context.child("second"), "net", dir.path(), TIME)
            .await
            .unwrap();
        let mut node = TestNode::over(context.child("pool"), node);
        assert_eq!(node.tip().unwrap(), second.tip());
        let view = node.view(Layer::Confirmed);
        assert_eq!(view.get("probe", b"a").unwrap(), Some(b"1".to_vec()));
        assert_eq!(view.get("probe", b"b").unwrap(), Some(b"2".to_vec()));
        assert!(matches!(
            node.apply(&second).await.unwrap(),
            Sequenced::Replayed
        ));

        let (third, _) = seal(&mut node).await;
        assert_eq!(third.height, 3);
        assert_eq!(third.parent, second.digest());
    });
}

#[test]
fn an_epoch_seats_the_validators_the_boundary_block_leaves() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (mut node, _) = found(context, dir.path()).await;
        let signer = key(7);
        let founding = vec![member(&key(1), "v1:1")];
        let validators = vec![member(&key(1), "v1:1"), member(&key(2), "v2:1")];
        let members = [validators.clone(), vec![member(&key(3), "r3:1")]].concat();
        let keys = |set: &[validators::Member]| -> Vec<Vec<u8>> {
            set.iter().map(|member| member.key.clone()).collect()
        };

        let enroll = |key: &ed25519::PrivateKey, address: &str| {
            let enroll = fixture_valset::Op::Enroll {
                address: Some(address.to_owned()),
                halo: address.to_owned(),
                invite: None,
            };
            frame(key, "valset", abi::encode(&enroll))
        };
        let promote = fixture_valset::Op::Vote(fixture_valset::Motion::Promote {
            key: key(2).public_key().as_ref().to_vec(),
        });
        let seating = [
            enroll(&key(2), "v2:1"),
            enroll(&key(3), "r3:1"),
            frame(&signer, "valset", abi::encode(&promote)),
        ];
        for frame in seating {
            new(node
                .submit(frame, Source::Client, Preconfirm::On)
                .await
                .unwrap()
                .unwrap());
        }
        let (_, applied) = seal(&mut node).await;
        assert_eq!(applied.height, 1);
        assert_eq!(node.epoch_members(0).unwrap(), Some(founding.clone()));
        assert_eq!(node.epoch_validators(0).unwrap(), Some(keys(&founding)));
        assert_eq!(node.epoch_members(1).unwrap(), Some(members.clone()));
        assert_eq!(node.epoch_validators(1).unwrap(), Some(keys(&validators)));
        assert_eq!(node.epoch_members(2).unwrap(), None);
        assert_eq!(node.epoch_validators(2).unwrap(), None);

        seal(&mut node).await;
        assert_eq!(node.epoch_validators(2).unwrap(), None);
        seal(&mut node).await;
        assert_eq!(node.epoch_members(2).unwrap(), Some(members));
        assert_eq!(node.epoch_validators(2).unwrap(), Some(keys(&validators)));
    });
}

#[test]
fn frames_verify_under_every_key_scheme() {
    let network = NETWORK.to_vec();
    let payload = b"payload".to_vec();

    let wallet = keyscheme::testkit::eth_key(3);
    let body = Body {
        scheme: Scheme::Secp256k1,
        signer: keyscheme::testkit::eth_pubkey(&wallet),
        network: network.clone(),
        anchor: origin(),
        salt: None,
        target: "probe".into(),
        payload: payload.clone(),
        client: None,
    };
    let proof = keyscheme::testkit::eth_proof(&wallet, FRAME_NAMESPACE, &body.preimage());
    let frame = Frame {
        body: body.clone(),
        proof,
    };
    let submission = verify(&frame.encode(), NETWORK).unwrap();
    assert_eq!(submission.signer, body.signer);
    assert_eq!(submission.anchor, origin());

    let passkey = keyscheme::testkit::passkey(5);
    let body = Body {
        scheme: Scheme::Secp256r1,
        signer: keyscheme::testkit::passkey_pubkey(&passkey),
        network: network.clone(),
        anchor: origin(),
        salt: None,
        target: "probe".into(),
        payload: payload.clone(),
        client: None,
    };
    let proof = keyscheme::testkit::passkey_proof(
        &passkey,
        "ducktape.test",
        FRAME_NAMESPACE,
        &body.preimage(),
        true,
    );
    let frame = Frame { body, proof };
    assert!(verify(&frame.encode(), NETWORK).is_ok());
    let mut tampered = frame.clone();
    tampered.body.payload = b"other".to_vec();
    assert_eq!(
        verify(&tampered.encode(), NETWORK).unwrap_err().reason,
        reason::INVALID_INPUT
    );

    let mut mislabeled = frame;
    mislabeled.body.scheme = Scheme::Ed25519;
    assert!(verify(&mislabeled.encode(), NETWORK).is_err());

    let mldsa = keyscheme::testkit::mldsa_key(7);
    let slhdsa = keyscheme::testkit::slhdsa_key(7);
    let post_quantum = [
        (Scheme::MlDsa65, mldsa.public_key()),
        (Scheme::SlhDsaSha2_192s, slhdsa.public_key()),
    ];
    for (scheme, signer) in post_quantum {
        let body = Body {
            scheme,
            signer: signer.clone(),
            network: network.clone(),
            anchor: origin(),
            salt: None,
            target: "probe".into(),
            payload: payload.clone(),
            client: None,
        };
        let proof = match scheme {
            Scheme::MlDsa65 => mldsa.sign(FRAME_NAMESPACE, &body.preimage()),
            _ => slhdsa.sign(FRAME_NAMESPACE, &body.preimage()),
        };
        let frame = Frame { body, proof };
        let submission = verify(&frame.encode(), NETWORK).unwrap();
        assert_eq!(submission.signer, signer);
        let mut tampered = frame.clone();
        tampered.body.payload = b"other".to_vec();
        assert!(verify(&tampered.encode(), NETWORK).is_err());
        let mut mislabeled = frame;
        mislabeled.body.scheme = Scheme::Ed25519;
        assert!(verify(&mislabeled.encode(), NETWORK).is_err());
    }
}

/// The weights of a node whose blocks carry `frames` of the size of `frame`.
fn carrying(frames: usize, frame: &[u8]) -> Weights {
    Weights {
        each: 0,
        largest: frames * frame.len(),
    }
}

/// `n` frames of one length by one key, the n-th writing its number.
fn numbered(signer: u64, n: u8) -> Vec<Vec<u8>> {
    let signer = key(signer);
    (0..n)
        .map(|n| frame(&signer, "probe", script(vec![set(b"n", &[n])])))
        .collect()
}

#[test]
fn a_block_carries_a_newcomers_frame_beside_the_crowd_that_filled_the_pool_before_it() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (founded, _) = found(context.child("found"), dir.path()).await;
        let (crowd, newcomer) = (numbered(7, 9), numbered(8, 1));
        let mut node = TestNode::weighing(context, founded.node, carrying(4, &crowd[0]));
        let mut held = 0;
        while let Ok(taken) = node.take("crowd", &crowd[held], Preconfirm::Off) {
            taken.unwrap();
            held += 1;
        }
        assert_eq!(held, 8, "the block that runs and the one that waits");
        node.take("newcomer", &newcomer[0], Preconfirm::Off)
            .unwrap()
            .unwrap();

        let (block, _) = seal(&mut node).await;
        let beside = [&crowd[..1], &newcomer[..], &crowd[1..8]].concat();
        assert_eq!(block.frames, beside);
        node.take("crowd", &crowd[8], Preconfirm::Off)
            .unwrap()
            .unwrap();
        let (block, _) = seal(&mut node).await;
        assert_eq!(block.frames, crowd[8..]);
        assert_eq!(node.pending(), 0);
    });
}

#[test]
fn a_frame_to_be_preconfirmed_is_predicted_in_its_turn_and_lands_only_after() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let (founded, _) = found(context.child("found"), dir.path()).await;
        let (crowd, newcomer) = (numbered(7, 6), numbered(8, 1));
        let mut node = TestNode::weighing(context, founded.node, carrying(4, &crowd[0]));
        for frame in &crowd {
            node.take("crowd", frame, Preconfirm::On).unwrap().unwrap();
        }
        node.take("newcomer", &newcomer[0], Preconfirm::On)
            .unwrap()
            .unwrap();
        let tip = node.tip().unwrap();
        let unpredicted = node.build(tip, std::iter::empty(), TIME + 1);
        assert!(unpredicted.frames.is_empty(), "nobody heard a prediction");

        let id = |frame: &[u8]| verify(frame, NETWORK).unwrap().id();
        for expected in [&crowd[0], &newcomer[0], &crowd[1]] {
            let (predicted, receipt) = node.mempool.predict_next().await.unwrap();
            assert_eq!(predicted, id(expected));
            let receipt = receipt.unwrap().unwrap();
            assert!(matches!(receipt.outcome, Outcome::Applied { .. }));
        }
        let block = node.build(tip, std::iter::empty(), TIME + 1);
        let ready = [&crowd[..1], &newcomer[..], &crowd[1..2]].concat();
        assert_eq!(block.frames, ready);
    });
}

#[test]
fn after_a_block_with_no_fuel_left_for_all_it_carried_the_parties_take_turns() {
    deterministic::Runner::default().start(|context| async move {
        let dir = fixture_wasm::home();
        let mut metered = genesis(vec![member(&key(1), "v1:1")]);
        metered.limits = Some(Limits {
            block_fuel: 0,
            ..Limits::default()
        });
        let (node, _, _) = Node::found(context.child("node"), "net", dir.path(), metered)
            .await
            .unwrap();
        let mut node = TestNode::over(context, node);
        let (crowd, newcomer) = (numbered(7, 3), numbered(8, 1));
        for frame in &crowd {
            node.take("crowd", frame, Preconfirm::Off).unwrap().unwrap();
        }
        node.take("newcomer", &newcomer[0], Preconfirm::Off)
            .unwrap()
            .unwrap();

        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames, [&crowd[..], &newcomer[..]].concat());
        assert_eq!(applied.unbegun, [1, 2, 3], "it had the fuel for one");
        let (block, applied) = seal(&mut node).await;
        assert_eq!(block.frames, [&newcomer[..], &crowd[1..]].concat());
        assert_eq!(applied.unbegun, [1, 2]);
    });
}
