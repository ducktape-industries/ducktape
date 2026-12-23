// Blobs read as one run of records, whole blobs or ranges of their bodies, however many answers
// carry them: an answer that ends part way is gone on from the byte held, by asking for the rest
// alone, and ends the read only when it brought nothing.

use std::collections::VecDeque;

use abi::{BlobId, Refusal, reason};
use async_compression::tokio::bufread::BrotliDecoder;
use futures::{Stream, StreamExt as _, TryStreamExt as _};
use reqwest::StatusCode;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING};
use tokio_util::io::{ReaderStream, StreamReader};

use super::read::named_body;
use super::{Client, unanswered};
use crate::wire::{OUTCOMES_HEADER, Served, route};
use crate::{Error, Result};

const BROTLI: &str = "br";
const HTTP2_DEFAULT_FRAME: usize = 1 << 14;

type Chunks = std::pin::Pin<Box<dyn Stream<Item = Result<bytes::Bytes>> + Send>>;

/// The coding a read asks its answers to travel in.
#[derive(Clone, Copy)]
enum Coding {
    Plain,
    Brotli,
}

/// One record a read is to yield.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanted {
    Whole(BlobId),
    Range { id: BlobId, offset: u64, len: u64 },
}

impl Client {
    pub async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>> {
        let mut answers = std::pin::pin!(self.blob_stream(vec![id]).await?);
        let served = answers.next().await.ok_or(Error::Short)??;
        served.held().map_err(Error::Refused)
    }

    pub async fn blobs(&self, ids: &[BlobId]) -> Result<Vec<Served>> {
        let Some((session, carried)) = self.session_for(route::BLOBS) else {
            return self.blob_stream(ids.to_vec()).await?.try_collect().await;
        };
        let body = &abi::encode(&ids);
        self.answering(move |used| async move {
            let pass = self.passed(&used).await?;
            let heard = session.asked(self, carried, pass, body.clone()).await?;
            heard.answered()
        })
        .await
    }

    pub async fn blob_stream(
        &self,
        ids: Vec<BlobId>,
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let wanted = ids.into_iter().map(Wanted::Whole).collect();
        self.reading(wanted, Coding::Plain).await
    }

    pub async fn blob_stream_in_brotli(
        &self,
        ids: Vec<BlobId>,
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let wanted = ids.into_iter().map(Wanted::Whole).collect();
        self.reading(wanted, Coding::Brotli).await
    }

    pub async fn blob_ranges(
        &self,
        ranges: &[(BlobId, u64, u64)],
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let wanted = ranges
            .iter()
            .map(|&(id, offset, len)| Wanted::Range { id, offset, len })
            .collect();
        self.reading(wanted, Coding::Plain).await
    }

    async fn reading(
        &self,
        left: VecDeque<Wanted>,
        coding: Coding,
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let mut reading = Reading {
            client: self.clone(),
            coding,
            left,
            got: Vec::new(),
            answer: None,
        };
        let asks_nothing = reading.left.is_empty();
        if !asks_nothing {
            reading.answer = Some(reading.opened().await?);
        }
        Ok(futures::stream::unfold(Some(reading), next_served))
    }

    async fn chunks(&self, route: &'static str, body: Vec<u8>, coding: Coding) -> Result<Chunks> {
        let body = bytes::Bytes::from(body);
        self.answering(move |used| {
            let body = body.clone();
            async move {
                let asked = self.read(self.http.post(self.url(route)), &used).await?;
                let asked = coding.asked(asked.header(OUTCOMES_HEADER, "1"));
                let response = asked.body(body).send().await?;
                let status = response.status();
                let chunks = coding.plain(response)?;
                if status != StatusCode::OK {
                    let body: Vec<bytes::Bytes> = chunks.try_collect().await?;
                    return Err(unanswered(status, &body.concat()));
                }
                Ok(chunks)
            }
        })
        .await
    }
}

impl Coding {
    fn asked(self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Coding::Plain => request,
            Coding::Brotli => request.header(ACCEPT_ENCODING, BROTLI),
        }
    }

    fn plain(self, response: reqwest::Response) -> Result<Chunks> {
        let coded = response.headers().get(CONTENT_ENCODING).cloned();
        match (coded, self) {
            (None, _) => Ok(Box::pin(response.bytes_stream().map_err(Error::from))),
            (Some(coded), Coding::Brotli) if coded == BROTLI => {
                let sent = response.bytes_stream().map_err(std::io::Error::other);
                let mut plain = BrotliDecoder::new(StreamReader::new(sent));
                plain.multiple_members(true);
                let plain = ReaderStream::with_capacity(plain, HTTP2_DEFAULT_FRAME);
                Ok(Box::pin(plain.map_err(undecoded)))
            }
            (Some(coded), _) => Err(misanswered(format!(
                "the node answered in the coding {coded:?}, which was not asked for"
            ))),
        }
    }
}

fn undecoded(error: std::io::Error) -> Error {
    match error.downcast::<reqwest::Error>() {
        Ok(sent) => Error::Http(sent),
        Err(error) => Error::Io(error),
    }
}

fn misanswered(sentence: String) -> Error {
    Error::Decode(Refusal::new(reason::PROTOCOL, sentence))
}

impl Wanted {
    fn whole(self) -> Option<BlobId> {
        match self {
            Wanted::Whole(id) => Some(id),
            Wanted::Range { .. } => None,
        }
    }

    fn range(self) -> Option<(BlobId, u64, u64)> {
        match self {
            Wanted::Whole(_) => None,
            Wanted::Range { id, offset, len } => Some((id, offset, len)),
        }
    }

    fn past(self, got: &[u8]) -> Wanted {
        let range = |id, offset: u64, len: u64, held: &[u8]| Wanted::Range {
            id,
            offset: offset.saturating_add(held.len() as u64),
            len: len.saturating_sub(held.len() as u64),
        };
        match self {
            Wanted::Range { id, offset, len } => range(id, offset, len, got),
            Wanted::Whole(id) => match blob::begun(got) {
                Some((header, body)) => range(id, 0, header.len, body),
                None => Wanted::Whole(id),
            },
        }
    }

    fn joined(self, mut got: Vec<u8>, last: Vec<u8>) -> Result<Vec<u8>> {
        if got.is_empty() {
            return Ok(last);
        }
        got.extend_from_slice(&last);
        if let Wanted::Whole(id) = self {
            named_body(id, &got)?;
        }
        Ok(got)
    }
}

struct Reading {
    client: Client,
    coding: Coding,
    left: VecDeque<Wanted>,
    got: Vec<u8>,
    answer: Option<Answer>,
}

async fn next_served(reading: Option<Reading>) -> Option<(Result<Served>, Option<Reading>)> {
    let mut reading = reading?;
    let wanted = *reading.left.front()?;
    match reading.served(wanted).await {
        Ok(served) => {
            reading.left.pop_front();
            Some((Ok(served), Some(reading)))
        }
        Err(error) => Some((Err(error), None)),
    }
}

impl Reading {
    async fn served(&mut self, wanted: Wanted) -> Result<Served> {
        loop {
            let mut answer = match self.answer.take() {
                Some(answer) => answer,
                None => self.opened().await?,
            };
            let rest = wanted.past(&self.got);
            match answer.record(rest).await? {
                Record::Read(served) => {
                    self.answer = Some(answer).filter(|answer| answer.left > 0);
                    let got = std::mem::take(&mut self.got);
                    return match served {
                        Served::Held(last) => wanted.joined(got, last).map(Served::Held),
                        unheld => Ok(unheld),
                    };
                }
                Record::Cut(cut) => self.go_on(answer.part(rest), answer.landed(), cut)?,
            }
        }
    }

    async fn opened(&mut self) -> Result<Answer> {
        let first = self.left.front().map(|first| first.past(&self.got));
        let wanted = first.into_iter().chain(self.left.iter().skip(1).copied());
        let whole: Vec<BlobId> = wanted.clone().map_while(Wanted::whole).collect();
        let ranges: Vec<(BlobId, u64, u64)> = wanted.map_while(Wanted::range).collect();
        let (route, body, asked) = match ranges.is_empty() {
            true => (route::BLOBS, abi::encode(&whole), whole.len()),
            false => (route::BLOBS_RANGES, abi::encode(&ranges), ranges.len()),
        };
        let chunks = self.client.chunks(route, body, self.coding).await?;
        Answer::counted(chunks, asked).await
    }

    fn go_on(&mut self, part: &[u8], landed: usize, cut: Error) -> Result<()> {
        let brought_nothing = part.is_empty() && landed == 0;
        if brought_nothing {
            return Err(cut);
        }
        self.got.extend_from_slice(part);
        tracing::info!(
            target: "ducktape::blob",
            event = "blob_answer_cut",
            landed,
            held = self.got.len(),
            left = self.left.len(),
            error = %cut.without_url(),
            "the node's answer ended before every blob it counted; the read asks for the rest alone"
        );
        Ok(())
    }
}

enum Record {
    Read(Served),
    Cut(Error),
}

struct Answer {
    chunks: Chunks,
    held: Vec<u8>,
    at: usize,
    asked: usize,
    left: usize,
}

impl Answer {
    async fn counted(chunks: Chunks, asked: usize) -> Result<Answer> {
        let mut answer = Answer {
            chunks,
            held: Vec::new(),
            at: 0,
            asked,
            left: asked,
        };
        let count = loop {
            if let Some(count) = answer.held.first_chunk::<4>() {
                break u32::from_le_bytes(*count) as usize;
            }
            answer.more().await?;
        };
        if count != asked {
            return Err(misanswered(format!(
                "the node answers {count} blobs of the {asked} asked"
            )));
        }
        answer.at = 4;
        Ok(answer)
    }

    async fn record(&mut self, of: Wanted) -> Result<Record> {
        loop {
            if let Some(served) = self.taken(of)? {
                return Ok(Record::Read(served));
            }
            if let Err(cut) = self.more().await {
                return Ok(Record::Cut(cut));
            }
        }
    }

    fn taken(&mut self, of: Wanted) -> Result<Option<Served>> {
        let unread = &self.held[self.at..];
        let read = match of {
            Wanted::Whole(_) => Served::framed(unread),
            Wanted::Range { len, .. } => {
                let len = usize::try_from(len).map_err(|_| {
                    misanswered(format!("a range of {len} bytes does not fit this platform"))
                })?;
                Served::ranged(unread, len)
            }
        };
        let Some((served, used)) = read.map_err(Error::Decode)? else {
            return Ok(None);
        };
        self.at += used;
        self.left -= 1;
        Ok(Some(served))
    }

    async fn more(&mut self) -> Result<()> {
        let chunk = self.chunks.next().await.ok_or(Error::Short)??;
        self.held.drain(..self.at);
        self.at = 0;
        self.held.extend_from_slice(&chunk);
        Ok(())
    }

    fn landed(&self) -> usize {
        self.asked - self.left
    }

    fn part(&self, of: Wanted) -> &[u8] {
        let Some((1, record)) = self.held[self.at..].split_first() else {
            return &[];
        };
        match of {
            Wanted::Range { .. } => record,
            Wanted::Whole(_) => {
                let framed = record.get(4..).unwrap_or_default();
                let goes_on_from_here = blob::begun(framed).is_some();
                match goes_on_from_here {
                    true => framed,
                    false => &[],
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
