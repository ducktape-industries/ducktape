// The node's read views: its state pinned after the last block it applied, with that moment's
// status encoded once, its commitments' sync readers and anchor, and the pool's preconfirmed layer.
// The writer and the pool publish fresh ones by swap; every reader loads the newest without waiting.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use arc_swap::{ArcSwap, ArcSwapOption};

use abi::{BlobId, ProgramId, Refusal};
use bytes::Bytes;
use consensus::Network;
use host::{Layer, Snapshot, Source, Tip};
use node::Node;
use tokio::sync::{OnceCell, watch};

use crate::census::Asking;
use crate::changes::Told;
use crate::wire::{NODE_CONTRACT, Status};
use crate::{Context, Descriptor, DescriptorChain as _, Result};

pub struct View<E: Context> {
    snapshot: Snapshot<E>,
    tip: Tip,
    root: abi::Root,
    pub(crate) block_time: Duration,
    pub(crate) paced_since: u64,
    status: Bytes,
    programs: OnceLock<Bytes>,
    readers: OnceCell<Arc<crate::readers::Readers>>,
    recognised: Arc<crate::readers::Recognised>,
    pub(crate) asking: Asking,
    sync: Arc<statesync::Published<E>>,
    _reader: watch::Receiver<()>,
}

pub(crate) struct Facts<'a> {
    pub(crate) descriptor: &'a Descriptor,
    pub(crate) network: &'a Network,
    pub(crate) identity: &'a [u8],
    pub(crate) readers: &'a watch::Sender<()>,
    pub(crate) recognised: &'a Arc<crate::readers::Recognised>,
    pub(crate) asking: &'a Asking,
}

impl<E: Context> View<E> {
    pub(crate) fn of(
        node: &Node<E>,
        facts: &Facts<'_>,
        anchor: Option<statesync::Anchor>,
    ) -> Result<View<E>> {
        let snapshot = node.snapshot()?;
        let source = snapshot.source();
        let tip = source.tip()?;
        let root = source.root()?;
        let paced_since = source.paced_since()?;
        let block_time = facts.descriptor.block_time(source.block_time_ms()?);
        let status = Status {
            network: facts.descriptor.network.clone(),
            time: facts.descriptor.time,
            block_time_ms: block_time.as_millis() as u64,
            epoch_length: facts.network.epoch_length,
            height: tip.height,
            tip: tip.id,
            root,
            epoch: facts.network.epoch_after(tip.height),
            identity: facts.identity.to_vec(),
            contract: NODE_CONTRACT,
            genesis: node.host().genesis(),
            roles: source.roles().clone(),
        };
        Ok(View {
            snapshot,
            tip,
            root,
            block_time,
            paced_since,
            status: Bytes::from(abi::encode(&status)),
            programs: OnceLock::new(),
            readers: OnceCell::new(),
            recognised: facts.recognised.clone(),
            asking: facts.asking.clone(),
            sync: Arc::new(statesync::Published::of(node, anchor)?),
            _reader: facts.readers.subscribe(),
        })
    }

    pub fn source(&self) -> Source<'_, E> {
        self.snapshot.source().heard_by(&self.asking)
    }

    pub(crate) fn snapshot(&self) -> Snapshot<E> {
        self.snapshot.clone()
    }

    pub fn tip(&self) -> Tip {
        self.tip
    }

    pub(crate) fn root(&self) -> abi::Root {
        self.root
    }

    pub(crate) fn sync(&self) -> &Arc<statesync::Published<E>> {
        &self.sync
    }

    pub fn status(&self) -> Bytes {
        self.status.clone()
    }

    pub(crate) fn programs(&self) -> Result<Bytes> {
        if let Some(encoded) = self.programs.get() {
            return Ok(encoded.clone());
        }
        let programs: BTreeMap<ProgramId, BlobId> = self.source().programs()?;
        let encoded = Bytes::from(abi::encode(&programs));
        Ok(self.programs.get_or_init(|| encoded).clone())
    }

    pub(crate) fn programs_read(&self, unread: &[ProgramId]) -> Result<Bytes> {
        if unread.is_empty() {
            return self.programs();
        }
        let mut programs: BTreeMap<ProgramId, BlobId> = self.source().programs()?;
        programs.retain(|program, _| !unread.contains(program));
        Ok(Bytes::from(abi::encode(&programs)))
    }

    /// Asked of the programs once for a view, by the first who wants it, while the rest wait for what
    /// that one is told. A refusal is not kept: the next asks again.
    pub(crate) async fn readers(
        &self,
        time: u64,
    ) -> host::Result<std::result::Result<Arc<crate::readers::Readers>, Refusal>> {
        let asking = async || match crate::readers::readers(&self.source(), time).await {
            Ok(Ok(readers)) => Ok(Arc::new(readers)),
            Ok(Err(refusal)) => Err(Ok(Err(refusal))),
            Err(error) => Err(Err(error)),
        };
        match self.readers.get_or_try_init(asking).await {
            Ok(readers) => Ok(Ok(readers.clone())),
            Err(untold) => untold,
        }
    }

    pub(crate) fn read_by_everyone(&self) -> bool {
        self.readers.get().is_some_and(|readers| readers.everyone())
    }

    pub(crate) fn recognised(&self) -> &crate::readers::Recognised {
        &self.recognised
    }
}

pub struct Speculative<E: Context> {
    view: Arc<View<E>>,
    snapshot: Snapshot<E>,
    step: u64,
}

impl<E: Context> Speculative<E> {
    pub(crate) fn over(view: Arc<View<E>>, snapshot: Snapshot<E>, step: u64) -> Speculative<E> {
        Speculative {
            view,
            snapshot,
            step,
        }
    }

    pub fn source(&self) -> Source<'_, E> {
        self.snapshot.source().heard_by(&self.view.asking)
    }

    pub(crate) fn step(&self) -> u64 {
        self.step
    }

    pub(crate) fn base(&self) -> u64 {
        self.view.tip().height
    }

    pub(crate) fn flushed(&self) -> state::Overlay {
        self.snapshot.flushed()
    }
}

pub enum Reading<E: Context> {
    Confirmed(Arc<View<E>>),
    Preconfirmed(Arc<Speculative<E>>),
}

impl<E: Context> Clone for Reading<E> {
    fn clone(&self) -> Reading<E> {
        match self {
            Reading::Confirmed(view) => Reading::Confirmed(view.clone()),
            Reading::Preconfirmed(speculative) => Reading::Preconfirmed(speculative.clone()),
        }
    }
}

impl<E: Context> Reading<E> {
    pub fn source(&self) -> Source<'_, E> {
        match self {
            Reading::Confirmed(view) => view.source(),
            Reading::Preconfirmed(speculative) => speculative.source(),
        }
    }

    pub(crate) fn step(&self) -> u64 {
        match self {
            Reading::Confirmed(view) => view.tip().height,
            Reading::Preconfirmed(speculative) => speculative.step(),
        }
    }

    pub(crate) fn height(&self) -> u64 {
        match self {
            Reading::Confirmed(view) => view.tip().height,
            Reading::Preconfirmed(speculative) => speculative.base(),
        }
    }

    pub(crate) fn told(&self) -> Told {
        match self {
            Reading::Confirmed(view) => Told::Block { root: view.root() },
            Reading::Preconfirmed(_) => Told::Flushed,
        }
    }
}

/// The newest this node knows, by which it judges who reads: the state its last block left, and the
/// one its pool foresees, where an account stands from the answer that says it was made.
pub(crate) struct Newest<E: Context> {
    pub(crate) view: Arc<View<E>>,
    pub(crate) foreseen: Option<Arc<Speculative<E>>>,
}

impl<E: Context> Clone for Newest<E> {
    fn clone(&self) -> Newest<E> {
        Newest {
            view: self.view.clone(),
            foreseen: self.foreseen.clone(),
        }
    }
}

impl<E: Context> std::ops::Deref for Newest<E> {
    type Target = View<E>;

    fn deref(&self) -> &View<E> {
        &self.view
    }
}

pub(crate) struct Current<E: Context> {
    pub(crate) views: ArcSwapOption<View<E>>,
    pub(crate) speculative: ArcSwapOption<Speculative<E>>,
    pub(crate) pins: Arc<Pins<E>>,
    #[cfg(feature = "testkit")]
    pub(crate) checking_anchors: crate::testkit::Gate,
}

/// The views readers pinned, each by its pin, held until its reader lets it go or the node
/// withdraws its views.
pub(crate) struct Pins<E: Context> {
    held: ArcSwap<BTreeMap<u64, Held<E>>>,
    withdrawn: watch::Sender<bool>,
}

pub(crate) type Stamped<E> = Arc<crate::crosspond::Close<Arc<View<E>>>>;

pub(crate) enum Held<E: Context> {
    Head(Arc<View<E>>),
    Close(Stamped<E>),
}

impl<E: Context> Clone for Held<E> {
    fn clone(&self) -> Held<E> {
        match self {
            Held::Head(view) => Held::Head(view.clone()),
            Held::Close(close) => Held::Close(close.clone()),
        }
    }
}

impl<E: Context> Held<E> {
    fn view(&self) -> &Arc<View<E>> {
        match self {
            Held::Head(view) => view,
            Held::Close(close) => &close.view,
        }
    }
}

/// One reader's pin: dropping it lets its view go.
pub(crate) struct Pinning<E: Context> {
    pins: Arc<Pins<E>>,
    pub(crate) pin: u64,
}

impl<E: Context> Pins<E> {
    pub(crate) fn pin(self: &Arc<Self>, pin: u64, holding: Held<E>) -> Pinning<E> {
        self.held.rcu(|held| {
            let mut held = BTreeMap::clone(held);
            held.insert(pin, holding.clone());
            held
        });
        Pinning {
            pins: self.clone(),
            pin,
        }
    }

    pub(crate) fn view(&self, pin: u64) -> std::result::Result<Arc<View<E>>, Refusal> {
        Ok(self.holding(pin)?.view().clone())
    }

    pub(crate) fn close(&self, pin: u64) -> std::result::Result<Stamped<E>, Refusal> {
        match self.holding(pin)? {
            Held::Close(close) => Ok(close),
            Held::Head(_) => Err(Refusal::new(
                abi::reason::INVALID_INPUT,
                format!("pin {pin} holds a head, and a pinned proof reads at a close"),
            )),
        }
    }

    fn holding(&self, pin: u64) -> std::result::Result<Held<E>, Refusal> {
        let held = self.held.load().get(&pin).cloned();
        held.ok_or_else(|| {
            let unheld = format!(
                "this node holds no pin {pin}: its reader let it go, or the node withdrew its \
                 views or restarted"
            );
            Refusal::new(abi::reason::STALE, unheld)
        })
    }

    fn let_go(&self, pin: u64) {
        self.held.rcu(|held| {
            let mut held = BTreeMap::clone(held);
            held.remove(&pin);
            held
        });
    }

    fn withdraw(&self) {
        self.held.store(Arc::default());
        self.withdrawn.send_replace(true);
    }
}

impl<E: Context> Pinning<E> {
    pub(crate) fn held(self) -> impl futures::Stream<Item = std::io::Result<Bytes>> + Send {
        let withdrawn = self.pins.withdrawn.subscribe();
        futures::stream::unfold((self, withdrawn), |(pinning, mut withdrawn)| async move {
            let _ = withdrawn.wait_for(|withdrawn| *withdrawn).await;
            drop(pinning);
            None
        })
    }
}

impl<E: Context> Drop for Pinning<E> {
    fn drop(&mut self) {
        self.pins.let_go(self.pin);
    }
}

impl<E: Context> Current<E> {
    pub(crate) fn new() -> Current<E> {
        Current {
            views: ArcSwapOption::empty(),
            speculative: ArcSwapOption::empty(),
            pins: Arc::new(Pins {
                held: ArcSwap::from_pointee(BTreeMap::new()),
                withdrawn: watch::channel(false).0,
            }),
            #[cfg(feature = "testkit")]
            checking_anchors: Default::default(),
        }
    }

    pub(crate) fn view(&self) -> Result<Arc<View<E>>> {
        self.views.load_full().ok_or(crate::Error::Stopped)
    }

    pub(crate) fn newest(&self) -> Result<Newest<E>> {
        Ok(self.foreseeing(self.view()?))
    }

    pub(crate) fn foreseeing(&self, view: Arc<View<E>>) -> Newest<E> {
        Newest {
            view,
            foreseen: self.speculative.load_full(),
        }
    }

    pub(crate) fn reading(&self, layer: Layer) -> Result<Reading<E>> {
        match layer {
            Layer::Confirmed => Ok(Reading::Confirmed(self.view()?)),
            Layer::Preconfirmed | Layer::Flushed => self
                .speculative
                .load_full()
                .map(Reading::Preconfirmed)
                .ok_or(crate::Error::Stopped),
        }
    }

    pub(crate) async fn for_anchor(
        &self,
        mut tips: watch::Receiver<u64>,
        finalized: &watch::Receiver<u64>,
        anchored: u64,
    ) -> Result<Arc<View<E>>> {
        loop {
            tips.borrow_and_update();
            let view = self.view()?;
            let applied = view.tip().height >= anchored;
            let unfinalized = anchored > *finalized.borrow();
            let judged = applied || unfinalized;
            if judged {
                return Ok(view);
            }
            drop(view);
            #[cfg(feature = "testkit")]
            self.checking_anchors.pass(anchored).await;
            tips.changed().await.map_err(|_| crate::Error::Stopped)?;
        }
    }

    pub(crate) fn withdraw(&self) {
        self.views.store(None);
        self.speculative.store(None);
        self.pins.withdraw();
    }
}

#[derive(Clone)]
pub struct Views<E: Context> {
    published: Arc<Current<E>>,
    clock: E,
}

impl<E: Context> Views<E> {
    pub(crate) fn new(published: Arc<Current<E>>, clock: E) -> Views<E> {
        Views { published, clock }
    }

    pub fn now(&self) -> Option<Arc<View<E>>> {
        self.published.views.load_full()
    }

    pub(crate) fn time(&self) -> u64 {
        self.clock.date_ms()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::future::Future;
    use std::sync::Arc;

    use abi::kernel::validators;
    use abi::role;
    use commonware_cryptography::{Signer as _, ed25519};
    use commonware_runtime::{Runner as _, Supervisor as _, tokio as runtime};
    use consensus::Network;
    use fixture_halo as halo;
    use fixture_probe::Step;
    use fixture_wasm::{ACCESS, AWAITS, BLOBS, HALO, IDENTITY, PROBE, PROGRAMS, VALSET};
    use host::{Founding, Genesis, Limits};
    use node::{Mempool, Node, Signing as _, Steady};
    use tokio::sync::watch;

    use super::{Facts, View};
    use crate::Descriptor;
    use crate::pool::WEIGHTS;
    use crate::turns::Party;

    pub(crate) const NETWORK: &[u8] = b"net";
    pub(crate) const TIME: u64 = 1_700_000_000;
    pub(crate) const ACCOUNT: abi::AccountNumber = 41;
    const NAME: &str = "net";
    const EPOCH_LENGTH: u64 = 2;
    const BLOCK_TIME_MS: u64 = 1_000;

    pub(crate) struct Founded {
        pub(crate) context: Steady<runtime::Context>,
        pub(crate) first: Arc<View<Steady<runtime::Context>>>,
        pub(crate) next: Arc<View<Steady<runtime::Context>>>,
        pub(crate) mempool: Mempool<Steady<runtime::Context>, Party>,
        pub(crate) key: ed25519::PrivateKey,
        pub(crate) spent: host::Spent,
    }

    fn founding(program: &str, code: &[u8], params: Vec<u8>, roles: &[&str]) -> Founding {
        Founding {
            program: program.to_owned(),
            code: code.to_vec(),
            params,
            roles: roles.iter().map(|role| (*role).to_owned()).collect(),
        }
    }

    /// The one key with an account on the founded network.
    pub(crate) fn person() -> ed25519::PrivateKey {
        ed25519::PrivateKey::from_seed(ACCOUNT)
    }

    /// A key that reads as [`person`]'s account and acts as nobody.
    pub(crate) fn reader() -> ed25519::PrivateKey {
        ed25519::PrivateKey::from_seed(ACCOUNT + 1)
    }

    pub(crate) fn genesis(key: &ed25519::PrivateKey) -> Genesis {
        let lanes = halo::Genesis { lanes: Vec::new() };
        let [person, reader] = [person(), reader()].map(|key| key.public_key().as_ref().to_vec());
        let reads = [b"#reads/", reader.as_slice()].concat();
        let validator = validators::Member {
            key: key.public_key().as_ref().to_vec(),
            address: Some("v1:1".to_owned()),
            halo: "v1:1".to_owned(),
        };
        Genesis {
            network: NETWORK.to_vec(),
            validators: vec![validator],
            programs: vec![
                founding("programs", PROGRAMS, Vec::new(), &[role::PROGRAMS]),
                founding("valset", VALSET, Vec::new(), &[role::VALIDATORS]),
                founding(
                    "identity",
                    IDENTITY,
                    abi::encode(&vec![(person, ACCOUNT), (reads, ACCOUNT)]),
                    &[role::IDENTITY],
                ),
                founding("blobs", BLOBS, Vec::new(), &[role::BLOBS]),
                founding("awaits", AWAITS, Vec::new(), &[role::AWAITS]),
                founding("halo", HALO, abi::encode(&lanes), &[role::HALO]),
                founding("access", ACCESS, Vec::new(), &[role::ACCESS]),
                founding("probe", PROBE, abi::encode(&Vec::<Step>::new()), &[]),
            ],
            blobs: Vec::new(),
            hooks: Vec::new(),
            limits: Some(Limits::default()),
            epoch_length: EPOCH_LENGTH,
            time: TIME,
            member_cap: 1,
            block_time_ms: std::num::NonZeroU64::new(BLOCK_TIME_MS).unwrap(),
            queries: validators::QueryPolicy::Signed,
            founder: None,
        }
    }

    pub(crate) async fn found_at(
        context: &Steady<runtime::Context>,
        dir: &std::path::Path,
    ) -> (
        Node<Steady<runtime::Context>>,
        node::Block,
        ed25519::PrivateKey,
    ) {
        found_on(genesis, context, dir).await
    }

    async fn found_on(
        genesis: impl FnOnce(&ed25519::PrivateKey) -> Genesis,
        context: &Steady<runtime::Context>,
        dir: &std::path::Path,
    ) -> (
        Node<Steady<runtime::Context>>,
        node::Block,
        ed25519::PrivateKey,
    ) {
        let key = ed25519::PrivateKey::from_seed(1);
        let found = Node::found(context.child("node"), NAME, dir, genesis(&key)).await;
        let (node, origin, _) = found.unwrap();
        (node, origin, key)
    }

    pub(crate) fn viewed(
        node: &Node<Steady<runtime::Context>>,
        key: &ed25519::PrivateKey,
    ) -> Arc<View<Steady<runtime::Context>>> {
        let descriptor = Descriptor {
            network: NAME.to_owned(),
            time: TIME,
            block_time_ms: BLOCK_TIME_MS,
        };
        let network = Network {
            epoch_length: EPOCH_LENGTH,
        };
        let identity = key.public_key().as_ref().to_vec();
        let (readers, _) = watch::channel(());
        let facts = Facts {
            descriptor: &descriptor,
            network: &network,
            identity: &identity,
            readers: &readers,
            recognised: &Arc::default(),
            asking: &crate::census::Asking::by_the_node().0,
        };
        Arc::new(View::of(node, &facts, None).unwrap())
    }

    /// The block after `tip` that holds what was sent, each op signed by its key.
    fn block_after<'a>(
        tip: host::Tip,
        sent: impl IntoIterator<Item = (&'a ed25519::PrivateKey, &'a str, Vec<u8>)>,
    ) -> node::Block {
        let frames = sent.into_iter().map(|(key, target, payload)| {
            let frame = node::Frame::sign(key, NETWORK, tip, None, target, payload);
            frame.encode().into()
        });
        node::Block::packed(tip, TIME + BLOCK_TIME_MS * (tip.height + 1), frames)
    }

    fn all_applied(sequenced: node::Sequenced) {
        let node::Sequenced::Applied { applied, .. } = sequenced else {
            panic!("a next block is applied");
        };
        for receipt in &applied.submissions {
            assert!(
                matches!(receipt.outcome, abi::Outcome::Applied { .. }),
                "{receipt:?}"
            );
        }
    }

    pub(crate) async fn next_block(
        node: &mut Node<Steady<runtime::Context>>,
        sent: &[(&ed25519::PrivateKey, fixture_valset::Op)],
    ) {
        let sent = sent
            .iter()
            .map(|(key, op)| (*key, "valset", abi::encode(op)));
        let block = block_after(node.tip().unwrap(), sent);
        all_applied(node.apply(&block).await.unwrap());
    }

    pub(crate) struct Hosted {
        pub(crate) host: host::Host<node::Steady<runtime::Context>>,
        signer: Vec<u8>,
    }

    impl Hosted {
        pub(crate) async fn apply(
            &mut self,
            height: u64,
            sent: Vec<(&str, Vec<u8>)>,
        ) -> host::Applied {
            let signer = self.signer.clone();
            self.apply_signed(signer, height, sent).await
        }

        pub(crate) async fn apply_signed(
            &mut self,
            signer: Vec<u8>,
            height: u64,
            sent: Vec<(&str, Vec<u8>)>,
        ) -> host::Applied {
            let submissions = sent
                .into_iter()
                .map(|(target, payload)| host::Submission {
                    signer: signer.clone(),
                    anchor: host::Tip {
                        height: 0,
                        id: [0; 32],
                    },
                    salt: Some(height),
                    target: target.to_owned(),
                    payload,
                    client: None,
                })
                .collect();
            let block = host::Block {
                height,
                id: [height as u8; 32],
                time: TIME + height,
                submissions,
            };
            self.host.apply(block).await.unwrap()
        }
    }

    pub(crate) fn hosted<F, R>(test: F)
    where
        F: FnOnce(Hosted) -> R,
        R: Future<Output = ()>,
    {
        hosted_on(genesis, test)
    }

    /// A network with no access program. Under one, a node cannot list itself with the halo fixture,
    /// which says no needs for a carried act.
    pub(crate) fn hosted_without_access<F, R>(test: F)
    where
        F: FnOnce(Hosted) -> R,
        R: Future<Output = ()>,
    {
        let without = |key: &ed25519::PrivateKey| {
            let mut founded = genesis(key);
            founded
                .programs
                .retain(|founding| founding.program != "access");
            founded
        };
        hosted_on(without, test)
    }

    fn hosted_on<F, R>(genesis: impl FnOnce(&ed25519::PrivateKey) -> Genesis, test: F)
    where
        F: FnOnce(Hosted) -> R,
        R: Future<Output = ()>,
    {
        let dir = fixture_wasm::home();
        let path = dir.path().to_owned();
        let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
        runtime::Runner::new(config).start(|context| async move {
            let context = node::Steady::new(context);
            let key = ed25519::PrivateKey::from_seed(1);
            let signer = key.public_key().as_ref().to_vec();
            let mut founded = genesis(&key);
            for program in &mut founded.programs {
                let is_identity = program.program == "identity";
                if is_identity {
                    program.params = abi::encode(&vec![(signer.clone(), 1u64)]);
                }
            }
            let founding = host::Host::found(context, NAME, &path, [0; 32], founded);
            let host = founding.await.unwrap().0;
            test(Hosted { host, signer }).await;
        });
    }

    pub(crate) fn founded<F, R>(test: F)
    where
        F: FnOnce(Founded) -> R,
        R: Future<Output = ()>,
    {
        founded_on(genesis, test)
    }

    /// What a node sees of a network once each of `blocks` is applied, its ops signed by [`person`].
    pub(crate) fn seen_after<F, R>(
        genesis: impl FnOnce(&ed25519::PrivateKey) -> Genesis,
        blocks: Vec<Vec<(&str, Vec<u8>)>>,
        test: F,
    ) where
        F: FnOnce(Arc<View<Steady<runtime::Context>>>) -> R,
        R: Future<Output = ()>,
    {
        let dir = fixture_wasm::home();
        let path = dir.path().to_owned();
        let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
        runtime::Runner::new(config).start(|context| async move {
            let context = Steady::new(context);
            let (mut node, _, key) = found_on(genesis, &context, &path).await;
            let person = person();
            for sent in blocks {
                let signed = |(target, payload)| (&person, target, payload);
                let block = block_after(node.tip().unwrap(), sent.into_iter().map(signed));
                all_applied(node.apply(&block).await.unwrap());
            }
            test(viewed(&node, &key)).await;
        });
    }

    pub(crate) fn founded_on<F, R>(genesis: impl FnOnce(&ed25519::PrivateKey) -> Genesis, test: F)
    where
        F: FnOnce(Founded) -> R,
        R: Future<Output = ()>,
    {
        let dir = fixture_wasm::home();
        let path = dir.path().to_owned();
        let config = runtime::Config::new().with_storage_directory(path.join("runtime"));
        runtime::Runner::new(config).start(|context| async move {
            let context = Steady::new(context);
            let (mut node, origin, key) = found_on(genesis, &context, &path).await;
            let first = viewed(&node, &key);
            let verified = node.verified();
            let pooled = context.child("mempool");
            let mempool = Mempool::new(pooled, verified, WEIGHTS, first.snapshot());
            let mut mempool = mempool.unwrap();
            let block = mempool.build(origin.tip(), [], TIME + BLOCK_TIME_MS, |_| true);
            node.apply(&block).await.unwrap();
            let spent = node.host().spent().clone();
            let next = viewed(&node, &key);
            test(Founded {
                context: context.child("test"),
                first,
                next,
                mempool,
                key,
                spent,
            })
            .await;
        });
    }
}
