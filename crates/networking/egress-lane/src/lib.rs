//! A halo node's egress wire: what its own reading (halo-node lane/own.rs) streams its server, what
//! the server sends back, as length-framed borsh; `shared` is the read hops on `ducktape/egress`.
pub mod shared;

use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::BLOCK_BYTES;
use abi::chain::Tip;
use abi::role::egress::RequestRow;
use abi::{ProgramId, Refusal};
use borsh::{BorshDeserialize, BorshSerialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

pub const LANE: &str = "ducktape/egress";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ToBox {
    Hello {
        network: String,
        block_time_ms: u64,
    },
    Body {
        id: u64,
        body: std::result::Result<Vec<u8>, String>,
    },
    Read {
        tip: Tip,
        role: ProgramId,
        assigned: Vec<RequestRow>,
        open: Vec<u64>,
        expiries: Vec<(u64, u64)>,
        serving: Vec<String>,
        member: bool,
    },
    Unbound,
    Taken {
        tag: u64,
        verdict: Verdict,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ToNode {
    Frame { tag: u64, frame: Vec<u8> },
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Verdict {
    Pending,
    Stale,
    Carried,
    Untaken,
    Refused(Refusal),
}

pub fn with_causes(error: &std::io::Error) -> String {
    let mut said = error.to_string();
    let mut cause = std::error::Error::source(error);
    while let Some(underneath) = cause {
        said.push_str(": ");
        said.push_str(&underneath.to_string());
        cause = underneath.source();
    }
    said
}

pub async fn write<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &impl BorshSerialize,
) -> std::io::Result<()> {
    let bytes = borsh::to_vec(message)?;
    let len = u32::try_from(bytes.len()).map_err(std::io::Error::other)?;
    writer.write_all(&len.to_le_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

pub async fn read<R: AsyncRead + Unpin, M: BorshDeserialize>(
    reader: &mut R,
    most: usize,
) -> std::io::Result<M> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > most {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("a message of {len} bytes is past the {most} this side reads"),
        ));
    }
    let mut bytes = Vec::new();
    reader.take(len as u64).read_to_end(&mut bytes).await?;
    if bytes.len() != len {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    borsh::from_slice(&bytes)
}

pub fn frame_message_most() -> std::io::Result<usize> {
    let empty = ToNode::Frame {
        tag: 0,
        frame: Vec::new(),
    };
    Ok(BLOCK_BYTES + borsh::to_vec(&empty)?.len())
}

pub fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
