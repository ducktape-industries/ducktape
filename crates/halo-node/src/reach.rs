//! A node reached by its key: its network's coordinators introduce this computer's key to it over
//! halo, or a line names the web address it registered, or the network's own link leads to it
//! (`by_link`), from a network both are on where nobody introduces them, and a client's every
//! connection crosses that link.
use std::net::{Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::role::halo::{Coordinator, Coordinators};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use ducklink::{Computer, NetworkLink};
use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use halo::{Class, Door, Halo, Lane, Seat, Udp, Unmet};
use light::Trust;
use node_client::Client;
use node_seal::reach::{Pass, Proof};

use crate::by_link::ByLink;
use crate::mesh::book::{Book, Entry};
use crate::mesh::{TARGET, joined_lanes};
use crate::tunnel::{Accepting, Tunnel};
use crate::{Error, Result};

const SOCKET: &str = node_home::names::HALO_SOURCE;
const MEMBER: &str = "halo:";
pub(crate) const SPENT: &str =
    "this invite was used already, was withdrawn or ran out: ask for a new one";

/// Why a text leads to no node.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unread {
    #[error("{0}")]
    Link(ducklink::Refused),
    #[error(transparent)]
    Access(#[from] node_seal::reach::Unread),
}

/// Has an account vouch for a halo's key to a node, which then lets that key in: asked with the
/// node's key and the halo's.
pub type Vouch = Arc<
    dyn Fn([u8; 32], [u8; 32]) -> BoxFuture<'static, std::result::Result<Proof, String>>
        + Send
        + Sync,
>;

/// Has an account hold a halo's key, asked with that key, so that every computer of the network
/// knows it.
pub type Holds =
    Arc<dyn Fn([u8; 32]) -> BoxFuture<'static, std::result::Result<(), String>> + Send + Sync>;

/// The node a network is joined through, as a person gives it.
pub enum Source {
    /// Its HTTP address.
    Address(String),
    /// The access text an app or `ducktape access` shows, and the web address its node registered
    /// where the line it stood on names one.
    Access {
        pass: Box<Pass>,
        https: Option<String>,
    },
    /// The link of its network.
    Network(Box<ByLink>),
}

/// The node a joined workspace syncs from again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    /// Its HTTP address.
    Address(String),
    /// Its key, met through the coordinators its network lists now.
    Member(PublicKey),
}

/// A member of a network, its web address where one is known, and the coordinators that introduce
/// this computer to it.
pub(crate) struct Meeting {
    pub(crate) node: PublicKey,
    pub(crate) https: Option<String>,
    pub(crate) coordinators: Vec<Seat>,
    pub(crate) proof: Option<Vec<u8>>,
}

/// A computer of a network and the `host:port` of its halo at each address on its own networks.
pub(crate) struct Beside {
    pub(crate) node: PublicKey,
    pub(crate) at: Vec<String>,
}

/// A client of a source, open while this is held.
pub struct Reached {
    pub client: Client,
    kept: Kept,
    listed: Coordinators,
    /// The computers that run the network, where the link it was found by vouches for them.
    pub(crate) seated: Option<Trust>,
    passage: Option<Passage>,
}

struct Passage {
    node: PublicKey,
    socket: PathBuf,
    _accepting: Accepting,
    own: Option<Arc<Halo>>,
    /// The introducers this computer is linked with, until the node knows its key, where one of them
    /// carries the link.
    carried_by: Option<Vec<Seat>>,
}

/// The nodes a line leads through, each of one network, tried in turn.
#[derive(Default)]
pub(crate) struct Tried {
    nodes: usize,
    whys: Vec<String>,
}

impl Tried {
    /// What the line ends with at the node just tried, or nothing where the next may still be there.
    pub(crate) fn ended<T>(&mut self, tried: Result<T>) -> Option<Result<T>> {
        match tried {
            Err(Error::Unreached(why)) => {
                self.nodes += 1;
                if !self.whys.contains(&why) {
                    self.whys.push(why);
                }
                None
            }
            ended => Some(ended),
        }
    }

    /// Why none of them was reached, each in its own words.
    pub(crate) fn none_reached(self) -> Error {
        let whys = self.whys.join("; ");
        Error::Unreached(match self.nodes {
            0 => "the invite names no node".to_owned(),
            1 => format!("the node was not reached: {whys}"),
            nodes => format!("none of the {nodes} nodes the invite names was reached: {whys}"),
        })
    }
}

impl Source {
    pub fn read(text: &str) -> std::result::Result<Source, Unread> {
        if let Some(link) = NetworkLink::meant(text) {
            let link = link.map_err(Unread::Link)?;
            let way = ByLink::alone(link);
            return Ok(Source::Network(Box::new(way)));
        }
        match Pass::read(text) {
            Ok(pass) => Ok(Source::introduced(pass)),
            Err(node_seal::reach::Unread::Prefix) => Ok(Source::Address(text.trim().to_owned())),
            Err(unread) => Err(unread.into()),
        }
    }

    fn introduced(pass: Pass) -> Source {
        Source::Access {
            pass: Box::new(pass),
            https: None,
        }
    }

    /// The nodes a line somebody handed over to add this computer by leads through, any of them
    /// alike: the members it names beside its `text`, each as `<key in hex>@<web address>`, then the
    /// others the text names. A name that does not read is passed over, for the rest may lead there.
    pub fn handed(text: &str, named: &[String]) -> std::result::Result<Vec<Source>, Unread> {
        let named: Vec<(PublicKey, String)> =
            named.iter().filter_map(|name| at_the_web(name)).collect();
        if let Some(link) = NetworkLink::meant(text) {
            let link = link.map_err(Unread::Link)?;
            let ways = ByLink::ways(link, named);
            let ways = ways.into_iter().map(Box::new).map(Source::Network);
            return Ok(ways.collect());
        }
        let passes = match Pass::handed(text) {
            Ok(passes) => passes,
            Err(node_seal::reach::Unread::Prefix) => {
                return Source::read(text).map(|address| vec![address]);
            }
            Err(unread) => return Err(unread.into()),
        };
        let is_named = |pass: &Pass| {
            let node = pass.signed.access.node;
            named.iter().any(|(named, _)| named.as_ref() == node)
        };
        let others = passes.iter().filter(|pass| !is_named(pass)).cloned();
        let others: Vec<Source> = others.map(Source::introduced).collect();
        let mut sources = Vec::new();
        if let Some(pass) = passes.first() {
            sources.extend(named.iter().map(|(node, https)| Source::Access {
                pass: Box::new(pass.at(bytes_of(node))),
                https: Some(https.clone()),
            }));
        }
        sources.extend(others);
        Ok(sources)
    }

    /// Whether a node that joins here finds the network again as it starts: a link that leads to a
    /// computer beside this one alone is no way back once either has moved.
    pub fn leads_back(&self) -> bool {
        match self {
            Source::Network(way) => way.leads_back(),
            Source::Address(_) | Source::Access { .. } => true,
        }
    }

    /// Whether it is the link of a network so named.
    pub fn leads_to(&self, network: &str) -> bool {
        match self {
            Source::Network(way) => way.leads_to(network),
            Source::Address(_) | Source::Access { .. } => false,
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
            https: None,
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
        let vouched = vouch(pass.signed.access.node, bytes_of(device)).await;
        Ok(Meeting {
            proof: Some(vouched.map_err(Error::Setup)?.write()),
            ..invited
        })
    }

    /// The same meeting with a node known to be at `https` too.
    pub(crate) fn at(self, https: Option<&String>) -> Meeting {
        Meeting {
            https: https.cloned(),
            ..self
        }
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
    fn at(base: &str) -> Reached {
        Reached {
            client: Client::new(base),
            kept: Kept::Address(base.to_owned()),
            listed: Coordinators::default(),
            seated: None,
            passage: None,
        }
    }

    /// What a workspace keeps of the source: never an invite's secret, nor the coordinators, which
    /// the network's validators change.
    pub fn kept(&self) -> &Kept {
        &self.kept
    }

    /// The coordinators the network lists, as whatever led here says.
    pub fn listed(&self) -> &Coordinators {
        &self.listed
    }

    /// Goes on as a key the node knows by now, over a link with nobody between the two and a client
    /// of its own, which asks as nobody yet. What an introducer carries is for a key it does not know.
    pub async fn let_in(&mut self) -> Result<()> {
        let Some(passage) = &mut self.passage else {
            return Ok(());
        };
        let (Some(halo), Some(introducers)) = (&passage.own, passage.carried_by.take()) else {
            return Ok(());
        };
        halo.names_itself();
        halo.peer([unaddressed(&passage.node)]);
        let directly = tokio::select! {
            biased;
            directly = halo.sought_directly(&passage.node) => directly,
            () = halo.endpoint_lost() => return Err(no_socket()),
        };
        directly.map_err(|unmet| unreached(&passage.node, &introducers, &unmet, None))?;
        self.client = Client::over_unix(passage.socket.clone())?;
        Ok(())
    }

    /// The same node, met by a link of `halo`, which nobody else holds.
    pub(crate) fn owning(mut self, halo: Arc<Halo>) -> Reached {
        if let Some(passage) = &mut self.passage {
            passage.own = Some(halo);
        }
        self
    }

    /// The same node, met by a link of `halo` that one of `introducers` carries.
    pub(crate) fn carried(self, halo: Arc<Halo>, introducers: Vec<Seat>) -> Reached {
        let mut carried = self.owning(halo);
        if let Some(passage) = &mut carried.passage {
            passage.carried_by = Some(introducers);
        }
        carried
    }

    pub(crate) fn listing(self, listed: Coordinators) -> Reached {
        Reached { listed, ..self }
    }
}

impl Drop for Passage {
    fn drop(&mut self) {
        if let Some(halo) = &self.own {
            halo.unlink(&self.node);
        }
    }
}

/// Reaches the first of `sources` that is there, each a node of one network.
pub async fn reached_any<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    sources: &[Source],
    dir: &Path,
) -> Result<Reached> {
    let mut tried = Tried::default();
    for source in sources {
        if let Some(ended) = tried.ended(reached(context, key, source, dir).await) {
            return ended;
        }
    }
    Err(tried.none_reached())
}

/// Reaches `source` as `key`, whose own halo is not running yet.
pub async fn reached<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    source: &Source,
    dir: &Path,
) -> Result<Reached> {
    match source {
        Source::Address(base) => Ok(Reached::at(base)),
        Source::Access { pass, https } => {
            let meeting = Meeting::invited(pass, &key.public_key())?.at(https.as_ref());
            let reached = met(context, key, &meeting, dir).await?;
            Ok(reached.listing(listed_in(pass)))
        }
        Source::Network(way) => way.reached(context, key, dir).await,
    }
}

/// Reaches the member of `meeting` as `key`, whose own halo is not running yet.
pub(crate) async fn met<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    meeting: &Meeting,
    dir: &Path,
) -> Result<Reached> {
    let (udp, door) = sockets()?;
    introduced(context, key, meeting, dir, udp, door).await
}

pub(crate) fn sockets() -> Result<(Udp, Option<Door>)> {
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let door = halo::door::beside(udp.local_addr()?)?.map(Door::from);
    Ok((udp.into(), door))
}

/// A halo of `key` for as long as it reaches a node, told its lanes by that node.
pub(crate) fn started<E: commonware_runtime::Metrics>(
    context: &E,
    key: &PrivateKey,
    udp: Udp,
    door: Option<Door>,
) -> Result<Halo> {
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
    Halo::start(context, key.clone(), config)
        .map_err(|error| Error::Setup(format!("this computer opens no UDP socket: {error}")))
}

pub(crate) fn no_socket() -> Error {
    Error::Setup("this computer's own UDP socket ended".to_owned())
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
        https,
        coordinators,
        proof,
    } = meeting;
    let member = Seat {
        https: https.clone(),
        ..unaddressed(node)
    };
    let ways = [coordinators.as_slice(), std::slice::from_ref(&member)].concat();
    let halo = started(context, key, udp, door)?;
    tracing::info!(
        target: TARGET,
        event = "halo_introducing",
        %node,
        https = https.as_deref().unwrap_or_default(),
        coordinators = named(coordinators),
        proven = proof.is_some(),
        "this computer calls the node at its web address, where it knows one, and the network's coordinators introduce the two; a node that does not know a computer they introduce answers it only on the word of an account there, or while the invite in its access text stands"
    );
    halo.peer([member]);
    halo.prove(node, proof.clone());
    halo.coordinate(coordinators.iter().cloned());
    let shown = proof.as_deref().and_then(Proof::read);
    let lanes = lanes_told(&halo, node, &ways, shown.as_ref()).await?;
    halo.plane().lanes(lanes);
    let halo = Arc::new(halo);
    Ok(over(halo.clone(), node.clone(), dir)?.owning(halo))
}

impl Beside {
    /// `computer` as a link names it, or none where that is no key.
    pub(crate) fn read(computer: &Computer) -> Option<Beside> {
        Some(Beside {
            node: PublicKey::decode(Copying(computer.key.as_slice())).ok()?,
            at: computer.at.clone(),
        })
    }
}

/// The first of `computers` that `halo` links with, all of them tried at once.
pub(crate) async fn first_beside(halo: &Halo, computers: &[Beside]) -> Result<PublicKey> {
    for Beside { node, at } in computers {
        halo.peer_at(node, at.clone());
    }
    let seeking = |beside: &Beside| {
        let node = beside.node.clone();
        async move { halo.sought(&node).await.is_ok().then_some(node) }
    };
    let mut sought: FuturesUnordered<_> = computers.iter().map(seeking).collect();
    let first = async {
        while let Some(linked) = sought.next().await {
            if linked.is_some() {
                return linked;
            }
        }
        None
    };
    let linked = tokio::select! {
        biased;
        linked = first => linked,
        () = halo.endpoint_lost() => return Err(no_socket()),
    };
    linked.ok_or_else(|| {
        let at = computers.iter().flat_map(|beside| &beside.at);
        let at: Vec<&str> = at.map(String::as_str).collect();
        Error::Unreached(format!(
            "this link leads to a computer on its own network alone, and it did not answer at {}: \
             be on the same Wi-Fi or private network, with that computer on",
            at.join(" or ")
        ))
    })
}

/// The lane table `node`, `shown` that proof, tells once it is linked, without which a halo opens no
/// stream. `ways` are the seats it is sought by: its own and the coordinators'.
async fn lanes_told(
    halo: &Halo,
    node: &PublicKey,
    ways: &[Seat],
    shown: Option<&Proof>,
) -> Result<Vec<Lane>> {
    loop {
        let sought = tokio::select! {
            biased;
            sought = halo.sought(node) => sought,
            () = halo.endpoint_lost() => return Err(no_socket()),
        };
        if let Err(unmet) = sought {
            return Err(unreached(node, ways, &unmet, shown));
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

/// The lane table `member` tells, or none where its link ends before it does.
pub(crate) async fn told_over_its_link(halo: &Halo, member: &PublicKey) -> Option<Vec<Lane>> {
    tokio::select! {
        lanes = joined_lanes(halo.told_lanes(member), None) => lanes.ok(),
        () = halo.unlinked(member) => None,
    }
}

fn node_of(pass: &Pass) -> Result<PublicKey> {
    PublicKey::decode(Copying(pass.signed.access.node.as_slice()))
        .map_err(|_| Error::Setup("the access text names no node key".to_owned()))
}

pub(crate) fn bytes_of(key: &PublicKey) -> [u8; 32] {
    key.as_ref().try_into().expect("an ed25519 key is 32 bytes")
}

fn unaddressed(node: &PublicKey) -> Seat {
    Seat {
        key: node.clone(),
        halo: None,
        https: None,
        validator: false,
    }
}

/// The key and the web address of a member written `<key in hex>@<web address>`.
fn at_the_web(name: &str) -> Option<(PublicKey, String)> {
    let (key, address) = name.split_once('@')?;
    let key = PublicKey::decode(Copying(hex::decode(key).ok()?.as_slice())).ok()?;
    Some((key, seating::relay_address(Some(address))?))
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

pub(crate) fn over(halo: Arc<Halo>, node: PublicKey, dir: &Path) -> Result<Reached> {
    let tunnel = Tunnel::bind(&dir.join(SOCKET), Class::Client)?;
    let socket = tunnel.path().to_owned();
    let client = tunnel.client()?;
    let accepting = tunnel.serve_member(halo, node.clone())?;
    Ok(Reached {
        client,
        kept: Kept::Member(node.clone()),
        listed: Coordinators::default(),
        seated: None,
        passage: Some(Passage {
            node,
            socket,
            _accepting: accepting,
            own: None,
            carried_by: None,
        }),
    })
}

fn named(coordinators: &[Seat]) -> String {
    let at: Vec<&str> = (coordinators.iter())
        .filter_map(|coordinator| coordinator.halo.as_deref())
        .collect();
    at.join(", ")
}

/// Why `node` was not reached: unreached where another node of the network may still be, whatever
/// this one did.
fn unreached(
    node: &PublicKey,
    ways: &[Seat],
    unmet: &[(PublicKey, Unmet)],
    shown: Option<&Proof>,
) -> Error {
    if unmet.is_empty() {
        return Error::Unreached(format!(
            "{node} has no address and no coordinator is listed to reach it through"
        ));
    }
    let turned_away_by_its_invite = matches!(shown, Some(Proof::Invite { .. }))
        && unmet.iter().any(|(_, step)| *step == Unmet::Declined);
    if turned_away_by_its_invite {
        return Error::Setup(SPENT.to_owned());
    }
    let steps: Vec<String> = unmet
        .iter()
        .map(|(key, step)| {
            let way = ways.iter().find(|way| way.key == *key);
            let at = way.and_then(|way| way.halo.clone().or(way.https.clone()));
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
    Error::Unreached(steps.join("; "))
}

fn turned_away(shown: Option<&Proof>) -> &'static str {
    match shown {
        Some(Proof::Account { .. }) => {
            "reached the node, which turned this computer away: no account there holds the key that \
             signed for it"
        }
        Some(Proof::Invite { .. } | Proof::Setup(_)) => {
            "reached the node, which turned this computer away: an invite that already made an \
             account, was withdrawn or ran out opens nothing more, so print a new one"
        }
        None => {
            "reached the node, which turned this computer away: no account there holds this \
             computer's key"
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
