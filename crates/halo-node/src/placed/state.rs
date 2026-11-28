//! What a halo follows of the chain for itself: the network's roles, held once proven when it
//! verifies, and its own placements under the halo program, whose every move it is told so it
//! reconciles then; a node that serves no follow, or roles that do not read, end the halo.
use std::sync::Arc;

use abi::Roles;
use abi::role::halo::{CODES, SLOTS};
use futures::StreamExt as _;
use node_client::wire::{Pushed, capabilities};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use super::TARGET;
use super::run::Served;
use crate::Patience;
use crate::mesh::vouched::{keyed, proven_roles};

#[cfg(test)]
mod tests;

const ROLES: &[u8] = b"roles";

type Entries = Vec<(Vec<u8>, Vec<u8>)>;

struct Following {
    halo: String,
    task: AbortHandle,
}

impl Drop for Following {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) async fn followed(
    served: Arc<Served>,
    me: Vec<u8>,
    moved: mpsc::UnboundedSender<u64>,
) -> String {
    let named = match served.client.capabilities().await {
        Ok(named) => named,
        Err(error) => return format!("the node named no capabilities: {error}"),
    };
    let serves_follow = named.iter().any(|name| name == capabilities::FOLLOW);
    if !serves_follow {
        return "the node serves no follow, so nothing tells the halo of its state".to_owned();
    }
    let (ended, mut unfollowed) = mpsc::unbounded_channel::<String>();
    let mut heads = served.newest.subscribe();
    let mut placements: Option<Following> = None;
    let mut owed: Option<Roles> = None;
    loop {
        let client = served.client.clone().patient();
        let mut stream = match client.follow(light::NETWORK, &[ROLES.to_vec()]).await {
            Ok(stream) => stream,
            Err(error) => return format!("the node refused to follow the roles: {error}"),
        };
        let mut seed = Vec::new();
        loop {
            tokio::select! {
                pushed = stream.next() => {
                    let Some(Ok(pushed)) = pushed else {
                        break;
                    };
                    match roles_told(pushed, &mut seed) {
                        Ok(Some(roles)) => owed = Some(roles),
                        Ok(None) => continue,
                        Err(why) => return why,
                    }
                }
                why = unfollowed.recv() => {
                    return why.unwrap_or_else(|| "the placements follow ended".to_owned());
                }
                changed = heads.changed(), if owed.is_some() => {
                    if changed.is_err() {
                        return "the halo stopped hearing heads".to_owned();
                    }
                }
            }
            let Some(told) = owed.take() else {
                continue;
            };
            let proven = match served.light.verifies() {
                true => Some(proven_roles(&served.light, Patience::Fails).await),
                false => None,
            };
            if !held(&told, proven.as_ref()) {
                owed = Some(told);
                continue;
            }
            let halo = told.get(abi::role::HALO).cloned();
            served.roles.send_replace(Some(told));
            placements = following(&served, &me, &moved, &ended, placements, halo);
        }
    }
}

fn held(told: &Roles, proven: Option<&Result<Roles, String>>) -> bool {
    match proven {
        None => true,
        Some(Ok(proven)) => proven == told,
        Some(Err(why)) => {
            tracing::info!(
                target: TARGET,
                event = "roles_unproven",
                %why,
                "the roles the node told are not proven yet; the halo holds the ones it had and proves again on the next head"
            );
            false
        }
    }
}

fn roles_told(pushed: Pushed, seed: &mut Entries) -> Result<Option<Roles>, String> {
    let value = match pushed {
        Pushed::Seed { entries, .. } => {
            seed.extend(entries);
            None
        }
        Pushed::Seeded { .. } => (std::mem::take(seed).into_iter())
            .find(|(key, _)| key == ROLES)
            .map(|(_, value)| value),
        Pushed::Block { writes, .. } => (writes.into_iter())
            .find(|(key, _)| key == ROLES)
            .and_then(|(_, value)| value),
        Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    };
    let Some(value) = value else {
        return Ok(None);
    };
    let roles = abi::decode(&value)
        .map_err(|refusal| format!("the network's roles do not read: {}", refusal.sentence))?;
    Ok(Some(roles))
}

fn following(
    served: &Arc<Served>,
    me: &[u8],
    moved: &mpsc::UnboundedSender<u64>,
    ended: &mpsc::UnboundedSender<String>,
    held: Option<Following>,
    halo: Option<String>,
) -> Option<Following> {
    let same = held.as_ref().map(|following| &following.halo) == halo.as_ref();
    if same {
        return held;
    }
    drop(held);
    let halo = halo?;
    let prefixes = vec![keyed(SLOTS.as_bytes(), me), CODES.as_bytes().to_vec()];
    let placed = placed(served.clone(), halo.clone(), prefixes, moved.clone());
    let ended = ended.clone();
    let task = tokio::spawn(async move {
        let why = placed.await;
        let _ = ended.send(why);
    });
    Some(Following {
        halo,
        task: task.abort_handle(),
    })
}

async fn placed(
    served: Arc<Served>,
    halo: String,
    prefixes: Vec<Vec<u8>>,
    moved: mpsc::UnboundedSender<u64>,
) -> String {
    loop {
        let client = served.client.clone().patient();
        let mut stream = match client.follow(&halo, &prefixes).await {
            Ok(stream) => stream,
            Err(error) => {
                return format!("the node refused to follow {halo}'s placements: {error}");
            }
        };
        while let Some(Ok(pushed)) = stream.next().await {
            let Some(height) = moved_at(&pushed) else {
                continue;
            };
            if moved.send(height).is_err() {
                return "the halo stopped hearing its placements".to_owned();
            }
        }
    }
}

fn moved_at(pushed: &Pushed) -> Option<u64> {
    match pushed {
        Pushed::Seeded { height } => Some(*height),
        Pushed::Block { height, writes, .. } => (!writes.is_empty()).then_some(*height),
        Pushed::Seed { .. } | Pushed::Answer { .. } | Pushed::Flushed { .. } => None,
    }
}
