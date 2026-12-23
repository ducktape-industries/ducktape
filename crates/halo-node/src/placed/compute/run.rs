//! One confined run from its ask to what it kept: its tree in its folder or its first line's seat,
//! its files placed, its steps handed to its keeper and waited on (by any halo that finds its
//! folder), each line's cache kept as its layer or cleared, and its log and kept folders put.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::role::halo::{KeptFiles, Phase, RunOutcome, Steps};
use node_client::endpoint::{Endpoint, Scheme};
use tokio::sync::{oneshot, watch};

use super::backend::{self, Wrapping};
use super::cache::{Cache, Ended, Lease, Leasing, Released, Unadded, removed};
use super::decide::{self, End, Ending, Outcome, Unsaid};
use super::keep;
use super::log::Log;
use super::seats::{Place, Turn};
use super::wrap;
use super::{Machine, Talk, out};

const ASKED: &str = "asked";
const LEASES: &str = "leases";
const ASKED_WRITING: &str = "asked.new";
const ASKING: &str = "asking the node where its members answer";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    Phase(Phase),
    Kept(KeptFiles),
    LetGo,
}

pub(crate) struct Asked {
    pub(crate) talk: Talk,
    pub(crate) root: PathBuf,
    pub(crate) cache: Option<Arc<Cache>>,
    pub(crate) steps: Steps,
    pub(crate) opened: Vec<PathBuf>,
    pub(crate) xcode: Option<super::ready::Xcode>,
    pub(crate) runs: Option<PathBuf>,
}

pub(crate) struct Found {
    pub(crate) steps: Steps,
    pub(crate) leases: Vec<Lease>,
}

pub(crate) fn found(dir: &Path) -> Result<Found, String> {
    let asked = std::fs::read(dir.join(ASKED)).map_err(|error| error.to_string())?;
    let steps = abi::decode::<Steps>(&asked)
        .map_err(|_| "the run's ask kept in its folder does not read".to_owned())?;
    let leases = match std::fs::read(dir.join(LEASES)) {
        Ok(text) => serde_json::from_slice(&text).map_err(|error| error.to_string())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.to_string()),
    };
    Ok(Found { steps, leases })
}

pub(crate) fn recorded(dir: &Path, steps: &Steps, leases: &[Lease]) -> Result<(), String> {
    let said = |error: std::io::Error| format!("the run was not kept in its folder: {error}");
    if !leases.is_empty() {
        let text = serde_json::to_vec(leases).map_err(|error| error.to_string())?;
        std::fs::write(dir.join(LEASES), text).map_err(said)?;
    }
    std::fs::write(dir.join(ASKED_WRITING), abi::encode(steps)).map_err(said)?;
    std::fs::rename(dir.join(ASKED_WRITING), dir.join(ASKED)).map_err(said)
}

pub(crate) async fn driven(
    mut asked: Asked,
    heard: watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
) {
    let placing = asked.talk.placing.take();
    let finished = finished(&asked, &heard, stop, placing).await;
    cleared_and_told(&asked, &heard, finished).await;
}

pub(crate) async fn taken_up(
    asked: Asked,
    leases: Vec<Lease>,
    heard: watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
) {
    let finished = kept_on(&asked, leases, &heard, stop).await;
    cleared_and_told(&asked, &heard, finished).await;
}

async fn kept_on(
    asked: &Asked,
    leases: Vec<Lease>,
    heard: &watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
) -> Heard {
    let dir = folder(asked);
    let tree = tree_of(&leases, &dir);
    let first = leases.first().zip(asked.cache.as_ref());
    let turn = first.and_then(|(lease, cache)| cache.turn_of_a_found_run(lease));
    let waited = keep::waited(&dir, stop).await;
    let _ = heard.send(Heard::Phase(Phase::Running));
    let held = Held { leases, tree };
    let kept = kept_end(asked, heard, waited, held, Ok(())).await;
    drop(turn);
    kept
}

async fn cleared_and_told(asked: &Asked, heard: &watch::Sender<Heard>, finished: Heard) {
    let folder = folder(asked);
    let cleared = backend::blocking(move || removed(&folder)).await;
    if let Err(error) = cleared {
        tracing::warn!(
            target: super::TARGET,
            event = "run_folder_unremoved",
            %error,
            "a run's folder stayed after its run ended"
        );
    }
    let _ = heard.send(finished);
}

fn folder(asked: &Asked) -> PathBuf {
    asked.root.join("runs").join(&asked.steps.name)
}

fn tree_of(leases: &[Lease], dir: &Path) -> PathBuf {
    let seat = leases.first().and_then(|lease| lease.seat.as_deref());
    seat.unwrap_or(dir).join(backend::TREE)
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

fn errored(line: String) -> Heard {
    Heard::Kept(KeptFiles {
        outcome: RunOutcome::Errored,
        exit_code: None,
        line,
        tail: String::new(),
        files: Vec::new(),
        outputs: Vec::new(),
        unpacked: Vec::new(),
    })
}

fn unkept_summary(summary: String, unkept: &[String]) -> String {
    if unkept.is_empty() {
        return summary;
    }
    format!("{summary}; not kept: {}", unkept.join("; "))
}

async fn node(talk: &Talk, connect: &[u16], log: &Log) -> Result<Reached, String> {
    let _ = log.line(ASKING);
    let (members, network) = members(talk).await?;
    Ok(Reached {
        node: reached(&members, connect),
        network,
    })
}

pub(crate) async fn members(talk: &Talk) -> Result<(Vec<String>, Option<String>), String> {
    let status = talk
        .client
        .status()
        .await
        .map_err(|error| error.to_string())?;
    let seated = node_client::seating(&talk.client, &talk.key, &status)
        .await
        .map_err(|error| error.to_string())?;
    let members: Vec<String> = (seated.seats.into_iter())
        .filter_map(|seat| seat.https)
        .collect();
    let chain = ducklink::ChainId::of(&status.network, &status.genesis);
    Ok((members, chain.map(|chain| chain.authority())))
}

struct Reached {
    node: Option<String>,
    network: Option<String>,
}

pub(crate) fn reached(members: &[String], connect: &[u16]) -> Option<String> {
    let web = |scheme| match scheme {
        Scheme::Wss => Some("https"),
        Scheme::Ws => Some("http"),
        Scheme::Tcp | Scheme::Tls => None,
    };
    members
        .iter()
        .filter_map(|address| address.parse::<Endpoint>().ok())
        .filter(|endpoint| connect.contains(&endpoint.port))
        .find_map(|endpoint| {
            Some(format!(
                "{}://{}",
                web(endpoint.scheme)?,
                endpoint.authority()
            ))
        })
}

fn machine_of(asked: &Asked) -> Machine {
    let Asked {
        steps,
        xcode,
        opened,
        ..
    } = asked;
    Machine {
        read: steps.read.iter().map(PathBuf::from).collect(),
        opened: opened.clone(),
        connect: steps.connect.clone(),
        toolchains: (steps.toolchains.iter())
            .map(|(name, path)| (name.clone(), PathBuf::from(path)))
            .collect(),
        xcode: xcode.clone(),
    }
}

fn written_by_a_step(steps: &Steps, line: usize) -> bool {
    let uses = steps.steps.iter().flat_map(|step| &step.lines);
    uses.filter(|used| used.line as usize == line)
        .any(|used| used.writes)
}

fn leasings(steps: &Steps) -> Vec<Leasing> {
    (steps.lines.iter().enumerate())
        .map(|(index, line)| Leasing {
            line: line.name.clone(),
            writes: written_by_a_step(steps, index),
        })
        .collect()
}

async fn first_line_in_turn(
    cache: Option<&Arc<Cache>>,
    steps: &Steps,
    log: &Log,
    stop: &mut oneshot::Receiver<Ending>,
) -> Result<Option<Turn>, Ending> {
    let first = leasings(steps).into_iter().next();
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
    tokio::select! {
        turn = next => Ok(turn.ok()),
        ending = stop => Err(ending.unwrap_or(Ending::Dropped)),
    }
}

async fn leased(cache: Option<&Arc<Cache>>, steps: &Steps) -> Result<Vec<Lease>, String> {
    if steps.lines.is_empty() {
        return Ok(Vec::new());
    }
    let cache = cache
        .cloned()
        .ok_or("this halo keeps no cache for the run's lines")?;
    let leasings = leasings(steps);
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

fn cached(line: &str, released: Result<Ended, String>) -> String {
    let ended = match released {
        Ok(ended) => ended,
        Err(error) => return format!("the cache did not take line {line}: {error}"),
    };
    let said = match ended.released {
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
    };
    match ended.emptied {
        0 => said,
        lines => {
            format!("{said}; lines emptied to leave the disk room to build this one again: {lines}")
        }
    }
}

fn wrapping<'a>(
    bwrap: Option<&'a Path>,
    net: Option<(&'a Path, &'a str)>,
    runs: Option<&'a Path>,
) -> Result<Wrapping<'a>, String> {
    match super::System::THIS {
        super::System::Linux => {
            let bwrap = bwrap.ok_or(
                "bwrap is not on this computer's PATH: a confined run starts only inside it",
            )?;
            runs.ok_or("the halo made no cgroup for its runs to enter")?;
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

async fn let_go(log: Result<Log, String>, leases: Vec<Lease>, cache: Option<Arc<Cache>>) -> Heard {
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
    Heard::LetGo
}

struct Launching<'a> {
    machine: &'a Machine,
    dir: &'a Path,
    tree: &'a Path,
    leases: &'a [Lease],
    node: Option<&'a str>,
    network: Option<&'a str>,
}

async fn started(
    asked: &Asked,
    launching: Launching<'_>,
    wrapping: Result<Wrapping<'_>, String>,
) -> Result<Vec<std::process::Command>, String> {
    let Launching {
        machine,
        dir,
        tree,
        leases,
        node,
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
        backend::blocking(move || keep::imaged(&root, &dir)).await?;
    }
    backend::placed(tree, &asked.steps.places, &asked.talk).await?;
    let run = backend::Run {
        machine,
        dir,
        tree,
        steps: &asked.steps,
        lines: &lines,
        node,
        network,
    };
    backend::launched(&run, &wrapping, wrap::inner)
}

async fn finished(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    mut stop: oneshot::Receiver<Ending>,
    placing: Option<super::super::retain::Reading>,
) -> Heard {
    let Asked {
        talk,
        root,
        cache,
        steps,
        ..
    } = asked;
    if let Err(error) = super::group::private_root(root) {
        return errored(format!("the run's folder is not private: {error}"));
    }
    let machine = machine_of(asked);
    if let Err(why) = backend::checked(steps, &machine) {
        return errored(format!("the run does not read: {why}"));
    }
    let dir = folder(asked);
    let log = match backend::opened(&dir).await {
        Ok(log) => log,
        Err(why) => return errored(format!("the run's log was not opened: {why}")),
    };
    let turn = match first_line_in_turn(cache.as_ref(), steps, &log, &mut stop).await {
        Ok(turn) => turn,
        Err(ending) => {
            let closed = log.closed().await;
            let unstarted = End::Unwaited("the run was stopped before its turn".to_owned());
            let held = Held {
                leases: Vec::new(),
                tree: tree_of(&[], &dir),
            };
            return kept_end(asked, heard, (unstarted, ending), held, closed).await;
        }
    };
    let connect = machine.connect.clone().unwrap_or_default();
    let reached = match node(talk, &connect, &log).await {
        Ok(reached) => reached,
        Err(why) => {
            let _ = log.closed().await;
            return errored(format!("the node did not answer: {why}"));
        }
    };
    let leased = leased(cache.as_ref(), steps).await;
    let emptied: usize = leased.iter().flatten().map(|lease| lease.emptied).sum();
    if emptied > 0 {
        let _ = log.line(&format!(
            "this run builds from nothing; lines emptied to make the disk room for it: {emptied}"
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
                dir: &dir,
                tree: &tree,
                leases,
                node: reached.node.as_deref(),
                network: reached.network.as_deref(),
            };
            let wrapping = wrapping(bwrap.as_deref(), net, asked.runs.as_deref());
            started(asked, launching, wrapping).await
        }
        Err(error) => Err(error.clone()),
    };
    drop(placing);
    let leases = leased.unwrap_or_default();
    let launched = launching.and_then(|commands| {
        recorded(&dir, steps, &leases)?;
        Ok(commands)
    });
    let first_closed = log.closed().await;
    let runs = asked.runs.as_deref();
    let launch = |commands: Vec<std::process::Command>| keep::launched(&dir, &commands, runs);
    let waited = match launched.and_then(launch) {
        Ok(()) => {
            let _ = heard.send(Heard::Phase(Phase::Running));
            keep::waited(&dir, stop).await
        }
        Err(error) => {
            let why = format!("the run did not start: {error}");
            (End::Unwaited(why), decide::unstarted(stop.try_recv()))
        }
    };
    let held = Held { leases, tree };
    let kept = kept_end(asked, heard, waited, held, first_closed).await;
    drop(turn);
    kept
}

struct Held {
    leases: Vec<Lease>,
    tree: PathBuf,
}

async fn kept_end(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    (end, ending): (End, Ending),
    held: Held,
    first_closed: Result<(), String>,
) -> Heard {
    let Asked {
        talk, cache, steps, ..
    } = asked;
    let Held { leases, tree } = held;
    let dir = folder(asked);
    let log = Log::appended(&dir.join("log"))
        .map_err(|error| format!("the run's log did not open again: {error}"));
    if let (End::Unwaited(why), Ok(log)) = (&end, &log) {
        let _ = log.line(why);
    }
    match ending {
        Ending::Dropped => return let_go(log, leases, cache.clone()).await,
        Ending::Running | Ending::Stopped => {}
    }
    let _ = heard.send(Heard::Phase(Phase::Keeping));
    let (mut outcome, exit_code, line) = decide::ended(&end, ending);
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
    let mut unkept = Vec::new();
    let outputs = match kept_through(&talk.heads, || out::outputs(talk, &tree, &steps.keep)).await {
        Ok(named) => named,
        Err(error) => {
            unkept.push(format!("the outputs were not put: {}", Unsaid::why(error)));
            outcome = decide::unkept(outcome);
            Vec::new()
        }
    };
    let log = dir.join("log");
    let tail = backend::blocking(move || {
        backend::log_end(&log)
            .map(|(_, end)| decide::tail(&end))
            .map_err(|error| error.to_string())
    })
    .await
    .unwrap_or_else(|error| format!("the log's last lines were not read: {error}"));
    let written = kept_through(&talk.heads, || out::written(talk, &dir, &tree, &steps.keep)).await;
    vacated(seats).await;
    match written {
        Ok(files) => Heard::Kept(KeptFiles {
            outcome: outcome_of(outcome),
            exit_code,
            line: unkept_summary(line, &unkept),
            tail,
            files,
            outputs,
            unpacked: Vec::new(),
        }),
        Err(error) => Heard::Kept(KeptFiles {
            outcome: outcome_of(decide::unkept(outcome)),
            exit_code,
            line: format!(
                "{line}; its log and kept folders were not kept: {}",
                Unsaid::why(error)
            ),
            tail,
            files: Vec::new(),
            outputs,
            unpacked: Vec::new(),
        }),
    }
}

async fn kept_through<T, H, F>(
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

    use abi::role::halo::{Line, LineUse, Step};

    use super::*;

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
            runs: None,
        }
    }

    #[tokio::test]
    async fn a_run_that_ends_takes_its_folder_with_it_read_only_parts_included() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("runs").join("run");
        let locked = folder.join("out").join("locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(locked.join("kept"), "kept").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let (said, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (_stop, stopped) = oneshot::channel();
        driven(asked(root.path(), "run"), said, stopped).await;
        let outcome = match &*heard.borrow() {
            Heard::Kept(kept) => Some(kept.outcome),
            Heard::Phase(_) | Heard::LetGo => None,
        };
        assert_eq!(outcome, Some(RunOutcome::Errored));
        assert!(!folder.exists());
        assert!(root.path().join("runs").exists());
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
        let line = leasings(&asked.steps).remove(0);
        let Place::Seated(another) = cache.turn(&line) else {
            panic!("no run is at the line's path yet");
        };
        let (said, heard) = watch::channel(Heard::Phase(Phase::Placing));
        let (stop, stopped) = oneshot::channel();
        stop.send(Ending::Stopped).unwrap();
        driven(asked, said, stopped).await;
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
        let (_stop, stopped) = oneshot::channel();
        driven(asked, said, stopped).await;
        assert_eq!(reads.lowest(), None);
    }

    #[tokio::test]
    async fn a_run_whose_node_has_not_answered_has_said_in_its_log_what_it_asks() {
        let root = tempfile::tempdir().unwrap();
        let at = root.path().join("node");
        let listener = tokio::net::UnixListener::bind(&at).unwrap();
        let mut asked = asked(root.path(), "run");
        asked.talk.client = node_client::Client::over_unix(at).unwrap();
        let dir = folder(&asked);
        let log = backend::opened(&dir).await.unwrap();
        let reached = tokio::select! {
            _ = node(&asked.talk, &[], &log) => unreachable!("the node never answers"),
            reached = listener.accept() => reached.unwrap(),
        };
        log.closed().await.unwrap();
        let said = std::fs::read_to_string(dir.join("log")).unwrap();
        assert!(said.trim_end().ends_with(ASKING), "{said}");
        drop(reached);
    }
}
