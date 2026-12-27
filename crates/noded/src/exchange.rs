use std::pin::Pin;

use abi::{BlobId, Refusal, reason};
use bytes::Bytes;
use commonware_cryptography::ed25519::PrivateKey;
use futures::{Stream, StreamExt as _};
use light::Followed;
use node_client::wire::{HOLD_HEADER, Status, route};
use node_client::{BlobsHeld, Client, HoldSource, Unfollowed};
use statesync::{Ending, Exchange, Failure, Fault, Held, Response};

use crate::{Error, Result, Workspace};

/// The one node a workspace joins its network at.
#[derive(Clone)]
pub struct Synced {
    client: Client,
    key: PrivateKey,
    workspace: Workspace,
    founded: u64,
}

impl Synced {
    pub fn at(client: Client, key: PrivateKey, workspace: &Workspace, founded: u64) -> Synced {
        Synced {
            client,
            key,
            workspace: workspace.clone(),
            founded,
        }
    }

    pub(crate) fn client(&self) -> &Client {
        &self.client
    }

    pub(crate) fn key(&self) -> &PrivateKey {
        &self.key
    }
}

impl Exchange for Synced {
    type Error = Error;

    async fn exchange(&self, request: statesync::Request) -> Result<Response> {
        answered(&self.client, &request).await
    }

    async fn hold(&self, past: Option<u64>) -> Result<Held> {
        loop {
            if let Some(held) = held_past(&self.client, past).await? {
                return Ok(held);
            }
        }
    }

    fn stream_blobs(&self, ids: Vec<BlobId>) -> impl Stream<Item = Result<Option<Vec<u8>>>> + Send {
        streamed_blobs(self.client.clone(), ids)
    }

    async fn trusted(&self) -> Result<Followed> {
        crate::known::trusted(&self.workspace, &self.client, &self.key).await
    }

    fn founded(&self) -> Option<u64> {
        Some(self.founded)
    }
}

impl HoldSource for Synced {
    async fn status(&self) -> node_client::Result<Status> {
        self.client.status().await
    }

    async fn hold_blobs(&self, hold: &node::Frame) -> node_client::Result<BlobsHeld> {
        self.client.hold_blobs(hold).await
    }
}

pub(crate) async fn answered(client: &Client, request: &statesync::Request) -> Result<Response> {
    match client.post(route::SYNC_ZSTD, request).await {
        Err(node_client::Error::Refused(refusal)) => Ok(Response::Refused(refusal)),
        answer => answer.map_err(unurled),
    }
}

pub fn streamed_blobs(
    client: Client,
    ids: Vec<BlobId>,
) -> impl Stream<Item = Result<Option<Vec<u8>>>> + Send {
    futures::stream::once(async move { client.blob_stream(ids).await })
        .flat_map(|opened| match opened {
            Ok(answers) => answers.left_stream(),
            Err(error) => futures::stream::once(futures::future::ready(Err(error))).right_stream(),
        })
        .map(|read| {
            read.map(|served| served.held().ok().flatten())
                .map_err(unurled)
        })
}

fn unurled(error: node_client::Error) -> Error {
    Error::Client(error.without_url())
}

fn at_or_below(head: &Response, past: u64) -> bool {
    matches!(head, Response::Head(head) if head.tip.height <= past)
}

type Body = Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>;

struct Applied {
    body: Body,
    read: Vec<u8>,
}

impl Applied {
    async fn framed(&mut self) -> Result<Option<Vec<u8>>> {
        loop {
            if let Some(framed) = taken(&mut self.read) {
                return Ok(Some(framed));
            }
            match self.body.next().await {
                Some(Ok(bytes)) => self.read.extend_from_slice(&bytes),
                Some(Err(error)) => return Err(unurled(node_client::Error::Http(error))),
                None => return Ok(None),
            }
        }
    }

    async fn above(mut self, past: u64) -> Result<()> {
        loop {
            let line = self.framed().await?;
            let Some(line) = line else {
                return Err(Error::Client(node_client::Error::Short));
            };
            let height: u64 = abi::decode(&line).map_err(undecoded)?;
            if height > past {
                return Ok(());
            }
        }
    }

    fn under(mut self, held: Held) -> Held {
        let ending: Ending =
            Box::pin(async move { while let Some(Ok(_)) = self.body.next().await {} });
        Held { ending, ..held }
    }
}

pub(crate) async fn held_past(client: &Client, past: Option<u64>) -> Result<Option<Held>> {
    let (held, applied) = opened(client).await?;
    let Some(past) = past.filter(|past| at_or_below(&held.head, *past)) else {
        return Ok(Some(applied.under(held)));
    };
    applied.above(past).await?;
    Ok(None)
}

async fn opened(client: &Client) -> Result<(Held, Applied)> {
    let response = client
        .opened(route::SYNC_HOLD, Vec::new())
        .await
        .map_err(unurled)?;
    let hold = response
        .headers()
        .get(HOLD_HEADER)
        .and_then(|number| number.to_str().ok())
        .and_then(|number| number.parse().ok());
    let mut applied = Applied {
        body: Box::pin(response.bytes_stream()),
        read: Vec::new(),
    };
    let Some(head) = applied.framed().await? else {
        return Err(undecoded(Refusal::new(
            reason::PROTOCOL,
            "the hold's answer ended before its head was whole",
        )));
    };
    let head = abi::decode(&head).map_err(undecoded)?;
    let held = Held {
        hold,
        ..Held::unheld(head)
    };
    Ok((held, applied))
}

fn taken(read: &mut Vec<u8>) -> Option<Vec<u8>> {
    let len = u32::from_le_bytes(*read.first_chunk::<4>()?) as usize;
    let framed = read.get(4..4 + len)?.to_vec();
    read.drain(..4 + len);
    Some(framed)
}

fn undecoded(refusal: Refusal) -> Error {
    Error::Client(node_client::Error::Decode(refusal))
}

impl Fault for Error {
    fn failure(&self) -> Failure {
        match self {
            Error::Client(error) | Error::SourceUnfollowed(Unfollowed::Unanswered(error)) => error
                .transient()
                .map_or(Failure::Definite, Failure::Transient),
            _ => Failure::Definite,
        }
    }
}
