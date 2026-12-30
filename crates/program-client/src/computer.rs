//! A computer's own words to its network, by the keys it acts with there, its node's and its halo's: that the two are of
//! one computer, and that it goes out of the network. Each is an op of the program that fills the halo role, sent by the
//! interface its live code carries, so whoever holds the key says the same with any client.
use std::path::Path;

use abi::chain::Layer;
use abi::{Outcome, role};
use borsh_json::Interface;
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use node_client::wire::Status;
use node_client::{Client, carrier};
use serde_json::Value;

use crate::asks::{halo, validators};
use crate::{Caller, Error, ask, interface, reply};

/// Whoever speaks for a computer to one node: where it keeps the interfaces it read, and the name its frames carry.
pub struct Speaker<'a> {
    pub dir: &'a Path,
    pub client: &'a Client,
    pub name: &'a str,
}

struct Spoken<'a> {
    program: &'a str,
    interface: Interface,
}

/// What a network holds a key as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Held {
    member: bool,
    listed: bool,
}

impl Speaker<'_> {
    /// Has the network hold that a node and the halo beside it are of one computer, so that whoever takes one out takes
    /// out both. It holds it once each has said so of the other. False where the halo program takes no such word.
    pub async fn pairs(&self, node: &PrivateKey, beside: &PrivateKey) -> Result<bool, Error> {
        let status = self.client.status().await?;
        let spoken = self.spoken(&status, role::HALO).await?;
        let [node_key, halo_key] = [node, beside].map(key_of);
        let Ok(asked) = spoken.interface.encode_query(&halo::beside(&node_key)) else {
            return Ok(false);
        };
        let asks = Caller {
            name: self.name,
            key: node,
        };
        let (program, layer) = (spoken.program, Layer::Confirmed);
        let answer = ask(self.client, asks, &status, program, asked, layer).await?;
        let holds = reply(&spoken.interface, program, &answer)?;
        if holds["beside"] == halo_key.as_str() {
            return Ok(true);
        }
        for (signs, other) in [(beside, node_key), (node, halo_key)] {
            let said = halo::stands_beside(other);
            self.lands(&status, signs, &spoken, &said).await?;
        }
        Ok(true)
    }

    /// Takes a computer out of its network by each of its `keys` the network still holds, and answers the last block that
    /// did. Where the network holds them as one computer's the first takes them all. A halo program from before that op
    /// has each key give up what it holds by itself, its seat as a member and its place on the list. A closed network
    /// tells a computer it let go no more than whether it holds a key, so what the programs take is read before.
    pub async fn takes_out(&self, keys: &[&PrivateKey]) -> Result<Option<u64>, Error> {
        let status = self.client.status().await?;
        let mut is_held = false;
        for key in keys {
            is_held |= self.held(&status, key).await? != Held::default();
        }
        if !is_held {
            return Ok(None);
        }
        let list = self.spoken(&status, role::HALO).await?;
        let valset = self.spoken(&status, role::VALIDATORS).await?;
        let mut out = None;
        for key in keys {
            let status = self.client.status().await?;
            let held = self.held(&status, key).await?;
            let whole = halo::take_out(key_of(key));
            let by_one_op = list.interface.encode_op(&whole).is_ok();
            let ops = match by_one_op {
                true => vec![(held != Held::default(), &list, whole)],
                false => vec![
                    (held.listed, &list, halo::leave()),
                    (held.member, &valset, validators::leave()),
                ],
            };
            for (_, to, op) in ops.into_iter().filter(|(holds, ..)| *holds) {
                out = Some(self.lands(&status, key, to, &op).await?);
            }
        }
        Ok(out)
    }

    async fn held(&self, status: &Status, key: &PrivateKey) -> Result<Held, Error> {
        let me = key.public_key().as_ref().to_vec();
        let members = carrier::members(self.client, key, status).await?;
        Ok(Held {
            member: members.iter().any(|member| member.key == me),
            listed: carrier::listed(self.client, key, status, me).await?,
        })
    }

    async fn spoken<'a>(&self, status: &'a Status, role: &str) -> Result<Spoken<'a>, Error> {
        let program = status
            .roles
            .bound(role)
            .map_err(|refusal| refusal.sentence)?;
        let interface = interface(self.dir, self.client, program).await?;
        Ok(Spoken { program, interface })
    }

    async fn lands(
        &self,
        status: &Status,
        signs: &PrivateKey,
        to: &Spoken<'_>,
        op: &Value,
    ) -> Result<u64, Error> {
        let op = to
            .interface
            .encode_op(op)
            .map_err(|error| error.to_string())?;
        let frame = Frame::sign_as(
            self.name,
            signs,
            status.network.as_bytes(),
            status.anchor(),
            None,
            to.program,
            op,
        );
        let (height, receipt) = self.client.land(&frame).await?;
        match receipt.outcome {
            Outcome::Applied { .. } => Ok(height),
            Outcome::Rejected(refusal) => Err(node_client::Error::Refused(refusal).into()),
        }
    }
}

fn key_of(key: &PrivateKey) -> String {
    abi::hex(key.public_key().as_ref())
}

#[cfg(test)]
mod tests;
