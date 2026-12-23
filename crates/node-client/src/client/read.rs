// Reads blobs checked against their ids: one blob's body, or a list the caller lays out straight
// into one file, cut into ranges that each read over their own /v1/blobs stream.

use std::num::NonZeroUsize;
use std::path::PathBuf;

use abi::BlobId;
use futures::StreamExt as _;
use tokio::io::{AsyncSeekExt as _, AsyncWriteExt as _};

use super::Client;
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
        Ok(Some(named_body(id, &framed)?.to_vec()))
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
        let mut reads = tokio::task::JoinSet::new();
        for range in ranges(&leaves, streams) {
            reads.spawn(read_range(self.clone(), range.to_vec(), to.clone()));
        }
        let mut missing = Vec::new();
        while let Some(read) = reads.join_next().await {
            let lacking = match read {
                Ok(lacking) => lacking?,
                Err(joined) => std::panic::resume_unwind(joined.into_panic()),
            };
            missing.extend(lacking);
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

fn ranges(leaves: &[Leaf], streams: NonZeroUsize) -> std::slice::Chunks<'_, Leaf> {
    let per_stream = leaves.len().div_ceil(streams.get()).max(1);
    leaves.chunks(per_stream)
}

async fn read_range(client: Client, leaves: Vec<Leaf>, to: PathBuf) -> Result<Vec<Leaf>> {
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
