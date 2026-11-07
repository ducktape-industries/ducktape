//! A halo node's own reading of its egress: each block it reads through its network's API what egress
//! assigned its key, with each request's body and expiry, and submits the frames its session signs,
//! as the one stream the session reads, so no member keeps egress state for it.
use std::collections::{BTreeSet, HashMap};

use crate::{Error, Result};
use abi::chain::{Layer, Preconfirm, RECENT, Tip};
use abi::role::egress::{Query, Reply, RequestRow};
use abi::role::{self, scheduler, validators};
use abi::{BlobId, ProgramId, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use chain_frame::frame::Frame;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use egress_lane::{ToBox, ToNode, Verdict, frame_message_most, read, with_causes, write};
use futures::StreamExt as _;
use node_client::Client;
use node_client::wire::{Status, Submitted};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex;
use tokio::task::{AbortHandle, JoinSet};

use crate::egress::TARGET;

struct Reading {
    role: ProgramId,
    tip: Tip,
    assigned: Vec<RequestRow>,
    serving: Vec<String>,
    member: bool,
}

struct Asking<'a> {
    client: &'a Client,
    key: &'a PrivateKey,
    status: Status,
}

impl Asking<'_> {
    async fn ask<Q: BorshSerialize, R: BorshDeserialize>(
        &self,
        program: &ProgramId,
        query: &Q,
    ) -> Result<R> {
        let frame = Frame::sign_query(
            self.key,
            self.status.network.as_bytes(),
            self.status.anchor(),
            program,
            abi::encode(query),
        )
        .encode();
        let answer = self.client.query(Layer::Confirmed, frame).await?;
        abi::decode(&answer).map_err(|refusal| Error::Client(node_client::Error::Decode(refusal)))
    }

    async fn expiry_height(&self, id: scheduler::EntryId) -> Option<u64> {
        let scheduler = self.status.roles.bound(role::SCHEDULER).ok()?.clone();
        let answer: scheduler::Reply = self
            .ask(&scheduler, &scheduler::Query::Entry { id })
            .await
            .ok()?;
        match answer {
            scheduler::Reply::Entry(entry) => entry.map(|entry| entry.height),
            scheduler::Reply::Due { .. } => None,
        }
    }
}

fn corrupt(what: &str) -> Error {
    Error::Client(node_client::Error::Decode(abi::Refusal::new(
        reason::PROTOCOL,
        format!("the {what} answered with another reply"),
    )))
}

async fn read_for(asking: &Asking<'_>) -> Result<Option<Reading>> {
    let Ok(role) = asking.status.roles.bound(role::EGRESS).cloned() else {
        return Ok(None);
    };
    let key = asking.key.public_key().as_ref().to_vec();
    let Reply::Requests(assigned) = asking
        .ask(&role, &Query::Assigned { key: key.clone() })
        .await?
    else {
        return Err(corrupt("egress program's request listing"));
    };
    let Reply::Node(row) = asking.ask(&role, &Query::Node { key: key.clone() }).await? else {
        return Err(corrupt("egress program's node row"));
    };
    let valset = asking
        .status
        .roles
        .bound(role::VALIDATORS)
        .cloned()
        .map_err(node_client::Error::Refused)?;
    let validators::Reply::Members(members) =
        asking.ask(&valset, &validators::Query::Members).await?
    else {
        return Err(corrupt("validators program's members"));
    };
    let member = members.iter().any(|member| member.key == key);
    let mut serving = row.map(|row| row.services).unwrap_or_default();
    serving.sort();
    Ok(Some(Reading {
        role,
        tip: asking.status.anchor(),
        assigned,
        serving,
        member,
    }))
}

async fn sought(client: Client, parts: Vec<BlobId>) -> std::result::Result<Vec<u8>, String> {
    let found = client
        .blobs(&parts)
        .await
        .map_err(|error| format!("the halo node could not read the request's body: {error}"))?;
    body_of(&parts, found)
}

fn body_of(parts: &[BlobId], found: Vec<Option<Vec<u8>>>) -> std::result::Result<Vec<u8>, String> {
    let missing = parts.iter().zip(&found).find(|(_, held)| held.is_none());
    if let Some((part, _)) = missing {
        return Err(format!(
            "the network does not hold part {part:?} of the request's body yet"
        ));
    }
    super::vouched::joined(parts, found)
}

struct Bodies {
    bodied: BTreeSet<u64>,
    fetching: HashMap<u64, AbortHandle>,
    fetches: JoinSet<(u64, std::result::Result<Vec<u8>, String>)>,
}

impl Bodies {
    fn follow(&mut self, client: &Client, assigned: &[RequestRow]) {
        let open: BTreeSet<u64> = assigned.iter().map(|row| row.id).collect();
        self.bodied.retain(|id| open.contains(id));
        self.fetching.retain(|id, fetch| {
            let kept = open.contains(id);
            if !kept {
                fetch.abort();
            }
            kept
        });
        for row in assigned {
            let asked = self.bodied.contains(&row.id) || self.fetching.contains_key(&row.id);
            if asked {
                continue;
            }
            let (id, client, parts) = (row.id, client.clone(), row.request.parts().to_vec());
            let fetch = self
                .fetches
                .spawn(async move { (id, sought(client, parts).await) });
            self.fetching.insert(id, fetch);
        }
    }
}

async fn told(asking: &Asking<'_>, bodies: &mut Bodies) -> Option<ToBox> {
    let reading = match read_for(asking).await {
        Ok(Some(reading)) => reading,
        Ok(None) => return Some(ToBox::Unbound),
        Err(error) => {
            tracing::debug!(
                target: TARGET,
                event = "egress_lane_unread",
                reason = "egress_query_failed",
                %error,
                "the halo node could not read the egress program for itself"
            );
            return None;
        }
    };
    bodies.follow(asking.client, &reading.assigned);
    let open: Vec<u64> = reading.assigned.iter().map(|row| row.id).collect();
    let assigned: Vec<RequestRow> = reading
        .assigned
        .into_iter()
        .filter(|row| bodies.bodied.contains(&row.id))
        .collect();
    let mut expiries = Vec::new();
    for row in &assigned {
        if let Some(height) = asking.expiry_height(row.expiry).await {
            expiries.push((row.id, height));
        }
    }
    Some(ToBox::Read {
        tip: reading.tip,
        role: reading.role,
        assigned,
        open,
        expiries,
        serving: reading.serving,
        member: reading.member,
    })
}

async fn push<W: AsyncWrite + Unpin>(
    client: &Client,
    key: &PrivateKey,
    writer: &Mutex<W>,
) -> std::io::Error {
    let mut blocks = match client.changes(RECENT).await {
        Ok(blocks) => blocks,
        Err(error) => return std::io::Error::other(error.to_string()),
    };
    let mut bodies = Bodies {
        bodied: BTreeSet::new(),
        fetching: HashMap::new(),
        fetches: JoinSet::new(),
    };
    let mut hello = true;
    loop {
        let status = match client.status().await {
            Ok(status) => status,
            Err(error) => return std::io::Error::other(error.to_string()),
        };
        if hello {
            let said = ToBox::Hello {
                network: status.network.clone(),
                block_time_ms: status.block_time_ms,
            };
            if let Err(error) = write(&mut *writer.lock().await, &said).await {
                return error;
            }
            hello = false;
        }
        let asking = Asking {
            client,
            key,
            status,
        };
        let written = match told(&asking, &mut bodies).await {
            Some(message) => write(&mut *writer.lock().await, &message).await,
            None => Ok(()),
        };
        if let Err(error) = written {
            return error;
        }
        tokio::select! {
            block = blocks.next() => {
                let ended = !matches!(block, Some(Ok(_)));
                if ended {
                    return std::io::Error::other("the network's block changes ended");
                }
            }
            Some(done) = bodies.fetches.join_next() => {
                let mut done = Some(done);
                while let Some(fetched) = done {
                    if let Ok((id, body)) = fetched {
                        let still_open = bodies.fetching.remove(&id).is_some();
                        if still_open {
                            bodies.bodied.insert(id);
                            let message = ToBox::Body { id, body };
                            if let Err(error) = write(&mut *writer.lock().await, &message).await {
                                return error;
                            }
                        }
                    }
                    done = bodies.fetches.try_join_next();
                }
            }
        }
    }
}

fn verdict(submitted: node_client::Result<Submitted>) -> Verdict {
    match submitted {
        Ok(_) => Verdict::Pending,
        Err(node_client::Error::Refused(refusal)) => match refusal.reason.as_str() {
            reason::ANCHOR => Verdict::Stale,
            reason::DUPLICATE => Verdict::Carried,
            _ => Verdict::Refused(refusal),
        },
        Err(error) => {
            tracing::debug!(
                target: TARGET,
                event = "egress_unsubmitted",
                reason = "node_failed",
                %error,
                "the halo node's frame did not reach the network; it is sent again next block"
            );
            Verdict::Untaken
        }
    }
}

async fn take<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    client: &Client,
    mut reader: R,
    writer: &Mutex<W>,
) -> std::io::Error {
    let most = match frame_message_most() {
        Ok(most) => most,
        Err(error) => return error,
    };
    loop {
        let ToNode::Frame { tag, frame } = match read(&mut reader, most).await {
            Ok(message) => message,
            Err(error) => return error,
        };
        let verdict = verdict(client.submit(frame, Preconfirm::Off).await);
        if let Err(error) = write(&mut *writer.lock().await, &ToBox::Taken { tag, verdict }).await {
            return error;
        }
    }
}

pub(crate) async fn serve<S: AsyncRead + AsyncWrite + Send>(
    client: Client,
    key: PrivateKey,
    stream: S,
) {
    let (reader, writer) = tokio::io::split(stream);
    let writer = Mutex::new(writer);
    let error = tokio::select! {
        error = push(&client, &key, &writer) => error,
        error = take(&client, reader, &writer) => error,
    };
    tracing::debug!(
        target: TARGET,
        event = "egress_own_reading_ended",
        error = %with_causes(&error),
        "the halo node's reading of its own egress ended; the round starts it again"
    );
}

#[cfg(test)]
mod tests;
