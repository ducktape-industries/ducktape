//! One confined run from its ask to what it kept: its inputs placed, its command wrapped and
//! waited on, its cache upper added as a layer or cleared, and its log, out and packs put as chunks.
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::role::halo::{Confined, Evicted, Kept, Phase, RunOutcome};
use tokio::sync::{oneshot, watch};

use super::backend::{self, Forge, Outputs, Workload, Wrapping};
use super::cache::{Cache, Caching, Ended, Fold, Folded, Lease, Released, Unadded};
use super::cgroup::Group;
use super::cores::Holding;
use super::decide::{self, End, Ending, Outcome, Unsaid};
use super::load::Tracked;
use super::wrap::{self, Overlay};
use super::{Machine, Talk, out};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Heard {
    Phase(Phase),
    Kept(Kept),
    Evicted(Evicted),
    LetGo,
}

pub(crate) struct Asked {
    pub(crate) talk: Talk,
    pub(crate) root: PathBuf,
    pub(crate) cache: Option<Arc<Cache>>,
    pub(crate) confined: Confined,
    pub(crate) group: Option<Arc<Group>>,
    pub(crate) tracked: Arc<Tracked>,
}

pub(crate) async fn driven(
    asked: Asked,
    holding: Holding,
    heard: watch::Sender<Heard>,
    stop: oneshot::Receiver<Ending>,
) {
    let finished = finished(&asked, holding, &heard, stop).await;
    asked.tracked.waited();
    let _ = heard.send(finished);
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
    Heard::Kept(Kept {
        outcome: RunOutcome::Errored,
        exit_code: None,
        line,
        tail: String::new(),
        changes: Vec::new(),
        outputs: Vec::new(),
        unpacked: Vec::new(),
    })
}

fn stopped_waiting(stopped: Result<Ending, oneshot::error::RecvError>) -> Heard {
    match stopped {
        Ok(Ending::Dropped) | Err(_) => Heard::LetGo,
        Ok(Ending::Running | Ending::Stopped | Ending::Evicted) => Heard::Kept(Kept {
            outcome: RunOutcome::Cancelled,
            exit_code: None,
            line: "stopped while it waited for its cores".to_owned(),
            tail: String::new(),
            changes: Vec::new(),
            outputs: Vec::new(),
            unpacked: Vec::new(),
        }),
    }
}

fn unpacked_summary(summary: String, unpacked: &[String]) -> String {
    if unpacked.is_empty() {
        return summary;
    }
    format!("{summary}; not packed: {}", unpacked.join("; "))
}

async fn forge(talk: &Talk) -> Result<Forge, String> {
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

fn machine_of(
    confined: &Confined,
    group: Option<Arc<Group>>,
    helper: PathBuf,
    cores: Vec<usize>,
) -> Machine {
    Machine {
        read: confined.read.iter().map(PathBuf::from).collect(),
        connect: confined.connect.clone(),
        toolchains: (confined.toolchains.iter())
            .map(|(name, path)| (name.clone(), PathBuf::from(path)))
            .collect(),
        group,
        helper,
        cores,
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

fn folding(fold: Option<Fold>) {
    let Some(fold) = fold else {
        return;
    };
    tokio::task::spawn_blocking(move || match fold.run() {
        Ok(Folded::Replaced(_) | Folded::Reset) => {}
        Ok(Folded::Failed(error)) => tracing::warn!(
            target: super::TARGET,
            event = "cache_fold_failed",
            %error,
            "a cache line's fold failed, so the line emptied"
        ),
        Err(error) => tracing::warn!(
            target: super::TARGET,
            event = "cache_fold_unsettled",
            %error,
            "a cache line's fold left what it could not read or remove"
        ),
    });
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
        Released::Unadded(Unadded::Full) => {
            "the cache keeps nothing of this run: its line is full and folding its layers".to_owned()
        }
    };
    folding(ended.fold);
    match ended.emptied {
        0 => said,
        lines => format!(
            "{said}; {lines} least recently leased lines emptied to keep the cache within its bound"
        ),
    }
}

#[cfg(target_os = "linux")]
fn wrapping<'a>(
    bwrap: Option<&'a Path>,
    overlay: Option<&'a Overlay>,
    net: Option<(&'a Path, &'a str)>,
) -> Result<Wrapping<'a>, String> {
    let bwrap = bwrap
        .ok_or("bwrap is not on this computer's PATH: a confined run starts only inside it")?;
    Ok(Wrapping::Bubblewrap {
        bwrap,
        overlay,
        net,
    })
}

#[cfg(not(target_os = "linux"))]
fn wrapping<'a>(
    bwrap: Option<&'a Path>,
    overlay: Option<&'a Overlay>,
    net: Option<(&'a Path, &'a str)>,
) -> Result<Wrapping<'a>, String> {
    let _ = (bwrap, overlay, net);
    Ok(Wrapping::Bare)
}

async fn cleared(dir: &Path, leased: Result<Option<Lease>, String>, cache: Option<Arc<Cache>>) {
    if let (Ok(Some(lease)), Some(cache)) = (leased, cache) {
        let released = backend::blocking(move || cache.release(lease, false)).await;
        folding(released.ok().and_then(|ended| ended.fold));
    }
    let gone = dir.to_path_buf();
    let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(gone)).await;
}

async fn let_go(
    dir: &Path,
    leased: Result<Option<Lease>, String>,
    cache: Option<Arc<Cache>>,
) -> Heard {
    cleared(dir, leased, cache).await;
    Heard::LetGo
}

async fn evicted(
    dir: &Path,
    leased: Result<Option<Lease>, String>,
    cache: Option<Arc<Cache>>,
    tracked: &Tracked,
) -> Heard {
    let log = dir.join("log");
    let tail = backend::blocking(move || {
        backend::log_end(&log)
            .map(|(_, end)| decide::tail(&end))
            .map_err(|error| error.to_string())
    })
    .await
    .unwrap_or_else(|error| format!("the log's last lines were not read: {error}"));
    cleared(dir, leased, cache).await;
    Heard::Evicted(Evicted {
        peak: tracked.peak(),
        tail,
    })
}

async fn finished(
    asked: &Asked,
    holding: Holding,
    heard: &watch::Sender<Heard>,
    mut stop: oneshot::Receiver<Ending>,
) -> Heard {
    let Asked {
        talk,
        root,
        cache,
        confined,
        group,
        tracked,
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
    let held = tokio::select! {
        given = holding.given() => given,
        stopped = &mut stop => return stopped_waiting(stopped),
    };
    let Ok(held) = held else {
        return errored("the computer's cores were let go before this run held them".into());
    };
    let machine = machine_of(confined, group.clone(), helper, held.cores().to_vec());
    if let Some(why) = backend::refuses(&workload, &machine.toolchains) {
        return errored(why);
    }
    let forge = match forge(talk).await {
        Ok(forge) => forge,
        Err(why) => return errored(format!("the node did not answer: {why}")),
    };
    let dir = root.join("runs").join(name);
    let leased = leased(cache.as_ref(), confined.requester, &workload.caching).await;
    let (bwrap, pasta) = (backend::on_path("bwrap"), backend::on_path("pasta"));
    let resolv = match pasta {
        Some(_) => Some(wrap::resolv().await),
        None => None,
    };
    let started = match &leased {
        Ok(lease) => {
            let overlay = lease.as_ref().map(|lease| &lease.overlay);
            let net = pasta.as_deref().zip(resolv.as_deref());
            match wrapping(bwrap.as_deref(), overlay, net) {
                Ok(wrapping) => {
                    backend::start(&machine, &dir, &workload, talk, &forge, wrapping).await
                }
                Err(why) => Err(why),
            }
        }
        Err(error) => Err(error.clone()),
    };
    let (end, ending) = match started {
        Ok((child, kill)) => {
            let _ = heard.send(Heard::Phase(Phase::Running));
            let backend::Kill::Group(group) = &kill;
            tracked.started(*group);
            backend::wait(child, kill, stop).await
        }
        Err(error) => {
            let mut stop = stop;
            let why = format!("the run did not start: {error}");
            let log = std::fs::OpenOptions::new()
                .append(true)
                .open(dir.join("log"));
            let _ = log.and_then(|mut log| writeln!(log, "{why}"));
            (End::Unwaited(why), decide::unstarted(stop.try_recv()))
        }
    };
    drop(held);
    tracked.waited();
    match ending {
        Ending::Evicted => return evicted(&dir, leased, cache.clone(), tracked).await,
        Ending::Dropped => return let_go(&dir, leased, cache.clone()).await,
        Ending::Running | Ending::Stopped => {}
    }
    let _ = heard.send(Heard::Phase(Phase::Keeping));
    let (mut outcome, exit_code, line) = decide::ended(&end, ending);
    if let (Ok(Some(lease)), Some(cache)) = (leased, cache.clone()) {
        let passed = outcome == Outcome::Passed;
        let released = backend::blocking(move || cache.release(lease, passed)).await;
        let said = cached(released);
        let log = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join("log"));
        let _ = log.and_then(|mut log| writeln!(log, "{said}"));
    }
    let listed = dir.clone();
    let (packs, mut unpacked) = backend::blocking(move || Ok(backend::packs(&listed)))
        .await
        .unwrap_or_else(|error| (Vec::new(), vec![error]));
    let outputs = match &workload.outputs {
        Outputs::Files => Vec::new(),
        Outputs::Blobs { kind } => match out::outputs(talk, &dir, kind).await {
            Ok(named) => named,
            Err(error) => {
                let why = Unsaid::why(error);
                unpacked.push(format!("the outputs were not put: {why}"));
                outcome = decide::unkept(outcome);
                Vec::new()
            }
        },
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
    match out::written(talk, &dir, &workload.keep, &confined.packs, packs, with_out).await {
        Ok((changes, refused)) => {
            unpacked.extend(refused);
            let gone = dir.clone();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(gone)).await;
            Heard::Kept(Kept {
                outcome: outcome_of(outcome),
                exit_code,
                line: unpacked_summary(line, &unpacked),
                tail,
                changes,
                outputs,
                unpacked,
            })
        }
        Err(error) => Heard::Kept(Kept {
            outcome: outcome_of(decide::unkept(outcome)),
            exit_code,
            line: format!(
                "{line}; its log and out were not kept and stay in {}: {}",
                dir.display(),
                Unsaid::why(error)
            ),
            tail,
            changes: Vec::new(),
            outputs,
            unpacked,
        }),
    }
}
