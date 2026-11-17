//! What this halo runs: the program code its owner placed on it, read on each head and each row
//! read through the light node, one run per event, each served only what its placement grants.
mod compute;

pub use compute::wrap::confine;
mod http;
mod lane;
mod process;
mod run;
mod secrets;
mod workdir;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::AccountNumber;
use abi::chain::Layer;
use abi::role::halo::{
    Capability, Event, MAX_PAGE, Node, Op, PLACED, Placement, PlacementId, Query, Reply,
};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use node_client::Client;
use node_client::wire::Head;
use runtime::{Limits, Runtime};
use tokio::sync::watch;

use crate::mesh::vouched::{joined, keyed, proven_role};
use crate::{Error, LightNode, Patience, Result, Seek, Sought};
use lane::Lanes;
use run::{Placed, Served};

pub(crate) const TARGET: &str = "ducktape::placed";
const FOLDERS: &str = "placed";
const LOGS: &str = "process-logs";

pub(crate) struct NodeApi {
    pub(crate) client: Client,
    pub(crate) reachable_base: String,
}

pub(crate) struct Host {
    served: Arc<Served>,
    me: Vec<u8>,
    owner: AccountNumber,
    registration: Registration,
    home: PathBuf,
    running: BTreeMap<String, Arc<Placed>>,
    handing: BTreeMap<String, u64>,
    listed: tokio::sync::watch::Sender<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Registration {
    Unread,
    Held,
}

#[derive(Debug, PartialEq, Eq)]
enum Listing {
    Owned,
    Asked,
    Unasked,
}

fn listing(node: Option<&Node>, owner: AccountNumber) -> Listing {
    let owned = node.is_some_and(|node| node.owner == Some(owner));
    let asked = node.is_some_and(|node| node.asks == Some(owner));
    match (owned, asked) {
        (true, _) => Listing::Owned,
        (false, true) => Listing::Asked,
        (false, false) => Listing::Unasked,
    }
}

pub(crate) async fn hosted(host: Option<Host>) -> Result<()> {
    let Some(host) = host else {
        tracing::warn!(
            target: TARGET,
            event = "placements_unrun",
            "this halo runs no light node, so it runs no placement: a placement is run only as the chain proves it"
        );
        return std::future::pending().await;
    };
    host.run().await
}

impl Host {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        api: NodeApi,
        light: Arc<LightNode>,
        key: PrivateKey,
        network: String,
        owner: AccountNumber,
        home: PathBuf,
        halo: &halo::Halo,
        evicts: bool,
        listed: tokio::sync::watch::Sender<bool>,
    ) -> Host {
        let me = key.public_key().as_ref().to_vec();
        let served = Served {
            client: api.client,
            reachable_base: api.reachable_base,
            key,
            network,
            runtime: Runtime::new(Limits {
                fuel: None,
                memory_bytes: None,
            }),
            processes: process::Processes::new(evicts),
            logs: home.join(LOGS),
            plane: halo.plane().clone(),
            peer: lane::peer_through(halo.peering()),
            light,
            newest: tokio::sync::watch::channel(None).0,
        };
        Host {
            served: Arc::new(served),
            me,
            owner,
            registration: Registration::Unread,
            home,
            running: BTreeMap::new(),
            handing: BTreeMap::new(),
            listed,
        }
    }

    pub(crate) async fn run(mut self) -> Result<()> {
        let served = self.served.clone();
        let mut newest = served.newest.subscribe();
        tokio::select! {
            ended = follow(|| served.client.heads(), &served.newest) => ended,
            ended = self.track(&mut newest) => ended,
        }
    }

    async fn track(&mut self, newest: &mut watch::Receiver<Option<Head>>) -> Result<()> {
        while newest.changed().await.is_ok() {
            let Some(head) = *newest.borrow_and_update() else {
                continue;
            };
            if let Err(why) = self.register().await {
                tracing::warn!(
                    target: TARGET,
                    event = "halo_unregistered",
                    height = head.height,
                    %why,
                    "the halo could not list itself under its owner; it tries again on the next head"
                );
            }
            if let Err(why) = self.reconcile(&head).await {
                tracing::info!(
                    target: TARGET,
                    event = "placements_unread",
                    height = head.height,
                    %why,
                    "the halo could not read what is placed on it; it keeps running what it had"
                );
            }
            for placed in self.running.values() {
                placed.reconcile_lanes();
                if let Some(event) = placed.hand(head.height) {
                    run::spawn(&self.served, placed, event, head);
                }
            }
        }
        Err(Error::Client(node_client::Error::Closed))
    }

    async fn register(&mut self) -> std::result::Result<(), String> {
        if self.registration == Registration::Held {
            return Ok(());
        }
        let halo = self.halo().await?;
        let asked = abi::encode(&Query::Node {
            key: self.me.clone(),
        });
        let answer = self
            .served
            .client
            .ask(Layer::Confirmed, &halo, asked)
            .await
            .map_err(|error| error.to_string())?;
        let Reply::Node(node) = abi::decode(&answer).map_err(|refusal| refusal.sentence)? else {
            return Err("halo answered Node with something else".to_owned());
        };
        match listing(node.as_ref(), self.owner) {
            Listing::Owned => {
                self.registration = Registration::Held;
                self.listed.send_replace(true);
            }
            Listing::Asked => {
                self.listed.send_replace(true);
            }
            Listing::Unasked => {
                let op = abi::encode(&Op::Register { owner: self.owner });
                self.served
                    .submit(&halo, op)
                    .await
                    .map_err(|refusal| refusal.sentence)?;
            }
        }
        Ok(())
    }

    async fn reconcile(&mut self, head: &Head) -> std::result::Result<(), String> {
        let listed = self.listed().await?;
        self.running
            .retain(|program, _| listed.contains_key(program));
        self.handing
            .retain(|program, _| listed.contains_key(program));
        for (program, placement) in listed {
            let held =
                (self.running.get(&program)).map(|placed| (&placed.placement, placed.handed()));
            let handing = self.handing.get(&program).copied();
            let Some((loaded, first)) = taking_over(held, handing, &placement, head.height) else {
                continue;
            };
            let id = placement.id;
            self.running.remove(&program);
            let (placed, arrivals) = match self.load(placement, loaded).await {
                Ok((placed, arrivals)) => (Arc::new(placed), arrivals),
                Err(why) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "placement_unloaded",
                        id,
                        %why,
                        "the halo could not load a placement; it tries again on the next head"
                    );
                    if first.is_none() {
                        self.handing.insert(program, loaded);
                    }
                    continue;
                }
            };
            if let Some(arrivals) = arrivals {
                run::serve_lanes(&self.served, &placed, arrivals);
            }
            if let Some(first) = first {
                run::spawn(&self.served, &placed, first, *head);
            }
            self.handing.remove(&program);
            self.running.insert(program, placed);
        }
        Ok(())
    }

    async fn listed(&self) -> std::result::Result<BTreeMap<String, Placement>, String> {
        let halo = self.halo().await?;
        let mut listed = BTreeMap::new();
        let mut after = None;
        loop {
            let asked = abi::encode(&Query::Placements {
                node: self.me.clone(),
                after,
                limit: Some(MAX_PAGE),
            });
            let answer = self
                .served
                .client
                .ask(Layer::Confirmed, &halo, asked)
                .await
                .map_err(|error| error.to_string())?;
            let Reply::Placements {
                placements, next, ..
            } = abi::decode(&answer).map_err(|refusal| refusal.sentence)?
            else {
                return Err("halo answered Placements with something else".to_owned());
            };
            let placed = |placement: &Placement| {
                let key = placed_key(&placement.node, placement.id);
                (key, abi::encode(placement))
            };
            for placement in proven(&self.served.light, &halo, placements, placed).await? {
                listed.insert(placement.program.clone(), placement);
            }
            match next {
                Some(next) => after = Some(next),
                None => return Ok(listed),
            }
        }
    }

    async fn halo(&self) -> std::result::Result<String, String> {
        proven_role(&self.served.light, abi::role::HALO, Patience::Fails).await
    }

    async fn load(
        &self,
        placement: Placement,
        loaded: u64,
    ) -> std::result::Result<(Placed, Option<tokio::sync::mpsc::Receiver<Event>>), String> {
        let framed = self
            .served
            .client
            .blobs(&[placement.code])
            .await
            .map_err(|error| error.to_string())?;
        let module = joined(&[placement.code], framed)?;
        let code = self
            .served
            .runtime
            .load(&module)
            .map_err(|fault| fault.to_string())?;
        let folder = folder(&self.home, &placement.program, placement.folder.as_deref());
        std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
        let granted_lanes = placement.grants.contains(&Capability::Lane);
        let (lanes, arrivals) = match granted_lanes {
            true => {
                let (lanes, arrivals) = Lanes::bind(
                    self.served.plane.clone(),
                    self.served.peer.clone(),
                    &placement.program,
                );
                (Some(lanes), Some(arrivals))
            }
            false => (None, None),
        };
        Ok((
            Placed::new(placement, code, folder, loaded, lanes),
            arrivals,
        ))
    }
}

fn taking_over(
    held: Option<(&Placement, u64)>,
    handing: Option<u64>,
    listed: &Placement,
    height: u64,
) -> Option<(u64, Option<Event>)> {
    match (held, handing) {
        (Some((running, _)), _) if running == listed => None,
        (Some((_, handed)), _) | (None, Some(handed)) => Some((handed, None)),
        (None, None) => Some((height, Some(Event::Placed { id: listed.id }))),
    }
}

struct Dropped {
    heard: bool,
    why: node_client::Error,
}

async fn follow<S, F>(subscribe: impl Fn() -> F, newest: &watch::Sender<Option<Head>>) -> Result<()>
where
    F: std::future::Future<Output = node_client::Result<S>>,
    S: futures::Stream<Item = node_client::Result<Head>> + Unpin,
{
    let mut drops: u64 = 0;
    loop {
        let dropped = heard(subscribe().await, newest).await;
        drops += 1;
        if drops.is_power_of_two() {
            tracing::info!(
                target: TARGET,
                event = "halo_heads_dropped",
                attempts = drops,
                why = %dropped.why,
                "the halo's head stream from its node ended; it subscribes again and keeps its placements running"
            );
        }
        let unheard = !dropped.heard;
        if unheard {
            tokio::time::sleep(halo::quic::IDLE).await;
        }
    }
}

async fn heard<S>(
    subscribed: node_client::Result<S>,
    newest: &watch::Sender<Option<Head>>,
) -> Dropped
where
    S: futures::Stream<Item = node_client::Result<Head>> + Unpin,
{
    let mut heads = match subscribed {
        Ok(heads) => heads,
        Err(why) => return Dropped { heard: false, why },
    };
    let mut heard = false;
    while let Some(head) = heads.next().await {
        match head {
            Ok(head) => {
                newest.send_replace(Some(head));
                heard = true;
            }
            Err(why) => return Dropped { heard, why },
        }
    }
    Dropped {
        heard,
        why: node_client::Error::Closed,
    }
}

pub(crate) async fn proven<T>(
    light: &LightNode,
    program: &str,
    rows: Vec<T>,
    told: impl Fn(&T) -> (Vec<u8>, Vec<u8>),
) -> std::result::Result<Vec<T>, String> {
    if !light.verifies() {
        return Ok(rows);
    }
    let told: Vec<(Vec<u8>, Vec<u8>)> = rows.iter().map(&told).collect();
    let sought: Vec<Seek> = (told.iter())
        .map(|(key, _)| Seek {
            key: key.clone(),
            value: None,
        })
        .collect();
    let found = light.seek(program, &sought, 0, Patience::Fails).await?;
    let proven = rows
        .into_iter()
        .zip(told.iter().zip(found))
        .filter_map(
            |(row, ((key, bytes), found))| match current(&found, bytes) {
                true => Some(row),
                false => {
                    tracing::warn!(
                        target: TARGET,
                        event = "row_unproven",
                        program,
                        key = %abi::hex(key),
                        "a relay told this halo of a row the chain does not hold as told"
                    );
                    None
                }
            },
        )
        .collect();
    Ok(proven)
}

fn current(found: &Sought, told: &[u8]) -> bool {
    matches!(found, Sought::Written(value) if value == told)
}

pub(crate) fn folder(home: &Path, program: &str, named: Option<&str>) -> PathBuf {
    match named {
        Some(folder) => PathBuf::from(folder),
        None => home.join(FOLDERS).join(program),
    }
}

fn placed_key(node: &[u8], id: PlacementId) -> Vec<u8> {
    let mut key = keyed(PLACED, node);
    key.extend_from_slice(&id.to_be_bytes());
    key
}

#[cfg(test)]
mod current_tests {
    use super::*;

    #[test]
    fn a_row_is_proven_only_as_the_chain_holds_it_now() {
        let now = Sought::Written(b"placed v2".to_vec());
        assert!(current(&now, b"placed v2"));
        assert!(!current(&now, b"placed v1"));
        assert!(!current(&now, b"placed"));
        assert!(!current(&Sought::Missing, b"placed v2"));
    }
}
