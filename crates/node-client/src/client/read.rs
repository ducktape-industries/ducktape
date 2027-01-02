// Reads blobs checked against their ids: one blob's body, or a list the caller lays out straight
// into one file, cut into runs that several /v1/blobs streams read, each taking the next. As in
// `pieces`, no run waits for the connection it was asked on.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;

use abi::BlobId;
use futures::StreamExt as _;
use tokio::io::{AsyncSeekExt as _, AsyncWriteExt as _};
use tokio::task::{AbortHandle, Id};

use super::Client;
use crate::pieces::PIECE;
use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub id: BlobId,
    pub offset: u64,
    pub len: u64,
}

impl Client {
    pub async fn blob_body(&self, id: BlobId) -> Result<Option<Vec<u8>>> {
        let Some(framed) = self.blob(id).await? else {
            return Ok(None);
        };
        let (_, body) = blob::parse(&framed).ok_or(Error::Misnamed(id))?;
        Ok(Some(body.to_vec()))
    }

    pub async fn read_leaves(
        &self,
        leaves: Vec<Leaf>,
        to: PathBuf,
        streams: NonZeroUsize,
    ) -> Result<()> {
        let size = leaves
            .iter()
            .map(|leaf| leaf.offset.saturating_add(leaf.len))
            .max()
            .unwrap_or(0);
        let file = tokio::fs::File::create(&to).await?;
        file.set_len(size).await?;
        drop(file);
        let client = self.asking_apart();
        let mut runs = Runs::of(&leaves);
        let mut reads = tokio::task::JoinSet::new();
        let mut missing = Vec::new();
        let mut came_free = false;
        loop {
            while reads.len() < streams.get()
                && let Some((number, leaves)) = runs.next(came_free)
            {
                came_free = false;
                let read = read_run(client.clone(), leaves.to_vec(), to.clone());
                let ask = reads.spawn(async move { (number, read.await) });
                runs.asked(number, leaves, ask);
            }
            let (ask, (number, read)) = match reads.join_next_with_id().await {
                None => break,
                Some(Ok(ended)) => ended,
                Some(Err(ended)) if ended.is_cancelled() => continue,
                Some(Err(ended)) => std::panic::resume_unwind(ended.into_panic()),
            };
            match read {
                Ok(lacking) => {
                    came_free = true;
                    let is_the_first_to_read_it = runs.read(number);
                    if is_the_first_to_read_it {
                        missing.extend(lacking);
                    }
                }
                Err(error) => {
                    let another_reads_it = runs.failed(number, ask);
                    if !another_reads_it {
                        return Err(error);
                    }
                }
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        missing.sort_by_key(|leaf: &Leaf| leaf.offset);
        Err(Error::Missing(
            missing.into_iter().map(|leaf| leaf.id).collect(),
        ))
    }
}

struct Runs<'a> {
    left: std::iter::Enumerate<std::vec::IntoIter<&'a [Leaf]>>,
    under_way: BTreeMap<usize, UnderWay<'a>>,
}

struct UnderWay<'a> {
    leaves: &'a [Leaf],
    asks: Vec<AbortHandle>,
}

impl<'a> Runs<'a> {
    fn of(leaves: &'a [Leaf]) -> Runs<'a> {
        Runs {
            left: runs(leaves).into_iter().enumerate(),
            under_way: BTreeMap::new(),
        }
    }

    /// A run nobody asked for yet, or where there is none left and a stream `came_free`, the one the fewest ask for.
    fn next(&mut self, came_free: bool) -> Option<(usize, &'a [Leaf])> {
        let next = self.left.next();
        let fewest = || {
            let under_way = self.under_way.iter();
            under_way.min_by_key(|(_, run)| run.asks.len())
        };
        next.or_else(|| {
            let (number, run) = came_free.then(fewest)??;
            Some((*number, run.leaves))
        })
    }

    fn asked(&mut self, number: usize, leaves: &'a [Leaf], ask: AbortHandle) {
        let asks = Vec::new();
        let run = self.under_way.entry(number);
        run.or_insert(UnderWay { leaves, asks }).asks.push(ask);
    }

    /// Ends the other asks for a run that was read now, and says whether it was not read before.
    fn read(&mut self, number: usize) -> bool {
        let Some(run) = self.under_way.remove(&number) else {
            return false;
        };
        run.asks.iter().for_each(AbortHandle::abort);
        true
    }

    /// Lets go of an ask that failed, and says whether another reads or has read its run.
    fn failed(&mut self, number: usize, ask: Id) -> bool {
        let Some(run) = self.under_way.get_mut(&number) else {
            return true;
        };
        run.asks.retain(|other| other.id() != ask);
        !run.asks.is_empty()
    }
}

/// The leaves as they follow each other, cut wherever they have come to a piece.
fn runs(leaves: &[Leaf]) -> Vec<&[Leaf]> {
    let mut runs = Vec::new();
    let (mut begins, mut bytes) = (0, 0);
    for (at, leaf) in leaves.iter().enumerate() {
        bytes += leaf.len;
        let is_last = at + 1 == leaves.len();
        if bytes >= PIECE || is_last {
            runs.push(&leaves[begins..=at]);
            (begins, bytes) = (at + 1, 0);
        }
    }
    runs
}

async fn read_run(client: Client, leaves: Vec<Leaf>, to: PathBuf) -> Result<Vec<Leaf>> {
    let mut file = tokio::fs::OpenOptions::new().write(true).open(&to).await?;
    let ids = leaves.iter().map(|leaf| leaf.id).collect();
    let answers = client.blob_stream(ids).await?;
    let mut answers = std::pin::pin!(answers);
    let mut missing = Vec::new();
    for leaf in leaves {
        let answer = answers.next().await.ok_or(Error::Short)??;
        let Some(framed) = answer.held().map_err(Error::Refused)? else {
            missing.push(leaf);
            continue;
        };
        let body = leaf_body(&leaf, &framed)?;
        file.seek(std::io::SeekFrom::Start(leaf.offset)).await?;
        file.write_all(body).await?;
    }
    file.flush().await?;
    Ok(missing)
}

fn leaf_body<'a>(leaf: &Leaf, framed: &'a [u8]) -> Result<&'a [u8]> {
    let body = named_body(leaf.id, framed)?;
    let laid_as_read = body.len() as u64 == leaf.len;
    if !laid_as_read {
        return Err(Error::Misnamed(leaf.id));
    }
    Ok(body)
}

pub(super) fn named_body(id: BlobId, framed: &[u8]) -> Result<&[u8]> {
    let named = blob::id_of(id.kind(), framed).is_ok_and(|hashed| hashed == id);
    if !named {
        return Err(Error::Misnamed(id));
    }
    let Some((_, body)) = blob::parse(framed) else {
        return Err(Error::Misnamed(id));
    };
    Ok(body)
}

#[cfg(test)]
mod tests;
