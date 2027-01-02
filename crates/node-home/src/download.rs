//! A file read by its URL, in pieces over several connections (`node_client::pieces`) where its server answers for a
//! part of one. Whoever reads it checks what came against the sha256 they know it by.
use std::ops::Range;
use std::sync::Arc;

use bytes::Bytes;
use futures::{StreamExt as _, TryStreamExt as _};
use node_client::Way;
use node_client::pieces::{Chunks, PIECE, Pieces, Short};
use reqwest::header::{CONTENT_RANGE, ETAG, HeaderValue, IF_RANGE, RANGE};
use reqwest::{Response, StatusCode};

/// Why a file, or the rest of it, did not come.
#[derive(Debug, thiserror::Error)]
pub enum Undelivered {
    #[error("not reached: {0}")]
    Unreached(reqwest::Error),
    #[error("refused: {0}")]
    Refused(StatusCode),
    #[error("cut short: {0}")]
    Cut(reqwest::Error),
    #[error("cut short: the answer ended before its last byte")]
    Short,
    #[error("answered with other bytes than were asked for")]
    OtherBytes,
}

impl From<Short> for Undelivered {
    fn from(_: Short) -> Undelivered {
        Undelivered::Short
    }
}

/// A file as it comes.
pub struct Download {
    /// Where in the file the bytes begin: where they were asked from, or its first one from a server that answers
    /// with the whole file alone.
    pub from: u64,
    /// How long the whole file is, where the server says.
    pub of: Option<u64>,
    sent: Sent,
}

enum Sent {
    InPieces(Pieces<Undelivered>),
    AtOnce { sent: Chunks<Undelivered>, got: u64 },
}

/// One file as its asks name it.
#[derive(Clone)]
struct Asked {
    http: reqwest::Client,
    way: Arc<dyn Way>,
    url: String,
    /// What the first answer's file is known by, so that no later one is out of a file put in its place.
    tag: Option<HeaderValue>,
}

impl Download {
    /// Asks `way` for the file at `url` from its byte `from` on.
    pub async fn open(way: Arc<dyn Way>, url: &str, from: u64) -> Result<Download, Undelivered> {
        // Over HTTP/2 every ask would share one connection.
        let http = reqwest::Client::builder().http1_only().build();
        let mut asked = Asked {
            http: http.map_err(Undelivered::Unreached)?,
            way,
            url: url.to_owned(),
            tag: None,
        };
        let first = asked.answer(from..from.saturating_add(PIECE)).await?;
        if first.status() == StatusCode::OK {
            let of = first.content_length();
            let sent = chunks(first);
            return Ok(Download {
                from: 0,
                of,
                sent: Sent::AtOnce { sent, got: 0 },
            });
        }
        let of = part_of(&first, from)?;
        let tag = first.headers().get(ETAG);
        asked.tag = tag.filter(|tag| tag.as_bytes().starts_with(b"\"")).cloned();
        let pieces = Pieces::new(from..of, chunks(first), move |part| {
            let opened = asked.clone().rest(part, of);
            Box::pin(futures::stream::once(opened).try_flatten())
        });
        Ok(Download {
            from,
            of: Some(of),
            sent: Sent::InPieces(pieces),
        })
    }

    /// The next bytes, or none past the last. `told` hears up to which byte the file would be here if none before it
    /// were missing.
    pub async fn next(&mut self, mut told: impl FnMut(u64)) -> Result<Option<Bytes>, Undelivered> {
        match &mut self.sent {
            Sent::InPieces(pieces) => pieces.next(told).await,
            Sent::AtOnce { sent, got } => {
                let next = sent.next().await.transpose()?;
                if let Some(bytes) = &next {
                    *got += bytes.len() as u64;
                    told(*got);
                }
                Ok(next)
            }
        }
    }
}

impl Asked {
    async fn answer(&self, part: Range<u64>) -> Result<Response, Undelivered> {
        let unreached = |error: reqwest::Error| Undelivered::Unreached(error.without_url());
        let range = format!("bytes={}-{}", part.start, part.end - 1);
        let mut asked = self.http.get(&self.url).header(RANGE, range);
        if let Some(tag) = &self.tag {
            asked = asked.header(IF_RANGE, tag);
        }
        let asked = asked.build().map_err(unreached)?;
        let answer = self.way.ask(&self.http, asked).await.map_err(unreached)?;
        match answer.status() {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT => Ok(answer),
            status => Err(Undelivered::Refused(status)),
        }
    }

    async fn rest(self, part: Range<u64>, of: u64) -> Result<Chunks<Undelivered>, Undelivered> {
        let from = part.start;
        let answer = self.answer(part).await?;
        let is_of_the_same_file = part_of(&answer, from)? == of;
        match is_of_the_same_file {
            true => Ok(chunks(answer)),
            false => Err(Undelivered::OtherBytes),
        }
    }
}

/// How long the file is that `answer` carries the bytes of from `from` on.
fn part_of(answer: &Response, from: u64) -> Result<u64, Undelivered> {
    let range = answer.headers().get(CONTENT_RANGE);
    let read = || {
        let (part, of) = range?
            .to_str()
            .ok()?
            .strip_prefix("bytes ")?
            .split_once('/')?;
        let (start, _) = part.split_once('-')?;
        let begins_there = start.parse::<u64>() == Ok(from);
        begins_there.then(|| of.parse().ok()).flatten()
    };
    read().ok_or(Undelivered::OtherBytes)
}

fn chunks(answer: Response) -> Chunks<Undelivered> {
    let sent = answer.bytes_stream();
    Box::pin(sent.map_err(|error| Undelivered::Cut(error.without_url())))
}

#[cfg(test)]
mod tests;
