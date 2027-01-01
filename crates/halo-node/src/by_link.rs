//! A network reached by its own link. An introducer the link names tells which computer runs the
//! network now and carries a first link to it, which never says where that computer is. The invite in
//! the link then has the network know this computer's key, and the two link directly. A link nobody
//! finds its network by names a computer of it, and leads straight there from a network both are on.
use std::path::Path;
use std::sync::Arc;

use abi::chain::Layer;
use abi::kernel::identity::InviteUse;
use abi::role::halo::Coordinators;
use abi::{Outcome, role};
use borsh_json::Interface;
use chain_frame::frame::{Frame, Signing as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use ducklink::{Brings, Computer, Lets, NetworkLink};
use finding::Sought;
use futures::StreamExt as _;
use halo::{Door, Located, Seat, Udp, Unfound};
use node_client::Client;
use node_client::wire::Status;
use node_home::Invited;
use node_seal::invite::Invite;
use program_client::asks::identity::reads_as;
use serde_json::Value;

use crate::join::By;
use crate::placed::register_invited;
use crate::reach::{self, Beside, Meeting, Reached};
use crate::{Error, Result};

/// One way a network's link leads to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ByLink {
    link: NetworkLink,
    /// A computer of the network and its web address, where the line the link stands on names one;
    /// else whichever computer an introducer or the link itself names.
    member: Option<(PublicKey, String)>,
}

/// The network took this computer's key: a join cut short from here on goes on by the same line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    pub network: String,
    pub key: Vec<u8>,
    /// Whether the join waits until whoever the invite is for says yes to that key.
    pub waits: bool,
}

/// A network that knows this computer's key, linked with directly.
pub(crate) struct Joined {
    pub(crate) reached: Reached,
    pub(crate) owner: u64,
}

impl ByLink {
    pub(crate) fn alone(link: NetworkLink) -> ByLink {
        ByLink { link, member: None }
    }

    /// The ways `link` leads, by the computers named beside it first.
    pub(crate) fn ways(link: NetworkLink, named: Vec<(PublicKey, String)>) -> Vec<ByLink> {
        let named = named.into_iter().map(Some);
        let ways = named.chain(std::iter::once(None));
        ways.map(|member| ByLink {
            link: link.clone(),
            member,
        })
        .collect()
    }

    pub(crate) fn leads_to(&self, network: &str) -> bool {
        self.link.network.label == network
    }

    /// Whether whoever came by it finds the network again by what the network says of itself.
    pub(crate) fn leads_back(&self) -> bool {
        self.member.is_some() || self.computers().is_empty()
    }

    /// The computers it leads straight to.
    pub(crate) fn computers(&self) -> &[Computer] {
        let brings = self.link.brings.as_ref();
        brings.map_or(&[], |brings| &brings.computers)
    }

    pub(crate) async fn reached<E: commonware_runtime::Metrics>(
        &self,
        context: &E,
        key: &PrivateKey,
        dir: &Path,
    ) -> Result<Reached> {
        match &self.member {
            Some((node, https)) => {
                let meeting = Meeting {
                    node: node.clone(),
                    https: Some(https.clone()),
                    coordinators: Vec::new(),
                    proof: None,
                };
                let reached = reach::met(context, key, &meeting, dir).await?;
                Ok(reached.listing(self.introducers()))
            }
            None => {
                let (udp, door) = reach::sockets()?;
                let names_computers = |brings: &&Brings| !brings.computers.is_empty();
                match self.link.brings.as_ref().filter(names_computers) {
                    Some(brings) => self.beside(context, key, dir, (udp, door), brings).await,
                    None => self.introduced(context, key, dir, udp, door).await,
                }
            }
        }
    }

    /// Straight to a computer `brings` names, which says of the network what an introducer would.
    async fn beside<E: commonware_runtime::Metrics>(
        &self,
        context: &E,
        key: &PrivateKey,
        dir: &Path,
        (udp, door): (Udp, Option<Door>),
        brings: &Brings,
    ) -> Result<Reached> {
        let halo = Arc::new(reach::started(context, key, udp, door)?);
        let beside: Vec<Beside> = brings.computers.iter().filter_map(Beside::read).collect();
        let computer = reach::first_beside(&halo, &beside).await?;
        let lanes = reach::told_over_its_link(&halo, &computer).await;
        let lanes = lanes.ok_or_else(|| {
            Error::Unreached(format!(
                "the link to the network's computer {computer} ended at once"
            ))
        })?;
        halo.plane().lanes(lanes);
        let reached = reach::over(halo.clone(), computer.clone(), dir)?.owning(halo);
        let found = reached.client.card_since(brings.set).await?;
        let known = Sought::from(&self.link).opened_by(&found, &computer);
        let known = known.map_err(|strange| {
            let network = self.link.network.authority();
            Error::Setup(format!(
                "the computer the link names is not {network}'s: {strange}"
            ))
        })?;
        let mut reached = reached.listing(known.card.coordinators);
        reached.seated = Some(known.seated);
        Ok(reached)
    }

    async fn introduced<E: commonware_runtime::Metrics>(
        &self,
        context: &E,
        key: &PrivateKey,
        dir: &Path,
        udp: Udp,
        door: Option<Door>,
    ) -> Result<Reached> {
        let introducers = seating::coordinator_seats(&self.introducers());
        if introducers.is_empty() {
            let network = self.link.network.authority();
            return Err(Error::Unreached(format!(
                "the link to {network} names nowhere to look the network up; there, `ducktape invite-computer` prints the line that adds a computer, and `ducktape link --invite` the link that `run --join` takes"
            )));
        }
        let halo = Arc::new(reach::started(context, key, udp, door)?);
        halo.coordinate(introducers.iter().cloned());
        let asked: Vec<PublicKey> = introducers.iter().map(|seat| seat.key.clone()).collect();
        let sought = Sought::from(&self.link);
        let located = tokio::select! {
            biased;
            located = halo.look_up(&asked, &sought) => located,
            () = halo.endpoint_lost() => return Err(reach::no_socket()),
        };
        let Located {
            introducer,
            computer,
            known,
        } = located.map_err(|unfound| nowhere(&introducers, &unfound))?;
        let unlinked = |why: String| {
            let at = at(&introducers, &introducer);
            Error::Unreached(format!("{at} knows the network's computer, but {why}"))
        };
        let genesis = known.card.founding.genesis();
        let carried = halo.introduced_by(&introducer, genesis, &computer).await;
        carried.map_err(|why| unlinked(why.to_string()))?;
        let lanes = reach::told_over_its_link(&halo, &computer).await;
        let lanes = lanes.ok_or_else(|| unlinked("the link to it ended at once".to_owned()))?;
        halo.plane().lanes(lanes);
        let reached = reach::over(halo.clone(), computer, dir)?;
        let mut reached = reached
            .carried(halo, introducers)
            .listing(known.card.coordinators);
        reached.seated = Some(known.seated);
        Ok(reached)
    }

    fn introducers(&self) -> Coordinators {
        let list = self.link.brings.as_ref();
        Coordinators {
            sequence: 0,
            list: list
                .map(|brings| brings.introducers.clone())
                .unwrap_or_default(),
        }
    }

    /// Reaches the network and, where it does not know `key` yet, has the invite in the link bring it
    /// in, or the account `by` runs it for hold it. The computer is `by`'s owner's, else whoever's
    /// the invite says.
    pub(crate) async fn joined<E: commonware_runtime::Metrics>(
        &self,
        context: &E,
        key: &PrivateKey,
        by: &By<'_>,
        dir: &Path,
    ) -> Result<Joined> {
        let reached = self.reached(context, key, dir).await?;
        self.brought_in(reached, key, by, dir).await
    }

    async fn brought_in(
        &self,
        mut reached: Reached,
        key: &PrivateKey,
        by: &By<'_>,
        dir: &Path,
    ) -> Result<Joined> {
        let asking = Asking {
            client: reached.client.clone().asking_as(key.clone()),
            key,
            dir,
        };
        if !asking.is_known().await? {
            self.taken(&asking, by).await?;
        }
        reached.let_in().await?;
        reached.client = reached.client.asking_as(key.clone());
        let owner = match by.owner {
            Some(owner) => owner,
            None => whose(&reached.client, key).await?,
        };
        Ok(Joined { reached, owner })
    }

    async fn taken(&self, asking: &Asking<'_>, by: &By<'_>) -> Result<()> {
        let network = asking.client.status().await?.network;
        let key = asking.key.public_key();
        let lets = self.link.brings.as_ref().map(|brings| &brings.lets);
        match (lets, by.holds) {
            (Some(Lets::Invited(secret)), _) => {
                let invited = invited(Invite(*secret), &network, asking.key);
                let register = register_invited(&node_home::computer_name(), &invited);
                asking.lands(role::HALO, &register).await?;
            }
            (Some(Lets::OwnDevice), Some(holds)) => {
                holds(reach::bytes_of(&key)).await.map_err(Error::Setup)?;
            }
            (Some(Lets::OwnDevice) | None, _) => {
                return Err(Error::Setup(format!(
                    "no account of {network} holds this computer's key, and this link holds no invite: copy the line {network} writes for a computer"
                )));
            }
        }
        let waits = !asking.is_known().await?;
        (by.told)(Taken {
            network: network.clone(),
            key: key.as_ref().to_vec(),
            waits,
        });
        match waits {
            true => asking.waits_until_known(&network).await,
            false => Ok(()),
        }
    }
}

/// What a computer asks and says of its own key at the node it reached.
struct Asking<'a> {
    client: Client,
    key: &'a PrivateKey,
    dir: &'a Path,
}

/// The program that says whether an account of the network holds a key, or reads by it, and the
/// question as it takes it.
struct WhoKnows {
    program: String,
    interface: Interface,
    asked: Vec<u8>,
}

impl Asking<'_> {
    async fn is_known(&self) -> Result<bool> {
        self.is_known_by(&self.who_knows().await?).await
    }

    async fn who_knows(&self) -> Result<WhoKnows> {
        let status = self.client.status().await?;
        let (program, interface) = self.program(&status, role::IDENTITY).await?;
        let asked = interface.encode_query(&reads_as(abi::hex(self.key.public_key().as_ref())));
        let asked = asked.map_err(|fault| older(&status, &fault))?;
        Ok(WhoKnows {
            program,
            interface,
            asked,
        })
    }

    async fn is_known_by(&self, who: &WhoKnows) -> Result<bool> {
        let asked = who.asked.clone();
        let answer = self.client.ask(Layer::Confirmed, &who.program, asked);
        let told = program_client::reply(&who.interface, &who.program, &answer.await?);
        let told = told.map_err(Error::Setup)?;
        Ok(told
            .pointer("/number")
            .is_some_and(|number| !number.is_null()))
    }

    async fn lands(&self, role: &str, op: &Value) -> Result<()> {
        let status = self.client.status().await?;
        let (program, interface) = self.program(&status, role).await?;
        let op = interface
            .encode_op(op)
            .map_err(|fault| older(&status, &fault))?;
        let network = status.network.as_bytes();
        let salt = Some(rand::random());
        let frame = Frame::sign(self.key, network, status.anchor(), salt, &program, op);
        let refusal = match self.client.land(&frame).await {
            Err(node_client::Error::Refused(refusal)) => refusal,
            landed => match landed?.1.outcome {
                Outcome::Applied { .. } => return Ok(()),
                Outcome::Rejected(refusal) => refusal,
            },
        };
        Err(Error::Setup(refusal.sentence))
    }

    async fn waits_until_known(&self, network: &str) -> Result<()> {
        let known = async {
            let who = self.who_knows().await?;
            let mut heads = self.client.heads().await?;
            while let Some(Ok(_)) = heads.next().await {
                if self.is_known_by(&who).await? {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        match known.await {
            Ok(true) => Ok(()),
            Ok(false)
            | Err(Error::Client(node_client::Error::Http(_) | node_client::Error::Ws(_))) => {
                Err(Error::Setup(format!(
                    "the link to {network} ended before an account there held this computer's key"
                )))
            }
            Err(why) => Err(why),
        }
    }

    async fn program(&self, status: &Status, role: &str) -> Result<(String, Interface)> {
        program(&self.client, self.dir, status, role).await
    }
}

async fn program(
    client: &Client,
    dir: &Path,
    status: &Status,
    role: &str,
) -> Result<(String, Interface)> {
    let program = status.roles.bound(role);
    let program = program.map_err(|refusal| Error::Setup(refusal.sentence))?;
    let interface = program_client::interface(dir, client, program).await;
    let interface = interface.map_err(|unread| match unread {
        program_client::Error::Client(why) => Error::Client(why),
        why => Error::Setup(why.to_string()),
    })?;
    Ok((program.to_owned(), interface))
}

/// Whether the programs `status` names bring a computer in by the network's link.
pub async fn joins_by_link(client: &Client, dir: &Path, status: &Status) -> Result<bool> {
    let (_, halo) = program(client, dir, status, role::HALO).await?;
    let (_, identity) = program(client, dir, status, role::IDENTITY).await?;
    let unsaid = Invited {
        invite: String::new(),
        proof: String::new(),
    };
    let takes_the_invite = halo.encode_op(&register_invited("", &unsaid)).is_ok();
    let says_who_is_known = identity.encode_query(&reads_as("")).is_ok();
    Ok(takes_the_invite && says_who_is_known)
}

fn older(status: &Status, fault: &borsh_json::Fault) -> Error {
    let network = &status.network;
    Error::Setup(format!(
        "the programs {network} runs do not read this link yet ({fault}): update them there first"
    ))
}

fn invited(invite: Invite, network: &str, key: &PrivateKey) -> Invited {
    let used = InviteUse {
        network: network.as_bytes().to_vec(),
        scheme: abi::Scheme::Ed25519,
        key: key.public_key().as_ref().to_vec(),
    };
    Invited {
        invite: abi::hex(&invite.key()),
        proof: abi::hex(&invite.proves(&used)),
    }
}

/// Whose computer the network lists `key` as.
async fn whose(client: &Client, key: &PrivateKey) -> Result<u64> {
    let status = client.status().await?;
    let me = key.public_key().as_ref().to_vec();
    let listed = node_client::carrier::computer(client, key, &status, me).await?;
    let owner = listed.and_then(|listed| listed.owner);
    owner.ok_or_else(|| {
        Error::Setup(format!(
            "{} knows this computer's key and lists no owner of it: name the account that owns it with --owner",
            status.network
        ))
    })
}

fn at(introducers: &[Seat], introducer: &PublicKey) -> String {
    let seat = introducers.iter().find(|seat| seat.key == *introducer);
    let at = seat.and_then(|seat| seat.halo.clone());
    at.unwrap_or_else(|| introducer.to_string())
}

fn nowhere(introducers: &[Seat], unfound: &[(PublicKey, Unfound)]) -> Error {
    let each = unfound.iter();
    let each = each.map(|(introducer, why)| format!("{}: {why}", at(introducers, introducer)));
    Error::Unreached(each.collect::<Vec<_>>().join("; "))
}

#[cfg(test)]
mod tests;
