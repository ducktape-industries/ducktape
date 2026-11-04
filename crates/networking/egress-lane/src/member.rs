//! What a halo node calls on a member over the lane for the programs on its computer: a frame to
//! pool and a blob put. The body goes as length-framed chunks, and the member answers the status
//! and body its own HTTP answers the same call with.
use std::io;

use borsh::{BorshDeserialize, BorshSerialize};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

pub const MOST_CHUNK: usize = 1 << 20;

const SUBMIT: &[u8] = b"ducktape/submit";
const PUT: &[u8] = b"ducktape/put";
const PUT_PART: &[u8] = b"ducktape/put-part";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    Submit,
    Put,
    PutPart,
}

impl Call {
    pub fn meta(self) -> &'static [u8] {
        match self {
            Call::Submit => SUBMIT,
            Call::Put => PUT,
            Call::PutPart => PUT_PART,
        }
    }

    pub fn of(meta: &[u8]) -> Option<Call> {
        [Call::Submit, Call::Put, Call::PutPart]
            .into_iter()
            .find(|call| call.meta() == meta)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Replied {
    pub status: u16,
    pub body: Vec<u8>,
}

pub async fn send<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8]) -> io::Result<()> {
    for chunk in bytes.chunks(MOST_CHUNK) {
        writer.write_u32_le(chunk.len() as u32).await?;
        writer.write_all(chunk).await?;
    }
    Ok(())
}

pub async fn end<W: AsyncWrite + Unpin>(writer: &mut W) -> io::Result<()> {
    writer.write_u32_le(0).await?;
    writer.flush().await
}

pub fn body<R: AsyncRead + Unpin + Send + 'static>(reader: R) -> impl AsyncRead + Unpin + Send {
    let chunks = futures::stream::unfold(Some(reader), |reader| async move {
        let mut reader = reader?;
        let len = match reader.read_u32_le().await {
            Ok(len) => len as usize,
            Err(error) => return Some((Err(error), None)),
        };
        if len == 0 {
            return None;
        }
        if len > MOST_CHUNK {
            let said = format!("a chunk of {len} bytes is past the {MOST_CHUNK} a chunk holds");
            return Some((Err(io::Error::new(io::ErrorKind::InvalidData, said)), None));
        }
        let mut chunk = vec![0; len];
        match reader.read_exact(&mut chunk).await {
            Ok(_) => Some((Ok(bytes::Bytes::from(chunk)), Some(reader))),
            Err(error) => Some((Err(error), None)),
        }
    });
    tokio_util::io::StreamReader::new(Box::pin(chunks))
}

#[cfg(test)]
mod tests;
