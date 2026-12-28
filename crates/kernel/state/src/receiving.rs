//! Raw operations received for one commitment, checked against its target before adoption.
use commonware_cryptography::sha256::Digest;
use commonware_runtime::Spawner;
use commonware_storage::{
    Context,
    journal::{
        self,
        contiguous::{Contiguous as _, Many, variable},
    },
};

use crate::commitment::{Begun, Engine, Files, NewFiles, Partitions, Touches, config, unfinished};
use crate::{Commitment, Error, Op, Result, SyncTarget};

pub struct Receiving<E: Context + Spawner> {
    context: E,
    name: String,
    target: SyncTarget,
    files: Files<E>,
}

impl<E: Context + Spawner> Receiving<E> {
    pub(crate) async fn open(
        context: E,
        name: &str,
        files: Option<Files<E>>,
        target: SyncTarget,
    ) -> Result<Self> {
        let (start, end) = (*target.range.start(), *target.range.end());
        let left = match files {
            Some(files) => Some(files),
            None => left_sure(&context, name, end).await?,
        };
        let covers = |files: &Files<E>| {
            let bounds = files.log.bounds();
            bounds.start <= start && start < bounds.end && bounds.end <= end
        };
        let files = match left {
            Some(files) if covers(&files) => resumed(files, start).await?,
            left => from_nothing(&context, name, left, start).await?,
        };
        Ok(Self {
            context,
            name: name.to_owned(),
            target,
            files,
        })
    }

    pub fn size(&self) -> u64 {
        self.files.log.size()
    }

    pub fn into_files(self) -> Files<E> {
        self.files
    }

    pub(crate) async fn kept_nodes(&self) -> Result<Option<Vec<Digest>>> {
        if self.files.nodes.is_some() {
            return Ok(Some(Vec::new()));
        }
        if self.size() != *self.target.range.end() {
            return Ok(None);
        }
        let nodes = config(&self.name).nodes;
        Engine::kept(self.context.child("kept"), nodes, &self.files, &self.target).await
    }

    pub async fn append(mut self, ops: &[Op]) -> Result<Self> {
        let from = self.size();
        let count = ops.len() as u64;
        let start = *self.target.range.start();
        let end = *self.target.range.end();
        let outside = count == 0 || count > end.saturating_sub(from);
        if outside {
            return Err(Error::SyncRange {
                from,
                count,
                start,
                end,
            });
        }
        (self.files.log, _) = self.files.log.append_many(Many::Flat(ops)).await?;
        Ok(self)
    }

    /// Has the disk hold what came so far, unless a stop would start the program over anyway.
    pub async fn sync(mut self) -> Result<Self> {
        if matches!(self.files.new_files, NewFiles::SureAtOnce) {
            self.files.log = self.files.log.sync().await?;
        }
        Ok(self)
    }

    pub async fn finish(self, pinned: Vec<Digest>) -> Result<Commitment<E>> {
        self.finish_or(pinned, &mut None).await
    }

    pub(crate) async fn finish_or(
        mut self,
        pinned: Vec<Digest>,
        refused: &mut Option<Files<E>>,
    ) -> Result<Commitment<E>> {
        let received = self.size();
        let end = *self.target.range.end();
        if received != end {
            return Err(Error::IncompleteSync { received, end });
        }
        self.files.log = self.files.log.sync().await?;
        let nodes = config(&self.name).nodes;
        let new_files = self.files.new_files.clone();
        let engine = Engine::received(
            &self.context,
            nodes,
            self.files,
            &self.target,
            pinned,
            refused,
        )
        .await?;
        match new_files {
            NewFiles::SureAtOnce => Commitment::over(self.name, engine).await,
            NewFiles::SureAtTheEnd(begun) => {
                Box::pin(begun.ended()).await?;
                drop(engine);
                let context = self.context.child("found");
                let found = Box::pin(Commitment::found(context, &self.name)).await?;
                unfinished::ends(&self.context, &self.name).await?;
                Ok(found)
            }
        }
    }
}

async fn left_sure<E: Context>(context: &E, name: &str, end: u64) -> Result<Option<Files<E>>> {
    if unfinished::stands(context, name).await? {
        return Ok(None);
    }
    let touches = Touches::default();
    let files = Partitions::new(context.child("log"), &touches);
    match variable::Journal::init_at_most(files, config(name).log, end).await {
        Ok(log) => Ok(Some(Files {
            touches,
            new_files: NewFiles::SureAtOnce,
            log,
            nodes: None,
        })),
        Err(journal::Error::ItemPruned(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

async fn from_nothing<E: Context + Spawner>(
    context: &E,
    name: &str,
    left: Option<Files<E>>,
    start: u64,
) -> Result<Files<E>> {
    if let Some(left) = left {
        left.destroy().await?;
    }
    Commitment::destroy_named(context, name).await?;
    unfinished::begins(context, name).await?;
    let touches = Touches::default();
    let new_files = NewFiles::SureAtTheEnd(Begun::default());
    let files = Partitions::new(context.child("fresh"), &touches).making(new_files.clone());
    let log = variable::Journal::init_at_size(files, config(name).log, start).await?;
    Ok(Files {
        touches,
        new_files,
        log,
        nodes: None,
    })
}

/// A log whose tree is open belonged to a store that adopts again: it keeps every operation its
/// index names until the store took in what came since.
async fn resumed<E: Context>(files: Files<E>, start: u64) -> Result<Files<E>> {
    if files.nodes.is_some() {
        return Ok(files);
    }
    let (log, _) = files.log.prune(start).await?;
    Ok(Files { log, ..files })
}
