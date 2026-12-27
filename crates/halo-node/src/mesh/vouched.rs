//! A light halo's checks: relays only from the members it proved, and the roles and members its light
//! node proves.

use abi::{ProgramId, Roles};
use commonware_cryptography::ed25519::PublicKey;
use host::ROLES;

use crate::{LightNode, Seek, Sought};

pub(super) fn relayable(
    proven: Option<&[Vec<u8>]>,
    distrusted: &[PublicKey],
    key: &PublicKey,
) -> bool {
    let validates =
        proven.is_none_or(|keys| keys.iter().any(|proven| proven.as_slice() == key.as_ref()));
    validates && !distrusted.contains(key)
}

pub(crate) async fn proven_roles(light: &LightNode) -> std::result::Result<Roles, String> {
    let roles = Seek {
        key: ROLES.to_vec(),
        value: None,
    };
    let sought = light.seek(light::NETWORK, &[roles], 0).await?;
    match sought.first() {
        Some(Sought::Written(value)) => abi::decode(value)
            .map_err(|refusal| format!("the proven roles do not read: {refusal:?}")),
        _ => Err("no close holds the network's roles".to_owned()),
    }
}

pub(crate) async fn proven_role(
    light: &LightNode,
    role: &str,
) -> std::result::Result<ProgramId, String> {
    let roles = proven_roles(light).await?;
    let bound = roles.get(role).cloned();
    bound.ok_or_else(|| format!("the proven roles bind no {role} program"))
}

pub(super) async fn members(
    light: &LightNode,
    keys: &[PublicKey],
) -> std::result::Result<Vec<Vec<u8>>, String> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let valset = proven_role(light, abi::role::VALIDATORS).await?;
    let rows: Vec<Seek> = keys
        .iter()
        .map(|key| Seek {
            key: member_row(key.as_ref()),
            value: None,
        })
        .collect();
    let sought = light.seek(&valset, &rows, 0).await?;
    let members = keys
        .iter()
        .zip(sought)
        .filter(|(_, sought)| matches!(sought, Sought::Written(_)))
        .map(|(key, _)| key.as_ref().to_vec())
        .collect();
    Ok(members)
}

fn member_row(key: &[u8]) -> Vec<u8> {
    keyed(b"m/", key)
}

pub(crate) fn keyed(prefix: &[u8], key: &[u8]) -> Vec<u8> {
    let mut row = prefix.to_vec();
    for &byte in key {
        row.push(byte);
        if byte == 0 {
            row.push(0xFF);
        }
    }
    row.extend_from_slice(&[0, 0]);
    row
}

#[cfg(test)]
mod tests;
