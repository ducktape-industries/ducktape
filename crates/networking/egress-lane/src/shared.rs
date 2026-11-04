//! A shared egress service's off-chain read on the lane: the hop a member hands a read on with,
//! and the head and bytes the node serving it tells back.
use abi::{Refusal, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use node::BLOCK_BYTES;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

use crate::{read, write};

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct ReadAsk {
    pub path: String,
    pub offset: u64,
    pub limit: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Fetched {
    pub status: u16,
    pub content_type: Option<String>,
    pub total: Option<u64>,
    pub body: Vec<u8>,
    pub next: Option<u64>,
}

#[derive(BorshSerialize, BorshDeserialize)]
pub struct Hop {
    pub frame: Vec<u8>,
    pub onward: Onward,
    pub wait_ms: u64,
}

#[derive(Clone, Copy, BorshSerialize, BorshDeserialize)]
pub enum Onward {
    ToMembers,
    ToHaloNodes,
}

#[derive(Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
struct Head {
    status: u16,
    content_type: Option<String>,
    total: Option<u64>,
    next: Option<u64>,
    len: u64,
}

pub async fn received<S: AsyncRead + Unpin>(
    stream: &mut S,
    limit: u64,
) -> Result<Fetched, Refusal> {
    let head: Result<Head, Refusal> = read(stream, BLOCK_BYTES).await.map_err(unheard)?;
    let head = head?;
    let past_the_ask = head.len > limit.min(BLOCK_BYTES as u64);
    if past_the_ask {
        return Err(Refusal::new(
            reason::PROTOCOL,
            "a read's answer runs past the bytes it asked for",
        ));
    }
    let mut body = vec![0; head.len as usize];
    stream.read_exact(&mut body).await.map_err(unheard)?;
    Ok(Fetched {
        status: head.status,
        content_type: head.content_type,
        total: head.total,
        body,
        next: head.next,
    })
}

fn unheard(error: std::io::Error) -> Refusal {
    Refusal::new(
        reason::WRONG_STATE,
        format!("the node serving the read gave no answer: {error}"),
    )
}

pub async fn told<S: AsyncWrite + Unpin>(
    stream: &mut S,
    fetched: Result<Fetched, Refusal>,
) -> std::io::Result<()> {
    let (head, body) = match fetched {
        Ok(fetched) => {
            let head = Head {
                status: fetched.status,
                content_type: fetched.content_type,
                total: fetched.total,
                next: fetched.next,
                len: fetched.body.len() as u64,
            };
            (Ok(head), fetched.body)
        }
        Err(refusal) => (Err(refusal), Vec::new()),
    };
    write(stream, &head).await?;
    stream.write_all(&body).await?;
    stream.shutdown().await
}

#[cfg(test)]
mod tests;
