//! A stream to an introducer: what is asked of it, one ask after another, what it answers, and the
//! link it carries once asked to, as packets each after its length.

use std::io;

use abi::open::Open;
use borsh::{BorshDeserialize, BorshSerialize};
use bytes::Bytes;
use finding::{Answer, Ask, MOST_ASKED, Turned};
use futures::{Sink, Stream};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::introducer::LET_GO;
use crate::links::Carried;
use crate::quic;
use crate::relay::{Ended, Pipe};
use crate::transport::{Ends as _, Error};

#[derive(Debug, thiserror::Error)]
pub enum Unasked {
    #[error("no link to the introducer: {0}")]
    Unreached(#[from] Error),
    #[error("the introducer runs a build that finds no networks")]
    Older,
    #[error("the stream to the introducer ended: {0}")]
    Cut(#[from] io::Error),
    #[error("{0}")]
    Turned(#[from] Turned),
    #[error("the link the introducer carried did not come up: {0}")]
    Unlinked(#[from] quic::Error),
}

pub struct Asking {
    stream: Carried,
}

impl Asking {
    pub(crate) fn over(stream: Carried) -> Asking {
        Asking { stream }
    }

    pub async fn ask(&mut self, ask: &Ask) -> Result<Answer, Unasked> {
        tell(&mut self.stream, ask).await?;
        let Some(length) = length(&mut self.stream).await? else {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        };
        let answer = said::<Answer>(&mut self.stream, length).await?;
        answer.ok_or(Unasked::Older)
    }

    /// Ends as the stream does, and a card registered over it stands no more.
    pub fn ended(&self) -> impl Future<Output = ()> + Send + 'static {
        self.stream.ended()
    }

    pub(crate) fn into_pipe(self) -> Pipe {
        pipe(self.stream)
    }
}

pub(crate) async fn tell<T: BorshSerialize>(stream: &mut Carried, told: &T) -> io::Result<()> {
    let framed = abi::encode(&Open::of(told));
    stream.write_all(&framed).await?;
    stream.flush().await
}

/// How long what is said next is, or none once the stream ended.
pub(crate) async fn length(stream: &mut Carried) -> io::Result<Option<usize>> {
    let mut length = [0; 4];
    match stream.read_exact(&mut length).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let length = usize::try_from(u32::from_le_bytes(length)).map_err(io::Error::other)?;
    if length > MOST_ASKED {
        let sentence = format!("{length} bytes were announced, past the {MOST_ASKED} said at once");
        return Err(io::Error::new(io::ErrorKind::InvalidData, sentence));
    }
    Ok(Some(length))
}

/// What was said, or none where this build has no name for it.
pub(crate) async fn said<T: BorshDeserialize>(
    stream: &mut Carried,
    length: usize,
) -> io::Result<Option<T>> {
    let mut said = Vec::new();
    stream.take(length as u64).read_to_end(&mut said).await?;
    if said.len() < length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Open::carried(said).read())
}

pub(crate) fn pipe(stream: Carried) -> Pipe {
    let Carried {
        send, recv, held, ..
    } = stream;
    let sending = futures::sink::unfold(send, async |mut send, packet: Bytes| {
        let length = u16::try_from(packet.len()).map_err(io::Error::other)?;
        send.write_all(&length.to_le_bytes()).await?;
        send.write_all(&packet).await?;
        Ok::<_, io::Error>(send)
    });
    let receiving = futures::stream::unfold(recv, move |mut recv| {
        let held = held.clone();
        async move {
            let packet = packet(&mut recv).await.transpose()?;
            held.moved();
            Some((packet, recv))
        }
    });
    Pipe {
        send: Box::pin(sending) as std::pin::Pin<Box<dyn Sink<Bytes, Error = io::Error> + Send>>,
        recv: Box::pin(receiving) as std::pin::Pin<Box<dyn Stream<Item = _> + Send>>,
    }
}

async fn packet(recv: &mut quinn::RecvStream) -> Result<Option<Bytes>, Ended> {
    let mut length = [0; 2];
    match recv.read_exact(&mut length).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(error) => return Err(cut(error)),
    }
    let mut packet = vec![0; usize::from(u16::from_le_bytes(length))];
    recv.read_exact(&mut packet).await.map_err(cut)?;
    Ok(Some(packet.into()))
}

fn cut(error: quinn::ReadExactError) -> Ended {
    match error {
        quinn::ReadExactError::ReadError(quinn::ReadError::Reset(code))
            if code == LET_GO.into() =>
        {
            Ended::LetGo
        }
        error => Ended::Unreceived(error.to_string()),
    }
}
