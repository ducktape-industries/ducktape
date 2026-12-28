//! A node reached by its key, with no address: its network's coordinators introduce this computer's
//! key to it over halo, and a client's every connection crosses that link.
use std::net::{Ipv4Addr, UdpSocket};
use std::path::Path;
use std::sync::Arc;

use abi::role::halo::{Coordinator, Coordinators};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use futures::future::BoxFuture;
use halo::{Class, Door, Halo, Lane, Seat, Udp, Unmet};
use node_client::Client;
use node_seal::reach::{Pass, Proof, Unread};

use crate::mesh::book::{Book, Entry};
use crate::mesh::{TARGET, joined_lanes};
use crate::tunnel::{Accepting, Tunnel};
use crate::{Error, Result};

const SOCKET: &str = node_home::names::HALO_SOURCE;
const MEMBER: &str = "halo:";
pub(crate) const SPENT: &str = "this invite was used already, or withdrawn: ask for a new one";

/// Has an account vouch for a halo's key to a node, which then lets that key in: asked with the
/// node's key and the halo's.
pub type Vouch = Arc<
    dyn Fn([u8; 32], [u8; 32]) -> BoxFuture<'static, std::result::Result<Proof, String>>
        + Send
        + Sync,
>;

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
    _accepting: Accepting,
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

    /// The nodes a text somebody handed over to add this computer by leads through, any of them
    /// alike: more than one where no node signed it.
    pub fn handed(text: &str) -> std::result::Result<Vec<Source>, Unread> {
        let through = |pass| Source::Access(Box::new(pass));
        match Pass::handed(text) {
            Ok(passes) => Ok(passes.into_iter().map(through).collect()),
            Err(Unread::Prefix) => Source::read(text).map(|address| vec![address]),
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
            coordinators: seating::coordinator_seats(&listed_in(pass)),
            proof: pass.invited(device.as_ref()).map(|proof| proof.write()),
        })
    }

    /// The node `pass` names, which lets `device` in by the account that vouches for it, else by
    /// the invite in `pass`.
    pub(crate) async fn vouched(
        pass: &Pass,
        device: &PublicKey,
        vouch: Option<&Vouch>,
    ) -> Result<Meeting> {
        let invited = Meeting::invited(pass, device)?;
        let Some(vouch) = vouch else {
            return Ok(invited);
        };
        let device = device
            .as_ref()
            .try_into()
            .expect("an ed25519 key is 32 bytes");
        let vouched = vouch(pass.signed.access.node, device).await;
        Ok(Meeting {
            proof: Some(vouched.map_err(Error::Setup)?.write()),
            ..invited
        })
    }

    /// Keeps the node as the member the halo in `dir` finds its network by at every start.
    pub(crate) fn keep(&self, dir: &Path) {
        let entry = Entry {
            key: self.node.clone(),
            proof: self.proof.clone(),
        };
        Book::open(dir).entered(&entry, &self.coordinators);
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
            met(context, key, &meeting, dir).await
        }
    }
}

/// Reaches the member of `meeting` as `key`, whose own halo is not running yet.
pub(crate) async fn met<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    meeting: &Meeting,
    dir: &Path,
) -> Result<Reached> {
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let door = halo::door::beside(udp.local_addr()?)?.map(Door::from);
    introduced(context, key, meeting, dir, udp.into(), door).await
}

async fn introduced<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    meeting: &Meeting,
    dir: &Path,
    udp: Udp,
    door: Option<Door>,
) -> Result<Reached> {
    let Meeting {
        node,
        coordinators,
        proof,
    } = meeting;
    let config = halo::Config {
        egress_bytes_per_sec: None,
        udp,
        door,
        queues: halo::Queues::default(),
        reach: halo::Https::shared(),
        admission: None,
        connections: crate::connections(),
        lanes: None,
    };
    let halo = Halo::start(context, key.clone(), config)
        .map_err(|error| Error::Setup(format!("this computer opens no UDP socket: {error}")))?;
    tracing::info!(
        target: TARGET,
        event = "halo_introducing",
        %node,
        coordinators = named(coordinators),
        proven = proof.is_some(),
        "the network's coordinators introduce this computer to the node; one that does not know it answers only on the word of an account there, or while the invite in its access text stands"
    );
    halo.peer([Seat {
        key: node.clone(),
        halo: None,
        https: None,
        validator: false,
    }]);
    halo.prove(node, proof.clone());
    halo.coordinate(coordinators.iter().cloned());
    let shown = proof.as_deref().and_then(Proof::read);
    let lanes = lanes_told(&halo, node, coordinators, shown.as_ref()).await?;
    halo.plane().lanes(lanes);
    let halo = Arc::new(halo);
    let mut reached = over(halo.clone(), node.clone(), dir)?;
    if let Some(passage) = &mut reached.passage {
        passage.own = Some(halo);
    }
    Ok(reached)
}

/// The lane table `node`, `shown` that proof, tells once it is linked, without which a halo opens no
/// stream.
async fn lanes_told(
    halo: &Halo,
    node: &PublicKey,
    coordinators: &[Seat],
    shown: Option<&Proof>,
) -> Result<Vec<Lane>> {
    loop {
        let sought = tokio::select! {
            biased;
            sought = halo.sought(node) => sought,
            () = halo.endpoint_lost() => {
                return Err(Error::Setup("this computer's own UDP socket ended".to_owned()));
            }
        };
        if let Err(unmet) = sought {
            return Err(unreached(coordinators, &unmet, shown));
        }
        if let Some(lanes) = told_over_its_link(halo, node).await {
            return Ok(lanes);
        }
    }
}

pub async fn lanes_told_by(halo: &Halo, member: &PublicKey) -> Vec<Lane> {
    loop {
        halo.linked(member).await;
        if let Some(lanes) = told_over_its_link(halo, member).await {
            return lanes;
        }
    }
}

async fn told_over_its_link(halo: &Halo, member: &PublicKey) -> Option<Vec<Lane>> {
    tokio::select! {
        lanes = joined_lanes(halo.told_lanes(member), None) => lanes.ok(),
        () = halo.unlinked(member) => None,
    }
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

fn over(halo: Arc<Halo>, node: PublicKey, dir: &Path) -> Result<Reached> {
    let tunnel = Tunnel::bind(&dir.join(SOCKET), Class::Client)?;
    let client = tunnel.client()?;
    let accepting = tunnel.serve_member(halo, node.clone())?;
    Ok(Reached {
        client,
        passage: Some(Passage {
            node,
            _accepting: accepting,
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

/// Unreached where another node of the network may still be, whatever this one did.
fn unreached(coordinators: &[Seat], unmet: &[(PublicKey, Unmet)], shown: Option<&Proof>) -> Error {
    if unmet.is_empty() {
        let why = "the node has no address and no coordinator is listed to reach it through";
        return Error::Setup(why.to_owned());
    }
    let turned_away_by_its_invite = matches!(shown, Some(Proof::Invite { .. }))
        && unmet.iter().any(|(_, step)| *step == Unmet::Declined);
    if turned_away_by_its_invite {
        return Error::Setup(SPENT.to_owned());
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
                Unmet::Declined => turned_away(shown),
                Unmet::Undialed { inside: true } => {
                    "introduced the two inside one network, where the node did not answer this computer: \
                     its firewall, or a Wi-Fi that keeps its devices apart, may stand between them"
                }
                Unmet::Undialed { inside: false } => {
                    "introduced the two, but neither could open a path to the other"
                }
            };
            format!("{at} {why}")
        })
        .collect();
    Error::Unreached(format!("the node was not reached: {}", steps.join("; ")))
}

fn turned_away(shown: Option<&Proof>) -> &'static str {
    match shown {
        Some(Proof::Account { .. }) => {
            "reached the node, which turned this computer away: no account there holds the key that \
             signed for it"
        }
        Some(Proof::Invite { .. } | Proof::Setup(_)) | None => {
            "reached the node, which turned this computer away: an invite that already made an \
             account or was withdrawn opens nothing more, so print a new one"
        }
    }
}

#[cfg(test)]
mod tests;
