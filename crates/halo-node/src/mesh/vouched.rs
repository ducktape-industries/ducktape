//! A light halo's checks: relays only from the members it proved, and a blob's bytes joined from
//! its framed parts by id.

use abi::{BlobId, ProgramId, Roles};
use commonware_cryptography::ed25519::PublicKey;

use crate::{LightNode, Patience, Seek, Sought};

const ROLES: &[u8] = b"roles";

pub(super) fn relayable(
    proven: Option<&[Vec<u8>]>,
    distrusted: &[PublicKey],
    key: &PublicKey,
) -> bool {
    let validates =
        proven.is_none_or(|keys| keys.iter().any(|proven| proven.as_slice() == key.as_ref()));
    validates && !distrusted.contains(key)
}

pub(crate) fn joined(
    parts: &[BlobId],
    framed: Vec<Option<Vec<u8>>>,
) -> std::result::Result<Vec<u8>, String> {
    if framed.len() != parts.len() {
        return Err(format!(
            "{} parts answered for {}",
            framed.len(),
            parts.len()
        ));
    }
    let mut body = Vec::new();
    for (part, framed) in parts.iter().zip(framed) {
        let named = abi::hex(part.digest());
        let framed = framed.ok_or_else(|| format!("part {named} is not served"))?;
        let id = blob::id_of(part.kind(), &framed).map_err(|_| format!("part {named} collides"))?;
        if id != *part {
            return Err(format!("part {named} hashes to another blob"));
        }
        let (_, bytes) = blob::parse(&framed).ok_or_else(|| format!("part {named} is unframed"))?;
        body.extend_from_slice(bytes);
    }
    Ok(body)
}

pub(crate) async fn proven_roles(
    light: &LightNode,
    patience: Patience,
) -> std::result::Result<Roles, String> {
    let roles = Seek {
        key: ROLES.to_vec(),
        value: None,
    };
    let sought = light.seek(light::NETWORK, &[roles], 0, patience).await?;
    match sought.first() {
        Some(Sought::Written(value)) => abi::decode(value)
            .map_err(|refusal| format!("the proven roles do not read: {refusal:?}")),
        _ => Err("no close holds the network's roles".to_owned()),
    }
}

pub(crate) async fn proven_role(
    light: &LightNode,
    role: &str,
    patience: Patience,
) -> std::result::Result<ProgramId, String> {
    let roles = proven_roles(light, patience).await?;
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
    let valset = proven_role(light, abi::role::VALIDATORS, Patience::Fails).await?;
    let rows: Vec<Seek> = keys
        .iter()
        .map(|key| Seek {
            key: member_row(key.as_ref()),
            value: None,
        })
        .collect();
    let sought = light.seek(&valset, &rows, 0, Patience::Fails).await?;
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
