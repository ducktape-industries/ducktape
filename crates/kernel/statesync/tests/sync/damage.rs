//! What a disk damaged of a state under the name a join takes: whichever part no longer reads, the
//! joiner keeps nothing of it and ends at its source's state.
use commonware_runtime::{Blob as _, WriteOptions};

use super::*;

const PARTITIONS: [&str; 8] = [
    "merkle-journal",
    "merkle-journal-blobs",
    "merkle-journal-metadata",
    "merkle-meta",
    "log_data",
    "log_offsets",
    "log_offsets-blobs",
    "log_offsets-metadata",
];

const WRITTEN_OVER: usize = 64;

/// A network its first joiner synced whole before a disk damaged what it keeps in `dir`, and that
/// went on by a block since.
struct Behind {
    network: Network,
    dir: tempfile::TempDir,
    tip: Tip,
}

async fn behind(context: &Ctx) -> Behind {
    let mut network = found(context).await;
    let tip = network.advance(churn(0)).await;
    let dir = tempfile::tempdir().unwrap();
    drop(joined(context, "first", &dir, &network).await);
    let mut behind = Behind { network, dir, tip };
    behind.goes_on(b"2").await;
    behind
}

async fn joined(
    context: &Ctx,
    label: &'static str,
    dir: &tempfile::TempDir,
    network: &Network,
) -> Node<Ctx> {
    let joined = join(
        context.child(label),
        "joiner",
        dir.path(),
        NETWORK.to_vec(),
        PAUSE,
        network.exchange(),
    );
    joined.await.unwrap().node
}

impl Behind {
    async fn goes_on(&mut self, value: &[u8]) {
        let steps = vec![set(b"a", value)];
        self.tip = self.network.advance(vec![frame(&key(11), steps)]).await;
    }

    async fn catches_up(&self, context: &Ctx) {
        let node = joined(context, "again", &self.dir, &self.network).await;
        let source = self.network.source.node.lock().await;
        assert_eq!(node.tip().unwrap(), self.tip);
        assert_eq!(node.host().root().unwrap(), source.host().root().unwrap());
        let keys = |node: &Node<Ctx>| {
            let view = node.view(Layer::Confirmed);
            [&b"a"[..], b"churn-0-0", b"churn-7-63"].map(|key| view.get("probe", key).unwrap())
        };
        assert_eq!(keys(&node), keys(&source));
    }
}

async fn written_over(context: &Ctx, partition: &str, at: fn(u64) -> Vec<u64>) -> usize {
    let name = state::commitment_name("joiner", "probe");
    let partition = format!("{}{partition}", state::partition_prefix(&name));
    let mut places = 0;
    for blob in context.scan(&partition).await.unwrap_or_default() {
        let (blob, len) = context.open(&partition, &blob).await.unwrap();
        for offset in at(len) {
            let within = (len - offset).min(WRITTEN_OVER as u64) as usize;
            let bytes = vec![0xa5; within];
            blob.write_at(offset, bytes, WriteOptions::DONT_CACHE)
                .await
                .unwrap();
            places += 1;
        }
        blob.sync().await.unwrap();
    }
    places
}

fn whole(len: u64) -> Vec<u64> {
    (0..len).step_by(WRITTEN_OVER).collect()
}

fn halfway(len: u64) -> Vec<u64> {
    (len > 0).then_some(len / 2).into_iter().collect()
}

#[test]
fn a_join_over_a_damaged_state_store_reads_none_of_it_and_adopts_the_sources() {
    deterministic::Runner::default().start(|context| async move {
        let behind = behind(&context).await;
        assert!(overwritten(&behind.dir.path().join("state")) > 0);
        behind.catches_up(&context).await;
    });
}

fn overwritten(dir: &Path) -> usize {
    let mut files = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files += overwritten(&path);
        } else {
            let len = std::fs::metadata(&path).unwrap().len() as usize;
            std::fs::write(&path, vec![0xa5; len.max(1)]).unwrap();
            files += 1;
        }
    }
    files
}

#[test]
fn a_join_over_a_commitment_with_any_one_partition_damaged_whole_adopts_the_sources_state() {
    deterministic::Runner::default().start(|context| async move {
        let mut behind = behind(&context).await;
        let mut untouched = Vec::new();
        for (turn, partition) in PARTITIONS.into_iter().enumerate() {
            if written_over(&context, partition, whole).await == 0 {
                untouched.push(partition);
            }
            behind.catches_up(&context).await;
            behind.goes_on(format!("turn-{turn}").as_bytes()).await;
        }
        assert!(!untouched.contains(&"log_data"), "{untouched:?}");
        assert!(
            !untouched.contains(&"merkle-journal-blobs"),
            "{untouched:?}"
        );
    });
}

#[test]
fn a_join_over_a_log_with_one_page_damaged_within_it_adopts_the_sources_state() {
    deterministic::Runner::default().start(|context| async move {
        let behind = behind(&context).await;
        assert!(written_over(&context, "log_data", halfway).await > 0);
        behind.catches_up(&context).await;
    });
}
