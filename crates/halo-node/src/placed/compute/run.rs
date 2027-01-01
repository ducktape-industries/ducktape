//! One confined run from its ask to what it kept: its tree in its folder or its first line's seat,
//! its files placed, its steps handed to its keeper and waited on (by any halo that finds its
//! folder), each line's cache kept as its layer or cleared, its log and kept folders put, and its
//! end and what it used kept in its folder until a run of its program that was told it ended well.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::ProgramId;
use abi::role::halo::{KeptFile, KeptFiles, Output, Phase, Reads, RunOutcome, Steps};
use tokio::sync::watch;

use crate::attached::lent::Lent;
use crate::attached::way::{Network, Way};
use crate::placed::opening::{Opening, PlaceNow, Shown};

use super::ask::KeptAsk;
use super::backend::{self, Wrapping};
use super::cache::{Allowance, Cache, Lease, Leasing, Released, Unadded, removed, tree_in};
use super::decide::{self, End, Ending, Outcome, Unsaid};
use super::end::KeptEnd;
use super::handed::{self, Handed};
use super::keep;
use super::log::Log;
use super::seats::{Place, Turn};
use super::used::{self, USED};
use super::wrap;
use super::{Machine, Sentence as _, Talk, out};

const ASKED: &str = "asked";
const LEASES: &str = "leases";
const ASKED_WRITING: &str = "asked.new";
const ENDED: &str = "ended";
const ENDED_WRITING: &str = "ended.new";
const ASKING: &str = "asking the node where its members answer";
const LAYING: &str = "laying the run's lines from the cache";
const READ_OF_THE_NETWORK: &str = "read as this computer of the network it is in: ";
const NO_LONGER_LET: &str =
    "the run was stopped: this computer's owner changed what the program may do here as it started";
const NO_NODE: &str = "this run is handed no node: the halo's own API does not answer at 127.0.0.1, and no member names a web address on a port the offer's connect lists";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    Phase(Phase),
    Kept(KeptFiles),
    LetGo,
}

/// A run whose placement left it: nobody waits for what it kept.
#[derive(Debug, PartialEq, Eq)]
struct LetGo;

pub(crate) struct Asked {
    pub(crate) talk: Talk,
    pub(crate) root: PathBuf,
    pub(crate) cache: Option<Arc<Cache>>,
    pub(crate) steps: Steps,
    pub(crate) opened: Vec<PathBuf>,
    pub(crate) xcode: Option<super::ready::Xcode>,
    pub(crate) runs: super::cgroup::Runs,
}

/// How far a run goes as it starts: what each step reads of the network, by its place among them, and by what stands
/// it is shown this computer's folders.
pub(crate) struct Allowed {
    pub(crate) reads: Vec<Reads>,
    pub(crate) place: PlaceNow,
}

/// What a run's folder says of it to the halo that finds it.
pub(crate) enum Found {
    Running { steps: Steps, leases: Vec<Lease> },
    Ended(KeptFiles),
}

pub(crate) fn found(dir: &Path) -> Result<Found, String> {
    if let Some(ended) = read_if_there(&dir.join(ENDED))? {
        let kept = stored::decode::<KeptEnd>(&ended).map_err(|unread| unread.to_string())?;
        return Ok(Found::Ended(kept.into()));
    }
    let asked = std::fs::read(dir.join(ASKED)).map_err(|error| error.to_string())?;
    let kept = stored::decode::<KeptAsk>(&asked).map_err(|unread| unread.to_string())?;
    let leases = match read_if_there(&dir.join(LEASES))? {
        Some(text) => serde_json::from_slice(&text).map_err(|error| error.to_string())?,
        None => Vec::new(),
    };
    Ok(Found::Running {
        steps: kept.into(),
        leases,
    })
}

fn read_if_there(at: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(at) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn end_recorded(dir: &Path, kept: &KeptFiles) -> Result<(), String> {
    let said = |error: std::io::Error| format!("the run's end was not kept: {error}");
    std::fs::create_dir_all(dir).map_err(said)?;
    let end = stored::encode(&KeptEnd::from(kept.clone()));
    std::fs::write(dir.join(ENDED_WRITING), end).map_err(said)?;
    std::fs::rename(dir.join(ENDED_WRITING), dir.join(ENDED)).map_err(said)?;
    for entry in std::fs::read_dir(dir).map_err(said)? {
        let entry = entry.map_err(said)?;
        let stays = [ENDED, USED].iter().any(|name| entry.file_name() == *name);
        if !stays {
            removed(&entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn recorded(dir: &Path, steps: &Steps, leases: &[Lease]) -> Result<(), String> {
    let said = |error: std::io::Error| format!("the run was not kept in its folder: {error}");
    if !leases.is_empty() {
        let text = serde_json::to_vec(leases).map_err(|error| error.to_string())?;
        std::fs::write(dir.join(LEASES), text).map_err(said)?;
    }
    let kept = stored::encode(&KeptAsk::from(steps.clone()));
    std::fs::write(dir.join(ASKED_WRITING), kept).map_err(said)?;
    std::fs::rename(dir.join(ASKED_WRITING), dir.join(ASKED)).map_err(said)
}

pub(crate) async fn driven(
    mut asked: Asked,
    allowed: Allowed,
    heard: watch::Sender<Heard>,
    mut stop: watch::Receiver<Ending>,
) {
    let placing = asked.talk.placing.take();
    let handed = Handed::default();
    let finished = finished(&asked, &allowed, &heard, &mut stop, placing, &handed).await;
    over(&asked, &heard, &stop, finished, handed).await;
}

pub(crate) async fn taken_up(
    asked: Asked,
    leases: Vec<Lease>,
    heard: watch::Sender<Heard>,
    mut stop: watch::Receiver<Ending>,
) {
    let handed = Handed::default();
    let finished = kept_on(&asked, leases, &heard, &mut stop, &handed).await;
    over(&asked, &heard, &stop, finished, handed).await;
}

async fn over(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    stop: &watch::Receiver<Ending>,
    finished: Result<KeptFiles, LetGo>,
    handed: Handed,
) {
    let named = handed::named(finished.as_ref().ok());
    recorded_and_told(asked, heard, stop, finished).await;
    settled(asked.cache.clone()).await;
    handed.released(&asked.talk, &named).await;
}

pub(crate) async fn settled(cache: Option<Arc<Cache>>) {
    if let Some(cache) = cache {
        lines_emptied(move || cache.settle()).await;
    }
}

/// Holds what every cache keeps to what the computer's owner lends them now.
pub(crate) async fn caches_held_to(allowance: Arc<Allowance>) {
    lines_emptied(move || allowance.settle()).await;
}

async fn lines_emptied(settle: impl FnOnce() -> Result<usize, String> + Send + 'static) {
    match backend::blocking(settle).await {
        Ok(0) => {}
        Ok(lines) => tracing::info!(
            target: super::TARGET,
            event = "cache_lines_emptied",
            lines,
            "lines emptied to leave the disk room to build an ended run's line again, or to keep to what this computer's owner lends"
        ),
        Err(error) => tracing::warn!(
            target: super::TARGET,
            event = "cache_unsettled",
            %error,
            "the disk may lack the room to build an ended run's line again, or keep more than this computer's owner lends"
        ),
    }
}

async fn kept_on(
    asked: &Asked,
    leases: Vec<Lease>,
    heard: &watch::Sender<Heard>,
    stop: &mut watch::Receiver<Ending>,
    handed: &Handed,
) -> Result<KeptFiles, LetGo> {
    let dir = folder(asked);
    let tree = tree_of(&leases, &dir);
    let first = leases.first().zip(asked.cache.as_ref());
    let turn = first.and_then(|(lease, cache)| cache.turn_of_a_found_run(lease));
    let waited = keep::waited(&dir, stop).await;
    let _ = heard.send(Heard::Phase(Phase::Running));
    let held = Held { leases, tree };
    let kept = kept_end(asked, heard, stop, waited, held, Ok(()), handed).await;
    drop(turn);
    kept
}

async fn recorded_and_told(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    stop: &watch::Receiver<Ending>,
    finished: Result<KeptFiles, LetGo>,
) {
    let folder = folder(asked);
    match finished {
        Ok(kept) => {
            let (at, end) = (folder.clone(), kept.clone());
            let recorded = backend::blocking(move || end_recorded(&at, &end)).await;
            unheard(
                recorded,
                "a run's end is told, and a halo started since would not find it",
            );
            let _ = heard.send(Heard::Kept(kept));
            let let_go_meanwhile = *stop.borrow() == Ending::Dropped;
            if !let_go_meanwhile {
                return;
            }
        }
        Err(LetGo) => {
            let _ = heard.send(Heard::LetGo);
        }
    }
    let cleared = backend::blocking(move || removed(&folder)).await;
    unheard(
        cleared,
        "a run's folder stayed after its placement let it go",
    );
}

fn unheard(done: Result<(), String>, what: &str) {
    if let Err(error) = done {
        tracing::warn!(
            target: super::TARGET,
            event = "run_folder_unkept",
            %error,
            "{what}"
        );
    }
}

fn folder(asked: &Asked) -> PathBuf {
    asked.root.join("runs").join(&asked.steps.name)
}

fn tree_of(leases: &[Lease], dir: &Path) -> PathBuf {
    let seat = leases.first().and_then(|lease| lease.seat.as_deref());
    tree_in(seat, dir)
}

fn seats_of(leases: &[Lease]) -> Vec<PathBuf> {
    leases
        .iter()
        .filter_map(|lease| lease.seat.clone())
        .collect()
}

fn outcome_of(outcome: Outcome) -> RunOutcome {
    match outcome {
        Outcome::Passed => RunOutcome::Passed,
        Outcome::Failed => RunOutcome::Failed,
        Outcome::Errored => RunOutcome::Errored,
        Outcome::Cancelled => RunOutcome::Cancelled,
    }
}

fn unrun(outcome: RunOutcome, line: String) -> KeptFiles {
    KeptFiles {
        outcome,
        exit_code: None,
        line,
        tail: String::new(),
        files: Vec::new(),
        outputs: Vec::new(),
        unpacked: Vec::new(),
    }
}

fn errored(line: String) -> KeptFiles {
    unrun(RunOutcome::Errored, line)
}

fn let_be(ending: Ending) -> Result<KeptFiles, LetGo> {
    match ending {
        Ending::Dropped => Err(LetGo),
        Ending::Stopped | Ending::Running => {
            Ok(unrun(RunOutcome::Cancelled, decide::STOPPED.to_owned()))
        }
    }
}

async fn node(talk: &Talk, connect: &[u16], reads: &[Reads], log: &Log) -> Result<Reached, String> {
    let _ = log.line(ASKING);
    let network = talk.network().await.sentence()?;
    let way = talk.own_api.way(&network, connect);
    if way.leads_nowhere() {
        let _ = log.line(NO_NODE);
    }
    let reads = talk.by_every_name(reads.to_vec()).await.sentence()?;
    Ok(Reached {
        way,
        network,
        reads,
    })
}

struct Reached {
    way: Way,
    network: Network,
    reads: Vec<Reads>,
}

async fn machine_of(asked: &Asked, place: &PlaceNow) -> Result<Machine, String> {
    let (place, steps) = (place.clone(), asked.steps.clone());
    let opened = asked.opened.clone();
    let read = move || {
        let opening = place.now(|place| Opening::of(&place));
        let read = opening.and_then(|opening| opening.read_by(&steps, &opened));
        read.map_err(|refusal| refusal.sentence)
    };
    Ok(Machine {
        read: backend::blocking(read).await?,
        opened: asked.opened.clone(),
        connect: asked.steps.connect.clone(),
        xcode: asked.xcode.clone(),
    })
}

/// The address each step of the run kept in `dir` is lent.
fn lent(asked: &Asked, reads: &[Reads], dir: &Path) -> Result<Vec<Option<Lent>>, String> {
    let lender = &asked.talk.own_api.lender;
    let began = lender.began(dir)?;
    let steps = (0u32..).zip(reads);
    Ok(steps
        .map(|(step, reads)| match reads {
            Reads::Nothing => None,
            reads => Some(lender.lends(&began, Some(step), reads.clone())),
        })
        .collect())
}

fn written_by_a_step(steps: &Steps, line: usize) -> bool {
    let uses = steps.steps.iter().flat_map(|step| &step.lines);
    uses.filter(|used| used.line as usize == line)
        .any(|used| used.writes)
}

fn leasings(steps: &Steps, dir: &Path) -> Vec<Leasing> {
    (steps.lines.iter().enumerate())
        .map(|(index, line)| Leasing {
            line: line.name.clone(),
            writes: written_by_a_step(steps, index),
            builds_from: (index == 0).then(|| dir.to_owned()),
        })
        .collect()
}

async fn first_line_in_turn(
    cache: Option<&Arc<Cache>>,
    steps: &Steps,
    dir: &Path,
    log: &Log,
    stop: &mut watch::Receiver<Ending>,
) -> Result<Option<Turn>, Ending> {
    let first = leasings(steps, dir).into_iter().next();
    let Some((leasing, cache)) = first.zip(cache) else {
        return Ok(None);
    };
    let next = match cache.turn(&leasing) {
        Place::Unshared => return Ok(None),
        Place::Seated(turn) => return Ok(Some(turn)),
        Place::Queued(next) => next,
    };
    let _ = log.line(&format!(
        "waiting for the run that builds at line {}'s path to end",
        leasing.line
    ));
    let turn = decide::unless_ended(stop, next).await?;
    Ok(turn.ok())
}

async fn leased(
    cache: Option<&Arc<Cache>>,
    steps: &Steps,
    dir: &Path,
) -> Result<Vec<Lease>, String> {
    if steps.lines.is_empty() {
        return Ok(Vec::new());
    }
    let cache = cache
        .cloned()
        .ok_or("this halo keeps no cache for the run's lines")?;
    let leasings = leasings(steps, dir);
    backend::blocking(move || {
        let mut leases = Vec::new();
        for leasing in &leasings {
            match cache.lease(leasing) {
                Ok(lease) => leases.push(lease),
                Err(error) => {
                    released_unpassed(&cache, leases);
                    return Err(error);
                }
            }
        }
        Ok(leases)
    })
    .await
}

fn released_unpassed(cache: &Cache, leases: Vec<Lease>) {
    let seats = seats_of(&leases);
    for lease in leases {
        let _ = cache.release(lease, false);
    }
    for seat in seats {
        let _ = removed(&seat);
    }
}

fn cached(line: &str, released: Result<Released, String>) -> String {
    let released = match released {
        Ok(released) => released,
        Err(error) => return format!("the cache did not take line {line}: {error}"),
    };
    match released {
        Released::Added(layer) => {
            format!("the cache keeps this run's line {line} as its layer {layer:016x}")
        }
        Released::Unadded(Unadded::Failed) => {
            format!("the cache keeps nothing of line {line}: the run did not pass")
        }
        Released::Unadded(Unadded::Read) => {
            format!("the cache keeps nothing of line {line}: the run only read it")
        }
        Released::Unadded(Unadded::Beside) => {
            format!(
                "the cache keeps nothing of line {line}: the run used a private copy outside the line's stable path"
            )
        }
        Released::Unadded(Unadded::Uncloneable) => {
            format!(
                "the cache keeps nothing of line {line}: the run left in it what a clone cannot carry (a socket, FIFO or device, or a file or folder its owner cannot read)"
            )
        }
    }
}

fn wrapping<'a>(
    bwrap: Option<&'a Path>,
    net: Option<(&'a Path, &'a str)>,
    runs: &super::cgroup::Runs,
) -> Result<Wrapping<'a>, String> {
    match super::System::THIS {
        super::System::Linux => {
            let bwrap = bwrap.ok_or(
                "bwrap is not on this computer's PATH: a confined run starts only inside it",
            )?;
            (runs.keepers.as_ref()).ok_or("the halo made no cgroup for its runs to enter")?;
            Ok(Wrapping::Bubblewrap { bwrap, net })
        }
        super::System::Mac | super::System::Other => Ok(Wrapping::Bare),
    }
}

async fn vacated(seats: Vec<PathBuf>) {
    for seat in seats {
        let cleared = backend::blocking(move || removed(&seat)).await;
        if let Err(error) = cleared {
            tracing::warn!(
                target: super::TARGET,
                event = "run_seat_unremoved",
                %error,
                "a run's seat stayed after its run ended, so its line's runs run beside it"
            );
        }
    }
}

async fn let_go(log: Result<Log, String>, leases: Vec<Lease>, cache: Option<Arc<Cache>>) {
    if let Ok(log) = log {
        let _ = log.closed().await;
    }
    let seats = seats_of(&leases);
    if let Some(cache) = cache {
        let _ = backend::blocking(move || {
            leases
                .into_iter()
                .for_each(|lease| drop(cache.release(lease, false)));
            Ok(())
        })
        .await;
    }
    vacated(seats).await;
}

struct Launching<'a> {
    machine: &'a Machine,
    reads: &'a [Reads],
    dir: &'a Path,
    tree: &'a Path,
    leases: &'a [Lease],
    way: &'a Way,
    network: Option<&'a str>,
}

async fn started(
    asked: &Asked,
    launching: Launching<'_>,
    wrapping: Result<Wrapping<'_>, String>,
    stop: &mut watch::Receiver<Ending>,
) -> Result<Vec<std::process::Command>, String> {
    let Launching {
        machine,
        reads,
        dir,
        tree,
        leases,
        way,
        network,
    } = launching;
    let wrapping = wrapping?;
    let lines: Vec<PathBuf> = leases.iter().map(|lease| lease.cache.clone()).collect();
    let bound = matches!(wrapping, Wrapping::Bubblewrap { .. });
    let made = {
        let (steps, tree, lines) = (asked.steps.clone(), tree.to_path_buf(), lines.clone());
        backend::blocking(move || backend::made(&tree, &steps, &lines, bound)).await
    };
    made.map_err(|why| format!("the run's tree was not made: {why}"))?;
    if bound {
        let (root, dir) = (asked.root.clone(), dir.to_path_buf());
        backend::blocking(move || keep::image_kept(&root, &dir)).await?;
    }
    backend::placed(tree, &asked.steps.places, &asked.talk, stop).await?;
    let run = backend::Run {
        machine,
        dir,
        tree,
        steps: &asked.steps,
        lines: &lines,
        way,
        lent: &lent(asked, reads, dir)?,
        network,
    };
    backend::launched(&run, &wrapping, wrap::inner)
}

async fn finished(
    asked: &Asked,
    allowed: &Allowed,
    heard: &watch::Sender<Heard>,
    stop: &mut watch::Receiver<Ending>,
    placing: Option<super::super::retain::Reading>,
    handed: &Handed,
) -> Result<KeptFiles, LetGo> {
    let Asked {
        talk,
        root,
        cache,
        steps,
        ..
    } = asked;
    if let Err(error) = super::group::private_root(root) {
        return Ok(errored(format!("the run's folder is not private: {error}")));
    }
    let machine = match machine_of(asked, &allowed.place).await {
        Ok(machine) => machine,
        Err(why) => return Ok(errored(format!("this computer does not run it: {why}"))),
    };
    if let Err(why) = backend::checked(steps, &machine) {
        return Ok(errored(format!("the run does not read: {why}")));
    }
    let dir = folder(asked);
    let log = match backend::opened(&dir).await {
        Ok(log) => log,
        Err(why) => return Ok(errored(format!("the run's log was not opened: {why}"))),
    };
    let turn = match first_line_in_turn(cache.as_ref(), steps, &dir, &log, stop).await {
        Ok(turn) => turn,
        Err(ending) => {
            let closed = log.closed().await;
            let unstarted = End::Unwaited("the run was stopped before its turn".to_owned());
            let held = Held {
                leases: Vec::new(),
                tree: tree_of(&[], &dir),
            };
            let waited = (unstarted, ending);
            return kept_end(asked, heard, stop, waited, held, closed, handed).await;
        }
    };
    let connect = machine.connect.as_deref().unwrap_or_default();
    let asking = node(talk, connect, &allowed.reads, &log);
    let reached = match decide::unless_ended(stop, asking).await {
        Ok(Ok(reached)) => reached,
        Ok(Err(why)) => {
            let _ = log.closed().await;
            return Ok(errored(format!("the node did not answer: {why}")));
        }
        Err(ending) => {
            let _ = log.closed().await;
            return let_be(ending);
        }
    };
    if !steps.lines.is_empty() {
        let _ = log.line(LAYING);
    }
    let leased = leased(cache.as_ref(), steps, &dir).await;
    let emptied: usize = leased.iter().flatten().map(|lease| lease.emptied).sum();
    if emptied > 0 {
        let _ = log.line(&format!(
            "lines emptied to make the disk room for this run: {emptied}"
        ));
    }
    for named in backend::toolchains_told_no_cache(&machine, &steps.steps) {
        let _ = log.line(&format!(
            "the toolchain {named} holds no `env` file, so its tools keep nothing in this run's cache"
        ));
    }
    let tree = tree_of(leased.as_deref().unwrap_or_default(), &dir);
    let (bwrap, pasta) = (backend::on_path("bwrap"), backend::on_path("pasta"));
    let resolv = pasta.as_ref().map(|_| {
        wrap::resolv().unwrap_or_else(|why| {
            let said =
                format!("this run resolves no name: {why}, so its resolv.conf names no nameserver");
            let _ = log.line(&said);
            wrap::unresolved(&said)
        })
    });
    let net = pasta.as_deref().zip(resolv.as_deref());
    let launching = match &leased {
        Ok(leases) => {
            let launching = Launching {
                machine: &machine,
                reads: &reached.reads,
                dir: &dir,
                tree: &tree,
                leases,
                way: &reached.way,
                network: reached.network.link(),
            };
            let wrapping = wrapping(bwrap.as_deref(), net, &asked.runs);
            started(asked, launching, wrapping, stop).await
        }
        Err(error) => Err(error.clone()),
    };
    drop(placing);
    let leases = leased.unwrap_or_default();
    let launched = launching.and_then(|commands| {
        machine.read.shown.kept(&dir)?;
        recorded(&dir, steps, &leases)?;
        Ok(commands)
    });
    let first_closed = log.closed().await;
    let runs = &asked.runs;
    let launch = |commands: Vec<std::process::Command>| keep::launched(&dir, &commands, runs);
    let waited = match launched.and_then(launch) {
        Ok(()) => {
            let _ = heard.send(Heard::Phase(Phase::Running));
            let let_now = still_let(&allowed.place, &machine.read.shown, &dir).await;
            let (end, ending) = keep::waited(&dir, stop).await;
            (let_now.map_or_else(End::Unwaited, |()| end), ending)
        }
        Err(error) => {
            let why = format!("the run did not start: {error}");
            (End::Unwaited(why), *stop.borrow())
        }
    };
    let held = Held { leases, tree };
    let kept = kept_end(asked, heard, stop, waited, held, first_closed, handed).await;
    drop(turn);
    kept
}

/// Stops a run that started as its computer's owner changed what it may be shown, since what stops the runs that go on
/// then finds only those that run.
async fn still_let(place: &PlaceNow, shown: &Shown, dir: &Path) -> Result<(), String> {
    let (place, shown, dir) = (place.clone(), shown.clone(), dir.to_owned());
    backend::blocking(move || {
        if place.now(|place| place.lets(&shown)) {
            return Ok(());
        }
        let _ = keep::stop(&dir);
        Err(NO_LONGER_LET.to_owned())
    })
    .await
}

struct Held {
    leases: Vec<Lease>,
    tree: PathBuf,
}

async fn kept_end(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    stop: &mut watch::Receiver<Ending>,
    (end, ending): (End, Ending),
    held: Held,
    first_closed: Result<(), String>,
    handed: &Handed,
) -> Result<KeptFiles, LetGo> {
    let Asked { cache, steps, .. } = asked;
    let Held { leases, tree } = held;
    let log = Log::appended(&folder(asked).join("log"))
        .map_err(|error| format!("the run's log did not open again: {error}"));
    if let (End::Unwaited(why), Ok(log)) = (&end, &log) {
        let _ = log.line(why);
    }
    match ending {
        Ending::Dropped => {
            let_go(log, leases, cache.clone()).await;
            return Err(LetGo);
        }
        Ending::Running | Ending::Stopped => {}
    }
    let _ = heard.send(Heard::Phase(Phase::Keeping));
    let read = asked.talk.own_api.lender.told_read(&folder(asked));
    if let (false, Ok(log)) = (read.is_empty(), &log) {
        let read: Vec<ProgramId> = read.into_iter().collect();
        let _ = log.line(&format!("{READ_OF_THE_NETWORK}{}", read.join(", ")));
    }
    let used = used::of_the_one_in(&folder(asked), None);
    let (outcome, exit_code, line) = decide::ended(&end, ending, used.ran_out_of_memory);
    let seats = seats_of(&leases);
    if let Some(cache) = cache.clone() {
        let passed = outcome == Outcome::Passed;
        let names: Vec<String> = (steps.lines.iter()).map(|line| line.name.clone()).collect();
        let released = backend::blocking(move || {
            let released = leases.into_iter().map(|lease| cache.release(lease, passed));
            Ok(names.into_iter().zip(released).collect::<Vec<_>>())
        })
        .await
        .unwrap_or_default();
        for (name, released) in released {
            if let Ok(log) = &log {
                let _ = log.line(&cached(&name, released));
            }
        }
    }
    let closed = match log {
        Ok(log) => log.closed().await,
        Err(why) => Err(why),
    };
    let line = match first_closed.and(closed) {
        Ok(()) => line,
        Err(why) => format!("{line}; {why}"),
    };
    let put = match ending {
        Ending::Running => put(asked, &tree, stop, handed).await,
        Ending::Stopped | Ending::Dropped => Err(ending),
    };
    vacated(seats).await;
    match put {
        Ok(put) => Ok(put.ended(outcome, exit_code, line)),
        Err(ending) => let_be(ending),
    }
}

/// What a run left, put on the network or why it was not, and its log's last lines.
struct Put {
    outputs: Result<Vec<Output>, String>,
    tail: String,
    files: Result<Vec<KeptFile>, String>,
}

impl Put {
    fn ended(self, outcome: Outcome, exit_code: Option<i32>, line: String) -> KeptFiles {
        let (mut outcome, mut line) = (outcome, line);
        if let Err(why) = &self.outputs {
            outcome = decide::unkept(outcome);
            line = format!("{line}; not kept: the outputs were not put: {why}");
        }
        if let Err(why) = &self.files {
            outcome = decide::unkept(outcome);
            line = format!("{line}; its log and kept folders were not kept: {why}");
        }
        KeptFiles {
            outcome: outcome_of(outcome),
            exit_code,
            line,
            tail: self.tail,
            files: self.files.unwrap_or_default(),
            outputs: self.outputs.unwrap_or_default(),
            unpacked: Vec::new(),
        }
    }
}

async fn put(
    asked: &Asked,
    tree: &Path,
    stop: &mut watch::Receiver<Ending>,
    handed: &Handed,
) -> Result<Put, Ending> {
    let Asked { talk, steps, .. } = asked;
    let dir = folder(asked);
    let gathered = out::outputs(tree, &steps.keep).await;
    let outputs = put_unless_ended(talk, gathered, stop, handed).await?;
    let log = dir.join("log");
    let tail = backend::blocking(move || {
        backend::log_end(&log)
            .map(|(_, end)| decide::tail(&end))
            .map_err(|error| error.to_string())
    })
    .await
    .unwrap_or_else(|error| format!("the log's last lines were not read: {error}"));
    let gathered = out::files(&dir, tree, &steps.keep).await;
    let files = put_unless_ended(talk, gathered, stop, handed).await?;
    Ok(Put {
        outputs,
        tail,
        files,
    })
}

async fn put_unless_ended<T>(
    talk: &Talk,
    gathered: Result<out::Gathered<T>, String>,
    stop: &mut watch::Receiver<Ending>,
    handed: &Handed,
) -> Result<Result<Vec<T>, String>, Ending> {
    let gathered = match gathered {
        Ok(gathered) => gathered,
        Err(why) => return Ok(Err(why)),
    };
    let put = decide::unless_ended(stop, gathered.put(talk, handed)).await?;
    Ok(put.map(|()| gathered.named()).map_err(Unsaid::why))
}

pub(super) async fn kept_through<T, H, F>(
    heads: &watch::Receiver<H>,
    mut write: impl FnMut() -> F,
) -> Result<T, Unsaid>
where
    F: std::future::Future<Output = Result<T, Unsaid>>,
{
    let mut heads = heads.clone();
    loop {
        heads.borrow_and_update();
        let why = match write().await {
            Err(Unsaid::Unreached(why)) => why,
            done => return done,
        };
        if heads.changed().await.is_err() {
            return Err(Unsaid::Unreached(why));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use commonware_cryptography::Signer as _;
    use commonware_cryptography::ed25519::PrivateKey;

    use abi::role::halo::{Capability, Given, Line, LineUse, Step};

    use super::*;
    use crate::attached::OwnApi;
    use crate::attached::lent::Lender;
    use crate::placed::blobs::{Blobs, no_room};
    use crate::placed::tenancy::Tenancy;

    #[tokio::test]
    async fn a_keep_its_node_did_not_reach_is_written_again_at_the_nodes_next_head_and_a_refusal_is_said_at_once()
     {
        use std::sync::atomic::{AtomicU32, Ordering};
        let (head, heads) = watch::channel(0u64);
        let tries = AtomicU32::new(0);
        let kept = kept_through(&heads, || {
            let tried = tries.fetch_add(1, Ordering::SeqCst);
            if tried == 0 {
                head.send_replace(1);
            }
            async move {
                match tried {
                    0 => Err(Unsaid::Unreached("the node stopped".into())),
                    _ => Ok(tried),
                }
            }
        })
        .await;
        assert_eq!(kept, Ok(1));
        let refused: Result<u32, Unsaid> =
            kept_through(&heads, || async { Err(Unsaid::Refused("refused".into())) }).await;
        assert_eq!(refused, Err(Unsaid::Refused("refused".into())));
        drop(head);
        let gone: Result<u32, Unsaid> =
            kept_through(&heads, || async { Err(Unsaid::Unreached("away".into())) }).await;
        assert_eq!(gone, Err(Unsaid::Unreached("away".into())));
    }

    fn asked(root: &Path, name: &str) -> Asked {
        Asked {
            talk: Talk {
                client: node_client::Client::new("http://127.0.0.1:9"),
                own_api: OwnApi::new(
                    ([127, 0, 0, 1], 9).into(),
                    Arc::new(Lender::new(PrivateKey::from_seed(0), root.to_path_buf())),
                    || None,
                ),
                blobs: Blobs::kept_in(root, no_room),
                key: PrivateKey::from_seed(0),
                placing: None,
                heads: watch::channel(None).1,
            },
            root: root.to_path_buf(),
            cache: None,
            steps: Steps {
                name: name.into(),
                read: Vec::new(),
                toolchains: Vec::new(),
                connect: None,
                lines: Vec::new(),
                places: Vec::new(),
                steps: Vec::new(),
                keep: Vec::new(),
            },
            opened: Vec::new(),
            xcode: None,
            runs: Default::default(),
        }
    }

    /// `asked`, allowed every folder of this computer and all of the network in each step.
    async fn driven(asked: Asked, said: watch::Sender<Heard>, stop: watch::Receiver<Ending>) {
        let given = Given {
            powers: vec![Capability::Shell, Capability::Process],
            ..Given::default()
        };
        let allowed = Allowed {
            reads: vec![Reads::Everything; asked.steps.steps.len()],
            place: PlaceNow {
                tenancy: Arc::new(Tenancy::new(&given)),
                written: watch::channel(Default::default()).1,
                dir: asked.root.clone(),
                home: asked.root.clone(),
            },
        };
        super::driven(asked, allowed, said, stop).await;
    }

    fn ending() -> (watch::Sender<Ending>, watch::Receiver<Ending>) {
        watch::channel(Ending::Running)
    }

    fn outcome(heard: &watch::Receiver<Heard>) -> Option<RunOutcome> {
        match &*heard.borrow() {
            Heard::Kept(kept) => Some(kept.outcome),
            Heard::Phase(_) | Heard::LetGo => None,
        }
    }

    #[tokio::test]
    async fn a_run_that_ends_leaves_its_end_alone_in_its_folder_read_only_parts_cleared() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("runs").join("run");
        let locked = folder.join("out").join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("kept"), "kept").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let (said, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (_asked, stop) = ending();
        driven(asked(root.path(), "run"), said, stop).await;
        assert_eq!(outcome(&heard), Some(RunOutcome::Errored));
        let left: Vec<_> = (std::fs::read_dir(&folder).unwrap())
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, [ENDED]);
        let Ok(Found::Ended(kept)) = found(&folder) else {
            panic!("a halo started since finds the end");
        };
        assert_eq!(*heard.borrow(), Heard::Kept(kept));
    }

    #[test]
    fn what_a_run_used_stays_beside_its_end() {
        let root = tempfile::tempdir().unwrap();
        for name in [USED, "log", "end"] {
            std::fs::write(root.path().join(name), "{}").unwrap();
        }
        end_recorded(root.path(), &errored("lost".to_owned())).unwrap();
        let mut left: Vec<_> = (std::fs::read_dir(root.path()).unwrap())
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, [ENDED, USED]);
    }

    #[tokio::test]
    async fn a_run_memory_ran_out_on_ends_errored_and_says_so() {
        let root = tempfile::tempdir().unwrap();
        let mut asked = asked(root.path(), "run");
        asked.talk.client = node_client::sim::client(axum::Router::new());
        let dir = folder(&asked);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log"), "said\n").unwrap();
        let ended = r#"{"cpu_us":5,"ran_out_of_memory":true}"#;
        std::fs::write(dir.join(USED), ended).unwrap();
        let (said, _heard) = watch::channel(Heard::Phase(Phase::Running));
        let (_ask, mut stop) = ending();
        let held = Held {
            leases: Vec::new(),
            tree: dir.join(backend::TREE),
        };
        let waited = (End::Signalled, Ending::Running);
        let handed = Handed::default();
        let kept = kept_end(&asked, &said, &mut stop, waited, held, Ok(()), &handed);
        let kept = kept.await.unwrap();
        assert_eq!(kept.outcome, RunOutcome::Errored);
        assert!(kept.line.starts_with(decide::NO_MEMORY), "{}", kept.line);
    }

    #[tokio::test]
    async fn a_run_its_placement_let_go_as_it_ended_leaves_no_folder() {
        let root = tempfile::tempdir().unwrap();
        let asked = asked(root.path(), "run");
        let folder = folder(&asked);
        std::fs::create_dir_all(&folder).unwrap();
        let (said, heard) = watch::channel(Heard::Phase(Phase::Keeping));
        let (_dropped, stop) = watch::channel(Ending::Dropped);
        let kept = errored("the node did not answer".to_owned());
        recorded_and_told(&asked, &said, &stop, Ok(kept)).await;
        assert_eq!(outcome(&heard), Some(RunOutcome::Errored));
        assert!(!folder.exists());
        std::fs::create_dir_all(&folder).unwrap();
        recorded_and_told(&asked, &said, &stop, Err(LetGo)).await;
        assert_eq!(*heard.borrow(), Heard::LetGo);
        assert!(!folder.exists());
    }

    fn with_a_step(mut asked: Asked) -> Asked {
        asked.steps.steps.push(abi::role::halo::Step {
            argv: vec!["/bin/true".to_owned()],
            env: Vec::new(),
            workdir: None,
            toolchain: None,
            lines: Vec::new(),
            lend: Vec::new(),
        });
        asked
    }

    /// A node that tells of each ask it takes and answers none.
    struct Silent {
        asked: tokio::sync::mpsc::UnboundedReceiver<()>,
        client: node_client::Client,
    }

    fn silent() -> Silent {
        silent_by(node_client::sim::client)
    }

    fn silent_by(client: impl FnOnce(axum::Router) -> node_client::Client) -> Silent {
        let (tells, asked) = tokio::sync::mpsc::unbounded_channel();
        let takes = move || async move {
            tells.send(()).unwrap();
            std::future::pending::<()>().await
        };
        Silent {
            asked,
            client: client(axum::Router::new().fallback(takes)),
        }
    }

    /// A node that is away for the first ask, and serves `routes` from the next one on.
    fn away_at_first(routes: axum::Router) -> node_client::Client {
        use axum::response::IntoResponse as _;
        use std::sync::atomic::{AtomicBool, Ordering};
        let is_back = Arc::new(AtomicBool::new(false));
        let answers = move |ask: axum::extract::Request, routes: axum::middleware::Next| {
            let was_back = is_back.swap(true, Ordering::SeqCst);
            async move {
                match was_back {
                    true => routes.run(ask).await,
                    false => axum::http::StatusCode::BAD_GATEWAY.into_response(),
                }
            }
        };
        node_client::sim::client(routes.layer(axum::middleware::from_fn(answers)))
    }

    async fn heads_keep_coming(head: &watch::Sender<Option<node_client::wire::Head>>) {
        loop {
            head.send_replace(None);
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_run_that_starts_while_its_node_is_away_asks_it_again_at_its_next_head() {
        let root = tempfile::tempdir().unwrap();
        let mut node = silent_by(away_at_first);
        let (head, heads) = watch::channel(None);
        let mut asked = with_a_step(asked(root.path(), "run"));
        asked.talk.client = node.client;
        asked.talk.heads = heads;
        let (said, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (ask, stop) = ending();
        let driving = tokio::spawn(driven(asked, said, stop));
        tokio::select! {
            again = node.asked.recv() => again.expect("the run ended without asking again"),
            () = heads_keep_coming(&head) => unreachable!("heads never end"),
        }
        ask.send_replace(Ending::Stopped);
        driving.await.unwrap();
        assert_eq!(outcome(&heard), Some(RunOutcome::Cancelled));
    }

    #[tokio::test]
    async fn a_file_whose_node_is_away_is_placed_at_the_nodes_next_head() {
        use abi::role::halo::{Content, Place};
        use node_client::wire::{Served, route};
        let root = tempfile::tempdir().unwrap();
        let framed = blob::frame("part", b"placed").unwrap();
        let id = blob::id_of(abi::HashKind::Sha256, &framed).unwrap();
        let answer = abi::encode(&vec![Served::Held(framed)]);
        let serves = axum::routing::post(move || std::future::ready(answer.clone()));
        let (head, heads) = watch::channel(None);
        let mut talk = asked(root.path(), "run").talk;
        talk.client = away_at_first(axum::Router::new().route(route::BLOBS, serves));
        talk.heads = heads;
        let places = [Place {
            path: "work/input".to_owned(),
            content: Content::Blob(id),
            exec: false,
        }];
        let (_ask, mut stop) = ending();
        let tree = root.path().join(backend::TREE);
        tokio::select! {
            placed = backend::placed(&tree, &places, &talk, &mut stop) => placed.unwrap(),
            () = heads_keep_coming(&head) => unreachable!("heads never end"),
        }
        let input = std::fs::read(tree.join("work/input")).unwrap();
        assert_eq!(input, b"placed");
    }

    #[tokio::test]
    async fn blobs_whose_node_is_away_are_put_again_at_its_next_head() {
        let root = tempfile::tempdir().unwrap();
        let mut node = silent_by(away_at_first);
        let (head, heads) = watch::channel(None);
        let mut talk = asked(root.path(), "run").talk;
        talk.client = node.client;
        talk.heads = heads;
        let items = vec![("part".to_owned(), b"put".to_vec())];
        tokio::select! {
            put = out::put_bytes(&talk, root.path(), items) => panic!("it gave up: {put:?}"),
            again = node.asked.recv() => again.unwrap(),
            () = heads_keep_coming(&head) => unreachable!("heads never end"),
        }
    }

    #[tokio::test]
    async fn a_run_stopped_while_its_node_answers_nothing_ends_cancelled_and_one_dropped_is_let_go()
    {
        for (asks, end) in [
            (Ending::Stopped, Some(RunOutcome::Cancelled)),
            (Ending::Dropped, None),
        ] {
            let root = tempfile::tempdir().unwrap();
            let mut node = silent();
            let mut asked = with_a_step(asked(root.path(), "run"));
            asked.talk.client = node.client;
            let (said, heard) = watch::channel(Heard::Phase(Phase::Placing));
            let (ask, stop) = ending();
            let driving = tokio::spawn(driven(asked, said, stop));
            node.asked.recv().await.unwrap();
            ask.send_replace(asks);
            driving.await.unwrap();
            assert_eq!(outcome(&heard), end, "{asks:?}");
        }
    }

    #[tokio::test]
    async fn a_run_stopped_while_what_it_left_is_put_ends_cancelled_and_keeps_nothing() {
        let root = tempfile::tempdir().unwrap();
        let mut node = silent();
        let mut asked = asked(root.path(), "run");
        asked.talk.client = node.client;
        let dir = folder(&asked);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log"), "said\n").unwrap();
        let (said, _heard) = watch::channel(Heard::Phase(Phase::Running));
        let (ask, mut stop) = ending();
        let held = Held {
            leases: Vec::new(),
            tree: dir.join(backend::TREE),
        };
        let waited = (End::Exited(0), Ending::Running);
        let handed = Handed::default();
        let keeping = kept_end(&asked, &said, &mut stop, waited, held, Ok(()), &handed);
        let stopped_once_putting = async {
            node.asked.recv().await.unwrap();
            ask.send_replace(Ending::Stopped);
        };
        let (kept, ()) = futures::join!(keeping, stopped_once_putting);
        let cancelled = unrun(RunOutcome::Cancelled, decide::STOPPED.to_owned());
        assert_eq!(kept, Ok(cancelled));
    }

    #[tokio::test]
    async fn a_run_stopped_before_it_ended_asks_its_node_to_hold_nothing() {
        let root = tempfile::tempdir().unwrap();
        let mut node = silent();
        let mut asked = asked(root.path(), "run");
        asked.talk.client = node.client;
        let dir = folder(&asked);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("log"), "said\n").unwrap();
        let (said, _heard) = watch::channel(Heard::Phase(Phase::Running));
        let (ask, mut stop) = ending();
        ask.send_replace(Ending::Stopped);
        let held = Held {
            leases: Vec::new(),
            tree: dir.join(backend::TREE),
        };
        let waited = (End::Signalled, Ending::Stopped);
        let handed = Handed::default();
        let kept = tokio::select! {
            kept = kept_end(&asked, &said, &mut stop, waited, held, Ok(()), &handed) => kept,
            _ = node.asked.recv() => panic!("a stopped run asked its node"),
        };
        let cancelled = unrun(RunOutcome::Cancelled, decide::STOPPED.to_owned());
        assert_eq!(kept, Ok(cancelled));
    }

    #[tokio::test]
    async fn a_runs_end_is_told_before_what_it_left_is_looked_up() {
        use chain_frame::frame::{Frame, Signing as _};
        let root = tempfile::tempdir().unwrap();
        let (_no_head_comes, heads) = watch::channel(None);
        let mut asked = asked(root.path(), "run");
        asked.talk.heads = heads;
        std::fs::create_dir_all(folder(&asked)).unwrap();
        let anchor = abi::chain::Tip {
            height: 1,
            id: [0; 32],
        };
        let key = PrivateKey::from_seed(0);
        let frame = Frame::sign(&key, b"duckpond", anchor, None, "blobs", Vec::new());
        let framed = blob::frame("program", b"built").unwrap();
        let handed = Handed::default();
        handed.note(&frame, vec![blob::contract::Entry::of(&framed).unwrap()]);
        let (said, mut heard) = watch::channel(Heard::Phase(Phase::Keeping));
        let (_ask, stop) = ending();
        let cancelled = unrun(RunOutcome::Cancelled, decide::STOPPED.to_owned());
        let told = Heard::Kept(cancelled.clone());
        tokio::select! {
            () = over(&asked, &said, &stop, Ok(cancelled), handed) => {
                panic!("what it left was settled with no head to look it up at")
            }
            heard = heard.wait_for(|heard| *heard == told) => assert!(heard.is_ok()),
        }
    }

    #[tokio::test]
    async fn a_run_stopped_while_another_builds_at_its_lines_path_ends_cancelled_and_holds_no_turn()
    {
        let root = tempfile::tempdir().unwrap();
        let cache = Arc::new(Cache::lending(&root.path().join("cache")).unwrap());
        let mut asked = asked(root.path(), "run");
        asked.cache = Some(cache.clone());
        asked.steps.lines = vec![Line {
            name: "core".into(),
            at: "cache".into(),
        }];
        asked.steps.steps = vec![Step {
            argv: vec!["true".into()],
            env: Vec::new(),
            workdir: None,
            toolchain: None,
            lines: vec![LineUse {
                line: 0,
                writes: false,
            }],
            lend: Vec::new(),
        }];
        let line = leasings(&asked.steps, &folder(&asked)).remove(0);
        let Place::Seated(another) = cache.turn(&line) else {
            panic!("no run is at the line's path yet");
        };
        let (said, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (ask, stop) = ending();
        ask.send_replace(Ending::Stopped);
        driven(asked, said, stop).await;
        let outcome = match &*heard.borrow() {
            Heard::Kept(kept) => Some(kept.outcome),
            Heard::Phase(_) | Heard::LetGo => None,
        };
        assert_eq!(outcome, Some(RunOutcome::Cancelled));
        drop(another);
        assert!(matches!(cache.turn(&line), Place::Seated(_)));
    }

    #[tokio::test]
    async fn a_runs_inputs_stay_held_until_its_placing_ends_and_no_longer() {
        let root = tempfile::tempdir().unwrap();
        let reads = Arc::new(super::super::super::retain::Reads::default());
        let mut asked = asked(root.path(), "run");
        asked.talk.placing = Some(reads.begin(9));
        assert_eq!(reads.lowest(), Some(9));
        let (said, _heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (_asked, stop) = ending();
        driven(asked, said, stop).await;
        assert_eq!(reads.lowest(), None);
    }

    #[tokio::test]
    async fn a_run_whose_node_has_not_answered_has_said_in_its_log_what_it_asks() {
        let root = tempfile::tempdir().unwrap();
        let mut silent = silent();
        let mut asked = asked(root.path(), "run");
        asked.talk.client = silent.client;
        let dir = folder(&asked);
        let log = backend::opened(&dir).await.unwrap();
        tokio::select! {
            _ = node(&asked.talk, &[], &[], &log) => unreachable!("the node never answers"),
            asked = silent.asked.recv() => asked.unwrap(),
        }
        log.closed().await.unwrap();
        let said = std::fs::read_to_string(dir.join("log")).unwrap();
        assert!(said.trim_end().ends_with(ASKING), "{said}");
    }
}
