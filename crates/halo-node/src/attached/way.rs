//! The way to a node a command is told, from facts of two owners: this halo knows where its own door
//! answers and over what link, its node says where the members answer the web and whom the network
//! answers. Only here is it said that there is no way.
#[cfg(test)]
mod tests;

use std::net::SocketAddr;

use commonware_cryptography::ed25519::PrivateKey;
use halo::Path;
use node_client::wire::Status;
use node_client::{Client, carrier};
use seating::endpoint::{Endpoint, Scheme};

use super::OwnApi;

/// A member at its public address, or the halo's own door, which reaches a member over the halo's link.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Node {
    Public(String),
    Own(SocketAddr),
    /// The door under the path that asks as this computer, so a command with no account of its own
    /// reads what the network answers its own computers.
    Lent(SocketAddr, String),
}

/// How a command reaches its node, or that it reaches none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Way(Option<Node>);

impl Way {
    pub(crate) fn url(&self) -> Option<String> {
        self.0.as_ref().map(|node| match node {
            Node::Public(url) => url.clone(),
            Node::Own(at) => crate::reachable_base(*at),
            Node::Lent(at, path) => format!("{}{path}", crate::reachable_base(*at)),
        })
    }

    pub(crate) fn loopback_port(&self) -> Option<u16> {
        match self.0.as_ref()? {
            Node::Public(_) => None,
            Node::Own(at) | Node::Lent(at, _) => Some(at.port()),
        }
    }
}

/// What a command that asks through this halo's own door is told: the way there, and the link id of the
/// network it works on, unless the node did not say it as the command started.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Told {
    pub(crate) way: Way,
    pub(crate) network: Option<String>,
}

fn link_of(status: &Status) -> Option<String> {
    let chain = ducklink::ChainId::of(&status.network, &status.genesis);
    chain.map(|chain| chain.authority())
}

/// What a command's halo asks its node before telling the command a way: where the members answer, the
/// network's link id, and whether it answers its own accounts and computers alone.
pub(crate) struct Network {
    members: Vec<String>,
    link: Option<String>,
    closed: bool,
}

impl Network {
    pub(crate) async fn asked(client: &Client, key: &PrivateKey) -> Result<Network, String> {
        let status = client.status().await.map_err(|error| error.to_string())?;
        let seated = seating::seated(client, key, &status)
            .await
            .map_err(|error| error.to_string())?;
        let closed = carrier::closed(client, key, &status)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Network {
            members: (seated.seats.into_iter())
                .filter_map(|seat| seat.https)
                .collect(),
            link: link_of(&status),
            closed,
        })
    }

    pub(crate) fn link(&self) -> Option<&str> {
        self.link.as_deref()
    }

    pub(crate) fn web_port_where_none_is_listed(&self, connect: &[u16]) -> Option<u16> {
        let first = self.web().next()?.0;
        self.public(connect).is_none().then_some(first)
    }

    fn public(&self, connect: &[u16]) -> Option<String> {
        self.web()
            .find(|(port, _)| connect.contains(port))
            .map(|(_, url)| url)
    }

    fn web(&self) -> impl Iterator<Item = (u16, String)> {
        (self.members.iter())
            .filter_map(|address| address.parse::<Endpoint>().ok())
            .filter_map(|endpoint| {
                let web = match endpoint.scheme {
                    Scheme::Wss => "https",
                    Scheme::Ws => "http",
                    Scheme::Tcp | Scheme::Tls => return None,
                };
                Some((endpoint.port, format!("{web}://{}", endpoint.authority())))
            })
    }
}

impl OwnApi {
    pub(crate) fn way(&self, network: &Network, connect: &[u16]) -> Way {
        let own = self.at.map(Node::Own);
        let public = network.public(connect).map(Node::Public);
        Way(match (network.closed, (self.path_in)()) {
            (true, _) => self.lent().or(public),
            (false, Some(Path::Direct)) => own.or(public),
            (false, Some(Path::Relayed | Path::Introduced) | None) => public.or(own),
        })
    }

    pub(crate) async fn told_through_this_door(&self, client: &Client, key: &PrivateKey) -> Told {
        let status = client.status().await.ok();
        let closed = match &status {
            Some(status) => carrier::closed(client, key, status).await.ok(),
            None => None,
        };
        let says_it_answers_others = closed == Some(false);
        Told {
            way: Way(match says_it_answers_others {
                true => self.at.map(Node::Own),
                false => self.lent(),
            }),
            network: status.as_ref().and_then(link_of),
        }
    }

    fn lent(&self) -> Option<Node> {
        self.at.map(|at| Node::Lent(at, self.lent.clone()))
    }
}

#[cfg(test)]
pub(crate) mod told {
    use super::*;

    pub(crate) const NONE: Way = Way(None);

    pub(crate) fn public(url: &str) -> Way {
        Way(Some(Node::Public(url.to_owned())))
    }

    pub(crate) fn own(at: &str) -> Way {
        Way(Some(Node::Own(at.parse().unwrap())))
    }

    pub(crate) fn lent(at: &str, path: &str) -> Way {
        Way(Some(Node::Lent(at.parse().unwrap(), path.to_owned())))
    }

    pub(crate) fn network(members: &[&str], closed: bool) -> Network {
        Network {
            members: members.iter().map(|&member| member.to_owned()).collect(),
            link: None,
            closed,
        }
    }
}
