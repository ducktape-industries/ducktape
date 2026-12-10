use abi::{BlobId, Refusal, reason};
use futures::{Stream, StreamExt as _};
use node_client::Client;
use node_client::wire::{HOLD_HEADER, route};
use statesync::{Ending, Exchange, Failure, Fault, Held, Response};

use crate::{Error, Result};

#[derive(Clone)]
pub struct Synced(pub Client);

impl Exchange for Synced {
    type Error = Error;

    async fn exchange(&self, request: statesync::Request) -> Result<Response> {
        self.0.post(route::SYNC, &request).await.map_err(unurled)
    }

    async fn hold(&self) -> Result<Held> {
        held(&self.0).await
    }

    fn stream_blobs(&self, ids: Vec<BlobId>) -> impl Stream<Item = Result<Option<Vec<u8>>>> + Send {
        streamed_blobs(self.0.clone(), ids)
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

async fn held(client: &Client) -> Result<Held> {
    let response = client
        .opened(route::SYNC_HOLD, Vec::new())
        .await
        .map_err(unurled)?;
    let hold = response
        .headers()
        .get(HOLD_HEADER)
        .and_then(|number| number.to_str().ok())
        .and_then(|number| number.parse().ok());
    let mut body = Box::pin(response.bytes_stream());
    let mut read = Vec::new();
    loop {
        if let Some(head) = framed_head(&read)? {
            let ending: Ending =
                Box::pin(async move { while let Some(Ok(_)) = body.next().await {} });
            return Ok(Held { head, hold, ending });
        }
        match body.next().await {
            Some(Ok(bytes)) => read.extend_from_slice(&bytes),
            Some(Err(error)) => return Err(unurled(node_client::Error::Http(error))),
            None => {
                return Err(undecoded(Refusal::new(
                    reason::PROTOCOL,
                    "the hold's answer ended before its head was whole",
                )));
            }
        }
    }
}

fn framed_head(read: &[u8]) -> Result<Option<Response>> {
    let Some(len) = read.first_chunk::<4>() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes(*len) as usize;
    let Some(head) = read[4..].get(..len) else {
        return Ok(None);
    };
    abi::decode(head).map(Some).map_err(undecoded)
}

fn undecoded(refusal: Refusal) -> Error {
    Error::Client(node_client::Error::Decode(refusal))
}

impl Fault for Error {
    fn failure(&self) -> Failure {
        match self {
            Error::Client(error) => error
                .transient()
                .map_or(Failure::Definite, Failure::Transient),
            _ => Failure::Definite,
        }
    }
}
