//! A halo joining a network through one of its members: the peers and chain id it reaches the network by, from that
//! member's status and seating, the validators its light node trusts, as the member's state records them for an epoch,
//! and who owns it, with the word of that account's invite where one brought it, all kept in its workspace.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;

use abi::chain::Layer;
use abi::kernel::identity::{INVITE_NAMESPACE, InviteUse};
use abi::role;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use light::Trust;
use node_client::Client;
use node_home::{HaloNode, Hold, Invited, LightSettings, Place, Workspace};
use node_seal::reach::Pass;
use program_client::asks::identity as asks;
use seating::endpoint::Endpoint;
use serde_json::Value;

use crate::by_link::{Joined, Taken};
use crate::mesh::book::{Book, Entry};
use crate::reach::{self, Beside, Holds, Kept, Meeting, Source, Tried, Vouch};
use crate::{Error, Result, Service};

/// Who lets a halo in, and who hears of it.
pub struct By<'a> {
    /// The account that owns the halo, where whoever runs it names one.
    pub owner: Option<u64>,
    pub vouch: Option<&'a Vouch>,
    /// Asked where the network does not know the halo's key and its link holds no invite.
    pub holds: Option<&'a Holds>,
    /// Hears once the network took the halo's key.
    pub told: &'a dyn Fn(Taken),
}

/// Joins through the first of `sources` that is reached, each a node of one network.
pub async fn joined_through_any<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: &Workspace,
    key: &PrivateKey,
    sources: &[Source],
    hold: &Hold,
    by: &By<'_>,
) -> Result<HaloNode> {
    let mut tried = Tried::default();
    for source in sources {
        let joined = joined(context, workspace, key, source, hold, by).await;
        if let Some(ended) = tried.ended(joined) {
            return ended;
        }
    }
    Err(tried.none_reached())
}

pub async fn joined<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: &Workspace,
    key: &PrivateKey,
    source: &Source,
    hold: &Hold,
    by: &By<'_>,
) -> Result<HaloNode> {
    let By { owner, vouch, .. } = *by;
    match source {
        Source::Address(base) => {
            let owner = owner.ok_or_else(|| {
                Error::Setup(
                    "joining by an address needs --owner: the account that owns this halo"
                        .to_owned(),
                )
            })?;
            let client = Client::new(base.clone());
            let without_an_address = Unaddressed::At { base, vouch };
            let by = Owner::named(owner);
            join(workspace, key, &client, by, hold, without_an_address, None).await
        }
        Source::Access { pass, https } => {
            let meeting = Meeting::vouched(pass, &key.public_key(), vouch).await?;
            let meeting = meeting.at(https.as_ref());
            let reached = reach::met(context, key, &meeting, workspace.dir()).await?;
            let client = &reached.client;
            let owner = match owner {
                Some(owner) => Owner::named(owner),
                None => Owner {
                    account: inviter(workspace.dir(), client, key, pass).await?,
                    invite: Some(pass),
                },
            };
            meeting.keep(workspace.dir());
            let introduced = Unaddressed::Introduced(https.as_deref());
            join(workspace, key, client, owner, hold, introduced, None).await
        }
        Source::Network(way) => {
            let dir = workspace.dir();
            let Joined { reached, owner } = way.joined(context, key, by, dir).await?;
            if let Kept::Member(node) = reached.kept() {
                let entry = Entry {
                    key: node.clone(),
                    proof: None,
                };
                let mut book = Book::open(dir);
                book.entered(&entry, &seating::coordinator_seats(reached.listed()));
                for Beside { node, at } in way.computers().iter().filter_map(Beside::read) {
                    book.keep_at(&node, at);
                }
            }
            let owner = Owner::named(owner);
            let introduced = Unaddressed::Introduced(None);
            let trust = reached.seated.clone();
            join(
                workspace,
                key,
                &reached.client,
                owner,
                hold,
                introduced,
                trust,
            )
            .await
        }
    }
}

/// Whom a halo that joins is to be owned by, and the invite of theirs it came by.
struct Owner<'a> {
    account: u64,
    invite: Option<&'a Pass>,
}

impl Owner<'_> {
    fn named(account: u64) -> Self {
        Owner {
            account,
            invite: None,
        }
    }
}

fn invited(pass: &Pass, network: &str, key: &PrivateKey) -> Option<Invited> {
    let used = InviteUse {
        network: network.as_bytes().to_vec(),
        scheme: abi::Scheme::Ed25519,
        key: key.public_key().as_ref().to_vec(),
    };
    let proof = pass.invite_signs(INVITE_NAMESPACE, &used.preimage())?;
    Some(Invited {
        invite: abi::hex(&pass.invite_key()?),
        proof: abi::hex(&proof),
    })
}

/// Whose computer the invite in `pass` makes this one. An identity program from before invites were
/// made for a computer says whose invite it is, which was the same then.
async fn inviter(dir: &Path, client: &Client, key: &PrivateKey, pass: &Pass) -> Result<u64> {
    let invite = pass.invite_key().ok_or_else(|| {
        Error::Setup(
            "this text holds no invite, so it does not say whose this computer is: name the account with --owner"
                .to_owned(),
        )
    })?;
    let client = client.clone().asking_as(key.clone());
    let status = client.status().await?;
    let identity =
        (status.roles.bound(role::IDENTITY)).map_err(|refusal| setup(refusal.sentence))?;
    let interface = program_client::of_role(dir, &client, &status, role::IDENTITY).await;
    let interface = interface.map_err(|unread| match unread {
        program_client::Error::Client(why) => Error::Client(why),
        why => setup(why.to_string()),
    })?;
    let invite = abi::hex(&invite);
    let (asked, reply, owner) = match interface.encode_query(&asks::node_invite(&invite)) {
        Err(borsh_json::Fault::UnknownVariant { .. }) => {
            let asked = interface.encode_query(&asks::invited_by(&invite));
            (asked, "/number", "/number")
        }
        asked => (asked, "/node_invite", "/node_invite/owner"),
    };
    let asked = asked.map_err(|fault| setup(fault.to_string()))?;
    let answer = client.ask(Layer::Confirmed, identity, asked).await?;
    let told = program_client::reply(&interface, identity, &answer).map_err(setup)?;
    let holds_none = told.pointer(reply) == Some(&Value::Null);
    if holds_none {
        return Err(setup(reach::SPENT.to_owned()));
    }
    let owner = told.pointer(owner).and_then(Value::as_u64);
    owner.ok_or_else(|| setup(told.to_string()))
}

fn setup(why: String) -> Error {
    Error::Setup(why)
}

/// How a halo finds its network at every start where it is told no validator's address: none names one,
/// or the network tells only its own where its computers are, which this one is not yet.
enum Unaddressed<'a> {
    /// By the member it came through, kept already, and at the web address it called it at.
    Introduced(Option<&'a str>),
    /// By the member at the address it joined by, called there again, or met through the coordinators
    /// that member tells and let in by the account that vouches for it.
    At {
        base: &'a str,
        vouch: Option<&'a Vouch>,
    },
    /// By this computer's own node.
    Beside(&'a LocalMember<'a>),
}

impl Unaddressed<'_> {
    /// Keeps the way in the halo's book, and answers the peers it dials beside it.
    async fn peers(
        &self,
        dir: &Path,
        key: &PrivateKey,
        client: &Client,
        network: &str,
    ) -> Result<Vec<String>> {
        match self {
            Unaddressed::Introduced(https) => Ok(https.iter().map(|&at| at.to_owned()).collect()),
            Unaddressed::Beside(member) if member.network == network => Ok(Vec::new()),
            Unaddressed::At { base, vouch } => {
                let at: Endpoint = base
                    .replacen("http", "ws", 1)
                    .parse()
                    .map_err(Error::Setup)?;
                let told = client.access().await?;
                let pass = Pass::read(&told).map_err(|unread| Error::Setup(unread.to_string()))?;
                let meeting = Meeting::vouched(&pass, &key.public_key(), *vouch).await?;
                meeting.keep(dir);
                Ok(vec![at.to_string()])
            }
            Unaddressed::Beside(_) => Err(Error::Setup(format!(
                "no validator of {network} names a halo or wss address to reach it through: \
                 join with the access text of one of its nodes"
            ))),
        }
    }
}

pub struct LocalMember<'a> {
    pub key: &'a PublicKey,
    pub network: &'a str,
    pub bound: SocketAddr,
}

impl LocalMember<'_> {
    pub async fn join(
        &self,
        workspace: &Workspace,
        key: &PrivateKey,
        client: &Client,
        owner: u64,
        hold: &Hold,
    ) -> Result<HaloNode> {
        join(
            workspace,
            key,
            client,
            Owner::named(owner),
            hold,
            Unaddressed::Beside(self),
            None,
        )
        .await
    }

    pub fn alongside(&self, joined: HaloNode, udp: Place) -> Result<(Service, Place)> {
        let mut service = Service::try_from(joined)?;
        if service.joined.chain_id != self.network {
            return Ok((service, udp));
        }
        let local = crate::mesh::LocalRoute {
            key: self.key.clone(),
            address: crate::local_socket(self.bound).to_string(),
        };
        let udp = match (udp.at().ip().is_unspecified(), self.bound) {
            (true, SocketAddr::V4(_)) => udp.on(Ipv4Addr::UNSPECIFIED.into()),
            (true, SocketAddr::V6(_)) => udp.on(Ipv6Addr::UNSPECIFIED.into()),
            (false, _) => udp,
        };
        service.local = Some(local);
        Ok((service, udp))
    }
}

/// Joins on what the node of `client` says, but for the computers it trusts at first, which are
/// `trust`'s where the way here named them.
async fn join(
    workspace: &Workspace,
    key: &PrivateKey,
    client: &Client,
    owner: Owner<'_>,
    _hold: &Hold,
    without_an_address: Unaddressed<'_>,
    trust: Option<Trust>,
) -> Result<HaloNode> {
    let status = client.status().await?;
    let seating = seating::seating(client, key, &status).await?;
    let addressed = peers_of(&seating.seats);
    let peers = match addressed.is_empty() {
        true => {
            let dir = workspace.dir();
            let finding = without_an_address.peers(dir, key, client, &status.network);
            finding.await?
        }
        false => addressed,
    };
    let trust = match trust {
        Some(trust) => trust,
        None => node_client::recorded(client, key, &status, status.epoch).await?,
    };
    let light = LightSettings {
        network: trust.network,
        epoch_length: trust.epoch_length,
        epoch: trust.epoch,
        validators: trust.validators.iter().map(hex::encode).collect(),
        verify: false,
    };
    let invited = (owner.invite).and_then(|pass| invited(pass, &status.network, key));
    let halo_node = HaloNode {
        chain_id: status.network,
        peers,
        owner: owner.account,
        accepts: None,
        opens: Vec::new(),
        run_cpus: None,
        light: Some(light),
        invited,
    };
    halo_node.trusts(workspace.settings()?.light)?;
    workspace.join_as_halo_node(&halo_node)?;
    Ok(halo_node)
}

fn peers_of(seats: &[halo::Seat]) -> Vec<String> {
    seats
        .iter()
        .filter(|seat| seat.validator)
        .flat_map(|seat| {
            let halo = seat
                .halo
                .iter()
                .flat_map(|at| dialed_from_this_host(at, held_by_this_host));
            halo.chain(seat.https.iter().cloned())
        })
        .collect()
}

fn held_by_this_host(ip: IpAddr) -> bool {
    UdpSocket::bind(SocketAddr::new(ip, 0)).is_ok()
}

fn dialed_from_this_host(at: &str, held: impl Fn(IpAddr) -> bool) -> Vec<String> {
    let registered = at.to_owned();
    let Ok(address) = at.parse::<SocketAddr>() else {
        return vec![registered];
    };
    let held_here = held(address.ip());
    if !held_here {
        return vec![registered];
    }
    let loopback = match address.ip() {
        IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    let on_loopback = SocketAddr::new(loopback, address.port()).to_string();
    vec![on_loopback, registered]
}

#[cfg(test)]
mod companion;

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use abi::kernel::identity::{INVITE_NAMESPACE, InviteUse};
    use commonware_codec::{Copying, DecodeExt as _};
    use commonware_cryptography::ed25519::{PrivateKey, PublicKey, Signature};
    use commonware_cryptography::{Signer as _, Verifier as _};
    use node_seal::reach::{Access, Pass};

    use super::{dialed_from_this_host as dialed, invited};

    #[test]
    fn an_invites_word_is_for_this_key_on_this_network_as_identity_reads_it() {
        let node = PrivateKey::from_seed(2);
        let access = Access {
            node: node.public_key().as_ref().try_into().unwrap(),
            chain: "home#1".to_owned(),
            coordinators: Vec::new(),
            sequence: 1,
        };
        let pass = Pass::inviting(access.sign(&node));
        let key = PrivateKey::from_seed(3);
        let kept = invited(&pass, "home", &key).unwrap();
        assert_eq!(kept.invite, abi::hex(&pass.invite_key().unwrap()));
        let used = InviteUse {
            network: b"home".to_vec(),
            scheme: abi::Scheme::Ed25519,
            key: key.public_key().as_ref().to_vec(),
        };
        let invite = pass.invite_key().unwrap();
        let invite = PublicKey::decode(Copying(invite.as_slice())).unwrap();
        let proof = hex::decode(&kept.proof).unwrap();
        let proof = Signature::decode(Copying(proof.as_slice())).unwrap();
        assert!(invite.verify(INVITE_NAMESPACE, &used.preimage(), &proof));
    }

    #[test]
    fn a_validator_this_host_holds_is_written_as_a_loopback_peer_beside_its_own_address() {
        let held = |_: IpAddr| true;
        let unheld = |_: IpAddr| false;
        let lan = "192.168.0.7:50206";
        assert_eq!(dialed(lan, held), ["127.0.0.1:50206", lan]);
        let unique_local = "[fd00::7]:9100";
        assert_eq!(dialed(unique_local, held), ["[::1]:9100", unique_local]);
        assert_eq!(dialed(lan, unheld), [lan]);
        assert_eq!(dialed("a.example.org:9100", held), ["a.example.org:9100"]);
    }
}
