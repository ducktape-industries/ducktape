//! A halo joining a network through one of its members: the peers and chain id it reaches the
//! network by and the validators its light node trusts, read from that member's status and
//! seating and kept in its workspace, with the account that owns it.
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use node_client::Client;
use node_home::{HaloNode, Hold, Workspace};

use crate::{Error, Result, Service};

pub async fn joined(
    workspace: &Workspace,
    key: &PrivateKey,
    node: String,
    owner: u64,
    hold: &Hold,
) -> Result<HaloNode> {
    join(workspace, key, &Client::new(node), owner, hold, None).await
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
        join(workspace, key, client, owner, hold, Some(self)).await
    }

    pub fn alongside(&self, joined: HaloNode, mut udp: SocketAddr) -> (Service, SocketAddr) {
        if joined.chain_id != self.network {
            return (joined.into(), udp);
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
        let service = Service {
            joined,
            local: Some(local),
        };
        (service, udp)
    }
}

async fn join(
    workspace: &Workspace,
    key: &PrivateKey,
    client: &Client,
    owner: u64,
    _hold: &Hold,
    local: Option<&LocalMember<'_>>,
) -> Result<HaloNode> {
    let status = client.status().await?;
    let seating = node_client::seating(client, key, &status).await?;
    let alongside = local.filter(|member| member.network == status.network);
    let peers = peers_of(&seating.seats, &status.network, alongside.map(|m| m.key))?;
    let validators: Vec<String> = seating
        .seats
        .iter()
        .filter(|seat| seat.validator)
        .map(|seat| hex::encode(seat.key.as_ref()))
        .collect();
    let light = light_settings(
        &status.network,
        status.epoch_length,
        status.epoch,
        &validators,
    );
    let halo_node = HaloNode {
        chain_id: status.network,
        peers,
        owner,
        accepts: None,
        opens: Vec::new(),
    };
    workspace.set_up_light(&light)?;
    workspace.join_as_halo_node(&halo_node)?;
    Ok(halo_node)
}

fn peers_of(seats: &[halo::Seat], network: &str, local: Option<&PublicKey>) -> Result<Vec<String>> {
    let peers: Vec<String> = seats
        .iter()
        .filter(|seat| seat.validator)
        .flat_map(|seat| {
            let halo = seat
                .halo
                .iter()
                .flat_map(|at| dialed_from_this_host(at, held_by_this_host));
            halo.chain(seat.https.iter().cloned())
        })
        .collect();
    let alongside_validator = seats
        .iter()
        .any(|seat| seat.validator && Some(&seat.key) == local);
    let unreachable = peers.is_empty() && !alongside_validator;
    if unreachable {
        return Err(Error::Setup(format!(
            "no validator of {network} names a halo or wss address to reach it through"
        )));
    }
    Ok(peers)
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

fn light_settings(network: &str, epoch_length: u64, epoch: u64, validators: &[String]) -> String {
    let quoted = |text: &str| toml::Value::String(text.to_owned()).to_string();
    let listed: Vec<String> = validators.iter().map(|key| quoted(key)).collect();
    format!(
        "\n[light]\nnetwork = {}\nepoch_length = {epoch_length}\nepoch = {epoch}\nvalidators = [{}]\n",
        quoted(network),
        listed.join(", "),
    )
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

    #[test]
    fn a_joined_halo_trusts_the_validators_its_source_named_at_join() {
        let keys = ["aa".repeat(32), "bb".repeat(32)];
        let text = super::light_settings("duckpond-1", 600, 7, &keys);
        let light = node_home::Settings::parse(&text).unwrap().light.unwrap();
        let trust = (light.network.as_str(), light.epoch_length, light.epoch);
        assert_eq!(trust, ("duckpond-1", 600, 7));
        assert_eq!(light.validators, keys);
        assert!(light.sources.is_empty());
    }
}
