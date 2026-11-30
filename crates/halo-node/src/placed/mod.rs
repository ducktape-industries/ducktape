//! What this halo runs: each slot the network placed on it with its program's approved code, read
//! when either moves and again on each head until every row is proven and loaded, one run per event.
mod compute;
mod follow;
mod state;

pub use compute::wrap::confine;
mod http;
mod lane;
mod process;
mod query;
mod resident;
mod run;
mod secrets;
mod workdir;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::AccountNumber;
use abi::carrier::{
    self,
    halo::{Listed, Running},
};
use abi::chain::Layer;
use abi::role::halo::{
    CODES, Capability, Event, LISTENING, MAX_PAGE, Placement, PlacementId, Port, SLOTS,
};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use node_client::Client;
use node_client::wire::Head;
use runtime::{Limits, Runtime};
use tokio::sync::{mpsc, watch};

use crate::mesh::vouched::{joined, keyed};
use crate::{Error, LightNode, Patience, Result, Seek, Sought};
use lane::Lanes;
use run::{Handing, Placed, Served};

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
    gone: mpsc::UnboundedReceiver<resident::Gone>,
    listed: tokio::sync::watch::Sender<bool>,
    reconciled: Reconciled,
    accepts: Vec<Capability>,
    description: Description,
}

enum Woke {
    Head(Option<Head>),
    Placements,
    Gone(resident::Gone),
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reconciled {
    Owed,
    Current,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Registration {
    Unread,
    Held,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Description {
    Owed,
    Told,
    Refused,
}

#[derive(Debug, PartialEq, Eq)]
enum Listing {
    Owned,
    Asked,
    Unasked,
}

fn listing(node: Option<&Listed>, owner: AccountNumber) -> Listing {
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
        accepts: Vec<Capability>,
    ) -> Host {
        let me = key.public_key().as_ref().to_vec();
        let (told_gone, gone) = mpsc::unbounded_channel();
        let served = Served {
            client: api.client.clone(),
            reachable_base: api.reachable_base,
            key,
            network,
            runtime: Runtime::with_trap_frames(Limits {
                fuel: None,
                memory_bytes: None,
            }),
            processes: process::Processes::new(
                compute::cgroup::Eviction::opened(evicts),
                api.client,
            ),
            logs: home.join(LOGS),
            plane: halo.plane().clone(),
            peer: lane::peer_through(halo.peering()),
            light,
            newest: tokio::sync::watch::channel(None).0,
            roles: tokio::sync::watch::channel(None).0,
            gone: told_gone,
            compiled: Default::default(),
        };
        Host {
            served: Arc::new(served),
            me,
            owner,
            registration: Registration::Unread,
            home,
            running: BTreeMap::new(),
            gone,
            listed,
            reconciled: Reconciled::Owed,
            accepts,
            description: Description::Owed,
        }
    }

    pub(crate) async fn run(mut self) -> Result<()> {
        let served = self.served.clone();
        let mut newest = served.newest.subscribe();
        let (moved, mut placements) = mpsc::unbounded_channel();
        let state = state::followed(served.clone(), self.me.clone(), moved);
        tokio::select! {
            ended = follow(|| served.client.heads(), &served.newest) => ended,
            why = state => Err(Error::Setup(why)),
            ended = self.track(&mut newest, &mut placements) => ended,
        }
    }

    async fn track(
        &mut self,
        newest: &mut watch::Receiver<Option<Head>>,
        placements: &mut mpsc::UnboundedReceiver<u64>,
    ) -> Result<()> {
        loop {
            match woke(newest, &mut self.gone, placements).await {
                Woke::Head(head) => self.headed(head).await,
                Woke::Placements => self.moved().await,
                Woke::Gone(gone) => self.unplace(gone),
                Woke::Closed => return Err(Error::Client(node_client::Error::Closed)),
            }
        }
    }

    async fn moved(&mut self) {
        self.reconciled = Reconciled::Owed;
        let head = *self.served.newest.borrow();
        let Some(head) = head else {
            return;
        };
        self.reconciliation(&head).await;
    }

    async fn reconciliation(&mut self, head: &Head) {
        match self.reconcile(head).await {
            Ok(reconciled) => self.reconciled = reconciled,
            Err(why) => {
                self.reconciled = Reconciled::Owed;
                tracing::info!(
                    target: TARGET,
                    event = "placements_unread",
                    height = head.height,
                    %why,
                    "the halo could not read what is placed on it; it keeps running what it had and reads again on the next head"
                );
            }
        }
    }

    async fn headed(&mut self, head: Option<Head>) {
        let Some(head) = head else {
            return;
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
        let describes =
            self.registration == Registration::Held && self.description == Description::Owed;
        if describes {
            self.describe().await;
        }
        if self.reconciled == Reconciled::Owed {
            self.reconciliation(&head).await;
        }
        for placed in self.running.values() {
            placed.reconcile_lanes();
            if let Some(event) = placed.hand(head.height) {
                run::spawn(&self.served, placed, event, head);
            }
        }
    }

    fn unplace(&self, gone: resident::Gone) {
        tracing::warn!(
            target: TARGET,
            event = "resident_gone",
            id = gone.placement,
            why = %gone.why,
            "a resident ended, so the halo takes its placement away"
        );
        let served = self.served.clone();
        tokio::spawn(async move {
            if let Err(why) = unplaced(&served, gone.placement).await {
                tracing::warn!(
                    target: TARGET,
                    event = "resident_unplace_unsent",
                    id = gone.placement,
                    %why,
                    "the halo could not take away the placement whose resident ended"
                );
            }
        });
    }

    async fn register(&mut self) -> std::result::Result<(), String> {
        if self.registration == Registration::Held {
            return Ok(());
        }
        let asked = abi::encode(&carrier::Read::Halo(carrier::halo::Read::Node {
            key: self.me.clone(),
        }));
        let answer = self
            .served
            .client
            .ask(Layer::Confirmed, carrier::PROGRAM, asked)
            .await
            .map_err(|error| error.to_string())?;
        let carrier::Answer::Halo(carrier::halo::Answer::Node(node)) =
            abi::decode(&answer).map_err(|refusal| refusal.sentence)?
        else {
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
                let register = carrier::halo::Act::Register { owner: self.owner };
                let op = abi::encode(&carrier::Act::Halo(register));
                self.served
                    .submit(carrier::PROGRAM, op)
                    .await
                    .map_err(|refusal| refusal.sentence)?;
            }
        }
        Ok(())
    }

    async fn describe(&mut self) {
        let describe = carrier::halo::Act::Describe {
            accepts: self.accepts.clone(),
        };
        let op = abi::encode(&carrier::Act::Halo(describe));
        match self.served.land(carrier::PROGRAM, op).await {
            Ok(_) => self.description = Description::Told,
            Err(refusal) => {
                tracing::warn!(
                    target: TARGET,
                    event = "halo_undescribed",
                    why = %refusal.sentence,
                    "the chain refused the grants this computer accepts; the halo tells them again when it starts"
                );
                self.description = Description::Refused;
            }
        }
    }

    async fn reconcile(&mut self, head: &Head) -> std::result::Result<Reconciled, String> {
        let (listed, proven) = self.listed(head.height).await?;
        let mut unloaded = false;
        let unlisted: Vec<String> = (self.running.keys())
            .filter(|program| proven == Reconciled::Current && !listed.contains_key(*program))
            .cloned()
            .collect();
        for program in unlisted {
            if let Some(placed) = self.running.remove(&program) {
                placed.end().await;
            }
        }
        for (program, placement) in listed {
            let missing = unaccepted(&self.accepts, &placement);
            if !missing.is_empty() {
                if let Some(refused) = self.running.remove(&program) {
                    refused.end().await;
                }
                let missing: Vec<&str> = missing.into_iter().map(Capability::as_str).collect();
                tracing::warn!(
                    target: TARGET,
                    event = "placement_unaccepted",
                    id = placement.id,
                    ?missing,
                    "a slot's code needs grants this computer does not accept, so the halo does not run it"
                );
                continue;
            }
            let held = (self.running.get(&program)).map(|placed| &placed.placement);
            let Some((handing, first)) = taking_over(held, &placement, head.height) else {
                continue;
            };
            let id = placement.id;
            if let Some(replaced) = self.running.remove(&program) {
                replaced.end().await;
            }
            let (placed, arrivals) = match self.load(placement, handing).await {
                Ok((placed, arrivals)) => (Arc::new(placed), arrivals),
                Err(why) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "placement_unloaded",
                        id,
                        %why,
                        "the halo could not load a placement; it tries again on the next head"
                    );
                    unloaded = true;
                    continue;
                }
            };
            if let Some(arrivals) = arrivals {
                run::serve_lanes(&self.served, &placed, arrivals);
            }
            run::spawn(&self.served, &placed, first, *head);
            self.running.insert(program, placed);
        }
        let running: BTreeSet<PlacementId> = (self.running.values())
            .map(|placed| placed.placement.id)
            .collect();
        self.served.processes.let_go(&running);
        Ok(settled(proven, unloaded))
    }

    async fn listening(&self, id: PlacementId) -> std::result::Result<Vec<Port>, String> {
        let halo = self.halo().await?;
        let sought = [Seek {
            key: listening_key(id),
            value: None,
        }];
        let found = (self.served.light)
            .seek(&halo, &sought, 0, Patience::Fails)
            .await?;
        ports_of(found.into_iter().next())
    }

    async fn listed(
        &self,
        height: u64,
    ) -> std::result::Result<(BTreeMap<String, Placement>, Reconciled), String> {
        let halo = self.halo().await?;
        let mut listed = BTreeMap::new();
        let mut reconciled = Reconciled::Current;
        let mut after = None;
        loop {
            let asked = abi::encode(&carrier::Read::Halo(carrier::halo::Read::Running {
                node: self.me.clone(),
                after,
                limit: Some(MAX_PAGE),
            }));
            let answer = self
                .served
                .client
                .ask(Layer::Confirmed, carrier::PROGRAM, asked)
                .await
                .map_err(|error| error.to_string())?;
            let carrier::Answer::Halo(carrier::halo::Answer::Running { running, next }) =
                abi::decode(&answer).map_err(|refusal| refusal.sentence)?
            else {
                return Err("halo answered Running with something else".to_owned());
            };
            let slotted = |running: &Running| {
                let slot = &running.slot;
                (slot_key(&slot.node, slot.id), abi::encode(slot))
            };
            let coded =
                |running: &Running| (code_key(&running.slot.program), abi::encode(&running.code));
            let told = running.len();
            let slots = proven(&self.served.light, &halo, running, slotted).await?;
            let proven = proven(&self.served.light, &halo, slots, coded).await?;
            if proven.len() < told {
                reconciled = Reconciled::Owed;
                tracing::info!(
                    target: TARGET,
                    event = "placements_unproven",
                    height,
                    "a placement listed on this halo is not proven yet; the halo keeps what it runs and reads again on the next head"
                );
            }
            for running in proven {
                let placement = running.slot.running(&running.code);
                listed.insert(placement.program.clone(), placement);
            }
            match next {
                Some(next) => after = Some(next),
                None => return Ok((listed, reconciled)),
            }
        }
    }

    async fn halo(&self) -> std::result::Result<String, String> {
        let roles = run::held_roles(&self.served).await?;
        let halo = roles.get(abi::role::HALO).cloned();
        halo.ok_or_else(|| "the network's roles bind no halo program".to_owned())
    }

    async fn load(
        &self,
        placement: Placement,
        handing: Arc<Handing>,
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
        let folder = folder(&self.home, &placement.program, placement.folder.as_deref())
            .map_err(|error| error.to_string())?;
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
        let listen = match placement.grants.contains(&Capability::Listen) {
            true => self.listening(placement.id).await?,
            false => Vec::new(),
        };
        Ok((
            Placed::new(placement, code, folder, handing, lanes, listen),
            arrivals,
        ))
    }
}

fn unaccepted(accepts: &[Capability], placement: &Placement) -> Vec<Capability> {
    (placement.grants.iter())
        .filter(|grant| !accepts.contains(grant))
        .copied()
        .collect()
}

fn settled(proven: Reconciled, unloaded: bool) -> Reconciled {
    match (proven, unloaded) {
        (Reconciled::Current, false) => Reconciled::Current,
        _ => Reconciled::Owed,
    }
}

fn taking_over(
    held: Option<&Placement>,
    listed: &Placement,
    height: u64,
) -> Option<(Arc<Handing>, Event)> {
    if held == Some(listed) {
        return None;
    }
    let first = Event::Placed { id: listed.id };
    Some((Arc::new(Handing::new(height)), first))
}

async fn woke(
    newest: &mut watch::Receiver<Option<Head>>,
    gone: &mut mpsc::UnboundedReceiver<resident::Gone>,
    placements: &mut mpsc::UnboundedReceiver<u64>,
) -> Woke {
    tokio::select! {
        changed = newest.changed() => match changed {
            Ok(()) => Woke::Head(*newest.borrow_and_update()),
            Err(_) => Woke::Closed,
        },
        moved = placements.recv() => match moved {
            Some(_) => Woke::Placements,
            None => Woke::Closed,
        },
        gone = gone.recv() => match gone {
            Some(gone) => Woke::Gone(gone),
            None => Woke::Closed,
        },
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

async fn unplaced(served: &Served, id: PlacementId) -> std::result::Result<(), String> {
    let op = abi::encode(&carrier::Act::Halo(carrier::halo::Act::Unplace { id }));
    (served.submit(carrier::PROGRAM, op).await).map_err(|refusal| refusal.sentence)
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

pub(crate) fn folder(home: &Path, program: &str, named: Option<&str>) -> std::io::Result<PathBuf> {
    std::path::absolute(home.join(FOLDERS).join(named.unwrap_or(program)))
}

fn listening_key(id: PlacementId) -> Vec<u8> {
    [LISTENING.as_bytes(), &id.to_be_bytes()].concat()
}

fn ports_of(found: Option<Sought>) -> std::result::Result<Vec<Port>, String> {
    match found {
        Some(Sought::Written(ports)) => abi::decode(&ports).map_err(|refusal| refusal.sentence),
        Some(Sought::Missing) | None => Ok(Vec::new()),
    }
}

fn slot_key(node: &[u8], id: PlacementId) -> Vec<u8> {
    let mut key = keyed(SLOTS.as_bytes(), node);
    key.extend_from_slice(&id.to_be_bytes());
    key
}

fn code_key(program: &str) -> Vec<u8> {
    keyed(CODES.as_bytes(), program.as_bytes())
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

    #[test]
    fn a_placement_without_a_listen_row_listens_on_no_port() {
        let port = Port {
            port: 443,
            proto: abi::role::halo::Proto::Tcp,
        };
        let written = Sought::Written(abi::encode(&vec![port]));
        assert_eq!(ports_of(Some(written)), Ok(vec![port]));
        assert_eq!(ports_of(Some(Sought::Missing)), Ok(Vec::new()));
        assert_eq!(ports_of(None), Ok(Vec::new()));
        assert!(ports_of(Some(Sought::Written(vec![1]))).is_err());
    }

    #[test]
    fn a_slots_folder_is_one_name_under_the_halos_own_root() {
        let home = Path::new("/var/halo");
        let named = folder(home, "exit", Some("vps1")).unwrap();
        assert_eq!(named, Path::new("/var/halo/placed/vps1"));
        let unnamed = folder(home, "exit", None).unwrap();
        assert_eq!(unnamed, Path::new("/var/halo/placed/exit"));
    }

    #[test]
    fn a_slot_and_its_code_are_proven_at_the_rows_the_halo_program_keeps() {
        let slot = slot_key(&[7, 0], 3);
        assert_eq!(
            slot,
            [b"s/".as_slice(), &[7, 0, 0xFF, 0, 0], &3u64.to_be_bytes()].concat()
        );
        assert_eq!(
            code_key("compute"),
            [b"c/".as_slice(), b"compute", &[0, 0]].concat()
        );
    }

    #[test]
    fn a_vote_that_changes_a_slots_code_takes_the_slot_over() {
        let slot = abi::role::halo::Slot {
            id: 3,
            node: vec![7],
            program: "compute".to_owned(),
            folder: None,
            by: 2,
            since: 9,
        };
        let code = |byte: u8| abi::role::halo::Code {
            code: abi::BlobId::Sha256([byte; 32]),
            len: 1,
            grants: vec![Capability::Process],
        };
        let held = slot.clone().running(&code(1));
        assert!(taking_over(Some(&held), &slot.clone().running(&code(1)), 5).is_none());
        assert!(taking_over(Some(&held), &slot.running(&code(2)), 5).is_some());
    }

    #[test]
    fn a_slot_whose_code_needs_a_grant_this_computer_does_not_accept_is_not_run() {
        let slot = abi::role::halo::Slot {
            id: 66,
            node: vec![7],
            program: "workspace".to_owned(),
            folder: None,
            by: 2,
            since: 9,
        };
        let code = abi::role::halo::Code {
            code: abi::BlobId::Sha256([1; 32]),
            len: 1,
            grants: vec![Capability::Process, Capability::Shell],
        };
        let placement = slot.running(&code);
        let all = [Capability::Process, Capability::Shell];
        assert!(unaccepted(&all, &placement).is_empty());
        assert_eq!(
            unaccepted(&[Capability::Process], &placement),
            vec![Capability::Shell]
        );
        assert_eq!(unaccepted(&[], &placement), code.grants);
    }
}
