// Blobs read as one run of records, whole blobs or ranges of their bodies, however many answers
// carry them: an answer that ends part way is gone on from the byte held, by asking for the rest
// alone, and ends the read only when it brought nothing. One blob asked for alone is read in pieces
// over several connections (`pieces`).

use std::collections::VecDeque;
use std::ops::Range;

use abi::{BlobId, Refusal, reason};
use futures::{Stream, StreamExt as _, TryStreamExt as _};
use reqwest::StatusCode;
use reqwest::header::CONTENT_ENCODING;
use zstd::stream::raw::{Decoder, InBuffer, Operation as _, OutBuffer};

use super::read::named_body;
use super::{Client, unanswered};
use crate::pieces::Pieces;
use crate::wire::{OUTCOMES_HEADER, Served, route};
use crate::{Error, Result};

type Chunks = crate::pieces::Chunks<Error>;

/// The form a read asks for its whole blobs in: records as they are, or packed as one zstd stream.
#[derive(Clone, Copy)]
enum Form {
    Plain,
    Zstd,
}

/// One record a read is to yield.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wanted {
    Whole(BlobId),
    Range { id: BlobId, offset: u64, len: u64 },
}

/// A custom section of the module one blob is, as the node answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Section {
    /// The node serves no blob by that id.
    NoBlob,
    /// The module carries no section by that name.
    NoSection,
    Held(Vec<u8>),
    Failed(Refusal),
}

impl Section {
    fn of(served: Served) -> Result<Section> {
        let carried: Option<Vec<u8>> = match served {
            Served::Absent => return Ok(Section::NoBlob),
            Served::Failed(refusal) => return Ok(Section::Failed(refusal)),
            Served::Held(carried) => abi::decode(&carried).map_err(Error::Decode)?,
        };
        Ok(carried.map_or(Section::NoSection, Section::Held))
    }
}

impl Client {
    pub async fn blob(&self, id: BlobId) -> Result<Option<Vec<u8>>> {
        match self.framed(id).await {
            Err(Error::Missing(_)) => Ok(None),
            framed => framed.map(Some),
        }
    }

    /// Asks for the whole blob first, since that answer alone says its kind and length, and reads it as far as the
    /// first piece goes.
    async fn framed(&self, id: BlobId) -> Result<Vec<u8>> {
        let client = self.asking_apart();
        let sent = client.chunks(route::BLOBS, abi::encode(&vec![id])).await?;
        let (mut framed, rest) = begun(sent, Wanted::Whole(id)).await?;
        let (header, body) = blob::begun(&framed).ok_or(Error::Misnamed(id))?;
        let (len, head) = (header.len, framed.len() - body.len());
        let opening = going_on(framed.split_off(head), rest);
        let mut pieces = Pieces::new(0..len, opening, move |part| {
            let opened = client.clone().part_of(id, part);
            Box::pin(futures::stream::once(opened).try_flatten())
        });
        while let Some(piece) = pieces.next(|_| {}).await? {
            framed.extend_from_slice(&piece);
        }
        named_body(id, &framed)?;
        Ok(framed)
    }

    async fn part_of(self, id: BlobId, part: Range<u64>) -> Result<Chunks> {
        let (offset, len) = (part.start, part.end - part.start);
        let asked = abi::encode(&vec![(id, offset, len)]);
        let sent = self.chunks(route::BLOBS_RANGES, asked).await?;
        let (first, rest) = begun(sent, Wanted::Range { id, offset, len }).await?;
        Ok(going_on(first, rest))
    }

    pub async fn blobs(&self, ids: &[BlobId]) -> Result<Vec<Served>> {
        let Some((session, carried)) = self.session_for(route::BLOBS) else {
            return self.blob_stream(ids.to_vec()).await?.try_collect().await;
        };
        let body = &abi::encode(&ids);
        self.answering(move |used| async move {
            let pass = self.passed(&used).await?;
            session.asked(self, carried, pass, body.clone()).await
        })
        .await
    }

    pub async fn blob_stream(
        &self,
        ids: Vec<BlobId>,
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let wanted = ids.into_iter().map(Wanted::Whole).collect();
        self.reading(wanted, Form::Plain).await
    }

    pub async fn blob_stream_in_zstd(
        &self,
        ids: Vec<BlobId>,
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let wanted = ids.into_iter().map(Wanted::Whole).collect();
        self.reading(wanted, Form::Zstd).await
    }

    pub async fn blob_ranges(
        &self,
        ranges: &[(BlobId, u64, u64)],
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let wanted = ranges
            .iter()
            .map(|&(id, offset, len)| Wanted::Range { id, offset, len })
            .collect();
        self.reading(wanted, Form::Plain).await
    }

    pub async fn blob_sections(&self, sections: &[(BlobId, &str)]) -> Result<Vec<Section>> {
        let served: Vec<Served> = self.post(route::BLOBS_SECTIONS, &sections).await?;
        let (answered, asked) = (served.len(), sections.len());
        if answered != asked {
            return Err(misanswered(format!(
                "the node answers {answered} sections of the {asked} asked"
            )));
        }
        served.into_iter().map(Section::of).collect()
    }

    async fn reading(
        &self,
        left: VecDeque<Wanted>,
        form: Form,
    ) -> Result<impl Stream<Item = Result<Served>> + Send + use<>> {
        let mut reading = Reading {
            client: self.clone(),
            form,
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

    async fn chunks(&self, route: &'static str, body: Vec<u8>) -> Result<Chunks> {
        let body = bytes::Bytes::from(body);
        self.answering(move |used| {
            let body = body.clone();
            async move {
                let asked = self.read(self.http()?.post(self.url(route)), &used).await?;
                let asked = asked.header(OUTCOMES_HEADER, "1").body(body);
                let response = self.send(asked).await?;
                let status = response.status();
                if let Some(coded) = response.headers().get(CONTENT_ENCODING) {
                    return Err(misanswered(format!(
                        "the node answered in the coding {coded:?}, which was not asked for"
                    )));
                }
                if status != StatusCode::OK {
                    return Err(unanswered(status, &response.bytes().await?));
                }
                let chunks = response.bytes_stream().map_err(Error::from);
                Ok(Box::pin(chunks) as Chunks)
            }
        })
        .await
    }
}

impl Form {
    fn route(self) -> &'static str {
        match self {
            Form::Plain => route::BLOBS,
            Form::Zstd => route::BLOBS_ZSTD,
        }
    }

    fn records(self, sent: Chunks) -> Result<Chunks> {
        match self {
            Form::Plain => Ok(sent),
            Form::Zstd => {
                let mut decoder = Decoder::new().map_err(Error::Io)?;
                let records = sent.map(move |packed| unpacked(&mut decoder, &packed?));
                Ok(Box::pin(records))
            }
        }
    }
}

fn unpacked(decoder: &mut Decoder<'static>, packed: &[u8]) -> Result<bytes::Bytes> {
    let mut left = InBuffer::around(packed);
    let mut records = Vec::new();
    loop {
        records.reserve(zstd::zstd_safe::DCtx::out_size());
        let (had, room) = (records.len(), records.capacity());
        let mut out = OutBuffer::around_pos(&mut records, had);
        decoder.run(&mut left, &mut out).map_err(Error::Io)?;
        let drained = left.pos() == packed.len() && records.len() < room;
        if drained {
            return Ok(records.into());
        }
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

/// The bytes of the one record `sent` carries, as far as they came when they began, and what brings the rest.
async fn begun(sent: Chunks, of: Wanted) -> Result<(Vec<u8>, Chunks)> {
    let mut answer = Answer::counted(sent, 1).await?;
    let (Wanted::Whole(id) | Wanted::Range { id, .. }) = of;
    loop {
        let part = answer.part(of);
        if !part.is_empty() {
            return Ok((part.to_vec(), answer.chunks));
        }
        match answer.taken(of)? {
            None => answer.more().await?,
            Some(Served::Absent) => return Err(Error::Missing(vec![id])),
            Some(Served::Failed(refusal)) => return Err(Error::Refused(refusal)),
            Some(Served::Held(_)) => return Err(Error::Misnamed(id)),
        }
    }
}

fn going_on(first: Vec<u8>, rest: Chunks) -> Chunks {
    Box::pin(futures::stream::iter([Ok(first.into())]).chain(rest))
}

struct Reading {
    client: Client,
    form: Form,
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
        if ranges.is_empty() {
            let sent = self.client.chunks(self.form.route(), abi::encode(&whole));
            let records = self.form.records(sent.await?)?;
            return Answer::counted(records, whole.len()).await;
        }
        let sent = self
            .client
            .chunks(route::BLOBS_RANGES, abi::encode(&ranges));
        Answer::counted(sent.await?, ranges.len()).await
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
