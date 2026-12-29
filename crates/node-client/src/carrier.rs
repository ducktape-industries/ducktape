//! What a network's own programs answer a client that asks them by role through the carrier, signed by
//! the client's key at the node's anchor.
#[cfg(test)]
mod tests;

use abi::carrier::{self, halo, identity, valset};
use abi::chain::Layer;
use abi::kernel::validators::{Member, QueryPolicy};
use abi::reason;
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::ed25519::PrivateKey;

use crate::wire::Status;
use crate::{Client, Error, Result};

pub async fn ask(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
    read: carrier::Read,
) -> Result<Vec<u8>> {
    let network = status.network.as_bytes();
    let query = abi::encode(&read);
    let frame = Frame::sign_query(key, network, status.anchor(), carrier::PROGRAM, query);
    client.query(Layer::Confirmed, frame.encode()).await
}

pub async fn valset(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
    read: valset::Read,
) -> Result<valset::Answer> {
    let answer = ask(client, key, status, carrier::Read::Valset(read)).await?;
    valset_answer(&answer)
}

pub async fn validators(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
) -> Result<Vec<Vec<u8>>> {
    match valset(client, key, status, valset::Read::Validators).await? {
        valset::Answer::Validators(validators) => Ok(validators),
        _ => Err(Error::corrupt(
            "the validators program answered Validators with another answer",
        )),
    }
}

pub async fn members(client: &Client, key: &PrivateKey, status: &Status) -> Result<Vec<Member>> {
    match valset(client, key, status, valset::Read::Members).await? {
        valset::Answer::Members(members) => Ok(members),
        _ => Err(Error::corrupt(
            "the validators program answered Members with another answer",
        )),
    }
}

/// Whether the network's halo program lists `node` among its computers.
pub async fn listed(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
    node: Vec<u8>,
) -> Result<bool> {
    let computer = computer(client, key, status, node).await?;
    Ok(computer.is_some())
}

/// How the network's halo program lists `node`, or none where it does not.
pub async fn computer(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
    node: Vec<u8>,
) -> Result<Option<halo::Listed>> {
    let read = carrier::Read::Halo(halo::Read::Node { key: node });
    let answer = ask(client, key, status, read).await?;
    match abi::decode(&answer).map_err(Error::Decode)? {
        carrier::Answer::Halo(halo::Answer::Node(node)) => Ok(node),
        _ => Err(Error::corrupt(
            "the halo role answered Node with another answer",
        )),
    }
}

pub async fn identity(
    client: &Client,
    key: &PrivateKey,
    status: &Status,
    read: identity::Read,
) -> Result<identity::Answer> {
    let answer = ask(client, key, status, carrier::Read::Identity(read)).await?;
    match abi::decode(&answer).map_err(Error::Decode)? {
        carrier::Answer::Identity(answer) => Ok(answer),
        _ => Err(Error::corrupt(
            "the identity role answered with another role's answer",
        )),
    }
}

pub async fn closed(client: &Client, key: &PrivateKey, status: &Status) -> Result<bool> {
    match valset(client, key, status, valset::Read::QueryPolicy).await {
        Ok(valset::Answer::QueryPolicy(policy)) => Ok(policy == QueryPolicy::Closed),
        Ok(_) => Err(Error::corrupt(
            "the validators program answered QueryPolicy with another answer",
        )),
        Err(Error::Refused(refusal)) if refusal.reason == reason::UNSUPPORTED => Ok(false),
        Err(error) => Err(error),
    }
}

fn valset_answer(answer: &[u8]) -> Result<valset::Answer> {
    match abi::decode(answer).map_err(Error::Decode)? {
        carrier::Answer::Valset(answer) => Ok(answer),
        _ => Err(Error::corrupt(
            "the validators role answered with another role's answer",
        )),
    }
}
