//! A commitment's operations in their order: the closed stretches from its packs, and the newest
//! from a journal that goes on where they end. Whoever writes holds the journal itself, and whoever
//! reads a view of it as it stood.
use std::ops::Range;

use commonware_runtime::ReadOptions;
use commonware_storage::Context;
use commonware_storage::journal::contiguous::{Batch, Contiguous, Many, variable};
use futures::{Stream, StreamExt as _, TryStreamExt as _, stream};

use super::Tuning;
use super::joined::{NewFiles, Partitions};
use super::pack;
use super::packs::{OPS_IN_A_PACK, Packs, Stretch};
use super::touched::Touches;
use crate::{Op, Result};

pub type Journal<E> = variable::Journal<Partitions<E>, Op>;
pub type Shown<E> = variable::Reader<'static, Partitions<E>, Op>;

#[derive(Clone)]
pub struct Config {
    pub journal: variable::Config<()>,
    pub packs: String,
}

pub struct Log<E: Context, J = Journal<E>> {
    packs: Packs<E>,
    newest: J,
}

impl<E: Context, J: Contiguous<Item = Op>> Log<E, J> {
    pub fn bounds(&self) -> Range<u64> {
        let Range { start, end } = self.newest.bounds();
        self.packs.start().unwrap_or(start)..end
    }

    pub fn size(&self) -> u64 {
        self.newest.bounds().end
    }

    pub fn newest_start(&self) -> u64 {
        self.newest.bounds().start
    }

    pub fn packs(&self) -> &Packs<E> {
        &self.packs
    }

    pub async fn read(&self, at: u64) -> pack::Result<Op> {
        if at < self.newest_start() {
            let mut read = self.packs.read_many(&[at]).await?;
            return Ok(read.swap_remove(0));
        }
        Ok(self.newest.read(at).await?)
    }

    pub async fn read_many(&self, positions: &[u64]) -> pack::Result<Vec<Op>> {
        let start = self.newest_start();
        let packed = positions.partition_point(|at| *at < start);
        let (packed, newest) = positions.split_at(packed);
        if packed.is_empty() {
            return Ok(self.newest.read_many(newest).await?);
        }
        let mut read = self.packs.read_many(packed).await?;
        read.extend(self.newest.read_many(newest).await?);
        Ok(read)
    }

    pub async fn replay(
        &self,
        range: Range<u64>,
        options: ReadOptions,
    ) -> pack::Result<impl Stream<Item = pack::Result<Batch<Op>>> + Send + '_> {
        let buffer = Tuning::default().replay_buffer;
        let split = self.newest_start().clamp(range.start, range.end);
        let newest = match split < range.end {
            true => Some(
                self.newest
                    .replay(split..range.end, buffer, options)
                    .await?,
            ),
            false => None,
        };
        let packed = self.packs.replay(range.start..split, buffer.get());
        let newest = stream::iter(newest).flatten().map_err(Into::into);
        Ok(packed.chain(newest))
    }

    pub fn closed_stretches(&self, from: u64) -> impl Iterator<Item = Range<u64>> + use<E, J> {
        let last = self.size().saturating_sub(OPS_IN_A_PACK);
        let mut start = from;
        std::iter::from_fn(move || {
            let end = (start / OPS_IN_A_PACK + 1) * OPS_IN_A_PACK;
            let closed = (end <= last).then_some(start..end);
            start = end;
            closed
        })
    }
}

impl<E: Context> Log<E> {
    pub async fn init(context: &E, touches: &Touches, config: Config) -> Result<Log<E>> {
        let files = Partitions::new(context.child("log"), touches);
        let newest = Journal::init(files, config.journal).await?;
        Self::over(context, touches, config.packs, newest).await
    }

    pub async fn init_at_most(
        context: &E,
        touches: &Touches,
        config: Config,
        size: u64,
    ) -> Result<Log<E>> {
        let files = Partitions::new(context.child("cut"), touches);
        let newest = Journal::init_at_most(files, config.journal, size).await?;
        Self::over(context, touches, config.packs, newest).await
    }

    pub async fn from_nothing(
        context: &E,
        touches: &Touches,
        config: Config,
        size: u64,
        new_files: NewFiles,
    ) -> Result<Log<E>> {
        let files = Partitions::new(context.child("fresh"), touches).making(new_files);
        let newest = Journal::init_at_size(files, config.journal, size).await?;
        Self::over(context, touches, config.packs, newest).await
    }

    async fn over(
        context: &E,
        touches: &Touches,
        partition: String,
        newest: Journal<E>,
    ) -> Result<Log<E>> {
        let files = Partitions::new(context.child("packs"), touches);
        let packs = Box::pin(Packs::open(files, partition, newest.bounds().start)).await?;
        Ok(Log { packs, newest })
    }

    pub async fn append(mut self, ops: &[Op]) -> Result<Log<E>> {
        (self.newest, _) = self.newest.append_many(Many::Flat(ops)).await?;
        Ok(self)
    }

    pub async fn commit(mut self) -> Result<Log<E>> {
        self.newest = self.newest.commit().await?;
        Ok(self)
    }

    pub async fn sync(mut self) -> Result<Log<E>> {
        self.newest = self.newest.sync().await?;
        Ok(self)
    }

    pub fn start_after(&self, to: u64) -> u64 {
        let section = Tuning::default().items_per_section.get();
        let journal = self.newest_start().max(to - to % section);
        self.packs.start_after(to).unwrap_or(journal)
    }

    pub async fn prune(mut self, to: u64) -> Result<Log<E>> {
        self.packs.prune(to).await?;
        if self.packs.start().is_none() {
            (self.newest, _) = self.newest.prune(to).await?;
        }
        Ok(self)
    }

    pub async fn adopt(mut self, packed: Vec<Stretch>) -> Result<Log<E>> {
        self.packs.adopt(packed);
        if let Some(end) = self.packs.end() {
            (self.newest, _) = self.newest.prune(end).await?;
        }
        Ok(self)
    }

    pub async fn shown(mut self) -> Result<(Log<E>, Log<E, Shown<E>>)> {
        let (journal, newest) = self.newest.snapshot().await?;
        self.newest = journal;
        let packs = self.packs.shown();
        Ok((self, Log { packs, newest }))
    }

    pub async fn destroy(self) -> Result<()> {
        self.newest.destroy().await?;
        Ok(self.packs.destroy().await?)
    }
}
