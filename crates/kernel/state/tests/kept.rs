//! A store closed clean puts each commitment's index back as it kept it, reaching the roots a
//! replay reaches; a kept index is read once, and one its log moved past is replayed. Its own
//! binary: it catches the open events through a scoped subscriber.
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::Path;
use std::sync::{Arc, Mutex};

use commonware_runtime::{Runner as _, Supervisor as _, deterministic};
use state::{Storage, Store, Writes};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

const APP: &str = "app";
const OTHER: &str = "other";
const BLOCKS: u64 = 40;

fn block(height: u64) -> Writes {
    let keys = |program: &str| {
        (0..16u64)
            .map(|key| {
                let name = format!("{program}/{key}").into_bytes();
                let value = format!("{height}/{key}").into_bytes();
                let deleted = (height + key).is_multiple_of(5);
                (name, (!deleted).then_some(value))
            })
            .collect::<BTreeMap<_, _>>()
    };
    Writes {
        programs: BTreeMap::from([(APP.to_owned(), keys(APP)), (OTHER.to_owned(), keys(OTHER))]),
        local: Default::default(),
    }
}

fn programs() -> [String; 2] {
    [APP.to_owned(), OTHER.to_owned()]
}

#[derive(Clone, Default)]
struct Opened(Arc<Mutex<BTreeMap<String, String>>>);

#[derive(Default)]
struct Fields {
    program: Option<String>,
    index: Option<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "program" => self.program = Some(value.to_owned()),
            "index" => self.index = Some(value.to_owned()),
            _ => {}
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn Debug) {}
}

impl<S: Subscriber> Layer<S> for Opened {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let (Some(program), Some(index)) = (fields.program, fields.index) else {
            return;
        };
        self.0.lock().unwrap().insert(program, index);
    }
}

impl Opened {
    fn took(&self) -> BTreeMap<String, String> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

fn each(index: &str) -> BTreeMap<String, String> {
    programs()
        .into_iter()
        .map(|program| (program, index.to_owned()))
        .collect()
}

async fn open(
    context: &deterministic::Context,
    name: &'static str,
    dir: &Path,
) -> Store<deterministic::Context> {
    let storage = Storage::open(dir).unwrap();
    Store::open(context.child(name), name, storage, programs())
        .await
        .unwrap()
}

#[test]
fn a_kept_index_comes_back_once_at_the_roots_a_replay_reaches_and_a_moved_log_is_replayed() {
    let kept = tempfile::tempdir().unwrap();
    let replayed = tempfile::tempdir().unwrap();
    let (kept, replayed) = (kept.path(), replayed.path());
    let opened = Opened::default();
    let subscriber = tracing_subscriber::registry().with(opened.clone());
    tracing::subscriber::with_default(subscriber, || {
        let (closed, checkpoint) =
            deterministic::Runner::default().start_and_recover(|context| async move {
                let mut store = open(&context, "kept", kept).await;
                for height in 0..BLOCKS {
                    store.commit(height, block(height)).await.unwrap();
                }
                store.close(&[]).await.unwrap();
                store.roots().unwrap()
            });
        assert_eq!(opened.took(), each("replayed"));

        let reopened = opened.clone();
        let (moved, checkpoint) =
            deterministic::Runner::from(checkpoint).start_and_recover(|context| async move {
                let mut store = open(&context, "kept", kept).await;
                assert_eq!(reopened.took(), each("kept"));
                assert_eq!(store.roots().unwrap(), closed);
                for height in BLOCKS..2 * BLOCKS {
                    store.commit(height, block(height)).await.unwrap();
                }
                let mut whole = open(&context, "whole", replayed).await;
                for height in 0..2 * BLOCKS {
                    whole.commit(height, block(height)).await.unwrap();
                }
                assert_eq!(store.roots().unwrap(), whole.roots().unwrap());
                store.roots().unwrap()
            });
        assert_eq!(opened.took(), each("replayed"));

        let (stale, checkpoint) =
            deterministic::Runner::from(checkpoint).start_and_recover(|context| async move {
                let mut store = open(&context, "kept", kept).await;
                assert_eq!(store.roots().unwrap(), moved);
                store.close(&[]).await.unwrap();
                for height in 2 * BLOCKS..3 * BLOCKS {
                    store.commit(height, block(height)).await.unwrap();
                }
                store.sync().await.unwrap();
                store.roots().unwrap()
            });
        assert_eq!(opened.took(), each("replayed"));

        deterministic::Runner::from(checkpoint).start(|context| async move {
            let store = open(&context, "kept", kept).await;
            assert_eq!(store.roots().unwrap(), stale);
        });
        assert_eq!(opened.took(), each("stale"));
    });
}
