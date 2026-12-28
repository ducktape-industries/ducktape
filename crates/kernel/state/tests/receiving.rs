//! Bulk state reception goes on in open files, starts over after a cut, rejects altered roots and
//! fills the adopted store. A sync that goes on in open files leaves the readers of what they held
//! before unharmed.
use std::{collections::BTreeMap, num::NonZeroU64, ops::Range};

use abi::{Entry, Root};
use commonware_cryptography::sha256::Digest;
use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use state::{Adoption, Commitment, Error, Op, Rows, Storage, Store, commitment_name, digest};

async fn indexed(
    context: deterministic::Context,
    storage: &Storage,
    name: &str,
) -> Commitment<deterministic::Context> {
    let rows = Rows::of(storage, name);
    let (commitment, _) = Commitment::reopen(context, name, rows).await.unwrap();
    commitment
}

fn writes(height: u64) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
    (0..32u64)
        .map(|key| {
            let name = format!("key/{key}").into_bytes();
            let value =
                (!((height + key).is_multiple_of(7))).then(|| height.to_le_bytes().to_vec());
            (name, value)
        })
        .collect()
}

#[test]
fn open_files_go_on_at_the_next_operation_and_a_cut_starts_over_to_the_held_root() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut source = indexed(context.child("source"), &storage, "source").await;
        for height in 0..128 {
            source.apply(height, &writes(height)).await.unwrap();
        }
        let serving = source.serving();
        let target = serving.target.clone();
        assert!(*target.range.start() > 0);
        let mut receiving = Commitment::receive(
            context.child("first"),
            &commitment_name("joined", "p"),
            None,
            target.clone(),
        )
        .await
        .unwrap();
        assert_eq!(receiving.size(), *target.range.start());
        let first = serving
            .ops(receiving.size(), NonZeroU64::new(3).unwrap())
            .await
            .unwrap();
        receiving = receiving
            .append(&first)
            .await
            .unwrap()
            .sync()
            .await
            .unwrap();
        let next = receiving.size();
        assert_eq!(next, *target.range.start() + first.len() as u64);
        let receiving = Commitment::receive(
            context.child("resumed"),
            &commitment_name("joined", "p"),
            Some(receiving.into_files()),
            target.clone(),
        )
        .await
        .unwrap();
        assert_eq!(receiving.size(), next);
        drop(receiving);
        let mut receiving = Commitment::receive(
            context.child("cut"),
            &commitment_name("joined", "p"),
            None,
            target.clone(),
        )
        .await
        .unwrap();
        assert_eq!(receiving.size(), *target.range.start());
        for height in 128..136 {
            source.apply(height, &writes(height)).await.unwrap();
        }
        while receiving.size() < *target.range.end() {
            let ops = serving
                .ops(receiving.size(), NonZeroU64::new(17).unwrap())
                .await
                .unwrap();
            assert!(!ops.is_empty());
            receiving = receiving.append(&ops).await.unwrap();
        }
        assert!(
            serving
                .ops(*target.range.end(), NonZeroU64::MIN)
                .await
                .unwrap()
                .is_empty()
        );
        let commitment = receiving
            .finish(serving.pinned().await.unwrap())
            .await
            .unwrap();
        assert_eq!(commitment.root().unwrap(), Root(target.root.0));
        assert_eq!(commitment.height().unwrap(), Some(127));
        let dir = tempfile::tempdir().unwrap();
        let store = Store::adopt_from(
            context.child("adopt"),
            "joined",
            Storage::open(dir.path()).unwrap(),
            127,
            BTreeMap::from([("p".to_owned(), commitment)]),
            &mut Adoption::default(),
        )
        .await
        .unwrap();
        for (key, value) in writes(127) {
            assert!(store.storage().get("p", &key).unwrap() == value);
        }
        assert_eq!(store.root("p").unwrap(), Some(Root(target.root.0)));
    });
}

#[test]
fn an_altered_operation_is_refused_instead_of_becoming_an_adoptable_commitment() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut source = indexed(context.child("source"), &storage, "source").await;
        source.apply(0, &writes(0)).await.unwrap();
        let serving = source.serving();
        let target = serving.target.clone();
        let mut ops = serving
            .ops(*target.range.start(), NonZeroU64::MAX)
            .await
            .unwrap();
        let op = ops
            .iter_mut()
            .find(|op| matches!(op, Op::Update(..)))
            .unwrap();
        let key = b"tampered";
        *op = Op::Update(
            digest(key),
            abi::encode(&Entry {
                key: key.to_vec(),
                value: b"wrong".to_vec(),
            }),
        );
        let receiving = Commitment::receive(context.child("receiving"), "receiving", None, target)
            .await
            .unwrap();
        let result = receiving
            .append(&ops)
            .await
            .unwrap()
            .finish(serving.pinned().await.unwrap())
            .await;
        assert!(matches!(result, Err(Error::RootMismatch { .. })));
    });
}

#[test]
fn a_dropped_tail_is_refused_before_building_the_database() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut source = indexed(context.child("source"), &storage, "source").await;
        source.apply(0, &writes(0)).await.unwrap();
        let serving = source.serving();
        let target = serving.target.clone();
        let mut ops = serving
            .ops(*target.range.start(), NonZeroU64::MAX)
            .await
            .unwrap();
        ops.pop().unwrap();
        let receiving = Commitment::receive(context.child("receiving"), "receiving", None, target)
            .await
            .unwrap();
        let result = receiving
            .append(&ops)
            .await
            .unwrap()
            .finish(serving.pinned().await.unwrap())
            .await;
        assert!(matches!(result, Err(Error::IncompleteSync { .. })));
    });
}

#[test]
fn an_untrusted_target_root_is_refused() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut source = indexed(context.child("source"), &storage, "source").await;
        source.apply(0, &writes(0)).await.unwrap();
        let serving = source.serving();
        let mut target = serving.target.clone();
        target.root = Digest([0; 32]);
        let ops = serving
            .ops(*target.range.start(), NonZeroU64::MAX)
            .await
            .unwrap();
        let receiving = Commitment::receive(context.child("receiving"), "receiving", None, target)
            .await
            .unwrap();
        let result = receiving
            .append(&ops)
            .await
            .unwrap()
            .finish(serving.pinned().await.unwrap())
            .await;
        assert!(matches!(result, Err(Error::RootMismatch { .. })));
    });
}

async fn applied(source: &mut Commitment<deterministic::Context>, heights: Range<u64>) {
    for height in heights {
        source.apply(height, &writes(height)).await.unwrap();
    }
}

async fn applied_past(source: &mut Commitment<deterministic::Context>, end: u64) {
    while source.size().unwrap() <= end {
        let height = source.height().unwrap().map_or(0, |height| height + 1);
        let value = Some(height.to_be_bytes().to_vec());
        let one = BTreeMap::from([(b"key/3".to_vec(), value)]);
        source.apply(height, &one).await.unwrap();
    }
}

#[test]
fn a_sync_goes_on_in_open_files_while_readers_hold_them() {
    deterministic::Runner::default().start(|context| async move {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut source = indexed(context.child("source"), &storage, "source").await;
        let mut other = indexed(context.child("other"), &storage, "other").await;
        applied(&mut source, 0..8).await;
        applied(&mut other, 100..101).await;
        let mut synced = Commitment::sync_from(
            context.child("joined"),
            "joined",
            source.serving().target.clone(),
            source.serving(),
        )
        .await
        .unwrap();
        let mut readers = Vec::new();
        for way in ["resumed", "foreign", "past"] {
            let end = synced.size().unwrap();
            match way {
                "resumed" => applied_past(&mut source, end).await,
                "foreign" => applied_past(&mut other, end).await,
                _ => applied(&mut source, 1_000..1_256).await,
            }
            let from = if way == "foreign" { &other } else { &source };
            let (serving, held) = (from.serving(), synced.serving());
            let goes_on = *serving.target.range.start() < end && end <= serving.size();
            assert_eq!(goes_on, way != "past");
            let start = *held.target.range.start();
            let read = held.ops(start, NonZeroU64::MAX).await.unwrap();
            readers.push((held, start, read));

            let mut files = Some(synced.into_files().await.unwrap());
            synced = Commitment::sync_over(
                context.child(way),
                "joined",
                &mut files,
                serving.target.clone(),
                serving.clone(),
            )
            .await
            .unwrap();
            assert_eq!(synced.root().unwrap(), Root(serving.target.root.0));
            for (held, start, read) in &readers {
                assert_eq!(&held.ops(*start, NonZeroU64::MAX).await.unwrap(), read);
            }
        }
        let root = synced.root().unwrap();
        drop((synced, readers));
        let reopened = Commitment::open(context.child("reopened"), "joined")
            .await
            .unwrap();
        assert_eq!(reopened.root().unwrap(), root);
    });
}
