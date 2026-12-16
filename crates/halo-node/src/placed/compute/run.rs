//! One confined run from its ask to what it kept: its tree in its folder or its line's seat, its
//! inputs placed, its command handed to its keeper and waited on (by any halo that finds its folder),
//! its cache folder kept as its line's layer or cleared, and its log, out and packs put as chunks.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::role::halo::{Confined, KeptFiles, Phase, RunOutcome};
use tokio::sync::{oneshot, watch};

use super::backend::{self, Forge, Outputs, Workload, Wrapping};
use super::cache::{Cache, Caching, Ended, Lease, Released, Unadded, removed};
use super::decide::{self, End, Ending, Outcome, Unsaid};
use super::keep;
use super::log::Log;
use super::wrap;

const ASKED: &str = "asked";
const LEASE: &str = "lease";
const ASKED_WRITING: &str = "asked.new";
const ASKING: &str = "asking the node which chain this is and where its members answer";
use super::{Machine, Talk, out};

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
    pub(crate) confined: Confined,
    pub(crate) opened: Vec<PathBuf>,
    pub(crate) xcode: Option<super::ready::Xcode>,
    pub(crate) runs: Option<PathBuf>,
}

pub(crate) struct Found {
    pub(crate) confined: Confined,
    pub(crate) lease: Option<Lease>,
}

pub(crate) fn found(dir: &Path) -> Result<Found, String> {
    let asked = std::fs::read(dir.join(ASKED)).map_err(|error| error.to_string())?;
    let confined = abi::decode::<Confined>(&asked)
        .map_err(|_| "the run's ask kept in its folder does not read".to_owned())?;
    let lease = match std::fs::read(dir.join(LEASE)) {
        Ok(text) => Some(serde_json::from_slice(&text).map_err(|error| error.to_string())?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.to_string()),
    };
    Ok(Found { confined, lease })
}

pub(crate) fn recorded(
    dir: &Path,
    confined: &Confined,
    leased: &Result<Option<Lease>, String>,
) -> Result<(), String> {
    let said = |error: std::io::Error| format!("the run was not kept in its folder: {error}");
    if let Ok(Some(lease)) = leased {
        let text = serde_json::to_vec(lease).map_err(|error| error.to_string())?;
        std::fs::write(dir.join(LEASE), text).map_err(said)?;
    }
    std::fs::write(dir.join(ASKED_WRITING), abi::encode(confined)).map_err(said)?;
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
    lease: Option<Lease>,
    heard: watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
) {
    let finished = kept_on(&asked, lease, &heard, stop).await;
    cleared_and_told(&asked, &heard, finished).await;
}

async fn kept_on(
    asked: &Asked,
    lease: Option<Lease>,
    heard: &watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
) -> Heard {
    let read = serde_json::from_slice(&asked.confined.workload).map_err(|error| error.to_string());
    let dir = folder(asked);
    let leased = Ok(lease);
    let (seat, tree) = seated(&leased, &dir);
    let waited = keep::waited(&dir, stop).await;
    let workload = match read.and_then(|read| Workload::read(&read)) {
        Ok(workload) => workload,
        Err(why) => return errored(format!("the run does not read: {why}")),
    };
    let _ = heard.send(Heard::Phase(Phase::Running));
    let held = Held { leased, seat, tree };
    kept_end(asked, heard, &workload, waited, held, Ok(())).await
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
    asked.root.join("runs").join(&asked.confined.name)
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

fn unpacked_summary(summary: String, unpacked: &[String]) -> String {
    if unpacked.is_empty() {
        return summary;
    }
    format!("{summary}; not packed: {}", unpacked.join("; "))
}

async fn forge(talk: &Talk, log: &Log) -> Result<Forge, String> {
    let _ = log.line(ASKING);
    let status = talk
        .client
        .status()
        .await
        .map_err(|error| error.to_string())?;
    let chain = format!("{}-{}", status.network, hex::encode(&status.genesis[..4]));
    let seated = node_client::seating(&talk.client, &talk.key, &status)
        .await
        .map_err(|error| error.to_string())?;
    Ok(Forge {
        chain,
        node: talk.reachable_base.clone(),
        members: seated
            .seats
            .into_iter()
            .filter_map(|seat| seat.https)
            .collect(),
    })
}

fn machine_of(asked: &Asked, helper: PathBuf) -> Machine {
    let Asked {
        root,
        confined,
        xcode,
        ..
    } = asked;
    Machine {
        read: confined.read.iter().map(PathBuf::from).collect(),
        opened: asked.opened.clone(),
        connect: confined.connect.clone(),
        toolchains: (confined.toolchains.iter())
            .map(|(name, path)| (name.clone(), PathBuf::from(path)))
            .collect(),
        helper,
        mirrors: backend::mirrors(root),
        xcode: xcode.clone(),
    }
}

async fn leased(
    cache: Option<&Arc<Cache>>,
    requester: u64,
    caching: &Caching,
) -> Result<Option<Lease>, String> {
    let Some(cache) = cache.cloned() else {
        return Ok(None);
    };
    let caching = caching.clone();
    backend::blocking(move || cache.lease(requester, &caching))
        .await
        .map(Some)
}

fn cached(released: Result<Ended, String>) -> String {
    let ended = match released {
        Ok(ended) => ended,
        Err(error) => return format!("the cache did not take this run's changes: {error}"),
    };
    let said = match ended.released {
        Released::Added(layer) => {
            format!("the cache keeps this run's changes as its layer {layer:016x}")
        }
        Released::Unadded(Unadded::Failed) => {
            "the cache keeps nothing of this run: it did not pass".to_owned()
        }
        Released::Unadded(Unadded::Reset) => {
            "the cache keeps nothing of this run: its line emptied past its bound after the run began".to_owned()
        }
        Released::Unadded(Unadded::Read) => {
            "the cache keeps nothing of this run: it only read its line".to_owned()
        }
        Released::Unadded(Unadded::Beside) => {
            "the cache keeps nothing of this run: another run of its line held the line's folder, so it built from nothing beside it".to_owned()
        }
        Released::Unadded(Unadded::Uncloneable) => {
            "the cache keeps nothing of this run: it left in its cache what a clone cannot carry (a socket, FIFO or device, or a file or folder its owner cannot read)".to_owned()
        }
    };
    match ended.emptied {
        0 => said,
        lines => format!(
            "{said}; {lines} least recently leased lines emptied to keep the cache within its bound"
        ),
    }
}

fn wrapping<'a>(
    bwrap: Option<&'a Path>,
    cache: Option<&'a Path>,
    net: Option<(&'a Path, &'a str)>,
    runs: Option<&'a Path>,
) -> Result<Wrapping<'a>, String> {
    match super::System::THIS {
        super::System::Linux => {
            let bwrap = bwrap.ok_or(
                "bwrap is not on this computer's PATH: a confined run starts only inside it",
            )?;
            runs.ok_or("the halo made no cgroup for its runs to enter")?;
            Ok(Wrapping::Bubblewrap { bwrap, cache, net })
        }
        super::System::Mac | super::System::Other => Ok(Wrapping::Bare { cache }),
    }
}

fn seated(leased: &Result<Option<Lease>, String>, dir: &Path) -> (Option<PathBuf>, PathBuf) {
    let seat = match leased {
        Ok(Some(lease)) => lease.seat.clone(),
        Ok(None) | Err(_) => None,
    };
    let tree = seat.clone().unwrap_or_else(|| dir.to_path_buf());
    (seat, tree)
}

async fn vacated(seat: Option<PathBuf>) {
    let Some(seat) = seat else {
        return;
    };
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

async fn let_go(
    log: Result<Log, String>,
    leased: Result<Option<Lease>, String>,
    seat: Option<PathBuf>,
    cache: Option<Arc<Cache>>,
) -> Heard {
    if let Ok(log) = log {
        let _ = log.closed().await;
    }
    if let (Ok(Some(lease)), Some(cache)) = (leased, cache) {
        let _ = backend::blocking(move || cache.release(lease, false)).await;
    }
    vacated(seat).await;
    Heard::LetGo
}

async fn finished(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
    placing: Option<super::super::retain::Reading>,
) -> Heard {
    let Asked {
        talk,
        root,
        cache,
        confined,
        ..
    } = asked;
    let name = &confined.name;
    let read = serde_json::from_slice(&confined.workload).map_err(|error| error.to_string());
    let workload = match read.and_then(|asked| Workload::read(&asked)) {
        Ok(workload) => workload,
        Err(why) => return errored(format!("the run does not read: {why}")),
    };
    if let Err(error) = super::group::private_root(root) {
        return errored(format!("the run's folder is not private: {error}"));
    }
    let helper = match backend::helper(root, name) {
        Ok(helper) => helper,
        Err(why) => return errored(format!("the node keeps no git-remote-duck: {why}")),
    };
    let machine = machine_of(asked, helper);
    if let Some(why) = backend::refuses(&workload, &machine.toolchains) {
        return errored(why);
    }
    let dir = folder(asked);
    let log = match backend::opened(&dir).await {
        Ok(log) => log,
        Err(why) => return errored(format!("the run's log was not opened: {why}")),
    };
    let forge = match forge(talk, &log).await {
        Ok(forge) => forge,
        Err(why) => {
            let _ = log.closed().await;
            return errored(format!("the node did not answer: {why}"));
        }
    };
    let leased = leased(cache.as_ref(), confined.requester, &workload.caching).await;
    let (seat, tree) = seated(&leased, &dir);
    let made = {
        let tree = tree.clone();
        backend::blocking(move || backend::made(&tree)).await
    };
    let (bwrap, pasta) = (backend::on_path("bwrap"), backend::on_path("pasta"));
    let made = match (made, &bwrap) {
        (Ok(()), Some(_)) => {
            let (root, tree) = (asked.root.clone(), tree.clone());
            backend::blocking(move || keep::imaged(&root, &tree)).await
        }
        (made, _) => made,
    };
    let resolv = pasta.as_ref().map(|_| {
        wrap::resolv().unwrap_or_else(|why| {
            let said =
                format!("this run resolves no name: {why}, so its resolv.conf names no nameserver");
            let _ = log.line(&said);
            wrap::unresolved(&said)
        })
    });
    let started = match (&leased, made) {
        (Ok(lease), Ok(())) => {
            let lent = lease.as_ref().map(|lease| lease.cache.as_path());
            let net = pasta.as_deref().zip(resolv.as_deref());
            match wrapping(bwrap.as_deref(), lent, net, asked.runs.as_deref()) {
                Ok(wrapping) => {
                    backend::start(&machine, &tree, &workload, talk, &forge, &log, wrapping).await
                }
                Err(why) => Err(why),
            }
        }
        (Ok(_), Err(why)) => Err(format!("the run's tree was not made: {why}")),
        (Err(error), _) => Err(error.clone()),
    };
    drop(placing);
    let launched = started.and_then(|command| {
        recorded(&dir, confined, &leased)?;
        Ok(command)
    });
    let first_closed = log.closed().await;
    let runs = asked.runs.as_deref();
    let launch = |command| keep::launched(&dir, &command, &keep::Keeping::Run, runs);
    let waited = match launched.and_then(launch) {
        Ok(()) => {
            let _ = heard.send(Heard::Phase(Phase::Running));
            keep::waited(&dir, stop).await
        }
        Err(error) => {
            let mut stop = stop;
            let why = format!("the run did not start: {error}");
            (End::Unwaited(why), decide::unstarted(stop.try_recv()))
        }
    };
    let held = Held { leased, seat, tree };
    kept_end(asked, heard, &workload, waited, held, first_closed).await
}

struct Held {
    leased: Result<Option<Lease>, String>,
    seat: Option<PathBuf>,
    tree: PathBuf,
}

async fn kept_end(
    asked: &Asked,
    heard: &watch::Sender<Heard>,
    workload: &Workload,
    (end, ending): (End, Ending),
    held: Held,
    first_closed: Result<(), String>,
) -> Heard {
    let Asked {
        talk,
        cache,
        confined,
        ..
    } = asked;
    let Held { leased, seat, tree } = held;
    let dir = folder(asked);
    let log = Log::appended(&dir.join("log"))
        .map_err(|error| format!("the run's log did not open again: {error}"));
    if let (End::Unwaited(why), Ok(log)) = (&end, &log) {
        let _ = log.line(why);
    }
    match ending {
        Ending::Dropped => return let_go(log, leased, seat, cache.clone()).await,
        Ending::Running | Ending::Stopped => {}
    }
    let _ = heard.send(Heard::Phase(Phase::Keeping));
    let (mut outcome, exit_code, line) = decide::ended(&end, ending);
    if let (Ok(Some(lease)), Some(cache)) = (leased, cache.clone()) {
        let passed = outcome == Outcome::Passed;
        let released = backend::blocking(move || cache.release(lease, passed)).await;
        let said = cached(released);
        if let Ok(log) = &log {
            let _ = log.line(&said);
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
    let listed = tree.clone();
    let (packs, mut unpacked) = backend::blocking(move || Ok(backend::packs(&listed)))
        .await
        .unwrap_or_else(|error| (Vec::new(), vec![error]));
    let outputs = match &workload.outputs {
        Outputs::Files => Vec::new(),
        Outputs::Blobs { kind } => {
            match kept_through(&talk.heads, || out::outputs(talk, &tree, kind)).await {
                Ok(named) => named,
                Err(error) => {
                    let why = Unsaid::why(error);
                    unpacked.push(format!("the outputs were not put: {why}"));
                    outcome = decide::unkept(outcome);
                    Vec::new()
                }
            }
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
    let with_out = workload.outputs == Outputs::Files;
    let written = kept_through(&talk.heads, || {
        out::written(
            talk,
            &dir,
            &tree,
            &workload.keep,
            &confined.packs,
            packs.clone(),
            with_out,
        )
    })
    .await;
    vacated(seat).await;
    match written {
        Ok((files, refused)) => {
            unpacked.extend(refused);
            Heard::Kept(KeptFiles {
                outcome: outcome_of(outcome),
                exit_code,
                line: unpacked_summary(line, &unpacked),
                tail,
                files,
                outputs,
                unpacked,
            })
        }
        Err(error) => Heard::Kept(KeptFiles {
            outcome: outcome_of(decide::unkept(outcome)),
            exit_code,
            line: format!(
                "{line}; its log and out were not kept: {}",
                Unsaid::why(error)
            ),
            tail,
            files: Vec::new(),
            outputs,
            unpacked,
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

    fn asked(root: &Path, name: &str, workload: &[u8]) -> Asked {
        Asked {
            talk: Talk {
                client: node_client::Client::new("http://127.0.0.1:9"),
                reachable_base: String::new(),
                key: PrivateKey::from_seed(0),
                placing: None,
                heads: watch::channel(None).1,
            },
            root: root.to_path_buf(),
            cache: None,
            confined: Confined {
                name: name.into(),
                requester: 1,
                workload: workload.to_vec(),
                read: Vec::new(),
                toolchains: Vec::new(),
                connect: None,
                packs: String::new(),
            },
            opened: Vec::new(),
            xcode: None,
            runs: None,
        }
    }

    #[test]
    fn runs_of_one_line_see_one_tree_in_turn_and_runs_side_by_side_their_own() {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::copying(&root.path().join("cache"), &[]).unwrap();
        let seen = |leased: &Result<Option<Lease>, String>, name: &str| {
            let (_, tree) = seated(leased, &root.path().join("runs").join(name));
            let lent = leased.as_ref().ok().and_then(Option::as_ref);
            let lent = lent.map(|lease| lease.cache.as_path());
            let runs = Some(Path::new("/c/runs/cgroup.procs"));
            let wrapped = wrapping(Some(Path::new("/usr/bin/bwrap")), lent, None, runs).unwrap();
            (wrapped.seen_at(&tree), wrapped.cache_at(&tree), tree)
        };
        let first = cache.lease(7, &Caching::Requesters).map(Some);
        let beside = cache.lease(7, &Caching::Requesters).map(Some);
        let (seen_first, cache_first, tree_first) = seen(&first, "1-1");
        let (.., tree_beside) = seen(&beside, "2-1");
        assert_ne!(tree_first, tree_beside, "side by side");
        for leased in [beside, first] {
            let (seat, _) = seated(&leased, root.path());
            cache.release(leased.unwrap().unwrap(), true).unwrap();
            if let Some(seat) = seat {
                removed(&seat).unwrap();
            }
        }
        let next = cache.lease(7, &Caching::Requesters).map(Some);
        let (seen_next, cache_next, _) = seen(&next, "3-1");
        assert_eq!((seen_next, cache_next), (seen_first, cache_first));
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
        driven(asked(root.path(), "run", b"unread"), said, stopped).await;
        let outcome = match &*heard.borrow() {
            Heard::Kept(kept) => Some(kept.outcome),
            Heard::Phase(_) | Heard::LetGo => None,
        };
        assert_eq!(outcome, Some(RunOutcome::Errored));
        assert!(!folder.exists());
        assert!(root.path().join("runs").exists());
    }

    #[tokio::test]
    async fn a_runs_inputs_stay_held_until_its_placing_ends_and_no_longer() {
        let root = tempfile::tempdir().unwrap();
        let reads = Arc::new(super::super::super::retain::Reads::default());
        let mut asked = asked(root.path(), "run", b"unread");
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
        let node = tokio::net::UnixListener::bind(&at).unwrap();
        let mut asked = asked(root.path(), "run", b"unread");
        asked.talk.client = node_client::Client::over_unix(at).unwrap();
        let dir = folder(&asked);
        let log = backend::opened(&dir).await.unwrap();
        let reached = tokio::select! {
            _ = forge(&asked.talk, &log) => unreachable!("the node never answers"),
            reached = node.accept() => reached.unwrap(),
        };
        log.closed().await.unwrap();
        let said = std::fs::read_to_string(dir.join("log")).unwrap();
        assert!(said.trim_end().ends_with(ASKING), "{said}");
        drop(reached);
    }
}
