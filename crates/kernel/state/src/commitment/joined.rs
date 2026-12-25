//! A commitment's storage, reading ranges that lie end to end as one. A paged journal asks for each
//! checksummed page as a range of its own, and a row spans as many pages as it is long: read page
//! by page, a large row costs a read of the disk for every one of them.
use std::future::Future;
use std::ops::RangeInclusive;
use std::pin::pin;
use std::time::{Duration, SystemTime};

use commonware_runtime::telemetry::metrics::{Metric, Registered};
use commonware_runtime::{
    Blob, BlobVersion, Clock, Error, Handle, IoBufMut, IoBufs, IoBufsMut, Metrics, Name,
    ReadOptions, Storage, Supervisor, WriteOptions,
};
use futures::{Stream, StreamExt as _, stream};

pub struct Joined<T>(pub T);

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
        self.0.read_at_buf(offset, len, bufs, options)
    }

    fn read_at(
        &self,
        offset: u64,
        len: usize,
        options: ReadOptions,
    ) -> impl Future<Output = Result<IoBufsMut, Error>> + Send {
        self.0.read_at(offset, len, options)
    }

    fn read_many(
        &self,
        ranges: &[(u64, usize)],
        options: ReadOptions,
    ) -> impl Stream<Item = Result<(usize, IoBufsMut), Error>> + Send {
        let runs = runs(ranges);
        let read = async move {
            let joined: Vec<(u64, usize)> = runs.iter().map(|run| (run.offset, run.len)).collect();
            let mut reads = pin!(self.0.read_many(&joined, options));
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
        self.0.start_read_many(ranges, options)
    }

    fn write_at(
        &self,
        offset: u64,
        bufs: impl Into<IoBufs> + Send,
        options: WriteOptions,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.0.write_at(offset, bufs, options)
    }

    fn resize(&self, len: u64) -> impl Future<Output = Result<(), Error>> + Send {
        self.0.resize(len)
    }

    fn sync(&self) -> impl Future<Output = Result<(), Error>> + Send {
        self.0.sync()
    }

    fn start_sync(&self) -> impl Future<Output = Handle<()>> + Send {
        self.0.start_sync()
    }
}

impl<E: Storage> Storage for Joined<E> {
    type Blob = Joined<E::Blob>;

    async fn open_versioned(
        &self,
        partition: &str,
        name: &[u8],
        versions: RangeInclusive<BlobVersion>,
    ) -> Result<(Self::Blob, u64, BlobVersion), Error> {
        let (blob, size, version) = self.0.open_versioned(partition, name, versions).await?;
        Ok((Joined(blob), size, version))
    }

    fn remove(
        &self,
        partition: &str,
        name: Option<&[u8]>,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.0.remove(partition, name)
    }

    fn remove_many(
        &self,
        partition: &str,
        names: &[Vec<u8>],
    ) -> impl Future<Output = Result<(), Error>> + Send {
        self.0.remove_many(partition, names)
    }

    fn scan(&self, partition: &str) -> impl Future<Output = Result<Vec<Vec<u8>>, Error>> + Send {
        self.0.scan(partition)
    }
}

impl<E: Supervisor> Supervisor for Joined<E> {
    fn name(&self) -> Name {
        self.0.name()
    }

    fn child(&self, label: &'static str) -> Self {
        Joined(self.0.child(label))
    }

    fn with_attribute(self, key: &'static str, value: impl std::fmt::Display) -> Self {
        Joined(self.0.with_attribute(key, value))
    }
}

impl<E: Metrics> Metrics for Joined<E> {
    fn register<N: Into<String>, H: Into<String>, M: Metric>(
        &self,
        name: N,
        help: H,
        metric: M,
    ) -> Registered<M> {
        self.0.register(name, help, metric)
    }

    fn encode(&self) -> String {
        self.0.encode()
    }
}

impl<E: Clock> governor::clock::Clock for Joined<E> {
    type Instant = SystemTime;

    fn now(&self) -> SystemTime {
        self.0.current()
    }
}

impl<E: Clock> governor::clock::ReasonablyRealtime for Joined<E> {}

impl<E: Clock> Clock for Joined<E> {
    fn current(&self) -> SystemTime {
        self.0.current()
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.0.sleep(duration)
    }

    fn sleep_until(
        &self,
        deadline: SystemTime,
    ) -> impl Future<Output = ()> + Send + 'static + use<E> {
        self.0.sleep_until(deadline)
    }
}

#[cfg(test)]
mod tests;
