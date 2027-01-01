//! What this halo runs: each slot the network placed on it with its program's approved code, read
//! when either moves and again on each head until every row is proven and loaded, one run per event.
pub(crate) mod again;
mod approved;
mod aside;
mod asks;
mod beyond;
pub(crate) mod blobs;
mod compute;
mod core;
mod counting;
mod follow;
mod given;
mod gone;
mod halo_op;
mod heads;
mod state;

pub use self::core::adopted_last;
pub(crate) use asks::ducktape;
pub(crate) use beyond::VERB as BEYOND;
#[cfg(target_os = "linux")]
pub use beyond::{Leading, led_beyond};
pub use compute::cgroup::{anchor, delegated, enter, lead, unsplit_here};
pub(crate) use compute::keep as keeper;
pub use compute::keep::{VERB as KEEP, keep};
pub(crate) use compute::ready::checked;
pub use compute::wrap::{Namespaces, confine};
pub use door::routes as door_routes;
pub(crate) use given::with_their_parts;
pub(crate) use halo_op::register_invited;
pub(crate) use http::with_causes;
pub use lane::Doors;
pub(crate) use process::started_with_no_address;
pub use sealing::{sealed_for, value_given};
pub(crate) use state::untold;
pub use workdir::{FILE_CHILD, answer_confined};
mod dialogue;
mod door;
mod env;
mod feeds;
mod http;
mod images;
mod lane;
mod locks;
mod log_asks;
mod log_lane;
mod logs;
mod opening;
mod outside;
mod process;
mod query;
mod retain;
mod run;
mod sealing;
mod secrets;
mod telling;
mod tenancy;
mod workdir;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use abi::carrier::{
    self,
    halo::{Granted, Held, Listed},
};
use abi::chain::Layer;
use abi::open::Open;
use abi::role::halo::{
    COUNTS_BY_NAME, Capability, Event, GRANTS, Given, Grants, LOG_KEPT, MAX_PAGE, OPTIONAL,
    OWNER_GRANTS, Placement, PlacementId, SHARES, SLOTS, Share, Slot,
};
use abi::{AccountNumber, BlobId, Entry, ProgramId, Refusal, Scan, reason};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;
use futures::StreamExt as _;
use node_client::Client;
use node_client::wire::Head;
use node_home::Invited;
use node_home::adopted::{self, Role, Tells, moves};
use node_home::program_logs::By;
use runtime::Side;
use tokio::sync::{mpsc, watch};

use crate::attached::OwnApi;
use crate::mesh::vouched::keyed;
use crate::{Error, GONE, LightNode, Result, Seek, Sought, TAKEN_OFF};
use given::{Owners, Stands, Voted};
use halo_op::Unsaid;
use lane::{Arrival, Lanes};
use run::{Handing, Placed, Served, Unlanded};
use state::{Claim, Moved};
use telling::{Telling, Untaken};
use tenancy::{Tenancy, Work};

pub(crate) const TARGET: &str = "ducktape::placed";
pub(crate) const FOLDERS: &str = node_home::names::PLACED;
/// Where the computer's operator sets a name of a placement's folder elsewhere: no code of one writes here, so it is
/// none of `node_home::names` and stays where the halo is taken off its computer.
const LOGS: &str = node_home::names::PROCESS_LOGS;
const UNSEEN: &str = "no halo shows its computer's screen or moves its mouse and keyboard";

/// How long a word to the member the halo goes through and back takes, while it goes through one.
pub(crate) type RoundTrip = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

pub(crate) struct NodeApi {
    pub(crate) round_trip: RoundTrip,
    pub(crate) client: Client,
    pub(crate) own: OwnApi,
    pub(crate) blobs: blobs::Blobs,
}

pub(crate) struct Host {
    served: Arc<Served>,
    me: Vec<u8>,
    owner: AccountNumber,
    invited: Option<Invited>,
    refused: Option<String>,
    registration: watch::Sender<Registration>,
    own_row: Reconciled,
    /// Whether a follow tells the halo as its own row moves.
    own_row_followed: bool,
    /// The height the rows its follows tell of last moved at.
    placements_moved: u64,
    listed_by: Option<u64>,
    home: PathBuf,
    /// The folder of each slot listed on this halo, whose commands hear of what moves on this computer.
    slots: watch::Sender<BTreeSet<PathBuf>>,
    running: Running,
    earlier_loads: EarlierLoads,
    unrunnable: BTreeMap<String, Unrunnable>,
    reconciled: Reconciled,
    unread: u64,
    accepts: Vec<Capability>,
    lacked: halo_op::Lacked,
    describing: Telling,
    telling: Telling,
    lending: Telling,
    way_moves: watch::Receiver<u64>,
    moves: bool,
    ends_once_off_the_list: bool,
    again: again::Again,
}

enum Woke {
    Head(Option<Head>),
    Moved(Moved),
    Closed,
}

#[derive(Clone, Default)]
struct Running(Arc<std::sync::Mutex<BTreeMap<String, Arc<Placed>>>>);

impl Running {
    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Arc<Placed>>> {
        self.0.lock().expect("the running lock is never poisoned")
    }

    fn programs(&self) -> Vec<String> {
        self.held().keys().cloned().collect()
    }

    fn placements(&self) -> Vec<Arc<Placed>> {
        self.held().values().cloned().collect()
    }

    fn of(&self, program: &str) -> Option<Arc<Placed>> {
        self.held().get(program).cloned()
    }

    fn left(&self, program: &str) -> Option<Arc<Placed>> {
        self.held().remove(program)
    }

    fn began(&self, program: String, placed: Arc<Placed>) {
        self.held().insert(program, placed);
    }
}

/// Up to which block an earlier load of a slot may have left work half done: the first this halo
/// heard of, as another may have run here until then, or the last before it ended the slot's runs.
#[derive(Default)]
struct EarlierLoads {
    first_heard: Option<u64>,
    ended: BTreeMap<String, u64>,
}

impl EarlierLoads {
    fn heard(&mut self, height: u64) {
        self.first_heard.get_or_insert(height);
    }

    fn ended(&mut self, program: &str, height: u64) {
        self.ended.insert(program.to_owned(), height);
    }

    fn left_until<'a>(&self, names: impl Iterator<Item = &'a str>, height: u64) -> u64 {
        let ended = names.filter_map(|name| self.ended.get(name).copied()).max();
        ended.or(self.first_heard).unwrap_or(height)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reconciled {
    Owed,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Registration {
    Unasked,
    Asked,
    Held,
    TakenOff,
}

#[derive(Debug, PartialEq, Eq)]
enum Description {
    Recorded,
    Untold,
}

impl Description {
    fn of(answer: &std::result::Result<(), Unlanded>) -> Description {
        match answer {
            Ok(()) => Description::Recorded,
            Err(_) => Description::Untold,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AfterDescription {
    Runs,
    Placements,
    Lacks,
}

fn after_description(
    tells: bool,
    placements: Reconciled,
    description: Description,
) -> impl Iterator<Item = AfterDescription> {
    [
        tells.then_some(AfterDescription::Runs),
        (placements == Reconciled::Owed).then_some(AfterDescription::Placements),
        (description == Description::Recorded).then_some(AfterDescription::Lacks),
    ]
    .into_iter()
    .flatten()
}

struct Unrunnable {
    code: BlobId,
    why: String,
    answered: Option<Answered>,
}

#[derive(Clone, Copy)]
enum Answered {
    Heard(PlacementId),
    Refused(PlacementId),
}

impl Unrunnable {
    fn owed(&self, id: PlacementId, code: BlobId) -> Option<carrier::halo::Act> {
        let answered = matches!(
            self.answered,
            Some(Answered::Heard(at) | Answered::Refused(at)) if at == id
        );
        let owed = !answered && self.code == code;
        owed.then(|| carrier::halo::Act::Unrunnable {
            id,
            code,
            why: self.why.clone(),
        })
    }

    fn moved(&mut self) {
        if let Some(Answered::Refused(_)) = self.answered {
            self.answered = None;
        }
    }
}

impl Registration {
    pub(crate) fn is_listed(self) -> bool {
        matches!(self, Registration::Asked | Registration::Held)
    }
}

fn registration(was: Registration, node: Option<&Listed>, owner: AccountNumber) -> Registration {
    let Some(node) = node else {
        return match was {
            Registration::Unasked => Registration::Unasked,
            Registration::Asked | Registration::Held | Registration::TakenOff => {
                Registration::TakenOff
            }
        };
    };
    let owned = node.owner == Some(owner);
    let asked = node.asks == Some(owner);
    match (owned, asked) {
        (true, _) => Registration::Held,
        (false, true) => Registration::Asked,
        (false, false) => Registration::Unasked,
    }
}

fn as_far_as(listed_by: u64, height: u64) -> std::result::Result<(), String> {
    match height < listed_by {
        true => Err(format!(
            "the member it reads through is at block {height}, before block {listed_by}, where the halo was listed"
        )),
        false => Ok(()),
    }
}

fn own_row(now: Registration, followed: bool) -> Reconciled {
    match now {
        Registration::Unasked => Reconciled::Owed,
        Registration::Asked if !followed => Reconciled::Owed,
        Registration::Asked | Registration::Held | Registration::TakenOff => Reconciled::Current,
    }
}

fn bound_in(roles: Option<&abi::Roles>, role: &str) -> std::result::Result<String, String> {
    let roles = roles.ok_or_else(|| "the node told the halo no roles yet".to_owned())?;
    let program = roles.bound(role).map_err(|refusal| refusal.sentence)?;
    Ok(program.clone())
}

fn ends_the_invite(unlanded: &Unlanded) -> Option<String> {
    use abi::reason::{INVALID_INPUT, NOT_FOUND, WRONG_STATE};
    if unlanded.key_stopped() {
        return Some(GONE.to_owned());
    }
    let (Unlanded::Refused(refusal) | Unlanded::Unpooled(refusal)) = unlanded else {
        return None;
    };
    match refusal.reason.as_str() {
        NOT_FOUND => Some(crate::reach::SPENT.to_owned()),
        WRONG_STATE | INVALID_INPUT => Some(refusal.sentence.clone()),
        _ => None,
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
    Box::pin(host.run()).await
}

impl Host {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        api: NodeApi,
        light: Arc<LightNode>,
        key: PrivateKey,
        network: String,
        owner: AccountNumber,
        invited: Option<Invited>,
        home: PathBuf,
        halo: &halo::Halo,
        ready: compute::ready::Readiness,
        run_cpus: Option<node_home::CpuList>,
        registration: watch::Sender<Registration>,
        accepts: Vec<Capability>,
        way_moves: watch::Receiver<u64>,
        doors: Doors,
        moves: bool,
        in_app: bool,
        ends_once_off_the_list: bool,
        again: again::Again,
    ) -> Host {
        let me = key.public_key().as_ref().to_vec();
        let (accepts, lacked) = grants_served(accepts, &ready);
        let served = Served {
            client: api.client,
            own_api: api.own,
            connections: halo.connections().clone(),
            blobs: api.blobs,
            key,
            network,
            processes: process::Processes::new(ready, run_cpus),
            beyond: beyond::Beyond::of(halo.peering()),
            logs: home.join(LOGS),
            program_logs: logs::ProgramLogs::in_home(&home, in_app.then_some(owner)),
            home: home.to_path_buf(),
            plane: halo.plane().clone(),
            peering: halo.peering(),
            round_trip: api.round_trip,
            light,
            newest: tokio::sync::watch::channel(None).0,
            rejoined: tokio::sync::watch::channel(0).0,
            carrying: Default::default(),
            counting: Default::default(),
            in_app,
            roles: tokio::sync::watch::channel(None).0,
            written: Default::default(),
            reads: Default::default(),
            pins: Default::default(),
            followed: Default::default(),
            session: Default::default(),
            doors,
        };
        Host {
            served: Arc::new(served),
            me,
            owner,
            invited,
            refused: None,
            registration,
            own_row: Reconciled::Owed,
            own_row_followed: false,
            placements_moved: 0,
            listed_by: None,
            home,
            slots: watch::channel(BTreeSet::new()).0,
            running: Running::default(),
            earlier_loads: EarlierLoads::default(),
            unrunnable: BTreeMap::new(),
            reconciled: Reconciled::Owed,
            unread: 0,
            accepts,
            lacked,
            describing: Telling::new(),
            telling: Telling::new(),
            lending: Telling::new(),
            way_moves,
            moves,
            ends_once_off_the_list,
            again,
        }
    }

    pub(crate) fn lacks(&self) -> Vec<(String, String)> {
        let named = |(grant, why): &(Capability, String)| (grant.as_str().to_owned(), why.clone());
        self.lacked.iter().map(named).collect()
    }

    pub(crate) fn heads(&self) -> watch::Receiver<Option<Head>> {
        self.served.newest.subscribe()
    }

    pub(crate) async fn run(mut self) -> Result<()> {
        let served = self.served.clone();
        let running = self.running.clone();
        let mut newest = served.newest.subscribe();
        let mut heads = served.newest.subscribe();
        let slots = self.slots.subscribe();
        let (moved, mut placements) = mpsc::unbounded_channel();
        let claim = Claim {
            registration: self.registration.subscribe(),
            moved,
        };
        let state = state::followed(served.clone(), self.me.clone(), claim.clone());
        let mut way_moves = self.way_moves.clone();
        let (moves, home) = (self.moves, self.home.clone());
        let core = async {
            match moves {
                true => core::followed(served.clone(), home, claim.clone()).await,
                false => std::future::pending().await,
            }
        };
        let again = self.again.clone();
        let again = again.asked(served.clone(), self.me.clone(), claim.registration.clone());
        let log_asks = log_asks::answered(served.clone(), self.me.clone(), claim.clone());
        let log_lane = log_lane::shown(served.clone());
        tokio::select! {
            ended = follow(
                || served.client.heads(),
                &served.newest,
                &served.rejoined,
                &mut way_moves,
            ) => ended,
            () = run::carry_taken(&served) => Err(Error::Client(node_client::Error::Closed)),
            () = closed_as_it_moves(&served, slots) => Err(Error::Client(node_client::Error::Closed)),
            () = retain::held(&served) => Err(Error::Client(node_client::Error::Closed)),
            () = served.blobs.tended(served.newest.subscribe()) => {
                Err(Error::Client(node_client::Error::Closed))
            }
            why = state => Err(Error::Setup(why)),
            ended = core => Err(ended),
            ended = again => Err(ended),
            () = log_asks => Err(Error::Client(node_client::Error::Closed)),
            () = log_lane => Err(Error::Client(node_client::Error::Closed)),
            ended = tracked(
                self.track(&mut newest, &mut placements),
                &mut heads,
                |head| handed(&served, &running, head),
            ) => ended,
        }
    }

    async fn track(
        &mut self,
        newest: &mut watch::Receiver<Option<Head>>,
        placements: &mut mpsc::UnboundedReceiver<Moved>,
    ) -> Result<()> {
        loop {
            match woke(newest, placements).await {
                Woke::Head(head) => self.headed(head).await,
                Woke::Moved(moved) => self.moved(&moved).await,
                Woke::Closed => return Err(Error::Client(node_client::Error::Closed)),
            }
            let gone = *self.registration.borrow() == Registration::TakenOff
                && self.reconciled == Reconciled::Current;
            let ends = gone && self.ends_once_off_the_list;
            if ends {
                let why = self.refused.take();
                return Err(Error::Unlisted(why.unwrap_or_else(|| GONE.to_owned())));
            }
        }
    }

    async fn moved(&mut self, moved: &Moved) {
        self.own_row = Reconciled::Owed;
        match moved {
            Moved::Untold => {
                self.own_row_followed = false;
                return;
            }
            Moved::Placements(height) => {
                self.own_row_followed = true;
                self.placements_moved = self.placements_moved.max(*height);
            }
            Moved::Codes(_) | Moved::EveryCode | Moved::Version { .. } => {}
        }
        self.reconciled = Reconciled::Owed;
        let roles = self.served.roles.borrow().clone();
        let halo = roles.as_ref().and_then(|roles| roles.get(abi::role::HALO));
        for telling in [&mut self.describing, &mut self.telling, &mut self.lending] {
            telling.moved(moved, halo.map(String::as_str));
        }
        forget_rewritten(&mut self.unrunnable, moved);
        for unrunnable in self.unrunnable.values_mut() {
            unrunnable.moved();
        }
        let head = *self.served.newest.borrow();
        self.headed(head).await;
    }

    async fn reconciliation(&mut self, head: &Head) {
        match self.reconcile(head).await {
            Ok(reconciled) => {
                self.reconciled = reconciled;
                self.unread = 0;
            }
            Err(why) => {
                self.reconciled = Reconciled::Owed;
                self.unread += 1;
                if self.unread.is_power_of_two() {
                    tracing::info!(
                        target: TARGET,
                        event = "placements_unread",
                        height = head.height,
                        attempts = self.unread,
                        %why,
                        "the halo could not read what is placed on it; it keeps running what it had and reads again on the next head"
                    );
                }
            }
        }
    }

    async fn headed(&mut self, head: Option<Head>) {
        let Some(head) = head else {
            return;
        };
        if self.own_row == Reconciled::Owed
            && let Err(why) = self.register().await
        {
            tracing::warn!(
                target: TARGET,
                event = "halo_unregistered",
                height = head.height,
                %why,
                "the halo could not list itself under its owner; it tries again on the next head"
            );
        }
        let describes =
            *self.registration.borrow() == Registration::Held && self.describing.due(head.height);
        let description = match describes {
            true => self.describe(head.height).await,
            false => Description::Untold,
        };
        let tells =
            *self.registration.borrow() == Registration::Held && self.telling.due(head.height);
        for next in after_description(tells, self.reconciled, description) {
            match next {
                AfterDescription::Runs => self.says_what_it_runs(head.height).await,
                AfterDescription::Placements => self.reconciliation(&head).await,
                AfterDescription::Lacks => self.say_lacked().await,
            }
        }
        let lends =
            *self.registration.borrow() == Registration::Held && self.lending.due(head.height);
        if lends {
            self.says_what_it_can_lend(head.height).await;
        }
    }

    async fn own_node(&self) -> std::result::Result<Option<Listed>, String> {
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
        Ok(node)
    }

    async fn listed_node(&mut self) -> std::result::Result<Option<Listed>, String> {
        let node = self.own_node().await?;
        let as_known = node.is_some() == self.listed_by.is_some();
        if as_known {
            return Ok(node);
        }
        let status = self.served.client.status().await;
        let height = status.map_err(|error| error.to_string())?.height;
        let Some(listed_by) = self.listed_by else {
            self.listed_by = Some(height);
            return Ok(node);
        };
        as_far_as(listed_by, height)?;
        self.own_node().await
    }

    async fn register(&mut self) -> std::result::Result<(), String> {
        let node = self.listed_node().await?;
        let was = *self.registration.borrow();
        let now = registration(was, node.as_ref(), self.owner);
        self.stands(now);
        match now {
            Registration::Unasked => self.ask_owner().await,
            Registration::Asked | Registration::Held | Registration::TakenOff => Ok(()),
        }
    }

    async fn ask_owner(&mut self) -> std::result::Result<(), String> {
        if let Some(invited) = &self.invited {
            let register = halo_op::register_invited(&node_home::computer_name(), invited);
            let node = self.served.node();
            match halo_op::said(&self.served, &node, &register).await {
                Ok(()) => return Ok(()),
                Err(Unsaid::Untaken(why)) => tracing::info!(
                    target: TARGET,
                    event = "halo_invite_unread",
                    %why,
                    "the network's halo program reads no invite, so the halo asks its owner instead"
                ),
                Err(Unsaid::Unread(why)) => return Err(why),
                Err(Unsaid::Unlanded(unlanded)) => return self.uninvited(unlanded).await,
            }
        }
        let register = carrier::halo::Act::Register { owner: self.owner };
        let op = abi::encode(&carrier::Act::Halo(register));
        let node = self.served.node();
        match self.served.land(&node, carrier::PROGRAM, op).await {
            Ok(_) => Ok(()),
            Err(unlanded) if unlanded.key_stopped() => {
                self.stands(Registration::TakenOff);
                Ok(())
            }
            Err(unlanded) => Err(unlanded.refusal().sentence),
        }
    }

    async fn uninvited(&mut self, unlanded: Unlanded) -> std::result::Result<(), String> {
        let ends = ends_the_invite(&unlanded);
        let said = unlanded.refusal().sentence;
        let Some(why) = ends else {
            return Err(said);
        };
        let listed = self.listed_node().await?;
        let is_its_owners = listed.is_some_and(|node| node.owner == Some(self.owner));
        if is_its_owners {
            return Ok(());
        }
        tracing::warn!(
            target: TARGET,
            event = "halo_uninvited",
            why = %said,
            "the network did not take the invite this computer joined by"
        );
        if !self.ends_once_off_the_list {
            self.invited = None;
            return Err(why);
        }
        self.refused = Some(why);
        self.stands(Registration::TakenOff);
        Ok(())
    }

    fn stands(&mut self, now: Registration) {
        let was = self.registration.send_replace(now);
        self.own_row = own_row(now, self.own_row_followed);
        if now != Registration::TakenOff {
            return;
        }
        self.reconciled = Reconciled::Owed;
        self.describing.forgotten();
        self.telling.forgotten();
        self.lending.forgotten();
        let stands_on = was != now && !self.ends_once_off_the_list;
        if stands_on {
            tracing::warn!(
                target: TARGET,
                event = "halo_taken_off",
                "{TAKEN_OFF}"
            );
        }
    }

    async fn tell_accepted(&self, accepts: Vec<Capability>) -> std::result::Result<(), Unlanded> {
        let describe = carrier::halo::Act::Describe { accepts };
        let op = abi::encode(&carrier::Act::Halo(describe));
        let node = self.served.node();
        let landed = self.served.land(&node, carrier::PROGRAM, op).await;
        landed.map(drop)
    }

    /// A network that reads no word named after its first version is told the ones it reads, and all of
    /// them again once it may read the rest.
    async fn describe(&mut self, height: u64) -> Description {
        let in_full = self.tell_accepted(self.accepts.clone()).await;
        let from_the_first = named_at_first(&self.accepts);
        let holds_a_later_word = from_the_first != self.accepts;
        let unread = in_full
            .as_ref()
            .is_err_and(Unlanded::names_what_is_not_read);
        let (description, answer) = match unread && holds_a_later_word {
            true => {
                let in_part = self.tell_accepted(from_the_first).await;
                (Description::of(&in_part), in_part.and(in_full))
            }
            false => (Description::of(&in_full), in_full),
        };
        if description == Description::Recorded {
            for unrunnable in self.unrunnable.values_mut() {
                unrunnable.answered = None;
            }
            self.lending.forgotten();
        }
        let answer = answer.map_err(|unlanded| Untaken::from(unlanded.refusal()));
        let why = self.describing.answered(height, answer);
        match (why, &description) {
            (None, _) => {}
            (Some(why), Description::Recorded) => tracing::info!(
                target: TARGET,
                event = "halo_described_in_part",
                ?why,
                "the network does not read every grant this computer accepts yet, so the halo told it the ones it reads; it tells the rest once the network's version or its halo program moves"
            ),
            (Some(why), Description::Untold) => tracing::warn!(
                target: TARGET,
                event = "halo_undescribed",
                ?why,
                "the chain refused the grants this computer accepts; the halo tells them again once its row, a placement or the halo program's code moves"
            ),
        }
        description
    }

    async fn says_what_it_runs(&mut self, height: u64) {
        let went_back = moves::went_back(&self.home, Role::Halo);
        let went_back = went_back.unwrap_or_else(|error| {
            tracing::warn!(target: TARGET, event = "moves_unread", %error, "the workspace does not say which core it went back from");
            None
        });
        let tells = Tells {
            went_back,
            starts_again: true,
            keeps_logs: true,
            reads_given: true,
            in_app: self.served.in_app,
            ..Tells::default()
        };
        let runs = adopted::runs(crate::EXECUTES, tells);
        let answer = self.told(&runs).await;
        if telling::is_heard(&answer) {
            self.keeps_that_it_works();
        }
        if let Some(untaken) = self.telling.answered(height, answer) {
            untaken.say(&self.served.network);
        }
    }

    fn keeps_that_it_works(&self) {
        if !self.moves {
            return;
        }
        if let Err(error) = moves::works(&self.home, Role::Halo) {
            tracing::error!(target: TARGET, event = "core_unmarked", %error, "the workspace does not keep that this core did its work");
        }
    }

    async fn told(&self, runs: &Open<carrier::Runs>) -> std::result::Result<(), Untaken> {
        let key = self.me.clone();
        let answer = self.halo_read(carrier::halo::Read::Runs { key }).await?;
        let carrier::halo::Answer::Runs(told) = answer else {
            let why = "halo answered Runs with something else";
            return Err(Untaken::Refused(why.to_owned()));
        };
        if told.as_ref() == Some(runs) {
            return Ok(());
        }
        let op = abi::encode(&carrier::Act::Halo(carrier::halo::Act::Runs(runs.clone())));
        let node = self.served.node();
        let landed = self.served.land(&node, carrier::PROGRAM, op).await;
        landed.map_err(Unlanded::refusal)?;
        Ok(())
    }

    async fn say_lacked(&self) {
        let lacked = self.lacked.iter().cloned();
        let (in_part, mut told): (halo_op::Lacked, halo_op::Lacked) =
            lacked.partition(|(grant, _)| self.accepts.contains(grant));
        self.say(&told).await;
        if !in_part.is_empty() {
            told.extend(in_part);
            self.say(&told).await;
        }
    }

    async fn say(&self, lacked: &halo_op::Lacked) {
        if lacked.is_empty() {
            return;
        }
        let node = self.served.node();
        let reasons = halo_op::lacks(lacked);
        let unsaid = halo_op::said(&self.served, &node, &reasons).await.err();
        let why = unsaid.map(|unsaid| match unsaid {
            Unsaid::Untaken(why) => {
                format!("the network's halo program takes no reason yet, only which grants it cannot do: {why}")
            }
            Unsaid::Unread(why) => why,
            Unsaid::Unlanded(unlanded) => unlanded.refusal().sentence,
        });
        if let Some(why) = why {
            tracing::warn!(
                target: TARGET,
                event = "halo_lacks_unsaid",
                %why,
                "the network was not told why this computer cannot take a grant; the halo tells it again when it starts"
            );
        }
    }

    async fn says_what_it_can_lend(&mut self, height: u64) {
        let placed = self.slots.borrow().clone();
        let most = self.served.processes.most(&self.home, &placed).await;
        let node = self.served.node();
        let said = halo_op::said(&self.served, &node, &halo_op::lends(&most)).await;
        let why = self.lending.answered(height, said.map_err(Untaken::from));
        match why {
            None => {}
            Some(Untaken::Refused(why)) => tracing::warn!(
                target: TARGET,
                event = "halo_lends_refused",
                %why,
                "the network refused to record how much of itself this computer can lend; the halo tells it again once its row, a placement or the halo program's code moves"
            ),
            Some(why) => tracing::info!(
                target: TARGET,
                event = "halo_lends_untold",
                ?why,
                "the network does not record yet how much of itself a computer can lend; the halo tells it once the network's version or its halo program moves"
            ),
        }
    }

    async fn tell_unrunnable(&mut self, program: &str, id: PlacementId, code: BlobId) {
        let Some(unrunnable) = self.unrunnable.get_mut(program) else {
            return;
        };
        let Some(act) = unrunnable.owed(id, code) else {
            return;
        };
        let op = abi::encode(&carrier::Act::Halo(act));
        let node = self.served.node();
        match self.served.land(&node, carrier::PROGRAM, op).await {
            Ok(_) => unrunnable.answered = Some(Answered::Heard(id)),
            Err(unlanded) => {
                let why = unlanded.refusal().sentence;
                tracing::warn!(
                    target: TARGET,
                    event = "unrunnable_untold",
                    id,
                    %why,
                    "the chain refused to hear that a slot's code cannot run here; the halo tells it again once its row, a placement or a program's code moves"
                );
                unrunnable.answered = Some(Answered::Refused(id));
            }
        }
    }

    async fn reconcile(&mut self, head: &Head) -> std::result::Result<Reconciled, String> {
        self.earlier_loads.heard(head.height);
        let (listed, proven) = self.listed(head.height).await?;
        let mut undone = false;
        let unlisted: Vec<String> = (self.running.programs().into_iter())
            .filter(|program| proven == Reconciled::Current && !listed.contains_key(program))
            .collect();
        for program in unlisted {
            self.ended(&program).await;
        }
        let (logged, logs) = self.logged(&listed).await?;
        undone |= logs == Reconciled::Owed;
        let all = proven == Reconciled::Current && logs == Reconciled::Current;
        if let Err(error) = self.served.program_logs.keeps(logged, all) {
            tracing::warn!(
                target: TARGET,
                event = "program_logs_unkept",
                %error,
                "this computer's disk did not take a program's log, or did not let go of one; the halo tries again on the next head"
            );
            undone = true;
        }
        if *self.registration.borrow() != Registration::TakenOff {
            self.served.processes.lend(self.share().await?).await;
        }
        let slots = judged(&self.home, &listed)?;
        // What a command writes counts until it was stopped, also where it is let no longer.
        let given = slots.iter().map(|slot| &slot.given);
        let written = opening::Written::of(given, &self.served.processes.runs_open());
        (self.served.written).send_modify(|known| known.joined(&written));
        let moved = (self.slots).send_if_modified(|known| listed_since(known, &slots, proven));
        if moved {
            self.lending.forgotten();
        }
        for (program, slotted) in &listed {
            let running = self.running.of(program);
            let running = running.filter(|placed| placed.placement.id == slotted.placement.id);
            if let Some(placed) = running {
                placed.allow(&slotted.given);
            }
        }
        if proven == Reconciled::Current {
            match self.no_longer_let_stopped(&slots).await {
                Ok(()) => drop(self.served.written.send_replace(written)),
                Err(why) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "commands_unjudged",
                        height = head.height,
                        %why,
                        "not every command and run was judged by what this computer's owner lets go on; the halo judges them again on the next head"
                    );
                    undone = true;
                }
            }
        }
        let kept = runs_kept(&self.accepts, &listed, proven == Reconciled::Current);
        let placed = placed_folders(&self.home, &self.accepts, &listed);
        for (
            program,
            Slotted {
                placement,
                needs,
                given,
                earlier,
            },
        ) in listed
        {
            let missing = unaccepted(&self.accepts, &needs);
            if !missing.is_empty() {
                self.ended(&program).await;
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
            let unrunnable = (self.unrunnable.get(&program))
                .is_some_and(|unrunnable| unrunnable.code == placement.code);
            if unrunnable {
                self.tell_unrunnable(&program, placement.id, placement.code)
                    .await;
                continue;
            }
            let runs = self.kept_running(&program, placement.id).await;
            let held = (runs.as_ref())
                .filter(|placed| placed.given == given && placed.earlier == earlier)
                .map(|placed| &placed.placement);
            let left_until = self.left_until(&program, &earlier, head.height);
            let taking_over = taking_over(held, &placement, head.height, left_until);
            let Some((handing, first)) = taking_over else {
                continue;
            };
            let (id, code) = (placement.id, placement.code);
            let tenancy = match &runs {
                Some(placed) => placed.tenancy.clone(),
                None => Arc::new(Tenancy::new(&given)),
            };
            let slotted = Slotted {
                placement,
                needs,
                given,
                earlier,
            };
            let loaded = self.load(tenancy, slotted, handing.clone()).await;
            let (placed, arrivals) = match loaded {
                Ok((placed, arrivals)) => (Arc::new(placed), arrivals),
                Err(Unloaded::Later(why)) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "placement_unloaded",
                        id,
                        %why,
                        "the halo could not load a placement; it tries again on the next head, and the code it replaces runs until then"
                    );
                    undone = true;
                    continue;
                }
                Err(Unloaded::Unrunnable(why)) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "placement_unrunnable",
                        id,
                        %why,
                        "a slot's code cannot run on this halo; it stays out until its code changes"
                    );
                    self.ended(&program).await;
                    let said = format!("this computer can't run the program's code: {why}");
                    self.served
                        .program_logs
                        .says(&program, None, By::Halo, &said);
                    let unrunnable = Unrunnable {
                        code,
                        why,
                        answered: None,
                    };
                    self.unrunnable.insert(program.clone(), unrunnable);
                    self.tell_unrunnable(&program, id, code).await;
                    continue;
                }
            };
            if let Some(replaced) = self.running.left(&program) {
                replaced.retire(&handing).await;
            }
            placed.reconcile_lanes();
            if let Some(arrivals) = arrivals {
                run::serve_lanes(&self.served, &placed, arrivals);
            }
            let first = Work::of(first, head.height);
            run::spawn(&self.served, &placed, first, *head);
            self.running.began(program, placed);
        }
        if let Some(kept) = kept {
            let processes = &self.served.processes;
            let cleared = match placed {
                Ok((root, placed)) => (processes
                    .unplaced_cleared(&root, &self.served.logs, placed)
                    .await)
                    .map(drop),
                Err(error) => Err(error.to_string()),
            };
            if let Err(why) = cleared {
                tracing::warn!(
                    target: TARGET,
                    event = "unplaced_uncleared",
                    %why,
                    "what slots no longer placed here kept was not cleared; the halo tries again on the next head"
                );
            }
            let _ = processes.let_go(&kept);
        }
        let settled = settled(proven, undone);
        if settled == Reconciled::Current {
            let running = self.running.placements();
            let running = running.iter();
            images::keep_only(
                &self.home,
                running.map(|placed| (&placed.tenancy.runtime, placed.placement.code)),
            );
        }
        Ok(settled)
    }

    async fn no_longer_let_stopped(
        &self,
        slots: &[process::Judged],
    ) -> std::result::Result<(), String> {
        let approvals = approved::Proven(&self.served);
        let processes = &self.served.processes;
        let whom = process::Whom {
            home: &self.home,
            written: self.served.written.borrow().clone(),
            slots,
        };
        (processes.no_longer_let_stopped(self.placements_moved, whom, &approvals)).await
    }

    /// Up to which block a load at `height` may find work left half done, under any name the program had.
    fn left_until(&self, program: &str, earlier: &[String], height: u64) -> u64 {
        let names = std::iter::once(program).chain(earlier.iter().map(String::as_str));
        let runs_still = names.clone().any(|name| self.running.of(name).is_some());
        match runs_still {
            true => height,
            false => self.earlier_loads.left_until(names, height),
        }
    }

    async fn ended(&mut self, program: &str) {
        let Some(placed) = self.running.left(program) else {
            return;
        };
        placed.end().await;
        let last = *self.served.newest.borrow();
        if let Some(last) = last {
            self.earlier_loads.ended(program, last.height);
        }
    }

    async fn kept_running(&mut self, program: &str, slot: PlacementId) -> Option<Arc<Placed>> {
        let placed = self.running.of(program)?;
        let same_slot = placed.placement.id == slot;
        if same_slot {
            return Some(placed);
        }
        self.ended(program).await;
        None
    }

    async fn listed(
        &self,
        height: u64,
    ) -> std::result::Result<(BTreeMap<String, Slotted>, Reconciled), String> {
        let taken_off = *self.registration.borrow() == Registration::TakenOff;
        if taken_off {
            return Ok((BTreeMap::new(), Reconciled::Current));
        }
        let halo = self.bound(abi::role::HALO)?;
        let renames = self.renames(height).await?;
        let mut listed = BTreeMap::new();
        let mut reconciled = Reconciled::Current;
        let mut after = None;
        loop {
            let (slots, next) = self.held(after).await?;
            let slotted = |held: &Held| (slot_key(&self.me, held.id), held.slot.bytes().to_vec());
            let told = slots.len();
            let slots = proven(&self.served.light, &halo, slots, slotted).await?;
            let mut unproven = slots.len() < told;
            let slots: Vec<(Slot, Open<Grants>)> = slots.into_iter().filter_map(readable).collect();
            let granting = |(slot, grants): &(Slot, Open<Grants>)| {
                (grants_key(&slot.program), grants.bytes().to_vec())
            };
            let told = slots.len();
            let proven = proven(&self.served.light, &halo, slots, granting).await?;
            unproven |= proven.len() < told;
            if unproven {
                reconciled = Reconciled::Owed;
                tracing::info!(
                    target: TARGET,
                    event = "placements_unproven",
                    height,
                    "a placement listed on this halo is not proven yet; the halo keeps what it runs and reads again on the next head"
                );
            }
            let proven: Vec<Granted> = proven.into_iter().filter_map(granted).collect();
            let programs: Vec<String> = (proven.iter())
                .map(|granted| granted.slot.program.clone())
                .collect();
            let optional = self.optional(&halo, &programs).await?;
            let codes = self.codes(&programs).await?;
            let owners = self.owners(&halo, &programs).await?;
            for granted in proven {
                let Some(code) = codes.get(&granted.slot.program).copied() else {
                    tracing::info!(
                        target: TARGET,
                        event = "slot_unrostered",
                        id = granted.slot.id,
                        program = %granted.slot.program,
                        "a slot's program runs no code on the chain, so the halo runs nothing in it"
                    );
                    continue;
                };
                let Granted { slot, grants } = granted;
                let needs = grants.grants.clone();
                let optional = optional.get(&slot.program).cloned().unwrap_or_default();
                let voted = Voted { grants, optional };
                let Stands { named, given } =
                    owners.gave(&slot.program, slot.id, voted, &self.accepts);
                let earlier = earlier_ids(&renames, &slot.program);
                let slotted = Slotted {
                    placement: slot.placed(code, named),
                    needs,
                    given,
                    earlier,
                };
                listed.insert(slotted.placement.program.clone(), slotted);
            }
            match next {
                Some(next) => after = Some(next),
                None => return Ok((listed, reconciled)),
            }
        }
    }

    async fn held(
        &self,
        after: Option<PlacementId>,
    ) -> std::result::Result<(Vec<Held>, Option<PlacementId>), String> {
        let node = self.me.clone();
        let limit = Some(MAX_PAGE);
        let held = carrier::halo::Read::Held { node, after, limit };
        let unasked = match self.halo_read(held).await {
            Ok(carrier::halo::Answer::Held { slots, next }) => return Ok((slots, next)),
            Ok(_) => return Err("halo answered Held with something else".to_owned()),
            Err(node_client::Error::Refused(refusal)) => refusal,
            Err(error) => return Err(error.to_string()),
        };
        let earlier = [reason::PROTOCOL, reason::UNSUPPORTED].contains(&&*unasked.reason);
        if !earlier {
            return Err(unasked.sentence);
        }
        let node = self.me.clone();
        let slots = carrier::halo::Read::Slots { node, after, limit };
        match self.halo_read(slots).await {
            Ok(carrier::halo::Answer::Slots { slots, next }) => {
                Ok((slots.into_iter().map(Held::from).collect(), next))
            }
            Ok(_) => Err("halo answered Slots with something else".to_owned()),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn halo_read(
        &self,
        read: carrier::halo::Read,
    ) -> node_client::Result<carrier::halo::Answer> {
        let asked = abi::encode(&carrier::Read::Halo(read));
        let client = &self.served.client;
        let answer = (client.ask(Layer::Confirmed, carrier::PROGRAM, asked)).await?;
        match abi::decode(&answer).map_err(node_client::Error::Decode)? {
            carrier::Answer::Halo(answer) => Ok(answer),
            _ => Err(node_client::Error::Decode(Refusal::new(
                reason::UNEXPECTED_REPLY,
                "the halo role answered with another role's answer",
            ))),
        }
    }

    async fn optional(
        &self,
        halo: &str,
        programs: &[String],
    ) -> std::result::Result<BTreeMap<String, Vec<Capability>>, String> {
        if programs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let sought: Vec<Seek> = (programs.iter())
            .map(|program| Seek {
                key: optional_key(program),
                value: None,
            })
            .collect();
        let found = self.served.light.seek(halo, &sought, 0).await?;
        (programs.iter().cloned().zip(found))
            .map(|(program, found)| offered(found).map(|grants| (program, grants)))
            .collect()
    }

    /// Of the programs listed here, those whose log the computer's owner has kept.
    async fn logged(
        &self,
        listed: &BTreeMap<String, Slotted>,
    ) -> std::result::Result<(BTreeSet<String>, Reconciled), String> {
        if listed.is_empty() {
            return Ok((BTreeSet::new(), Reconciled::Current));
        }
        let halo = self.bound(abi::role::HALO)?;
        let of_this_computer = keyed(LOG_KEPT.as_bytes(), &self.me);
        let scan = Scan::prefix(&of_this_computer);
        let told = (self.served.client)
            .scan(Layer::Confirmed, &halo, &scan)
            .await
            .map_err(|error| error.to_string())?;
        let rows = told.len();
        let row = |entry: &Entry| (entry.key.clone(), entry.value.clone());
        let proven = proven(&self.served.light, &halo, told, row).await?;
        Ok(kept_logs(&of_this_computer, listed.keys(), rows, &proven))
    }

    /// What this computer's owner gave `programs`. The halo program's code is read on both sides of its rows,
    /// so a halo that changes between them keeps what stands and reads again.
    async fn owners(&self, halo: &str, programs: &[String]) -> std::result::Result<Owners, String> {
        let named = [halo.to_owned()];
        let before = self.codes(&named).await?;
        let code = (before.get(halo).copied())
            .ok_or_else(|| "the network's halo program runs no code".to_owned())?;
        let sought = given::sought(&self.me, programs);
        let found = self.served.light.seek(halo, &sought, 0).await?;
        if self.codes(&named).await? != before {
            return Err("the halo program changed while its rows were read".to_owned());
        }
        match given::rows(found, programs, code)? {
            Some(rows) => Ok(Owners::Each(rows)),
            None => Ok(Owners::Together {
                takes: self.takes(halo).await?,
                anyones: self.unnamed(halo).await?,
            }),
        }
    }

    async fn takes(&self, halo: &str) -> std::result::Result<Vec<Capability>, String> {
        let sought = [Seek {
            key: keyed(OWNER_GRANTS.as_bytes(), &self.me),
            value: None,
        }];
        let found = self.served.light.seek(halo, &sought, 0).await?;
        let allowed = match found.into_iter().next() {
            Some(found @ Sought::Written(_)) => Some(offered(found)?),
            _ => None,
        };
        Ok(taken(&self.accepts, allowed))
    }

    async fn unnamed(&self, halo: &str) -> std::result::Result<Vec<Capability>, String> {
        let sought = [Seek {
            key: COUNTS_BY_NAME.as_bytes().to_vec(),
            value: None,
        }];
        let found = self.served.light.seek(halo, &sought, 0).await?;
        Ok(unnamed(found.into_iter().next().unwrap_or(Sought::Missing)))
    }

    async fn share(&self) -> std::result::Result<Share, String> {
        let halo = self.bound(abi::role::HALO)?;
        let sought = [Seek {
            key: keyed(SHARES.as_bytes(), &self.me),
            value: None,
        }];
        let found = self.served.light.seek(&halo, &sought, 0).await?;
        lent(found.into_iter().next().unwrap_or(Sought::Missing))
    }

    async fn codes(
        &self,
        programs: &[String],
    ) -> std::result::Result<BTreeMap<String, BlobId>, String> {
        if programs.is_empty() {
            return Ok(BTreeMap::new());
        }
        let sought: Vec<Seek> = (programs.iter())
            .map(|program| Seek {
                key: program.as_bytes().to_vec(),
                value: None,
            })
            .collect();
        let found = (self.served.light).seek(host::PROGRAMS, &sought, 0).await?;
        let mut codes = BTreeMap::new();
        for (program, found) in programs.iter().zip(found) {
            if let Sought::Written(value) = found {
                let code: BlobId = abi::decode(&value).map_err(|refusal| refusal.sentence)?;
                codes.insert(program.clone(), code);
            }
        }
        Ok(codes)
    }

    fn bound(&self, role: &str) -> std::result::Result<String, String> {
        bound_in(self.served.roles.borrow().as_ref(), role)
    }

    async fn renames(
        &self,
        height: u64,
    ) -> std::result::Result<BTreeMap<ProgramId, ProgramId>, String> {
        let programs = self.bound(abi::role::PROGRAMS)?;
        let renames = renames_at(&self.served.client, &programs, height).await;
        renames.map_err(|error| error.to_string())
    }

    async fn load(
        &self,
        tenancy: Arc<Tenancy>,
        slotted: Slotted,
        handing: Arc<Handing>,
    ) -> std::result::Result<
        (
            Placed,
            Option<tokio::sync::mpsc::UnboundedReceiver<Arrival>>,
        ),
        Unloaded,
    > {
        let Slotted {
            placement,
            given,
            earlier,
            ..
        } = &slotted;
        let later = |error: String| Unloaded::Later(error);
        let served = &self.served;
        let module = (served
            .blob_unless_away(&served.client, placement.code)
            .await)
            .map_err(|refusal| later(refusal.sentence))?
            .ok_or_else(|| later("the halo's node does not hold its code".to_owned()))?
            .body;
        let heads = heads::declared(&module);
        let runtime = tenancy.runtime.clone();
        let (home, id) = (self.home.clone(), placement.code);
        let compiling = move || images::load(&runtime, &home, &id, &module);
        let code = tokio::task::spawn_blocking(compiling)
            .await
            .map_err(|lost| later(lost.to_string()))?
            .map_err(|fault| Unloaded::Unrunnable(fault.to_string()))?;
        if !code.exports(Side::Placed.export()) {
            return Err(Unloaded::Unrunnable(format!(
                "{}'s code carries no node entry ({})",
                placement.program,
                Side::Placed.export()
            )));
        }
        let folder = folder(&self.home, &placement.program, placement.folder.as_deref())
            .map_err(|error| later(error.to_string()))?;
        std::fs::create_dir_all(&folder).map_err(|error| later(error.to_string()))?;
        let granted_lanes = given.has(Capability::Lane);
        let (lanes, arrivals) = match granted_lanes {
            true => {
                let (lanes, arrivals) = Lanes::unbound(
                    self.served.plane.clone(),
                    lane::peer_through(&self.served.peering),
                    &placement.program,
                    earlier,
                    self.served.doors.clone(),
                );
                (Some(lanes), Some(arrivals))
            }
            false => (None, None),
        };
        let asker = self.served.counting.asker(&placement.program);
        let http = http::Pool::new(self.served.beyond.clone(), asker.clone());
        Ok((
            Placed::new(
                tenancy, slotted, code, heads, folder, handing, lanes, http, asker,
            ),
            arrivals,
        ))
    }
}

/// Closes each address this computer comes to have to the approved commands that run by then in the
/// slots listed here, those an earlier halo started too.
async fn closed_as_it_moves(served: &Served, mut slots: watch::Receiver<BTreeSet<PathBuf>>) {
    let mut moves = routes::moves().fuse();
    let mut sighted = served.peering.sighted();
    loop {
        let listed = slots.borrow_and_update().clone();
        let closed = (served.processes).closed_to_the_running(listed, &served.beyond);
        if let Err(why) = closed.await {
            tracing::warn!(
                target: TARGET,
                event = "commands_unclosed",
                %why,
                "an approved command was stopped, or not found to be told, as this computer's addresses moved"
            );
        }
        tokio::select! {
            Some(()) = moves.next() => {}
            Ok(()) = sighted.changed() => {}
            Ok(()) = slots.changed() => {}
            else => return std::future::pending().await,
        }
    }
}

fn grants_served(
    accepts: Vec<Capability>,
    ready: &compute::ready::Readiness,
) -> (Vec<Capability>, halo_op::Lacked) {
    let none_of = |grant: &Capability| match grant {
        Capability::Process => ready.runs_none(),
        Capability::Command => ready.starts_none_approved(),
        Capability::Screen | Capability::Input => Some(UNSEEN),
        Capability::Confined => ready.confines_no_shell(),
        _ => None,
    };
    let in_part = |grant: &Capability| match grant {
        Capability::Shell => ready.confines_no_shell(),
        _ => None,
    };
    let lacked: halo_op::Lacked = (accepts.iter())
        .filter_map(|grant| Some((*grant, none_of(grant).or(in_part(grant))?.to_owned())))
        .collect();
    let accepts: Vec<Capability> = (accepts.into_iter())
        .filter(|grant| none_of(grant).is_none())
        .collect();
    for (grant, why) in &lacked {
        tracing::warn!(
            target: TARGET,
            event = "grant_lacked",
            grant = grant.as_str(),
            accepted = accepts.contains(grant),
            %why,
            "this computer cannot do this grant; one it accepts even so, it does unconfined alone"
        );
    }
    (accepts, lacked)
}

fn named_at_first(accepts: &[Capability]) -> Vec<Capability> {
    (accepts.iter().copied())
        .filter(|grant| grant.began() == abi::began::FIRST)
        .collect()
}

fn followed(renames: Vec<(ProgramId, ProgramId)>) -> BTreeMap<ProgramId, ProgramId> {
    renames.into_iter().collect()
}

/// Each name a program had, with the one it has now.
pub(crate) async fn renames(
    client: &Client,
) -> node_client::Result<BTreeMap<ProgramId, ProgramId>> {
    let status = client.status().await?;
    match status.roles.get(abi::role::PROGRAMS) {
        Some(programs) => renames_at(client, programs, status.height).await,
        None => Ok(BTreeMap::new()),
    }
}

/// Each name a program had, with the one it has at `height`.
async fn renames_at(
    client: &Client,
    programs: &str,
    height: u64,
) -> node_client::Result<BTreeMap<ProgramId, ProgramId>> {
    use abi::kernel::programs::{Read, Reply};
    let asked = abi::encode(&Read::Renames(height));
    let answer = client.ask(Layer::Confirmed, programs, asked).await?;
    match abi::decode(&answer).map_err(node_client::Error::Refused)? {
        Reply::Renames(renames) => Ok(followed(renames)),
        _ => Err(node_client::Error::Refused(Refusal::new(
            abi::reason::PROTOCOL,
            "the programs role answered Renames with something else",
        ))),
    }
}

fn earlier_ids(renames: &BTreeMap<ProgramId, ProgramId>, program: &str) -> Vec<String> {
    (renames.iter())
        .filter(|(_, to)| *to == program)
        .map(|(from, _)| from.clone())
        .collect()
}

/// What a slot's code can't do without and this computer doesn't do.
fn unaccepted(accepts: &[Capability], needs: &[Capability]) -> Vec<Capability> {
    (needs.iter())
        .filter(|grant| !accepts.contains(grant))
        .copied()
        .collect()
}

fn runs_kept(
    accepts: &[Capability],
    listed: &BTreeMap<String, Slotted>,
    current: bool,
) -> Option<BTreeSet<PlacementId>> {
    let accepted = (listed.values())
        .filter(|slotted| unaccepted(accepts, &slotted.needs).is_empty())
        .map(|slotted| slotted.placement.id);
    current.then(|| accepted.collect())
}

fn judged(
    home: &Path,
    listed: &BTreeMap<String, Slotted>,
) -> std::result::Result<Vec<process::Judged>, String> {
    let judged = listed.values().map(|slotted| {
        let placement = &slotted.placement;
        let dir = folder(home, &placement.program, placement.folder.as_deref())?;
        Ok(process::Judged {
            program: placement.program.clone(),
            dir,
            given: slotted.given.clone(),
        })
    });
    (judged.collect::<std::io::Result<_>>()).map_err(|error| error.to_string())
}

/// Whether the folders of the slots listed here are others than `known`, which holds them from then on. A
/// slot not proven yet may run still, so while one is owed none known goes.
fn listed_since(
    known: &mut BTreeSet<PathBuf>,
    slots: &[process::Judged],
    proven: Reconciled,
) -> bool {
    let mut listed: BTreeSet<PathBuf> = slots.iter().map(|slot| slot.dir.clone()).collect();
    if proven == Reconciled::Owed {
        listed.extend(known.iter().cloned());
    }
    let moved = listed != *known;
    *known = listed;
    moved
}

fn placed_folders(
    home: &Path,
    accepts: &[Capability],
    listed: &BTreeMap<String, Slotted>,
) -> std::io::Result<(PathBuf, BTreeSet<PathBuf>)> {
    let root = std::path::absolute(home.join(FOLDERS))?;
    let placed = (listed.values())
        .filter(|slotted| unaccepted(accepts, &slotted.needs).is_empty())
        .map(|slotted| {
            let placement = &slotted.placement;
            folder(home, &placement.program, placement.folder.as_deref())
        })
        .collect::<std::io::Result<_>>()?;
    Ok((root, placed))
}

fn settled(proven: Reconciled, undone: bool) -> Reconciled {
    match (proven, undone) {
        (Reconciled::Current, false) => Reconciled::Current,
        _ => Reconciled::Owed,
    }
}

fn taking_over(
    held: Option<&Placement>,
    listed: &Placement,
    height: u64,
    left_until: u64,
) -> Option<(Arc<Handing>, Event)> {
    if held == Some(listed) {
        return None;
    }
    let first = Event::Placed { id: listed.id };
    Some((Arc::new(Handing::new(height, left_until)), first))
}

fn forget_rewritten(unrunnable: &mut BTreeMap<String, Unrunnable>, moved: &Moved) {
    match moved {
        Moved::Placements(_) | Moved::Version { .. } | Moved::Untold => {}
        Moved::Codes(programs) => unrunnable.retain(|program, _| !programs.contains(program)),
        Moved::EveryCode => unrunnable.clear(),
    }
}

async fn woke(
    newest: &mut watch::Receiver<Option<Head>>,
    placements: &mut mpsc::UnboundedReceiver<Moved>,
) -> Woke {
    tokio::select! {
        changed = newest.changed() => match changed {
            Ok(()) => Woke::Head(*newest.borrow_and_update()),
            Err(_) => Woke::Closed,
        },
        moved = placements.recv() => match moved {
            Some(moved) => Woke::Moved(moved),
            None => Woke::Closed,
        },
    }
}

async fn tracked(
    placing: impl std::future::Future<Output = Result<()>>,
    heads: &mut watch::Receiver<Option<Head>>,
    mut hand: impl FnMut(Head),
) -> Result<()> {
    let handing = async {
        while heads.changed().await.is_ok() {
            let head = *heads.borrow_and_update();
            if let Some(head) = head {
                hand(head);
            }
        }
    };
    tokio::select! {
        ended = placing => ended,
        () = handing => Err(Error::Client(node_client::Error::Closed)),
    }
}

fn handed(served: &Arc<Served>, running: &Running, head: Head) {
    served.heads_moved();
    for placed in running.placements() {
        placed.reconcile_lanes();
        placed.hand(served, head);
    }
}

struct Dropped {
    heard: bool,
    why: node_client::Error,
}

async fn follow<S, F>(
    subscribe: impl Fn() -> F,
    newest: &watch::Sender<Option<Head>>,
    rejoined: &watch::Sender<u64>,
    way_moves: &mut watch::Receiver<u64>,
) -> Result<()>
where
    F: std::future::Future<Output = node_client::Result<S>>,
    S: futures::Stream<Item = node_client::Result<Head>> + Unpin,
{
    let mut drops: u64 = 0;
    loop {
        let _ = way_moves.borrow_and_update();
        let dropped = heard(subscribe().await, newest, rejoined).await;
        drops += 1;
        if drops.is_power_of_two() {
            tracing::info!(
                target: TARGET,
                event = "halo_heads_dropped",
                attempts = drops,
                why = %dropped.why,
                "the halo's head stream from its node ended; it subscribes again, once its way to the network moves if it heard no head, and keeps its placements running"
            );
        }
        let unheard = !dropped.heard;
        if unheard && way_moves.changed().await.is_err() {
            return Err(Error::Client(node_client::Error::Closed));
        }
    }
}

async fn heard<S>(
    subscribed: node_client::Result<S>,
    newest: &watch::Sender<Option<Head>>,
    rejoined: &watch::Sender<u64>,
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
                let first_head_of_this_stream = !heard;
                if first_head_of_this_stream {
                    rejoined.send_modify(|streams| *streams += 1);
                }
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
    let found = light.seek(program, &sought, 0).await?;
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

/// Those of `listed` whose log the rows of this computer say is kept, by those proven of the `told` ones there are.
fn kept_logs<'a>(
    of_this_computer: &[u8],
    listed: impl Iterator<Item = &'a String>,
    told: usize,
    proven: &[Entry],
) -> (BTreeSet<String>, Reconciled) {
    let kept: BTreeSet<&[u8]> = proven.iter().map(|entry| entry.key.as_slice()).collect();
    let is_kept = |program: &&String| {
        let row = keyed(of_this_computer, program.as_bytes());
        kept.contains(row.as_slice())
    };
    let reconciled = match proven.len() < told {
        true => Reconciled::Owed,
        false => Reconciled::Current,
    };
    (listed.filter(is_kept).cloned().collect(), reconciled)
}

fn current(found: &Sought, told: &[u8]) -> bool {
    matches!(found, Sought::Written(value) if value == told)
}

pub(crate) fn folder(home: &Path, program: &str, named: Option<&str>) -> std::io::Result<PathBuf> {
    std::path::absolute(home.join(FOLDERS).join(named.unwrap_or(program)))
}

pub(crate) fn outside(home: &Path, program: &str, named: Option<&str>) -> std::io::Result<PathBuf> {
    std::path::absolute(
        home.join(node_home::names::OUTSIDE)
            .join(named.unwrap_or(program)),
    )
}

fn slot_key(node: &[u8], id: PlacementId) -> Vec<u8> {
    let mut key = keyed(SLOTS.as_bytes(), node);
    key.extend_from_slice(&id.to_be_bytes());
    key
}

fn grants_key(program: &str) -> Vec<u8> {
    keyed(GRANTS.as_bytes(), program.as_bytes())
}

pub(crate) struct Slotted {
    pub(crate) placement: Placement,
    /// The powers the vote says its code can't do without.
    pub(crate) needs: Vec<Capability>,
    /// What its asks are held to. Its placement names the powers of it that were given to this program.
    pub(crate) given: Given,
    pub(crate) earlier: Vec<String>,
}

enum Unloaded {
    Later(String),
    Unrunnable(String),
}

fn optional_key(program: &str) -> Vec<u8> {
    keyed(OPTIONAL.as_bytes(), program.as_bytes())
}

fn readable(held: Held) -> Option<(Slot, Open<Grants>)> {
    let Some(slot) = held.slot.read() else {
        tracing::warn!(
            target: TARGET,
            event = "slot_unreadable",
            id = held.id,
            "a slot's row on the chain is none this halo reads, so the halo runs nothing in it"
        );
        return None;
    };
    Some((slot, held.grants))
}

fn granted((slot, grants): (Slot, Open<Grants>)) -> Option<Granted> {
    let Some(grants) = grants.read() else {
        tracing::warn!(
            target: TARGET,
            event = "grants_unreadable",
            id = slot.id,
            program = %slot.program,
            "a program's grants row on the chain is none this halo reads, so the halo runs nothing in its slot"
        );
        return None;
    };
    Some(Granted { slot, grants })
}

fn offered(found: Sought) -> std::result::Result<Vec<Capability>, String> {
    match found {
        Sought::Written(bytes) => {
            let mut grants: Vec<Capability> =
                abi::decode(&bytes).map_err(|refusal| refusal.sentence)?;
            grants.retain(|grant| !matches!(grant, Capability::Other(_)));
            Ok(grants)
        }
        Sought::Missing => Ok(Vec::new()),
    }
}

/// What every program placed here may do though no row names it for one: a halo program from before
/// `Capability::Counts` gives it to none by name, and what reads the counts there goes on reading them.
fn unnamed(by_name: Sought) -> Vec<Capability> {
    match by_name {
        Sought::Written(_) => Vec::new(),
        Sought::Missing => vec![Capability::Counts],
    }
}

fn lent(found: Sought) -> std::result::Result<Share, String> {
    match found {
        Sought::Written(bytes) => {
            let share: Open<Share> = abi::decode(&bytes).map_err(|refusal| refusal.sentence)?;
            (share.read()).ok_or_else(|| "this halo does not read its owner's share".to_owned())
        }
        Sought::Missing => Ok(Share::default()),
    }
}

fn taken(accepts: &[Capability], allowed: Option<Vec<Capability>>) -> Vec<Capability> {
    match allowed {
        Some(allowed) => (allowed.into_iter())
            .filter(|grant| accepts.contains(grant))
            .collect(),
        None => (accepts.iter().copied())
            .filter(|grant| !grant.is_its_owners_alone())
            .collect(),
    }
}

#[cfg(test)]
mod current_tests {
    use super::*;

    #[test]
    fn an_optional_grant_this_build_cannot_name_is_not_offered() {
        let row = abi::encode(&vec![8u8, 7, 9, 42]);
        let offered = offered(Sought::Written(row));
        assert_eq!(offered, Ok(vec![Capability::Screen, Capability::Input]));
    }

    #[test]
    fn every_program_has_the_counts_until_the_halo_program_gives_them_by_name() {
        assert_eq!(unnamed(Sought::Missing), [Capability::Counts]);
        assert!(unnamed(Sought::Written(abi::encode(&true))).is_empty());
    }

    #[test]
    fn a_row_is_proven_only_as_the_chain_holds_it_now() {
        let now = Sought::Written(b"placed v2".to_vec());
        assert!(current(&now, b"placed v2"));
        assert!(!current(&now, b"placed v1"));
        assert!(!current(&now, b"placed"));
        assert!(!current(&Sought::Missing, b"placed v2"));
    }

    #[test]
    fn a_log_is_kept_by_its_proven_row_and_one_told_and_not_proven_yet_is_looked_at_again() {
        let of_this_computer = keyed(LOG_KEPT.as_bytes(), &[7, 0]);
        let row = |program: &str| Entry {
            key: keyed(&of_this_computer, program.as_bytes()),
            value: Vec::new(),
        };
        let listed = ["compute".to_owned(), "o/model".to_owned()];
        let kept = |told, proven: &[Entry]| {
            let (kept, reconciled) = kept_logs(&of_this_computer, listed.iter(), told, proven);
            (kept.into_iter().collect::<Vec<_>>(), reconciled)
        };
        assert_eq!(kept(0, &[]), (Vec::new(), Reconciled::Current));
        assert_eq!(kept(1, &[]), (Vec::new(), Reconciled::Owed));
        assert_eq!(
            kept(2, &[row("o/model"), row("gone")]),
            (vec!["o/model".to_owned()], Reconciled::Current)
        );
    }

    #[test]
    fn a_computer_is_lent_whole_until_its_owner_sets_how_much_of_it() {
        assert_eq!(lent(Sought::Missing), Ok(Share::default()));
        let share = Share {
            memory: Some(64 << 30),
            ..Share::default()
        };
        let mut written = abi::encode(&share);
        written.extend(b"a later field");
        let row = abi::encode(&Open::<Share>::carried(written));
        assert_eq!(lent(Sought::Written(row)), Ok(share));
        let unread = abi::encode(&Open::<Share>::carried(vec![7]));
        assert!(lent(Sought::Written(unread)).is_err());
    }

    #[test]
    fn the_owners_list_narrows_what_a_node_accepts_once_the_owner_rules() {
        let accepts = [Capability::Process, Capability::Shell, Capability::Http];
        let allowed = vec![Capability::Http, Capability::Screen, Capability::Process];
        assert_eq!(
            taken(&accepts, Some(allowed)),
            vec![Capability::Http, Capability::Process]
        );
        assert_eq!(taken(&accepts, Some(Vec::new())), Vec::<Capability>::new());
        assert_eq!(taken(&accepts, None), accepts.to_vec());
    }

    #[test]
    fn a_computer_takes_loopback_only_once_its_owner_gives_it() {
        let accepts = Capability::BY_DEFAULT;
        assert!(accepts.contains(&Capability::Loopback));
        assert!(!taken(&accepts, None).contains(&Capability::Loopback));
        let given = vec![Capability::Submit, Capability::Loopback];
        assert_eq!(taken(&accepts, Some(given.clone())), given);
    }

    #[test]
    fn a_network_from_before_a_grant_was_named_is_told_the_ones_it_reads() {
        let told = named_at_first(&Capability::BY_DEFAULT);
        let left_out: Vec<Capability> = (Capability::BY_DEFAULT.into_iter())
            .filter(|grant| !told.contains(grant))
            .collect();
        assert_eq!(
            left_out,
            [
                Capability::Loopback,
                Capability::Command,
                Capability::Counts,
                Capability::Confined,
                Capability::Abroad,
                Capability::Upload,
            ]
        );
        assert_eq!(named_at_first(&told), told);
    }

    #[test]
    fn only_a_network_that_answered_it_reads_no_such_word_is_told_fewer() {
        let accepts = Capability::BY_DEFAULT.to_vec();
        let act = carrier::Act::Halo(carrier::halo::Act::Describe { accepts });
        let read = abi::began::decode_at::<carrier::Act>(&abi::encode(&act), abi::began::FIRST);
        let unread = read.unwrap_err();
        assert!(Unlanded::Refused(unread.clone()).names_what_is_not_read());
        assert!(!Unlanded::Unpooled(unread.clone()).names_what_is_not_read());
        assert!(!Unlanded::Unknown(unread).names_what_is_not_read());
        let stopped = Refusal::new(reason::UNAUTHORIZED, "the key is stopped");
        assert!(!Unlanded::Refused(stopped).names_what_is_not_read());
    }

    #[test]
    fn a_computer_told_in_part_is_told_whole_as_the_version_begins_and_a_lost_answer_is_no_answer()
    {
        let unread = Refusal::new(reason::PROTOCOL, "Unexpected variant tag: 10");
        let told_in_part = || Err(Untaken::from(unread.clone()));
        let begins = 640;
        let mut describing = Telling::new();
        assert!(describing.answered(1, told_in_part()).is_some());
        assert!(!describing.due(begins));
        describing.moved(&Moved::Version { begins }, None);
        assert!(!describing.due(begins - 1));
        assert!(describing.due(begins));
        assert!(describing.answered(begins, Ok(())).is_none());
        assert!(!describing.due(begins + 1));

        let unknown = Unlanded::Unknown(Refusal::new(reason::WRONG_STATE, "the link dropped"));
        let mut describing = Telling::new();
        describing.answered(1, Err(Untaken::from(unknown.refusal())));
        describing.moved(&Moved::EveryCode, None);
        assert!(describing.due(2));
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
    fn a_renamed_programs_node_code_knows_each_name_it_had() {
        let renames = followed(vec![
            ("compute".to_owned(), "o/compute".to_owned()),
            ("rank".to_owned(), "o/rank".to_owned()),
        ]);
        assert_eq!(earlier_ids(&renames, "o/compute"), ["compute"]);
        assert_eq!(earlier_ids(&renames, "model"), Vec::<String>::new());
    }

    #[test]
    fn an_old_name_used_again_is_signed_for_only_by_the_program_the_kernel_follows_it_to() {
        let renames = followed(vec![
            ("a".to_owned(), "b".to_owned()),
            ("a".to_owned(), "c".to_owned()),
        ]);
        assert_eq!(earlier_ids(&renames, "b"), Vec::<String>::new());
        assert_eq!(earlier_ids(&renames, "c"), ["a"]);
    }

    #[test]
    fn a_slot_and_its_code_are_proven_at_the_rows_the_halo_program_keeps() {
        let slot = slot_key(&[7, 0], 3);
        assert_eq!(
            slot,
            [b"s/".as_slice(), &[7, 0, 0xFF, 0, 0], &3u64.to_be_bytes()].concat()
        );
        assert_eq!(
            grants_key("compute"),
            [b"r/".as_slice(), b"compute", &[0, 0]].concat()
        );
    }

    fn slotted(grants: Vec<Capability>) -> Slotted {
        let slot = abi::role::halo::Slot {
            id: 3,
            node: vec![7],
            program: "compute".to_owned(),
            folder: None,
            by: 2,
            since: 9,
        };
        let code = abi::role::halo::Code {
            code: abi::BlobId::Sha256([2; 32]),
            len: 1,
            grants: grants.clone(),
        };
        Slotted {
            placement: slot.running(&code, grants.clone()),
            needs: grants.clone(),
            given: Given {
                powers: grants,
                ..Given::default()
            },
            earlier: Vec::new(),
        }
    }

    #[test]
    fn a_proven_list_keeps_each_accepted_slots_runs_whatever_its_code_and_its_load() {
        let listed = BTreeMap::from([("compute".to_owned(), slotted(vec![Capability::Process]))]);
        let kept = runs_kept(&[Capability::Process], &listed, true);
        assert_eq!(kept, Some(BTreeSet::from([3])));
    }

    #[test]
    fn a_slot_refused_its_grants_lets_its_runs_go() {
        let listed = BTreeMap::from([("compute".to_owned(), slotted(vec![Capability::Process]))]);
        assert_eq!(runs_kept(&[], &listed, true), Some(BTreeSet::new()));
    }

    #[test]
    fn a_list_not_yet_proven_lets_no_run_go_not_even_an_unloaded_slots() {
        let kept = runs_kept(&[Capability::Process], &BTreeMap::new(), false);
        assert_eq!(kept, None);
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
        let running =
            |code: abi::role::halo::Code| slot.clone().running(&code, code.grants.clone());
        let held = running(code(1));
        assert!(taking_over(Some(&held), &running(code(1)), 5, 5).is_none());
        assert!(taking_over(Some(&held), &running(code(2)), 5, 5).is_some());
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
        let placement = slot.running(&code, code.grants.clone());
        let all = [Capability::Process, Capability::Shell];
        assert!(unaccepted(&all, &placement.grants).is_empty());
        assert_eq!(
            unaccepted(&[Capability::Process], &placement.grants),
            vec![Capability::Shell]
        );
        assert_eq!(unaccepted(&[], &placement.grants), code.grants);
    }

    #[test]
    fn an_optional_grant_is_handed_only_where_this_computer_accepts_it() {
        let code = abi::role::halo::Code {
            code: abi::BlobId::Sha256([1; 32]),
            len: 1,
            grants: vec![Capability::Shell, Capability::Process],
        };
        let optional = [Capability::Screen, Capability::Input];
        let desktop = [Capability::Process, Capability::Shell, Capability::Screen];
        assert_eq!(
            code.granted(&optional, &desktop),
            [Capability::Process, Capability::Shell, Capability::Screen]
        );
        assert_eq!(
            code.granted(&optional, &Capability::BY_DEFAULT),
            [Capability::Process, Capability::Shell]
        );
        let placement = abi::role::halo::Slot {
            id: 66,
            node: vec![7],
            program: "workspace".to_owned(),
            folder: None,
            by: 2,
            since: 9,
        }
        .running(&code, code.granted(&optional, &Capability::BY_DEFAULT));
        assert!(unaccepted(&Capability::BY_DEFAULT, &placement.grants).is_empty());
    }

    #[test]
    fn an_optional_row_the_halo_program_never_wrote_offers_nothing() {
        assert_eq!(offered(Sought::Missing), Ok(Vec::new()));
        let written = abi::encode(&vec![Capability::Screen]);
        assert_eq!(
            offered(Sought::Written(written)),
            Ok(vec![Capability::Screen])
        );
    }

    fn ready() -> compute::ready::Readiness {
        compute::ready::Readiness {
            runs: Ok(compute::ready::Ready::default()),
            shells: Ok(()),
        }
    }

    #[test]
    fn a_computer_accepts_process_where_it_confines_runs_and_says_which_shells_it_does_not() {
        let all = vec![Capability::Process, Capability::Shell, Capability::Submit];
        let refused = compute::ready::Readiness {
            runs: Err("no bwrap here".to_owned()),
            shells: Ok(()),
        };
        assert_eq!(
            grants_served(all.clone(), &refused),
            (
                vec![Capability::Shell, Capability::Submit],
                vec![(Capability::Process, "no bwrap here".to_owned())]
            )
        );
        let unconfining = compute::ready::Readiness {
            runs: Err("an old kernel".to_owned()),
            shells: Err("an old kernel".to_owned()),
        };
        let why = |grant| (grant, "an old kernel".to_owned());
        assert_eq!(
            grants_served(all.clone(), &unconfining),
            (
                vec![Capability::Shell, Capability::Submit],
                vec![why(Capability::Process), why(Capability::Shell)]
            ),
            "a shell its owner lets reach everything still runs there"
        );
        let runs_alone = compute::ready::Readiness {
            runs: Ok(compute::ready::Ready::default()),
            shells: Err("an old kernel".to_owned()),
        };
        assert_eq!(
            grants_served(all.clone(), &runs_alone),
            (all.clone(), vec![why(Capability::Shell)]),
            "a run its namespaces keep apart needs less of the kernel than a shell"
        );
        assert_eq!(grants_served(all.clone(), &ready()), (all, Vec::new()));
        let command = vec![Capability::Command];
        assert_eq!(
            grants_served(command.clone(), &runs_alone),
            (Vec::new(), vec![why(Capability::Command)])
        );
        assert_eq!(
            grants_served(command.clone(), &ready()),
            (command, Vec::new())
        );
    }

    #[test]
    fn a_command_kept_to_its_folder_is_accepted_only_where_this_computer_confines_one() {
        let named = vec![Capability::Confined, Capability::Abroad, Capability::Upload];
        assert_eq!(
            grants_served(named.clone(), &ready()),
            (named.clone(), Vec::new())
        );
        let unconfining = compute::ready::Readiness {
            runs: Err("an old kernel".to_owned()),
            shells: Err("an old kernel".to_owned()),
        };
        let (accepted, lacked) = grants_served(named, &unconfining);
        assert_eq!(accepted, [Capability::Abroad, Capability::Upload]);
        assert_eq!(lacked, [(Capability::Confined, "an old kernel".to_owned())]);
    }

    #[test]
    fn a_screen_and_an_input_are_accepted_nowhere_whatever_the_operator_names() {
        let named = vec![Capability::Screen, Capability::Input, Capability::Shell];
        assert_eq!(
            grants_served(named, &ready()),
            (
                vec![Capability::Shell],
                vec![
                    (Capability::Screen, UNSEEN.to_owned()),
                    (Capability::Input, UNSEEN.to_owned()),
                ]
            )
        );
    }
}
