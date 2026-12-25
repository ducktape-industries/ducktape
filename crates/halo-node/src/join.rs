//! A halo joining a network through one of its members: the peers and chain id it reaches the
//! network by and the validators its light node trusts, read from that member's status and
//! seating and kept in its workspace, with the account that owns it.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;

use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use node_client::Client;
use node_home::{HaloNode, Hold, LightSettings, Workspace};
use node_seal::reach::Pass;

use crate::reach::{self, Meeting, Source, Vouch};
use crate::{Error, Result, Service};

pub async fn joined<E: commonware_runtime::Metrics>(
    context: &E,
    workspace: &Workspace,
    key: &PrivateKey,
    source: &Source,
    owner: u64,
    hold: &Hold,
    vouch: Option<&Vouch>,
) -> Result<HaloNode> {
    match source {
        Source::Address(base) => {
            let client = Client::new(base.clone());
            let without_an_address = vouch.map_or(Unaddressed::No, Unaddressed::Vouched);
            join(workspace, key, &client, owner, hold, without_an_address).await
        }
        Source::Access(pass) => {
            let meeting = Meeting::vouched(pass, &key.public_key(), vouch).await?;
            let reached = reach::met(context, key, &meeting, workspace.dir()).await?;
            meeting.keep(workspace.dir());
            let client = &reached.client;
            join(workspace, key, client, owner, hold, Unaddressed::Introduced).await
        }
    }
}

/// How a halo finds its network at every start where no validator of it names an address.
enum Unaddressed<'a> {
    /// It does not.
    No,
    /// By the member its access text named, kept already.
    Introduced,
    /// By the member at the address it joined by, met through the coordinators that member tells and
    /// let in by the account that vouches for it.
    Vouched(&'a Vouch),
    /// By this computer's own node.
    Beside(&'a LocalMember<'a>),
}

impl Unaddressed<'_> {
    async fn finds(
        &self,
        dir: &Path,
        key: &PrivateKey,
        client: &Client,
        network: &str,
    ) -> Result<()> {
        let unreachable = |with: &str| {
            Err(Error::Setup(format!(
                "no validator of {network} names a halo or wss address to reach it through{with}"
            )))
        };
        match self {
            Unaddressed::Introduced => Ok(()),
            Unaddressed::Beside(member) if member.network == network => Ok(()),
            Unaddressed::Vouched(vouch) => {
                let told = client.access().await?;
                let pass = Pass::read(&told).map_err(|unread| Error::Setup(unread.to_string()))?;
                let meeting = Meeting::vouched(&pass, &key.public_key(), Some(vouch)).await?;
                if meeting.coordinators.is_empty() {
                    return unreachable(", and its nodes list no coordinator to meet them through");
                }
                meeting.keep(dir);
                Ok(())
            }
            Unaddressed::Beside(_) | Unaddressed::No => {
                unreachable(": join with the access text of one of its nodes")
            }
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
            owner,
            hold,
            Unaddressed::Beside(self),
        )
        .await
    }

    pub fn alongside(
        &self,
        joined: HaloNode,
        mut udp: SocketAddr,
    ) -> Result<(Service, SocketAddr)> {
        let mut service = Service::try_from(joined)?;
        if service.joined.chain_id != self.network {
            return Ok((service, udp));
        }
        let local = crate::mesh::LocalRoute {
            key: self.key.clone(),
            address: crate::local_socket(self.bound).to_string(),
        };
        if udp.ip().is_unspecified() {
            udp.set_ip(match self.bound {
                SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
                SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
            });
        }
        service.local = Some(local);
        Ok((service, udp))
    }
}

async fn join(
    workspace: &Workspace,
    key: &PrivateKey,
    client: &Client,
    owner: u64,
    _hold: &Hold,
    without_an_address: Unaddressed<'_>,
) -> Result<HaloNode> {
    let status = client.status().await?;
    let seating = seating::seating(client, key, &status).await?;
    let peers = peers_of(&seating.seats);
    if peers.is_empty() {
        let dir = workspace.dir();
        without_an_address
            .finds(dir, key, client, &status.network)
            .await?;
    }
    let validators: Vec<String> = seating
        .seats
        .iter()
        .filter(|seat| seat.validator)
        .map(|seat| hex::encode(seat.key.as_ref()))
        .collect();
    let light = LightSettings {
        network: status.network.clone(),
        epoch_length: status.epoch_length,
        epoch: status.epoch,
        validators,
        verify: false,
    };
    let halo_node = HaloNode {
        chain_id: status.network,
        peers,
        owner,
        accepts: None,
        opens: Vec::new(),
        run_cpus: None,
        light: Some(light),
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

    use super::dialed_from_this_host as dialed;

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
