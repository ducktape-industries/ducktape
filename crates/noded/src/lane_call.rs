//! `/v1/lane/call`: one request carried over halo to a node on a lane capped below `Critical`, and
//! the bytes it writes back, whole; this node holds nothing of it.
#[cfg(test)]
mod tests;

use ::halo::{Class, Halo};
use abi::{Refusal, reason};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use node::BLOCK_BYTES;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::wire::LaneCall;

pub(crate) const ANSWER_BYTES: usize = BLOCK_BYTES;

pub(crate) async fn called(halo: &Halo, call: LaneCall) -> Result<Vec<u8>, Refusal> {
    let LaneCall {
        node,
        lane,
        meta,
        body,
    } = call;
    let to = PublicKey::decode(Copying(node.as_slice())).map_err(|error| {
        Refusal::new(
            reason::INVALID_INPUT,
            format!("{} is no node key: {error}", hex::encode(&node)),
        )
    })?;
    let listed = halo
        .plane()
        .enabled()
        .into_iter()
        .find(|listed| listed.name == lane);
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
    let mut stream = halo
        .plane()
        .open_relayed(&lane, &to, Class::Client, &meta)
        .await
        .map_err(unopened)?;
    stream.write_all(&body).await.map_err(broken)?;
    stream.shutdown().await.map_err(broken)?;
    let mut answer = Vec::new();
    let most = ANSWER_BYTES as u64 + 1;
    (&mut stream)
        .take(most)
        .read_to_end(&mut answer)
        .await
        .map_err(broken)?;
    if answer.len() > ANSWER_BYTES {
        return Err(Refusal::new(
            reason::CAPACITY,
            format!("the answer passed {ANSWER_BYTES} bytes"),
        ));
    }
    Ok(answer)
}

fn unopened(error: ::halo::Error) -> Refusal {
    match error {
        ::halo::Error::NoLane(lane) => {
            Refusal::new(reason::NOT_FOUND, format!("the node serves no lane {lane}"))
        }
        other => Refusal::new(reason::WRONG_STATE, other.to_string()),
    }
}

fn broken(error: std::io::Error) -> Refusal {
    Refusal::new(reason::WRONG_STATE, format!("the stream broke: {error}"))
}
