//! A join over a snapshot its source gave: it takes in the operations the snapshot holds for each
//! program only where they give the root its head names, and any other sends it to the proofs.
use commonware_runtime::{Blob as _, ReadOptions, WriteOptions};

use super::*;

const OFFSETS: [&str; 2] = ["log_offsets-blobs", "log_offsets-metadata"];

pub(super) struct Snapshot {
    context: Ctx,
    head: statesync::Head,
    pub(super) discards: Arc<AtomicUsize>,
}

impl statesync::Place for Snapshot {
    type Error = Infallible;

    async fn place(&mut self, _: &str) -> Result<Option<statesync::Head>, Infallible> {
        Ok(Some(self.head.clone()))
    }

    async fn discard(&mut self) -> Result<(), Infallible> {
        self.discards.fetch_add(1, Ordering::SeqCst);
        for program in self.head.targets.keys() {
            let name = state::commitment_name("joiner", program);
            state::Commitment::destroy_named(&self.context, &name)
                .await
                .unwrap();
            for kind in ["log_data", "merkle-meta"].into_iter().chain(OFFSETS) {
                let _ = self.context.remove(&copy(program, kind), None).await;
            }
        }
        Ok(())
    }
}

fn partition(store: &str, program: &str, kind: &str) -> String {
    let name = state::commitment_name(store, program);
    format!("{}{kind}", state::partition_prefix(&name))
}

fn copy(program: &str, kind: &str) -> String {
    state::copy_of(&partition("joiner", program, kind)).unwrap()
}

async fn laid(context: &Ctx, from: &str, program: &str, kinds: &[&str]) {
    for kind in kinds {
        let (held, copy) = (partition(from, program, kind), copy(program, kind));
        let _ = context.remove(&copy, None).await;
        for name in context.scan(&held).await.unwrap() {
            let (blob, len) = context.open(&held, &name).await.unwrap();
            let read = blob.read_at(0, len as usize, ReadOptions::default());
            let bytes = read.await.unwrap().coalesce().as_ref().to_vec();
            let (blob, _) = context.open(&copy, &name).await.unwrap();
            let options = WriteOptions::DONT_CACHE;
            blob.write_at(0, bytes, options).await.unwrap();
            blob.sync().await.unwrap();
        }
    }
}

async fn synced_and_closed(
    context: &Ctx,
    network: &Network,
    name: &'static str,
) -> statesync::Head {
    let dir = fixture_wasm::home();
    let joined = join(
        context.child(name),
        name,
        dir.path(),
        NETWORK.to_vec(),
        PAUSE,
        network.exchange(),
    );
    let statesync::Joined { node, anchor, .. } = joined.await.unwrap();
    let manifest = statesync::manifest(&node).unwrap();
    statesync::Head {
        tip: manifest.tip,
        anchor,
        targets: manifest.targets,
    }
}

pub(super) async fn snapshot_of(context: &Ctx, network: &Network) -> Snapshot {
    let head = synced_and_closed(context, network, "snapshot").await;
    for program in head.targets.keys() {
        laid(context, "snapshot", program, &["log_data", "merkle-meta"]).await;
        laid(context, "snapshot", program, &OFFSETS).await;
    }
    Snapshot {
        context: context.child("discards"),
        head,
        discards: Arc::default(),
    }
}

/// A join over a snapshot, and what it did with it.
struct Joining {
    joined: statesync::Joined<Ctx>,
    _dir: fixture_wasm::Home,
    proofs: usize,
    discards: usize,
}

async fn joining(context: &Ctx, network: &Network, snapshot: Snapshot) -> Joining {
    let (discards, proofs) = (snapshot.discards.clone(), Arc::new(AtomicUsize::new(0)));
    let dir = fixture_wasm::home();
    let joined = join_with(
        context.child("joiner"),
        "joiner",
        dir.path(),
        NETWORK.to_vec(),
        PAUSE,
        network.counting(&proofs, usize::MAX),
        snapshot,
    );
    Joining {
        joined: joined.await.unwrap(),
        _dir: dir,
        proofs: proofs.load(Ordering::SeqCst),
        discards: discards.load(Ordering::SeqCst),
    }
}

impl Joining {
    fn went_by_proof(&self) {
        assert_eq!(self.discards, 1);
        assert!(self.proofs > 0, "the join synced probe by proof");
    }

    fn took_the_snapshot(&self) {
        assert_eq!(self.discards, 0);
        assert_eq!(self.proofs, 0, "the join asked for probe's proofs");
    }

    fn read(&self, key: &[u8]) -> Option<Vec<u8>> {
        let view = self.joined.node.view(Layer::Confirmed);
        view.get("probe", key).unwrap()
    }

    async fn is_at(&self, tip: Tip, network: &Network) {
        assert_eq!(self.joined.node.tip().unwrap(), tip);
        let root = self.joined.node.host().root().unwrap();
        assert_eq!(root, network.root().await);
    }
}

fn sets(pairs: &[(&[u8], &[u8])]) -> Vec<Vec<u8>> {
    let steps = pairs.iter().map(|(key, value)| set(key, value));
    vec![frame(&key(11), steps.collect())]
}

#[test]
fn a_join_adopts_a_snapshot_that_gives_its_heads_roots_with_no_proof_and_applies_the_blocks_after_it()
 {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance(sets(&[(b"a", b"1")])).await;
        let snapshot = snapshot_of(&context, &network).await;
        let placed = snapshot.head.tip;
        let tip = network.advance(sets(&[(b"b", b"2")])).await;
        assert!(tip.height > placed.height);

        let mut joining = joining(&context, &network, snapshot).await;
        joining.took_the_snapshot();
        assert_eq!(joining.joined.node.tip().unwrap(), placed);

        caught_up(&mut joining.joined.node, &network.source).await;
        joining.is_at(tip, &network).await;
        assert_eq!(joining.read(b"b"), Some(b"2".to_vec()));
    });
}

#[test]
fn a_join_refuses_a_snapshot_short_of_its_newest_log_section_and_syncs_the_state_by_proof() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let section = state::Tuning::default().items_per_section.get() as usize;
        let frames = (0..2 * section / 64)
            .map(|n| {
                let steps = (0..64)
                    .map(|i| set(format!("{n}-{i}").as_bytes(), b"1"))
                    .collect();
                frame(&key(11), steps)
            })
            .collect();
        let tip = network.advance(frames).await;
        let snapshot = snapshot_of(&context, &network).await;
        let log = copy("probe", "log_data");
        let mut sections = context.scan(&log).await.unwrap();
        sections.sort();
        assert!(sections.len() > 1, "{} sections", sections.len());
        let newest = sections.pop().unwrap();
        context.remove(&log, Some(newest.as_slice())).await.unwrap();

        let joining = joining(&context, &network, snapshot).await;
        joining.went_by_proof();
        joining.is_at(tip, &network).await;
    });
}

#[test]
fn a_join_refuses_a_snapshot_whose_copy_is_older_than_its_head_names() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        network.advance(sets(&[(b"a", b"1")])).await;
        let mut snapshot = snapshot_of(&context, &network).await;
        let copied = snapshot.head.targets["probe"].clone();
        let tip = network.advance(sets(&[(b"a", b"2")])).await;
        let Ok(Response::Head(later)) = network.exchange().exchange(Request::Head).await else {
            panic!("the source answers its head");
        };
        assert_eq!(later.tip, tip);
        assert_ne!(copied, later.targets["probe"], "probe's root moved");
        snapshot.head = later;

        let joining = joining(&context, &network, snapshot).await;
        joining.went_by_proof();
        joining.is_at(tip, &network).await;
        assert_eq!(joining.read(b"a"), Some(b"2".to_vec()));
    });
}

#[test]
fn a_join_refuses_a_snapshot_of_other_operations_than_its_heads_root_is_of() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let mut other = found_as(&context, "other").await;
        let tip = network.advance(sets(&[(b"a", b"1")])).await;
        other.advance(sets(&[(b"a", b"2")])).await;
        let snapshot = snapshot_of(&context, &network).await;
        let elsewhere = synced_and_closed(&context, &other, "elsewhere").await;
        let named = |head: &statesync::Head| head.targets["probe"].range.clone();
        assert_eq!(named(&snapshot.head), named(&elsewhere));
        laid(&context, "elsewhere", "probe", &["log_data"]).await;

        let joining = joining(&context, &network, snapshot).await;
        joining.went_by_proof();
        joining.is_at(tip, &network).await;
        assert_eq!(joining.read(b"a"), Some(b"1".to_vec()));
    });
}

#[test]
fn a_join_finds_a_snapshots_operations_where_its_own_log_has_them() {
    deterministic::Runner::default().start(|context| async move {
        let mut network = found(&context).await;
        let mut other = found_as(&context, "other").await;
        network
            .advance(sets(&[(b"a", b"1"), (b"b", b"twenty")]))
            .await;
        other
            .advance(sets(&[(b"a", b"twenty"), (b"b", b"1")]))
            .await;
        let snapshot = snapshot_of(&context, &network).await;
        synced_and_closed(&context, &other, "elsewhere").await;
        laid(&context, "elsewhere", "probe", &OFFSETS).await;

        let mut joining = joining(&context, &network, snapshot).await;
        joining.took_the_snapshot();
        assert_eq!(joining.read(b"a"), Some(b"1".to_vec()));
        assert_eq!(joining.read(b"b"), Some(b"twenty".to_vec()));
        let tip = network.advance(sets(&[(b"c", b"3")])).await;
        caught_up(&mut joining.joined.node, &network.source).await;
        joining.is_at(tip, &network).await;
    });
}
