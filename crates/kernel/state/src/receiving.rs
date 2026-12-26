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

use crate::commitment::{Engine, Files, Partitions, Touches, config};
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
        let config = config(name).log;
        let left = match files {
            Some(files) => Some(files),
            None => {
                let touches = Touches::default();
                let log = Partitions::new(context.child("log"), &touches);
                match variable::Journal::init_at_most(log, config.clone(), end).await {
                    Ok(log) => Some(Files {
                        touches,
                        log,
                        nodes: None,
                    }),
                    Err(journal::Error::ItemPruned(_)) => None,
                    Err(error) => return Err(error.into()),
                }
            }
        };
        let covers = |files: &Files<E>| {
            let bounds = files.log.bounds();
            bounds.start <= start && start < bounds.end && bounds.end <= end
        };
        let files = match left {
            Some(files) if covers(&files) => resumed(files, start).await?,
            left => {
                if let Some(left) = left {
                    left.destroy().await?;
                }
                let touches = Touches::default();
                let fresh = Partitions::new(context.child("fresh"), &touches);
                let log = variable::Journal::init_at_size(fresh, config, start).await?;
                Files {
                    touches,
                    log,
                    nodes: None,
                }
            }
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

    pub async fn sync(mut self) -> Result<Self> {
        self.files.log = self.files.log.sync().await?;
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
        let engine = Engine::received(
            self.context,
            nodes,
            self.files,
            &self.target,
            pinned,
            refused,
        )
        .await?;
        Commitment::over(self.name, engine).await
    }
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
