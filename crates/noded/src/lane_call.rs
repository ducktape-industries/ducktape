//! One request carried over halo to a node on a lane capped below `Critical`, and the bytes it writes
//! back: whole for `/v1/lane/call`, as they come for a session's `Lane`; this node holds nothing of it.
#[cfg(test)]
mod tests;

use ::halo::{Class, Halo, Medium};
use abi::{Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use node::BLOCK_BYTES;
use tokio::io::{AsyncRead, AsyncWriteExt as _};

use crate::wire::LaneCall;

pub(crate) const ANSWER_BYTES: usize = BLOCK_BYTES;

pub(crate) async fn called<M: Medium>(halo: &Halo<M>, call: LaneCall) -> Result<Vec<u8>, Refusal> {
    let to = carried(halo, &call)?;
    let LaneCall {
        lane, meta, body, ..
    } = call;
    halo.plane()
        .asked_relayed(&lane, &to, Class::Client, &meta, &body, ANSWER_BYTES as u64)
        .await
        .map_err(unanswered)
}

pub(crate) async fn listened<M: Medium>(
    halo: &Halo<M>,
    call: LaneCall,
) -> Result<impl AsyncRead + Send + Unpin + use<M>, Refusal> {
    let to = carried(halo, &call)?;
    let LaneCall {
        lane, meta, body, ..
    } = call;
    let opened = async {
        let plane = halo.plane();
        let mut stream = plane.open_relayed(&lane, &to, Class::Client, &meta).await?;
        stream.write_all(&body).await?;
        stream.shutdown().await?;
        Ok::<_, ::halo::Error>(stream)
    };
    opened.await.map_err(unanswered)
}

fn carried<M: Medium>(halo: &Halo<M>, call: &LaneCall) -> Result<PublicKey, Refusal> {
    let LaneCall { node, lane, .. } = call;
    let to = PublicKey::decode(Copying(node.as_slice())).map_err(|error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("{} is no node key: {error}", hex::encode(node)),
        )
    })?;
    let listed = halo
        .plane()
        .enabled()
        .into_iter()
        .find(|listed| listed.name == *lane);
    let Some(listed) = listed else {
        return Err(Refusal::new(
            reason::NOT_FOUND,
            format!("the lane table lists no enabled lane {lane}"),
        ));
    };
    if listed.cap == Class::Critical {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("{lane} is capped critical, which a lane call never carries"),
        ));
    }
    Ok(to)
}

fn unanswered(error: ::halo::Error) -> Refusal {
    match error {
        ::halo::Error::NoLane(lane) => {
            Refusal::new(reason::NOT_FOUND, format!("the node serves no lane {lane}"))
        }
        ::halo::Error::Overlong(_) => Refusal::new(reason::CAPACITY, error.to_string()),
        ::halo::Error::Io(error) => {
            Refusal::new(reason::WRONG_STATE, format!("the stream broke: {error}"))
        }
        other => Refusal::new(reason::WRONG_STATE, other.to_string()),
    }
}
