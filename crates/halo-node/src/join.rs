//! A halo joining a network through one of its members: the peers and chain id it reaches the
//! network by and the validators its light node trusts, read from that member's status and
//! seating and kept in its workspace, with the account that owns it.
use commonware_cryptography::ed25519::PrivateKey;
use node_client::Client;
use node_home::{HaloNode, Workspace};

use crate::{Error, Result};

pub async fn joined(
    workspace: &Workspace,
    key: &PrivateKey,
    node: String,
    owner: u64,
) -> Result<HaloNode> {
    let client = Client::new(node);
    let status = client.status().await?;
    let seating = node_client::seating(&client, key, &status).await?;
    let peers: Vec<String> = seating
        .seats
        .iter()
        .filter(|seat| seat.validator)
        .flat_map(|seat| seat.halo.iter().chain(seat.https.iter()).cloned())
        .collect();
    if peers.is_empty() {
        return Err(Error::Setup(format!(
            "no validator of {} names a halo or wss address to reach it through",
            status.network
        )));
    }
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
        evict: true,
    };
    workspace.set_up_light(&light)?;
    workspace.join_as_halo_node(&halo_node)?;
    Ok(halo_node)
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
mod tests {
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
