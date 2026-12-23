//! A node reached by its key, with no address: its network's coordinators introduce this computer's
//! key to it over halo, and a client's every connection crosses that link.
use std::net::{Ipv4Addr, UdpSocket};
use std::path::Path;
use std::sync::Arc;

use abi::role::halo::{Coordinator, Coordinators};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use halo::{Class, Halo, Lane, Seat, Udp, Unmet};
use node_client::{Client, coordinator_seats};
use node_seal::reach::{Pass, Unread};
use tokio::task::AbortHandle;

use crate::mesh::{TARGET, joined_lanes};
use crate::tunnel::Tunnel;
use crate::{Error, Result};

const SOCKET: &str = "halo-source.sock";
const MEMBER: &str = "halo:";

/// The node a network is joined through, as a person gives it.
pub enum Source {
    /// Its HTTP address.
    Address(String),
    /// The access text an app or `ducktape access` shows.
    Access(Box<Pass>),
}

/// The node a joined workspace syncs from again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Its HTTP address.
    Address(String),
    /// Its key, met through the coordinators its network lists now.
    Member(PublicKey),
}

/// A member of a network, and the coordinators that introduce this computer to it.
pub(crate) struct Meeting {
    pub(crate) node: PublicKey,
    pub(crate) network: String,
    pub(crate) coordinators: Vec<Seat>,
    pub(crate) proof: Option<Vec<u8>>,
}

/// A client of a source, open while this is held.
pub struct Reached {
    pub client: Client,
    passage: Option<Passage>,
}

struct Passage {
    node: PublicKey,
    accepting: AbortHandle,
    own: Option<Arc<Halo>>,
}

impl Source {
    pub fn read(text: &str) -> std::result::Result<Source, Unread> {
        match Pass::read(text) {
            Ok(pass) => Ok(Source::Access(Box::new(pass))),
            Err(Unread::Prefix) => Ok(Source::Address(text.trim().to_owned())),
            Err(unread) => Err(unread),
        }
    }

    /// What a workspace keeps of it: never an invite's secret, nor the coordinators, which the
    /// network's validators change.
    pub fn kept(&self) -> Result<Kept> {
        match self {
            Source::Address(base) => Ok(Kept::Address(base.clone())),
            Source::Access(pass) => node_of(pass).map(Kept::Member),
        }
    }

    /// The coordinators an access text lists.
    pub fn listed(&self) -> Coordinators {
        match self {
            Source::Address(_) => Coordinators::default(),
            Source::Access(pass) => listed_in(pass),
        }
    }
}

impl Kept {
    pub fn read(text: &str) -> Result<Kept> {
        let text = text.trim();
        let Some(key) = text.strip_prefix(MEMBER) else {
            return Ok(Kept::Address(text.to_owned()));
        };
        let bytes = hex::decode(key).unwrap_or_default();
        PublicKey::decode(Copying(bytes.as_slice()))
            .map(Kept::Member)
            .map_err(|_| Error::Setup(format!("the source {text} names no node key")))
    }
}

impl std::fmt::Display for Kept {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Kept::Address(base) => write!(f, "{base}"),
            Kept::Member(node) => write!(f, "{MEMBER}{}", hex::encode(node.as_ref())),
        }
    }
}

impl Meeting {
    pub(crate) fn invited(pass: &Pass, device: &PublicKey) -> Result<Meeting> {
        Ok(Meeting {
            node: node_of(pass)?,
            network: pass.signed.access.chain.clone(),
            coordinators: coordinator_seats(&listed_in(pass)),
            proof: pass.invited(device.as_ref()).map(|proof| proof.write()),
        })
    }
}

impl Reached {
    pub fn at(client: Client) -> Reached {
        Reached {
            client,
            passage: None,
        }
    }
}

impl Drop for Passage {
    fn drop(&mut self) {
        self.accepting.abort();
        if let Some(halo) = &self.own {
            halo.unlink(&self.node);
        }
    }
}

/// Reaches `source` as `key`, whose own halo is not running yet.
pub async fn reached<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    source: &Source,
    dir: &Path,
) -> Result<Reached> {
    match source {
        Source::Address(base) => Ok(Reached::at(Client::new(base.clone()))),
        Source::Access(pass) => {
            let meeting = Meeting::invited(pass, &key.public_key())?;
            introduced(context, key, meeting, dir, any_socket()?).await
        }
    }
}

/// Reaches the source a workspace of `network` kept, as `key`, whose own halo is not running.
pub async fn reached_again<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    kept: &Kept,
    network: &str,
    listed: &Coordinators,
    dir: &Path,
) -> Result<Reached> {
    match kept {
        Kept::Address(base) => Ok(Reached::at(Client::new(base.clone()))),
        Kept::Member(node) => {
            let meeting = Meeting {
                node: node.clone(),
                network: network.to_owned(),
                coordinators: coordinator_seats(listed),
                proof: None,
            };
            introduced(context, key, meeting, dir, any_socket()?).await
        }
    }
}

fn any_socket() -> Result<Udp> {
    Ok(UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?.into())
}

async fn introduced<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    meeting: Meeting,
    dir: &Path,
    udp: Udp,
) -> Result<Reached> {
    let Meeting {
        node,
        network,
        coordinators,
        proof,
    } = meeting;
    let config = halo::Config {
        chain: network,
        egress_bytes_per_sec: None,
        udp,
        queues: halo::Queues::default(),
        reach: halo::Https::shared(),
        admission: None,
    };
    let halo = Halo::start(context, key.clone(), config)
        .map_err(|error| Error::Setup(format!("this computer opens no UDP socket: {error}")))?;
    tracing::info!(
        target: TARGET,
        event = "halo_introducing",
        %node,
        coordinators = named(&coordinators),
        invited = proof.is_some(),
        "the network's coordinators introduce this computer to the node; one that does not know it answers only while the invite in its access text stands"
    );
    halo.peer([Seat {
        key: node.clone(),
        halo: None,
        https: None,
        validator: false,
    }]);
    halo.prove(&node, proof);
    halo.coordinate(coordinators.iter().cloned());
    let lanes = lanes_told(&halo, &node, &coordinators).await?;
    halo.plane().lanes(lanes);
    let halo = Arc::new(halo);
    let mut reached = over(halo.clone(), node, Class::Client, dir)?;
    if let Some(passage) = &mut reached.passage {
        passage.own = Some(halo);
    }
    Ok(reached)
}

/// The lane table `node` tells once it is linked, without which a halo opens no stream.
async fn lanes_told(halo: &Halo, node: &PublicKey, coordinators: &[Seat]) -> Result<Vec<Lane>> {
    loop {
        if let Err(unmet) = halo.sought(node).await {
            return Err(Error::Setup(unreached(coordinators, &unmet)));
        }
        tokio::select! {
            lanes = joined_lanes(halo.told_lanes(node), None) => return lanes,
            () = halo.unlinked(node) => {}
        }
    }
}

/// Reaches `node` over the halo a running node holds.
pub fn through(halo: Arc<Halo>, node: PublicKey, dir: &Path) -> Result<Reached> {
    over(halo, node, Class::Member, dir)
}

fn node_of(pass: &Pass) -> Result<PublicKey> {
    PublicKey::decode(Copying(pass.signed.access.node.as_slice()))
        .map_err(|_| Error::Setup("the access text names no node key".to_owned()))
}

fn listed_in(pass: &Pass) -> Coordinators {
    let access = &pass.signed.access;
    let listed = access.coordinators.iter().map(|coordinator| Coordinator {
        key: coordinator.key.to_vec(),
        at: coordinator.at.clone(),
    });
    Coordinators {
        sequence: access.sequence,
        list: listed.collect(),
    }
}

fn over(halo: Arc<Halo>, node: PublicKey, class: Class, dir: &Path) -> Result<Reached> {
    let tunnel = Tunnel::bind(&dir.join(SOCKET), class)?;
    let client = tunnel.client()?;
    let accepting = tunnel.serve_member(halo, node.clone())?;
    Ok(Reached {
        client,
        passage: Some(Passage {
            node,
            accepting,
            own: None,
        }),
    })
}

fn named(coordinators: &[Seat]) -> String {
    let at: Vec<&str> = (coordinators.iter())
        .filter_map(|coordinator| coordinator.halo.as_deref())
        .collect();
    at.join(", ")
}

fn unreached(coordinators: &[Seat], unmet: &[(PublicKey, Unmet)]) -> String {
    if unmet.is_empty() {
        return "the node has no address and no coordinator is listed to reach it through"
            .to_owned();
    }
    let steps: Vec<String> = unmet
        .iter()
        .map(|(key, step)| {
            let listed = coordinators.iter().find(|listed| listed.key == *key);
            let at = listed.and_then(|listed| listed.halo.clone());
            let at = at.unwrap_or_else(|| key.to_string());
            let why = match step {
                Unmet::Unreached => "did not answer this computer",
                Unmet::Unlinked => "holds no link to the node, which may be off or away",
                Unmet::Undialed { inside: true } => {
                    "introduced the two inside one network, where the node did not answer this computer"
                }
                Unmet::Undialed { inside: false } => {
                    "introduced the two, but neither could open a path to the other"
                }
            };
            format!("{at} {why}")
        })
        .collect();
    format!("the node was not reached: {}", steps.join("; "))
}

#[cfg(test)]
mod tests;
