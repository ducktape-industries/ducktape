//! A log that holds many sections below its floor, as a join leaves it, drops them in one change of
//! each folder they lie in, and a crash that brings some of them back is finished on reopen.
use std::collections::BTreeMap;
use std::future::Future;
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use commonware_runtime::signal::Signal;
use commonware_runtime::telemetry::metrics::{Metric, Registered};
use commonware_runtime::{
    BlobVersion, Clock, Error, Handle, Metrics, Name, Runner as _, Spawner, Storage, Supervisor,
    deterministic,
};
use state::{Commitment, Rows};

const LOG: &str = "backlog";
const KEYS: u32 = 4096;
const SECTION: u64 = 4096;
const BLOCKS: u64 = 12;
const FOLDERS: usize = 3;

type Block = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

#[derive(Default)]
struct Changes {
    dropped: Vec<usize>,
    torn: Option<usize>,
}

struct Dropping<E> {
    context: E,
    changes: Arc<Mutex<Changes>>,
}

impl<E> Dropping<E> {
    fn over(context: E, torn: Option<usize>) -> Self {
        let changes = Changes {
            dropped: Vec::new(),
            torn,
        };
        Dropping {
            context,
            changes: Arc::new(Mutex::new(changes)),
        }
    }

    fn tears(&self, names: usize) -> bool {
        let mut changes = self.changes.lock().unwrap();
        let change = changes.dropped.len();
        changes.dropped.push(names);
        changes.torn == Some(change)
    }
}

impl<E: Storage> Storage for Dropping<E> {
    type Blob = E::Blob;

    fn open_versioned(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> impl Future<Output = Result<(Self::Blob, u64, BlobVersion), Error>> + Send {
        self.context.open_versioned(partition, name, versions)
    }

    async fn remove(&self, partition: &str, name: Option<&[u8]>) -> Result<(), Error> {
        self.tears(1);
        self.context.remove(partition, name).await
    }

    async fn remove_many(&self, partition: &str, names: &[Vec<u8>]) -> Result<(), Error> {
        if !self.tears(names.len()) {
            return self.context.remove_many(partition, names).await;
        }
        let gone: Vec<Vec<u8>> = names.iter().skip(1).step_by(2).cloned().collect();
        self.context.remove_many(partition, &gone).await?;
        Err(Error::Closed)
    }

    fn scan(&self, partition: &str) -> impl Future<Output = Result<Vec<Vec<u8>>, Error>> + Send {
        self.context.scan(partition)
    }
}

impl<E: Supervisor> Supervisor for Dropping<E> {
    fn name(&self) -> Name {
        self.context.name()
    }

    fn child(&self, label: &'static str) -> Self {
        Dropping {
            context: self.context.child(label),
            changes: self.changes.clone(),
        }
    }

    fn with_attribute(self, key: &'static str, value: impl std::fmt::Display) -> Self {
        Dropping {
            context: self.context.with_attribute(key, value),
            changes: self.changes,
        }
    }
}

impl<E: Spawner> Spawner for Dropping<E> {
    fn shared(self, blocking: bool) -> Self {
        Dropping {
            context: self.context.shared(blocking),
            changes: self.changes,
        }
    }

    fn dedicated(self) -> Self {
        Dropping {
            context: self.context.dedicated(),
            changes: self.changes,
        }
    }

    fn spawn<F, Fut, T>(self, f: F) -> Handle<T>
    where
        F: FnOnce(Self) -> Fut + Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        let changes = self.changes;
        self.context
            .spawn(move |context| f(Dropping { context, changes }))
    }

    fn stop(
        self,
        value: i32,
        timeout: Option<Duration>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.context.stop(value, timeout)
    }

    fn stopped(&self) -> Signal {
        self.context.stopped()
    }
}

impl<E: Metrics> Metrics for Dropping<E> {
    fn register<N: Into<String>, H: Into<String>, M: Metric>(
        &self,
        name: N,
        help: H,
        metric: M,
    ) -> Registered<M> {
        self.context.register(name, help, metric)
    }

    fn encode(&self) -> String {
        self.context.encode()
    }
}

impl<E: Clock> governor::clock::Clock for Dropping<E> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.context.current()
    }
}

impl<E: Clock> governor::clock::ReasonablyRealtime for Dropping<E> {}

impl<E: Clock> Clock for Dropping<E> {
    fn current(&self) -> SystemTime {
        self.context.current()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.context.sleep(duration)
    }

    fn sleep_until(
        &self,
        deadline: SystemTime,
    ) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.context.sleep_until(deadline)
    }
}

fn block(height: u64) -> Block {
    (0..KEYS)
        .map(|key| {
            let value = (height * u64::from(KEYS) + u64::from(key)).to_be_bytes();
            (key.to_be_bytes().to_vec(), Some(value.to_vec()))
        })
        .collect()
}

fn live(height: u64) -> BTreeMap<Vec<u8>, Vec<u8>> {
    let written = block(height).into_iter();
    written
        .filter_map(|(key, value)| Some((key, value?)))
        .collect()
}

async fn opened<E>(context: E, rows: &Rows) -> Commitment<E>
where
    E: Storage + Clock + Metrics + Spawner,
{
    let (commitment, _) = Commitment::reopen(context, LOG, rows.clone())
        .await
        .unwrap();
    commitment
}

async fn behind<E>(context: E, rows: &Rows) -> Commitment<E>
where
    E: Storage + Clock + Metrics + Spawner,
{
    let mut commitment = opened(context, rows).await;
    commitment.keep_until_held();
    for height in 0..BLOCKS {
        commitment.apply(height, &block(height)).await.unwrap();
    }
    assert_eq!(commitment.bounds().unwrap().start, 0);
    for _ in 0..2 {
        commitment.hold(NonZeroUsize::MIN).unwrap();
    }
    commitment
}

fn rows(dir: &tempfile::TempDir) -> Rows {
    Rows::of(&state::Storage::open(dir.path()).unwrap(), LOG)
}

#[test]
fn a_backlog_of_sections_goes_in_one_change_of_each_folder() {
    let dir = tempfile::tempdir().unwrap();
    let rows = rows(&dir);
    deterministic::Runner::default().start(|context| async move {
        let context = Dropping::over(context, None);
        let changes = context.changes.clone();
        let mut commitment = behind(context, &rows).await;
        let sections = commitment.floor().unwrap() / SECTION;
        assert!(sections > 4, "{sections} sections lie below the floor");
        changes.lock().unwrap().dropped.clear();
        commitment.apply(BLOCKS, &block(BLOCKS)).await.unwrap();
        assert_eq!(commitment.bounds().unwrap().start, sections * SECTION);
        let dropped = changes.lock().unwrap().dropped.clone();
        assert_eq!(dropped.len(), FOLDERS);
        assert!(
            dropped.iter().all(|&names| names as u64 >= sections),
            "{dropped:?}"
        );
    });
}

#[test]
fn a_crash_that_brings_back_some_of_a_dropped_backlog_is_finished_on_reopen() {
    for torn in 0..FOLDERS {
        let dir = tempfile::tempdir().unwrap();
        let rows = rows(&dir);
        deterministic::Runner::default().start(|context| async move {
            let dropping = Dropping::over(context.child("torn"), None);
            let changes = dropping.changes.clone();
            let mut commitment = behind(dropping, &rows).await;
            let start = commitment.floor().unwrap() / SECTION * SECTION;
            {
                let mut changes = changes.lock().unwrap();
                changes.dropped.clear();
                changes.torn = Some(torn);
            }
            let applied = commitment.apply(BLOCKS, &block(BLOCKS)).await;
            assert!(applied.is_err(), "the prune was cut in its change {torn}");
            drop(commitment);

            let whole = tempfile::tempdir().unwrap();
            let whole = Rows::of(&state::Storage::open(whole.path()).unwrap(), "whole");
            let (mut reference, _) =
                Commitment::reopen(context.child("whole"), "whole", whole.clone())
                    .await
                    .unwrap();
            for height in 0..=BLOCKS {
                reference.apply(height, &block(height)).await.unwrap();
            }

            let mut healed = opened(context.child("healed"), &rows).await;
            assert_eq!(healed.height().unwrap(), Some(BLOCKS));
            assert_eq!(healed.bounds().unwrap().start, start);
            assert_eq!(healed.root().unwrap(), reference.root().unwrap());
            assert_eq!(healed.entries().await.unwrap(), live(BLOCKS));
            for height in BLOCKS + 1..BLOCKS + 4 {
                healed.apply(height, &block(height)).await.unwrap();
                reference.apply(height, &block(height)).await.unwrap();
            }
            assert!(healed.bounds().unwrap().start > start);
            assert_eq!(healed.root().unwrap(), reference.root().unwrap());
        });
    }
}
