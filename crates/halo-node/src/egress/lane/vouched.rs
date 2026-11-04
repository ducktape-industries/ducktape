//! A light halo node's checks: relays only from the members it proved, each request's body from
//! its sources by blob id, and each request proven before its call where blocks stamp, else after it
//! at the next close; a relay that named another request than the chain holds is not used again.
use std::sync::Arc;

use abi::role::egress::RequestRow;
use abi::{BlobId, ProgramId, Roles};
use borsh::BorshDeserialize as _;
use commonware_cryptography::ed25519::PublicKey;
use futures::StreamExt as _;
use futures::channel::mpsc;
use tokio::task::AbortHandle;

use crate::egress::TARGET;
use crate::{LightNode, Seek, Sought};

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

pub(super) async fn verified_body(
    light: &LightNode,
    parts: &[BlobId],
) -> std::result::Result<Vec<u8>, String> {
    if parts.is_empty() {
        return Ok(Vec::new());
    }
    let mut unread = Vec::new();
    for source in light.sources() {
        let read = match source.blobs(parts).await {
            Ok(framed) => joined(parts, framed),
            Err(error) => Err(error.to_string()),
        };
        match read {
            Ok(body) => return Ok(body),
            Err(why) => unread.push(format!("{}: {why}", source.base())),
        }
    }
    Err(format!(
        "no source gave the request's body as its parts hash: {}",
        unread.join("; ")
    ))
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

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Proven {
    Held,
    Forged,
    Unproven(String),
}

pub(super) fn proven(sought: std::result::Result<Sought, String>, row: &RequestRow) -> Proven {
    match sought {
        Ok(Sought::Written(stored)) => match RequestRow::deserialize(&mut stored.as_slice()) {
            Ok(held) if same_request(&held, row) => Proven::Held,
            Ok(_) => Proven::Forged,
            Err(error) => Proven::Unproven(format!("the stored request does not read: {error}")),
        },
        Ok(Sought::Missing) => Proven::Unproven("the close after it holds no write of it".into()),
        Err(why) => Proven::Unproven(why),
    }
}

fn same_request(held: &RequestRow, row: &RequestRow) -> bool {
    held.id == row.id
        && held.requester == row.requester
        && held.request == row.request
        && held.delivery == row.delivery
}

pub(super) struct Called {
    pub relay: PublicKey,
    pub role: ProgramId,
    pub row: RequestRow,
    pub heard: u64,
    pub call: AbortHandle,
}

pub(super) async fn vouch(
    light: Arc<LightNode>,
    mut calls: mpsc::UnboundedReceiver<Called>,
    forged: mpsc::UnboundedSender<PublicKey>,
) {
    while let Some(first) = calls.next().await {
        let mut batch = vec![first];
        while let Ok(called) = calls.try_recv() {
            batch.push(called);
        }
        let egress = match proven_egress(&light).await {
            Ok(egress) => egress,
            Err(why) => {
                for called in batch {
                    judged(called, Proven::Unproven(why.clone()), &forged);
                }
                continue;
            }
        };
        let (named, misnamed): (Vec<Called>, Vec<Called>) =
            batch.into_iter().partition(|called| called.role == egress);
        for called in misnamed {
            judged(called, Proven::Forged, &forged);
        }
        proven_at_one_close(&light, &egress, named, &forged).await;
    }
}

pub(super) async fn before_call(
    light: &LightNode,
    role: &ProgramId,
    row: &RequestRow,
    heard: u64,
    relay: Option<&PublicKey>,
    forged: &mpsc::UnboundedSender<PublicKey>,
) -> std::result::Result<(), String> {
    let proven = match proven_egress(light).await {
        Ok(egress) if egress == *role => {
            let sought = light.seek(role, &[request_seek(row)], heard).await;
            let first = sought.and_then(|sought| {
                sought
                    .into_iter()
                    .next()
                    .ok_or_else(|| "the read answered no row".to_owned())
            });
            proven(first, row)
        }
        Ok(_) => Proven::Forged,
        Err(why) => Proven::Unproven(why),
    };
    let id = row.id;
    match proven {
        Proven::Held => Ok(()),
        Proven::Unproven(why) => {
            tracing::info!(
                target: TARGET,
                event = "egress_request_unproven",
                id,
                %why,
                "no close proved the request before its call, so it is not called"
            );
            Err(format!(
                "no close proved the request before its call: {why}"
            ))
        }
        Proven::Forged => {
            tracing::warn!(
                target: TARGET,
                event = "egress_request_forged",
                id,
                "the chain holds another request under the id the relay named, or binds \
                 egress to another program: the request is not called and the relay is not used \
                 again"
            );
            if let Some(relay) = relay {
                let _ = forged.unbounded_send(relay.clone());
            }
            Err("the chain holds another request under this id".to_owned())
        }
    }
}

fn request_seek(row: &RequestRow) -> Seek {
    Seek {
        key: [b"request/".as_slice(), &row.id.to_be_bytes()].concat(),
        value: Some(abi::encode(&row.id)),
    }
}

async fn proven_egress(light: &LightNode) -> std::result::Result<ProgramId, String> {
    proven_role(light, abi::role::EGRESS).await
}

async fn proven_role(light: &LightNode, role: &str) -> std::result::Result<ProgramId, String> {
    let roles = Seek {
        key: ROLES.to_vec(),
        value: None,
    };
    let sought = light.seek(light::NETWORK, &[roles], 0).await?;
    match sought.first() {
        Some(Sought::Written(value)) => bound(value, role),
        _ => Err("no close holds the network's roles".to_owned()),
    }
}

fn bound(roles: &[u8], role: &str) -> std::result::Result<ProgramId, String> {
    let roles: Roles = abi::decode(roles)
        .map_err(|refusal| format!("the proven roles do not read: {refusal:?}"))?;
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

async fn proven_at_one_close(
    light: &LightNode,
    role: &str,
    calls: Vec<Called>,
    forged: &mpsc::UnboundedSender<PublicKey>,
) {
    if calls.is_empty() {
        return;
    }
    let after = calls.iter().map(|called| called.heard).max().unwrap_or(0);
    let rows: Vec<Seek> = calls
        .iter()
        .map(|called| request_seek(&called.row))
        .collect();
    let sought: Vec<std::result::Result<Sought, String>> =
        match light.seek(role, &rows, after).await {
            Ok(sought) => sought.into_iter().map(Ok).collect(),
            Err(why) => calls.iter().map(|_| Err(why.clone())).collect(),
        };
    for (called, sought) in calls.into_iter().zip(sought) {
        let proven = proven(sought, &called.row);
        judged(called, proven, forged);
    }
}

fn judged(called: Called, proven: Proven, forged: &mpsc::UnboundedSender<PublicKey>) {
    let id = called.row.id;
    let relay = &called.relay;
    match proven {
        Proven::Held => tracing::debug!(
            target: TARGET,
            event = "egress_request_proven",
            id,
            %relay,
            "the chain holds the request as the relay named it"
        ),
        Proven::Unproven(why) => tracing::info!(
            target: TARGET,
            event = "egress_request_unproven",
            id,
            %relay,
            %why,
            "no close proved the request the relay named"
        ),
        Proven::Forged => {
            called.call.abort();
            tracing::warn!(
                target: TARGET,
                event = "egress_request_forged",
                id,
                %relay,
                "the chain holds another request under the id the relay named, or binds \
                 egress to another program: the call is stopped and the relay is not used again"
            );
            let _ = forged.unbounded_send(called.relay.clone());
        }
    }
}

#[cfg(test)]
mod tests;
