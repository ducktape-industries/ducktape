//! A commitment's partitions, which note every file they touch and read ranges that lie end to end
//! as one. A paged journal asks for each checksummed page as a range of its own, and a row spans as
//! many pages as it is long: read page by page, a large row costs a read of the disk for each.
use std::future::Future;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use commonware_runtime::telemetry::metrics::{Metric, Registered};
use commonware_runtime::{
    Blob, BlobVersion, Clock, Error, Handle, IoBufMut, IoBufs, IoBufsMut, Metrics, Name,
    ReadOptions, Storage, Supervisor, WriteOptions,
};
use futures::future::try_join_all;
use futures::{FutureExt as _, Stream, StreamExt as _, stream};

use super::runtime;
use super::touched::Touches;
use crate::place;

/// What the runtime holds of one commitment.
pub struct Partitions<E> {
    context: E,
    touches: Touches,
    new_files: NewFiles,
}

/// When the disk is sure to hold a file that is made, and what a journal syncs of it.
#[derive(Clone)]
pub(crate) enum NewFiles {
    SureAtOnce,
    /// Once a join has all of a program, which is signed unfinished until then.
    SureAtTheEnd(Begun),
}

/// The syncs a join began, which the disk works off together while the join goes on.
#[derive(Clone, Default)]
pub(crate) struct Begun(Arc<Mutex<Vec<Handle<()>>>>);

impl Begun {
    fn syncs(&self) -> MutexGuard<'_, Vec<Handle<()>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn begin(&self, blob: &impl Blob) {
        let sync = blob.start_sync().await;
        self.syncs().push(sync);
    }

    pub(crate) async fn ended(&self) -> crate::Result<()> {
        let syncs = std::mem::take(&mut *self.syncs());
        try_join_all(syncs).await.map_err(runtime)?;
        Ok(())
    }
}

impl<E> Partitions<E> {
    pub(crate) fn new(context: E, touches: &Touches) -> Partitions<E> {
        Partitions {
            context,
            touches: touches.clone(),
            new_files: NewFiles::SureAtOnce,
        }
    }

    pub(crate) fn making(self, new_files: NewFiles) -> Partitions<E> {
        Partitions { new_files, ..self }
    }

    pub(crate) fn touch(&self, partition: &str, name: &[u8]) {
        self.touches.touch(&place::file(partition, name));
    }
}

/// One of a commitment's files.
pub struct Joined<B> {
    blob: B,
    file: PathBuf,
    touches: Touches,
    new_files: NewFiles,
}

struct Run {
    offset: u64,
    len: usize,
    ranges: Vec<(usize, usize)>,
}

fn runs(ranges: &[(u64, usize)]) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for (index, (offset, len)) in ranges.iter().copied().enumerate() {
        match runs.last_mut() {
            Some(run) if run.offset.checked_add(run.len as u64) == Some(offset) => {
                run.len += len;
                run.ranges.push((index, len));
            }
            _ => runs.push(Run {
                offset,
                len,
                ranges: vec![(index, len)],
            }),
        }
    }
    runs
}

impl Run {
    fn split(&self, read: IoBufsMut) -> Vec<(usize, IoBufsMut)> {
        if let [(index, _)] = self.ranges[..] {
            return vec![(index, read)];
        }
        let read = read.coalesce();
        let mut rest = read.as_ref();
        let ranges = self.ranges.iter().map(|(index, len)| {
            let (range, after) = rest.split_at(*len);
            rest = after;
            (*index, IoBufMut::from(range).into())
        });
        ranges.collect()
    }
}

impl<B: Blob> Blob for Joined<B> {
    fn read_at_buf(
        &self,
        offset: u64,
        len: usize,
        bufs: impl Into<IoBufsMut> + Send,
        options: ReadOptions,
    ) -> impl Future<Output = Result<IoBufsMut, Error>> + Send {
        self.blob.read_at_buf(offset, len, bufs, options)
    }

    fn read_at(
        &self,
        offset: u64,
        len: usize,
        options: ReadOptions,
    ) -> impl Future<Output = Result<IoBufsMut, Error>> + Send {
        self.blob.read_at(offset, len, options)
    }

    fn read_many(
        &self,
        ranges: &[(u64, usize)],
        options: ReadOptions,
    ) -> impl Stream<Item = Result<(usize, IoBufsMut), Error>> + Send {
        let runs = runs(ranges);
        let read = async move {
            let joined: Vec<(u64, usize)> = runs.iter().map(|run| (run.offset, run.len)).collect();
            let mut reads = pin!(self.blob.read_many(&joined, options));
            let mut split = Vec::new();
            while let Some(read) = reads.next().await {
                match read {
                    Ok((run, bytes)) => split.extend(runs[run].split(bytes).into_iter().map(Ok)),
                    Err(error) => return vec![Err(error)],
                }
            }
            split
        };
        stream::once(read).flat_map(stream::iter)
    }

    fn start_read_many(
        &self,
        ranges: &[(u64, usize)],
        options: ReadOptions,
    ) -> impl Future<Output = Handle<Vec<IoBufsMut>>> + Send {
        self.blob.start_read_many(ranges, options)
    }

    fn write_at(
        &self,
        offset: u64,
        bufs: impl Into<IoBufs> + Send,
        options: WriteOptions,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.touches.touch(&self.file);
        self.blob.write_at(offset, bufs, options)
    }

    fn resize(&self, len: u64) -> impl Future<Output = Result<(), Error>> + Send {
        self.touches.touch(&self.file);
        self.blob.resize(len)
    }

    fn sync(&self) -> impl Future<Output = Result<(), Error>> + Send {
        match &self.new_files {
            NewFiles::SureAtOnce => self.blob.sync().boxed(),
            NewFiles::SureAtTheEnd(begun) => begun.begin(&self.blob).map(Ok).boxed(),
        }
    }

    fn start_sync(&self) -> impl Future<Output = Handle<()>> + Send {
        match &self.new_files {
            NewFiles::SureAtOnce => self.blob.start_sync().boxed(),
            NewFiles::SureAtTheEnd(begun) => {
                let begins = begun.begin(&self.blob);
                begins.map(|()| Handle::ready(Ok(()))).boxed()
            }
        }
    }
}

impl<E: Storage> Storage for Partitions<E> {
    type Blob = Joined<E::Blob>;

    async fn open_versioned(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> Result<(Self::Blob, u64, BlobVersion), Error> {
        let context = &self.context;
        let (blob, size, version) = match self.new_files {
            NewFiles::SureAtOnce => context.open_versioned(partition, name, versions).await?,
            NewFiles::SureAtTheEnd(_) => context.open_unsynced(partition, name, versions).await?,
        };
        let file = place::file(partition, name);
        let may_be_new = size == 0;
        if may_be_new {
            self.touches.touch(&file);
        }
        let joined = Joined {
            blob,
            file,
            touches: self.touches.clone(),
            new_files: self.new_files.clone(),
        };
        Ok((joined, size, version))
    }

    fn remove(
        &self,
        partition: &str,
        name: Option<&[u8]>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        match name {
            Some(name) => self.touches.touch(&place::file(partition, name)),
            None => self.touches.forget(),
        }
        self.context.remove(partition, name)
    }

    fn remove_many(
        &self,
        partition: &str,
        names: &[Vec<u8>],
    ) -> impl Future<Output = Result<(), Error>> + Send {
        for name in names {
            self.touches.touch(&place::file(partition, name));
        }
        self.context.remove_many(partition, names)
    }

    fn scan(&self, partition: &str) -> impl Future<Output = Result<Vec<Vec<u8>>, Error>> + Send {
        self.context.scan(partition)
    }
}

impl<E: Supervisor> Supervisor for Partitions<E> {
    fn name(&self) -> Name {
        self.context.name()
    }

    fn child(&self, label: &'static str) -> Self {
        let new_files = self.new_files.clone();
        Partitions::new(self.context.child(label), &self.touches).making(new_files)
    }

    fn with_attribute(self, key: &'static str, value: impl std::fmt::Display) -> Self {
        Partitions {
            context: self.context.with_attribute(key, value),
            touches: self.touches,
            new_files: self.new_files,
        }
    }
}

impl<E: Metrics> Metrics for Partitions<E> {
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

impl<E: Clock> governor::clock::Clock for Partitions<E> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.context.current()
    }
}

impl<E: Clock> governor::clock::ReasonablyRealtime for Partitions<E> {}

impl<E: Clock> Clock for Partitions<E> {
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

#[cfg(test)]
mod tests;
