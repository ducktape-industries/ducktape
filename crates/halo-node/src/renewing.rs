//! How a coordinator comes to a later release by itself, at the time of day its operator set (`halo coordinate
//! --updates-at`). An hour before, it takes the release its publisher names and has it run the same line beside it, in a
//! copy of what the workspace keeps. At that time it becomes it in its own process, as a halo becomes the core its network
//! voted (`node_home::adopted`). The release has worked once most of the networks that stood here stand again, each its
//! operator entered among them, and else the core before it runs again and that release is not tried once more. Which
//! networks a release has to answer for is the word of the core before it, never the release's own.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::process::Stdio;
use std::str::FromStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use abi::BlobId;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::{PrivateKey, PublicKey};
use commonware_runtime::tokio::{Config, Context, Runner};
use commonware_runtime::{Runner as _, Supervisor as _};
use ducklink::ChainId;
use finding::{Answer, Ask, Entry, Genesis, Named, Taken, Turned};
use halo::{Carries, Seat};
use node_home::Workspace;
use node_home::adopted::moves::{self, Try};
use node_home::adopted::{self, Role};
use node_home::release::Channel;
use stored::Stored;
use tokio::time::Instant;

use crate::{introducing, reach};

mod updates;
use updates::Looked;
pub use updates::{accept, accept_none};

/// What a release is run as beside the coordinator that is to become it.
pub const TRIES: &str = "tries";

const TARGET: &str = "ducktape::halo";
const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
/// How long before it moves a coordinator says so, which its operator passes on to the networks that meet here.
const NOTICE: u64 = HOUR;
/// How long the networks have to come back. A node links again as it hears that its coordinator stopped, and hands its card
/// in once its network signed another block.
const COME_BACK: Duration = Duration::from_secs(5 * 60);
/// How long a coordinator on this computer has to answer for all its networks. One whose desk is stuck holds the link and
/// says nothing, so nothing else ends the wait.
const ANSWERS: Duration = Duration::from_secs(60);

/// A moment of every day (UTC), in seconds from midnight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Daily(u64);

impl FromStr for Daily {
    type Err = &'static str;

    fn from_str(named: &str) -> Result<Daily, Self::Err> {
        let below = |most: u64, digits: &str| {
            let are_two = digits.len() == 2 && digits.bytes().all(|digit| digit.is_ascii_digit());
            let number = digits.parse::<u64>().ok().filter(|_| are_two)?;
            Some(number).filter(|number| *number < most)
        };
        let moment = named.split_once(':').and_then(|(hours, minutes)| {
            let (hours, minutes) = (below(24, hours)?, below(60, minutes)?);
            Some(Daily(hours * HOUR + minutes * 60))
        });
        moment.ok_or("not a time of day in UTC, as 19:30 is")
    }
}

impl fmt::Display for Daily {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.0 / HOUR, self.0 % HOUR / 60)
    }
}

impl Daily {
    fn notice(self) -> Daily {
        Daily((self.0 + DAY - NOTICE) % DAY)
    }

    /// How long that moment is off at `now`, in seconds: a whole day where it is now.
    fn after(self, now: u64) -> Duration {
        let since = (now + DAY - self.0) % DAY;
        Duration::from_secs(DAY - since)
    }

    fn away(self) -> Duration {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        self.after(now.unwrap_or_default().as_secs())
    }
}

/// Where a coordinator answers whoever is on its own computer, and by which key.
#[derive(Clone)]
pub(crate) struct Here {
    at: SocketAddr,
    key: PublicKey,
    within: Duration,
}

impl Here {
    pub(crate) fn at(bound: SocketAddr, key: PublicKey) -> Here {
        let own = match bound.ip() {
            IpAddr::V4(ip) if ip.is_unspecified() => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(ip) if ip.is_unspecified() => Ipv6Addr::LOCALHOST.into(),
            ip => ip,
        };
        Here {
            at: SocketAddr::new(own, bound.port()),
            key,
            within: ANSWERS,
        }
    }

    /// What it answers of each of `networks`, asked by a device nobody knows that has the network's link alone.
    async fn answers(&self, context: &Context, networks: &[Named]) -> Result<Vec<Answer>, String> {
        let answered = tokio::time::timeout(self.within, self.asked(context, networks)).await;
        answered.map_err(|_| "it does not answer".to_owned())?
    }

    async fn asked(&self, context: &Context, networks: &[Named]) -> Result<Vec<Answer>, String> {
        let device = PrivateKey::decode(Copying(&rand::random::<[u8; 32]>()[..])).map_err(said)?;
        let any: IpAddr = match self.at.is_ipv4() {
            true => Ipv4Addr::UNSPECIFIED.into(),
            false => Ipv6Addr::UNSPECIFIED.into(),
        };
        let udp = UdpSocket::bind((any, 0)).map_err(said)?;
        let halo = reach::started(&context.child("device"), &device, udp.into(), None);
        let halo = halo.map_err(said)?;
        halo.coordinate([Seat {
            key: self.key.clone(),
            halo: Some(self.at.to_string()),
            https: None,
            validator: false,
        }]);
        let mut asking = halo.asking(&self.key).await.map_err(said)?;
        let mut answers = Vec::new();
        let nobodys = Named::Whole(rand::random());
        for network in networks.iter().cloned().chain([nobodys]) {
            let since = None;
            let answer = asking.ask(&Ask::Find { network, since }).await;
            answers.push(answer.map_err(said)?);
        }
        halo.stopped().await;
        match answers.pop() {
            Some(Answer::Not(Turned::Unknown)) => Ok(answers),
            answer => Err(format!("of a network there is none of it says {answer:?}")),
        }
    }

    /// Those of `networks` that are found here now, and those that are not.
    async fn found(
        &self,
        context: &Context,
        networks: Vec<Named>,
    ) -> Result<(Vec<Named>, Vec<Named>), String> {
        let answers = self.answers(context, &networks).await?;
        let mut answers = answers.into_iter();
        let is_found = |_: &Named| matches!(answers.next(), Some(Answer::Found(_)));
        Ok(networks.into_iter().partition(is_found))
    }
}

fn by_its_link(network: &Entry) -> Named {
    match network.id() {
        Some(id) => Named::Id {
            label: id.label,
            salt: id.salt,
        },
        None => Named::Whole(*network.genesis()),
    }
}

fn name(network: &Named) -> String {
    match network {
        Named::Id { label, salt } => ChainId {
            label: label.clone(),
            salt: salt.clone(),
        }
        .authority(),
        Named::Whole(genesis) => abi::hex(genesis),
    }
}

/// The networks that stood with a coordinator as it left for a later release.
#[derive(BorshSerialize, BorshDeserialize)]
struct Stood(Vec<Named>);

impl Stored for Stood {
    const RECORD: &'static str =
        "the networks that stood as this coordinator left for a later core";
}

/// A release this coordinator tried and is to move to.
#[derive(Debug, PartialEq, Eq)]
struct Next {
    number: u64,
    core: BlobId,
    commit: String,
}

pub(crate) struct Renewing {
    context: Context,
    workspace: Workspace,
    at: Daily,
    here: Here,
}

impl Renewing {
    pub(crate) fn new(context: Context, workspace: Workspace, at: Daily, here: Here) -> Renewing {
        Renewing {
            context,
            workspace,
            at,
            here,
        }
    }

    /// Ends once this coordinator is to become the release its workspace now names, or with why the one that runs here is
    /// not kept.
    pub(crate) async fn goes_on(self) -> Result<(), String> {
        let dir = self.workspace.dir();
        if moves::is_tried_here(dir, Role::Halo).map_err(said)? {
            self.works().await?;
        }
        let went_back = moves::went_back(dir, Role::Halo).map_err(said)?;
        if let Some(Try { decision, step, .. }) = went_back {
            tracing::error!(target: TARGET, event = "core_went_back", number = decision, ?step, "this coordinator went back from that release and does not try it again");
        }
        updates::starts(&self.workspace, self.at);
        let channel = Channel::of_this_build();
        loop {
            tokio::time::sleep(self.at.notice().away()).await;
            match self.a_day(&channel).await {
                Ok(true) => return Ok(()),
                Ok(false) => {}
                Err(why) => {
                    tracing::warn!(target: TARGET, event = "core_untaken", why, "this coordinator stays on the core it runs, and looks for a later one tomorrow");
                    self.looked(Looked::untaken(&why));
                }
            }
        }
    }

    fn looked(&self, looked: Looked) {
        updates::looked(&self.workspace, self.at, looked);
    }

    /// The hour before its time and the moment it ends in: true where it chose a release then.
    async fn a_day(&self, channel: &Channel) -> Result<bool, String> {
        let moves_at = Instant::now() + self.at.away();
        let Some(next) = self.looks(channel, moves_at).await? else {
            return Ok(false);
        };
        tokio::time::sleep_until(moves_at).await;
        self.chooses(&next).await
    }

    /// Waits until the networks that stood here had time to come back, and keeps this release where most of them did.
    async fn works(&self) -> Result<(), String> {
        tokio::time::sleep(COME_BACK).await;
        let missing = self.missing().await?;
        moves::works(self.workspace.dir(), Role::Halo).map_err(said)?;
        self.workspace.forget_stood().map_err(said)?;
        tracing::info!(target: TARGET, event = "core_works", number = node_home::build_time(), missing = missing.join(", "), "this coordinator keeps the release it moved to");
        Ok(())
    }

    /// The networks that stood with the core before this one and do not now, or why they are too many.
    async fn missing(&self) -> Result<Vec<String>, String> {
        let stood = self.workspace.stood::<Stood>().map_err(said)?;
        let Stood(stood) = stood.ok_or("nothing says which networks stood here before")?;
        let (back, missing) = self.here.found(&self.context, stood).await?;
        let known = self.workspace.all_remembered::<Entry>().map_err(said)?;
        let entered = known.iter().filter(|network| network.is_entered());
        let entered: Vec<Named> = entered.map(by_its_link).collect();
        let lost = missing.iter().filter(|network| entered.contains(network));
        let lost: Vec<String> = lost.map(name).collect();
        if !lost.is_empty() {
            let lost = lost.join(", ");
            return Err(format!(
                "{lost}, which the operator entered here, did not come back"
            ));
        }
        let missing: Vec<String> = missing.iter().map(name).collect();
        came_back(back.len(), &missing)?;
        Ok(missing)
    }

    /// The release named now, tried here before `moves_at`. None where none is later.
    async fn looks(&self, channel: &Channel, moves_at: Instant) -> Result<Option<Next>, String> {
        let built = node_home::build_time();
        let next = tokio::time::timeout_at(moves_at, next(channel, &self.workspace, built)).await;
        self.workspace.forget_the_trial().map_err(said)?;
        let next =
            next.map_err(|_| "the hour before its time was too short to try it".to_owned())??;
        let Some(next) = next else {
            self.looked(Looked::default());
            return Ok(None);
        };
        self.looked(Looked::waits(&next));
        let (Next { number, commit, .. }, at) = (&next, self.at);
        let follows = adopted::follows(&self.workspace, next.core).map_err(said)?;
        tracing::info!(target: TARGET, event = "core_waits", number, commit, %at, follows, "a later release was tried here, and this coordinator becomes it at that time (UTC), or only once its operator accepts it where it follows none by itself");
        Ok(Some(next))
    }

    /// Chooses the release that was tried. False where `node.toml` holds this coordinator and its operator did not accept
    /// that release.
    async fn chooses(&self, &Next { number, core, .. }: &Next) -> Result<bool, String> {
        if !adopted::follows(&self.workspace, core).map_err(said)? {
            tracing::info!(target: TARGET, event = "core_held", number, "node.toml holds this coordinator on the core it runs, until its operator accepts that release");
            return Ok(false);
        }
        let known = self.workspace.all_remembered::<Entry>().map_err(said)?;
        let known = known.iter().map(by_its_link).collect();
        let (stood, _) = self.here.found(&self.context, known).await?;
        tracing::info!(target: TARGET, event = "core_moves", number, stood = stood.len(), "this coordinator becomes that release");
        self.workspace.keep_stood(&Stood(stood)).map_err(said)?;
        let dir = self.workspace.dir();
        moves::choose(dir, Role::Halo, core, Some(number), crate::EXECUTES).map_err(said)?;
        Ok(true)
    }
}

fn came_back(back: usize, missing: &[String]) -> Result<(), String> {
    let most = missing.is_empty() || back > missing.len();
    match most {
        true => Ok(()),
        false => Err(format!(
            "{back} of the {} networks that stood here came back, and not {}",
            back + missing.len(),
            missing.join(", ")
        )),
    }
}

/// The release `channel` names, taken and tried here. None where it is no later than this build, of the time `built`, or
/// this coordinator went back from it. A build that names no time is earlier than any release.
async fn next(
    channel: &Channel,
    workspace: &Workspace,
    built: Option<u64>,
) -> Result<Option<Next>, String> {
    let dir = workspace.dir();
    let release = channel.newest().await.map_err(said)?;
    let number = release.number();
    let went_back = moves::went_back(dir, Role::Halo).map_err(said)?;
    let failed_here = went_back.is_some_and(|tried| tried.decision == Some(number));
    let is_next = Some(number) > built && !failed_here;
    if !is_next {
        return Ok(None);
    }
    let commit = release.commit();
    let commit = commit.ok_or("the publisher's file names no commit for its release")?;
    let core = release.halo().map_err(said)?;
    if adopted::taken(dir, Role::Halo, number).map_err(said)? != Some(core) {
        let program = release.halo_fetched().await.map_err(said)?;
        let dir = dir.to_owned();
        let taken = tokio::task::spawn_blocking(move || {
            adopted::lets_go_of_the_rest(&dir, Role::Halo)?;
            adopted::take(&dir, Role::Halo, number, &core, &program)
        });
        taken.await.map_err(said)?.map_err(said)?;
    }
    let taken = adopted::newest(dir, Role::Halo).map_err(said)?;
    let taken = taken.filter(|taken| taken.blob == core);
    let taken = taken.ok_or("the release left this workspace")?;
    is_built_of(&taken.program, commit).await?;
    tried(workspace, &taken.program).await?;
    Ok(Some(Next {
        number,
        core,
        commit: commit.to_owned(),
    }))
}

/// Refuses a `program` built from another commit than the one its publisher's file names it under, whose number is then
/// not its own: an earlier build could stand there as a later one.
async fn is_built_of(program: &Path, commit: &str) -> Result<(), String> {
    let mut asked = tokio::process::Command::new(program);
    asked
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let version = asked.output().await.map_err(said)?.stdout;
    let version = String::from_utf8_lossy(&version);
    let version = version.trim();
    match version.ends_with(&format!("({commit})")) {
        true => Ok(()),
        false => Err(format!(
            "the release is listed as built from {commit}, and its file says {version:?}"
        )),
    }
}

/// Has `program` run this coordinator's line beside it, in a copy of what its workspace keeps, and answer there for every
/// network this core reads. Then reads what that left: this core may have to go on from it.
async fn tried(workspace: &Workspace, program: &Path) -> Result<(), String> {
    let copy = workspace.copied_for_a_trial().map_err(said)?;
    let given = read(&copy)?;
    let mut beside = tokio::process::Command::new(program);
    beside.args([TRIES, "--in"]).arg(copy.dir()).arg("--");
    beside.args(std::env::args_os().skip(1));
    let ran = beside.stdin(Stdio::null()).kill_on_drop(true).output();
    let ran = ran.await.map_err(said)?;
    if !ran.status.success() {
        let why = String::from_utf8_lossy(&ran.stderr);
        return Err(format!("the release fails beside this one: {}", why.trim()));
    }
    let answered = String::from_utf8_lossy(&ran.stdout);
    let answered: BTreeSet<&str> = answered.lines().collect();
    let is_answered_for = |genesis: &Genesis| answered.contains(abi::hex(genesis).as_str());
    let given_networks = given.networks.iter();
    let unanswered = given_networks.filter(|(genesis, _)| !is_answered_for(genesis));
    let unanswered: Vec<&str> = unanswered.map(|(_, (name, _))| name.as_str()).collect();
    if !unanswered.is_empty() {
        let unanswered = unanswered.join(", ");
        return Err(format!(
            "the release does not answer for {unanswered}, which this one keeps"
        ));
    }
    let unread = |why| format!("this core does not read what the release writes: {why}");
    let left = read(&copy).map_err(unread)?;
    match left == given {
        true => Ok(()),
        false => Err(unread("it is not what the release was given".to_owned())),
    }
}

/// What a coordinator's workspace holds, as this core reads it.
#[derive(PartialEq)]
struct Read {
    key: PublicKey,
    /// Each by its first block, with its name and whether the operator entered it.
    networks: BTreeMap<Genesis, (String, bool)>,
}

fn read(workspace: &Workspace) -> Result<Read, String> {
    let networks = workspace.all_remembered::<Entry>().map_err(said)?;
    let named = |network: &Entry| {
        let held = (name(&by_its_link(network)), network.is_entered());
        (*network.genesis(), held)
    };
    Ok(Read {
        key: workspace.identity().map_err(said)?.public_key(),
        networks: networks.iter().map(named).collect(),
    })
}

/// Runs a coordinator in `copy`, a copy of its workspace, on a port of its own: it reads all that is kept there and writes
/// each network anew, and a device nobody knows asks it for every one. It prints the first block of each it answered for,
/// a line each, since the core that asks knows better which there are.
pub fn tries(copy: &Workspace, carries: Carries, keeps: usize) -> Result<(), String> {
    copy.settings().map_err(said)?;
    let key = copy.identity().map_err(said)?;
    let introducer = introducing::introducer(copy, carries, keeps).map_err(said)?;
    let networks: Vec<Entry> = introducer.registry.networks().cloned().collect();
    let all = Taken {
        keep: networks.clone(),
        drop: Vec::new(),
    };
    introducing::kept(copy, &all).map_err(said)?;
    let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(said)?;
    let runtime = Config::new().with_storage_directory(copy.runtime_dir());
    Runner::new(runtime).start(|context| async move {
        let coordinator = halo::Coordinator::start(&context, key.clone(), udp.into(), introducer)
            .map_err(said)?;
        let here = Here::at(coordinator.udp().map_err(said)?, key.public_key());
        let links: Vec<Named> = networks.iter().map(by_its_link).collect();
        let answers = here.answers(&context, &links).await?;
        coordinator.stopped().await;
        for ((network, link), answer) in networks.iter().zip(&links).zip(answers) {
            if answer != Answer::Not(Turned::Away) {
                let name = name(link);
                return Err(format!(
                    "of {name}, of which nobody is here, it says {answer:?}"
                ));
            }
            println!("{}", abi::hex(network.genesis()));
        }
        Ok(())
    })
}

fn said(error: impl fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests;
