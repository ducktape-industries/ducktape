//! `ducktape machine`: each machine `[machine]` names is a resources offer of kind `compute`. It
//! offers and beats, serves the run API (`api.rs`) the egress halo node beside it calls, runs each
//! run wrapped and confined, keeps its log and out in files and reports the run's end to resources.
mod api;
mod backend;
mod cache;
mod card;
mod decide;
mod load;
mod meter;
mod out;
mod vouch;
mod wrap;

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use abi::role::egress::DEFAULT_WAIT;
use borsh_json::Interface;
use commonware_cryptography::{Signer as _, ed25519};
use futures::StreamExt as _;
use halo_node::LightNode;
use host::{Layer, RECENT};
use node::{Frame, Preconfirm};
use noded::{Client, LightSettings, MachineEntry, MachineSettings, Settings, Workspace};
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;

use crate::{Sentence as _, json as said};
use backend::{Forge, Outputs, Workload, Wrapping};
use decide::{End, Ended, Ending, Outcome, Phase, Unsaid};

const RESOURCES: &str = "ducktape-industries/resources";
const EGRESS: &str = "egress";
const KIND: &str = "compute";
const FILES: &str = "files";
const TARGET: &str = "ducktape::machine";

pub fn init(workspace: &Workspace) -> Result<(), String> {
    let key = workspace
        .machine_key_or_create(rand_core::UnwrapErr(rand::rngs::SysRng))
        .sentence()?;
    println!("{}", hex::encode(key.public_key().as_ref()));
    Ok(())
}

pub fn confine(
    read: Vec<PathBuf>,
    write: Vec<PathBuf>,
    connect: Vec<u16>,
    listen: bool,
    env: PathBuf,
    command: Vec<std::ffi::OsString>,
) -> Result<(), String> {
    wrap::confine(read, write, connect, listen, env, command)
}

pub fn consent(
    workspace: &Workspace,
    client: Client,
    account: u64,
    network: Option<String>,
    expires: Option<u64>,
) -> Result<(), String> {
    let key = workspace.machine_key().sentence()?;
    let asked = said::Consenting {
        account,
        key: None,
        scheme: abi::Scheme::Ed25519,
        network,
        expires,
    };
    let consent = crate::client_runtime()?.block_on(said::consent(&client, &key, asked))?;
    said::print(&consent);
    Ok(())
}

pub fn attached(workspace: &Workspace, client: Client) -> Result<(), String> {
    let (settings, light) = settings(workspace, None)?;
    let limited = noded::machine::Limits::of(&settings) != noded::machine::Limits::default();
    if limited {
        return Err(
            "[machine]'s cpus, nice and memory hold a machine that runs as its own \
                    process (`ducktape machine run`); the one a node runs beside its halo node \
                    takes none"
                .to_owned(),
        );
    }
    let key = workspace.machine_key().sentence()?;
    crate::client_runtime()?.block_on(serve(workspace, client, key, settings, light))
}

pub fn run(workspace: &Workspace, client: Client, config: Option<PathBuf>) -> Result<(), String> {
    let (settings, light) = settings(workspace, config)?;
    noded::machine::limit_self(&noded::machine::Limits::of(&settings)).sentence()?;
    let key = workspace.machine_key().sentence()?;
    let _logs = noded::Logs::install(noded::DEFAULT_LOG)?;
    crate::client_runtime()?.block_on(serve(workspace, client, key, settings, light))
}

fn work_root(workspace: &Workspace, settings: &MachineSettings) -> Result<PathBuf, String> {
    let work = match &settings.work {
        Some(work) => work.clone(),
        None => workspace.dir().join("machine"),
    };
    noded::machine::private_root(&work).sentence()?;
    let work = std::fs::canonicalize(&work).sentence()?;
    let workspace = std::fs::canonicalize(workspace.dir()).sentence()?;
    if workspace.starts_with(&work) {
        return Err(format!(
            "[machine] work {} is or holds the workspace {}, where run folders would sit among \
             the node's own files",
            work.display(),
            workspace.display()
        ));
    }
    Ok(work)
}

#[cfg(test)]
fn settings_of(text: &str) -> MachineSettings {
    Settings::parse(text).unwrap().machine.unwrap()
}

fn settings(
    workspace: &Workspace,
    config: Option<PathBuf>,
) -> Result<(MachineSettings, Option<LightSettings>), String> {
    let read = match config {
        Some(path) => {
            let text = std::fs::read_to_string(&path).sentence()?;
            Settings::parse(&text)
                .map_err(|reason| format!("{} is refused: {reason}", path.display()))?
        }
        None => workspace.settings().sentence()?,
    };
    let machine = read.machine.ok_or("the settings hold no [machine] table")?;
    if machine.machines.is_empty() {
        return Err("[machine] names no machines".into());
    }
    for entry in &machine.machines {
        for label in &entry.labels {
            label_of(label).map_err(|why| format!("machine {}'s {why}", entry.name))?;
        }
    }
    Ok((machine, read.light))
}

fn label_of(label: &str) -> Result<(String, String), String> {
    label
        .split_once('=')
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .ok_or_else(|| format!("label {label:?} is no key=value"))
}

fn terms(machine: &MachineEntry) -> Value {
    json!({ "notarizes": false, "serves": machine.serves })
}

fn secret_of(settings: &MachineSettings) -> Result<Vec<u8>, String> {
    let path = settings.secret.as_ref().ok_or(
        "[machine] names no secret: the file holding what the egress halo node sends in the \
         ducktape-machine header of every call",
    )?;
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("[machine] secret {} is not read: {error}", path.display()))?;
    let secret = text.trim().as_bytes().to_vec();
    if secret.is_empty() {
        return Err(format!("[machine] secret {} is empty", path.display()));
    }
    Ok(secret)
}

fn isolation() -> Result<Value, String> {
    let backend = sandbox::backend().map_err(|refused| refused.to_string())?;
    match backend {
        sandbox::Backend::Landlock { abi } => Ok(json!({ "landlock": { "abi": abi } })),
        sandbox::Backend::Seatbelt => Ok(json!("seatbelt")),
    }
}

fn confinement(
    workspace: &Workspace,
    work: &Path,
    machines: &[MachineEntry],
) -> Result<(), String> {
    let mut kept = vec![
        std::fs::canonicalize(workspace.dir()).sentence()?,
        work.to_path_buf(),
    ];
    let caches = machines.iter().filter_map(|machine| machine.cache.as_ref());
    kept.extend(caches.map(|cache| std::fs::canonicalize(cache).unwrap_or(cache.clone())));
    for machine in machines {
        let read = &machine.read;
        for path in read {
            unshared(&machine.name, path, &kept)?;
        }
        let backend = sandbox::backend().map_err(|refused| {
            format!("machine {} confines each run, and {refused}", machine.name)
        })?;
        tracing::info!(
            target: TARGET,
            event = "machine_confined",
            machine = %machine.name,
            backend = %backend,
            read = ?read,
            write = "each run's work, out and tmp",
            connect = ?machine.connect.as_deref().unwrap_or_default(),
            sockets = "stream TCP only, to the ports in connect on any host; no UDP, unix, raw or \
                       other socket, no listen and no io_uring",
            names = "resolved over TCP (RES_OPTIONS=use-vc) where connect lists 53; a musl \
                     userland resolves none",
            "a shell machine confines each run with Landlock and seccomp"
        );
    }
    Ok(())
}

fn unshared(machine: &str, path: &Path, kept: &[PathBuf]) -> Result<(), String> {
    let resolved = std::fs::canonicalize(path).map_err(|error| {
        format!(
            "machine {machine}'s read {} does not resolve: {error}",
            path.display()
        )
    })?;
    let overlaps = kept
        .iter()
        .find(|kept| resolved.starts_with(kept) || kept.starts_with(&resolved));
    if let Some(overlapped) = overlaps {
        return Err(format!(
            "machine {machine}'s read {} overlaps {}, the workspace, the work root or a cache, and \
             a run could read the machine's key, another run or a cache layer being written",
            path.display(),
            overlapped.display()
        ));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn namespaced(
    bwrap: &Path,
    pasta: Option<&Path>,
    caches: &[Arc<cache::Cache>],
) -> Result<(), String> {
    wrap::probe(bwrap, pasta, None)?;
    for cache in caches {
        wrap::probe(bwrap, pasta, Some(&cache.scratch()))?;
    }
    tracing::info!(
        target: TARGET,
        event = "machine_wrapped",
        bwrap = %bwrap.display(),
        pasta = ?pasta,
        caches = caches.len(),
        "each run starts in bubblewrap's user, mount and pid namespaces, confined inside, and \
         under pasta in a network namespace of its own"
    );
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn namespaced(_: &Path, _: Option<&Path>, caches: &[Arc<cache::Cache>]) -> Result<(), String> {
    match caches.is_empty() {
        true => Ok(()),
        false => {
            Err("a machine's cache is an overlay bubblewrap mounts, and only Linux has it".into())
        }
    }
}

fn unpacked_summary(summary: String, unpacked: &[String]) -> String {
    if unpacked.is_empty() {
        return summary;
    }
    format!("{summary}; not packed: {}", unpacked.join("; "))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    Land,
    Pool,
}

pub struct Talk {
    client: Client,
    key: ed25519::PrivateKey,
    resources_schema: Interface,
    egress_schema: Interface,
    files_schema: Interface,
}

impl Talk {
    async fn resources(&self, op: Value, landing: Landing) -> Result<Value, String> {
        self.send(RESOURCES, &self.resources_schema, op, landing)
            .await
    }

    async fn resources_ask(&self, query: Value) -> Result<Value, String> {
        self.ask(RESOURCES, &self.resources_schema, query).await
    }

    async fn egress_ask(&self, query: Value) -> Result<Value, String> {
        self.ask(EGRESS, &self.egress_schema, query).await
    }

    async fn files_ask(&self, query: Value) -> Result<Value, String> {
        self.ask(FILES, &self.files_schema, query).await
    }

    async fn send(
        &self,
        program: &str,
        interface: &Interface,
        op: Value,
        landing: Landing,
    ) -> Result<Value, String> {
        let sent = self.sending(program, interface, op, landing).await;
        sent.map_err(Unsaid::why)
    }

    async fn sending(
        &self,
        program: &str,
        interface: &Interface,
        op: Value,
        landing: Landing,
    ) -> Result<Value, Unsaid> {
        let payload = interface
            .encode_op(&op)
            .sentence()
            .map_err(Unsaid::Refused)?;
        let status = self.client.status().await.map_err(Unsaid::of)?;
        let frame = Frame::sign_as(
            crate::CLIENT,
            &self.key,
            status.network.as_bytes(),
            status.anchor(),
            Some(crate::salt()),
            program,
            payload.clone(),
        );
        let sent = said::Sent {
            interface,
            program,
            payload: &payload,
        };
        match landing {
            Landing::Land => {
                let landed = self.client.land(&frame).await.map_err(Unsaid::of)?;
                sent.landed(&frame, Ok(landed)).map_err(Unsaid::Refused)
            }
            Landing::Pool => {
                let pooled = self.client.submit(frame.encode(), Preconfirm::Off).await;
                let submitted = pooled.map_err(Unsaid::of)?;
                sent.submitted(&frame, Ok(submitted))
                    .map_err(Unsaid::Refused)
            }
        }
    }

    async fn ask(
        &self,
        program: &str,
        interface: &Interface,
        query: Value,
    ) -> Result<Value, String> {
        let asked = self.asking(program, interface, query).await;
        asked.map_err(Unsaid::why)
    }

    async fn asking(
        &self,
        program: &str,
        interface: &Interface,
        query: Value,
    ) -> Result<Value, Unsaid> {
        let request = interface
            .encode_query(&query)
            .sentence()
            .map_err(Unsaid::Refused)?;
        let status = self.client.status().await.map_err(Unsaid::of)?;
        let answer = said::asked(
            &self.client,
            &self.key,
            &status,
            program,
            request,
            Layer::Confirmed,
        )
        .await
        .map_err(Unsaid::of)?;
        said::reply(interface, program, &answer).map_err(Unsaid::Refused)
    }

    async fn identity(&self, query: &identity::Query) -> Result<identity::Reply, String> {
        let status = self.client.status().await.sentence()?;
        let program = status
            .roles
            .bound(abi::role::IDENTITY)
            .map_err(|refusal| refusal.sentence)?
            .to_owned();
        let answer = said::ask(
            &self.client,
            &self.key,
            &status,
            &program,
            abi::encode(query),
            Layer::Confirmed,
        )
        .await?;
        abi::decode(&answer).map_err(|refusal| refusal.sentence)
    }

    async fn account(&self) -> Result<u64, String> {
        let asked = identity::Query::OfKey {
            key: self.key.public_key().as_ref().to_vec(),
        };
        match self.identity(&asked).await? {
            identity::Reply::Number(Some(account)) => Ok(account),
            identity::Reply::Number(None) => Err(
                "machine.key acts as no account: make one with identity's create_agent and add \
                 the key to it with add_key"
                    .into(),
            ),
            _ => Err("identity answered OfKey with another reply".into()),
        }
    }
}

struct Shared {
    talk: Talk,
    forge: Forge,
    bwrap: PathBuf,
    net: Option<PathBuf>,
    clones: bool,
    work: PathBuf,
    secret: Vec<u8>,
    alive_ms: u64,
    block_ms: u64,
    light: Option<Arc<LightNode>>,
}

pub struct Offered {
    shared: Arc<Shared>,
    machine: MachineEntry,
    tag: String,
    runs: api::Runs,
    running: AtomicU64,
    cache: Option<Arc<cache::Cache>>,
    cpu: std::sync::Mutex<Option<load::CpuTimes>>,
}

impl Offered {
    fn refuses(&self, workload: &Workload) -> Option<String> {
        backend::refuses(workload, &self.machine.toolchains, self.shared.clones)
    }

    fn labels(&self) -> Vec<(String, String)> {
        let mut labels: Vec<(String, String)> = self
            .machine
            .labels
            .iter()
            .filter_map(|label| label_of(label).ok())
            .collect();
        labels.push(("runner".into(), "landlock".into()));
        let toolchains = self.machine.toolchains.keys();
        labels.extend(toolchains.map(|named| ("toolchain".to_owned(), named.clone())));
        labels
    }

    async fn offer(&self, isolation: &Value) -> Result<(), String> {
        let offer = json!({ "offer": { "offer": {
            "name": self.machine.name,
            "kind": KIND,
            "labels": self.labels(),
            "capacity": self.machine.capacity,
            "reach": { "egress": { "node": "", "service": self.machine.service } },
            "terms": terms(&self.machine),
            "isolation": isolation,
        }}});
        let offered = self.shared.talk.resources(offer, Landing::Land).await;
        offered.map(|_| ()).map_err(|error| {
            format!(
                "machine {} is not offered to resources: {error}",
                self.machine.name
            )
        })
    }

    async fn beat(&self) -> Result<(), String> {
        let running = self.running.load(Ordering::SeqCst);
        let free = self.machine.capacity.saturating_sub(running);
        let sample = load::sample(&self.shared.work);
        let before = match self.cpu.lock() {
            Ok(mut cpu) => std::mem::replace(&mut *cpu, sample.cpu),
            Err(_) => None,
        };
        let mut readings = load::readings(&self.machine.name, before, &sample);
        readings.extend(self.run_readings().await);
        let beat =
            json!({ "beat": { "name": self.machine.name, "free": free, "readings": readings } });
        self.shared
            .talk
            .resources(beat, Landing::Pool)
            .await
            .map(|_| ())
    }

    fn running(&self) -> Vec<Arc<api::Held>> {
        let runs = self.runs.lock();
        let held = runs.map(|runs| runs.values().cloned().collect::<Vec<_>>());
        let running = |run: &Arc<api::Held>| matches!(*run.phase.borrow(), Phase::Running);
        held.unwrap_or_default()
            .into_iter()
            .filter(running)
            .collect()
    }

    async fn sample(&self) {
        let running = self.running();
        if running.is_empty() {
            return;
        }
        let sampled = backend::blocking(move || {
            let (procs, page) = (meter::procs(), meter::page());
            for run in running {
                run.meter.sample(&procs, page, meter::written_by);
            }
            Ok(())
        });
        let _ = sampled.await;
    }

    async fn run_readings(&self) -> Vec<(String, u64)> {
        let hz = meter::hz();
        let mut readings = Vec::new();
        for run in self.running() {
            let (request, attempt) = run.placement;
            let key = format!("run.{request}.{attempt}");
            readings.extend(run.meter.beat(&key, &self.machine.name, hz));
            let folders = run.meter.folders();
            let held = backend::blocking(move || Ok(meter::held(&folders))).await;
            readings.push((format!("{key}.disk_used"), held.unwrap_or(0)));
        }
        readings
    }

    async fn withdraw(&self) -> Result<(), String> {
        let withdraw = json!({ "withdraw": { "name": self.machine.name } });
        self.shared
            .talk
            .resources(withdraw, Landing::Land)
            .await
            .map(|_| ())
    }

    async fn idle(&self, provider: u64) -> bool {
        let told = self.runs.lock().is_ok_and(|runs| {
            runs.values()
                .all(|held| matches!(*held.phase.borrow(), Phase::Ended(_)))
        });
        if !told {
            return false;
        }
        let asked =
            json!({ "offer": { "offer": { "provider": provider, "name": self.machine.name } } });
        let reply = self.shared.talk.resources_ask(asked).await;
        reply.is_ok_and(|reply| decide::offer_gone(&reply))
    }

    async fn end_ghosts(&self, provider: u64, started: u64) {
        let mut after = Value::Null;
        let mut held = Vec::new();
        loop {
            let asked = json!({ "holds": {
                "offer": { "provider": provider, "name": self.machine.name },
                "page": { "after": after, "limit": null },
            }});
            let reply = match self.shared.talk.resources_ask(asked).await {
                Ok(reply) => reply,
                Err(error) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "machine_holds_unread",
                        machine = %self.machine.name,
                        %error,
                        "resources was not asked what the offer holds, so no claim of before the start is ended"
                    );
                    return;
                }
            };
            let (claims, next) = decide::claims(&reply, started);
            held.extend(claims);
            match next {
                Some(next) => after = Value::String(next),
                None => break,
            }
        }
        for (request, attempt) in held {
            let report = json!({ "report": {
                "request": request,
                "attempt": attempt,
                "outcome": Outcome::Errored.word(),
                "readings": [],
                "evidence": null,
            }});
            match self.shared.talk.resources(report, Landing::Land).await {
                Ok(_) => tracing::info!(
                    target: TARGET,
                    event = "machine_ghost_ended",
                    machine = %self.machine.name,
                    request,
                    attempt,
                    "a claim resources held with no run behind it is reported errored"
                ),
                Err(error) => tracing::warn!(
                    target: TARGET,
                    event = "machine_ghost_kept",
                    machine = %self.machine.name,
                    request,
                    attempt,
                    %error,
                    "resources took no report of a claim with no run behind it"
                ),
            }
        }
    }

    async fn stop_all(&self) {
        let held: Vec<Arc<api::Held>> = match self.runs.lock() {
            Ok(runs) => runs.values().cloned().collect(),
            Err(_) => Vec::new(),
        };
        for run in &held {
            let stop = run.stop.lock().ok().and_then(|mut stop| stop.take());
            if let Some(stop) = stop {
                let _ = stop.send(Ending::Stopped);
            }
        }
        for run in held {
            let mut phase = run.phase.clone();
            let _ = phase
                .wait_for(|phase| matches!(phase, Phase::Ended(_)))
                .await;
        }
    }

    async fn stop_lost(&self) {
        let held: Vec<Arc<api::Held>> = match self.runs.lock() {
            Ok(runs) => runs.values().cloned().collect(),
            Err(_) => Vec::new(),
        };
        for run in held {
            let (request, attempt) = run.placement;
            let asked = json!({ "request": { "id": request } });
            let live = match self.shared.talk.resources_ask(asked).await {
                Ok(reply) => decide::attempt_live(&reply, attempt),
                Err(error) => {
                    tracing::warn!(
                        target: TARGET,
                        event = "machine_attempt_unread",
                        request,
                        attempt,
                        %error,
                        "resources was not asked whether the run's attempt still holds"
                    );
                    continue;
                }
            };
            if live {
                continue;
            }
            let stop = run.stop.lock().ok().and_then(|mut stop| stop.take());
            if let Some(stop) = stop {
                tracing::warn!(
                    target: TARGET,
                    event = "machine_run_lost",
                    request,
                    attempt,
                    "resources no longer holds the run's attempt, so the machine stops it"
                );
                let _ = stop.send(Ending::Stopped);
            }
        }
    }

    async fn ran(
        self: Arc<Self>,
        name: String,
        workload: Workload,
        claim: vouch::Claim,
        phase: watch::Sender<Phase>,
        stop: oneshot::Receiver<Ending>,
        held: Arc<api::Held>,
    ) {
        self.running.fetch_add(1, Ordering::SeqCst);
        {
            let card = card::card(&name, &self.machine.name, claim.requester, &workload);
            let path = self
                .shared
                .work
                .join(&self.machine.name)
                .join(format!("{name}.card"));
            let (described, run, placement) = (self.clone(), name.clone(), claim.placement);
            tokio::spawn(async move {
                let talk = &described.shared.talk;
                if let Err(error) = card::describe(talk, path, placement, card).await {
                    tracing::warn!(
                        target: TARGET,
                        event = "machine_run_undescribed",
                        %run,
                        %error,
                        "resources took no card of the run"
                    );
                }
            });
        }
        let (ended, readings) = self.through(&name, &held, &workload, &phase, stop).await;
        let (request, attempt) = claim.placement;
        self.running.fetch_sub(1, Ordering::SeqCst);
        let kind = json!({ "kind": { "name": KIND } });
        let readings = match self.shared.talk.resources_ask(kind).await {
            Ok(kind) => decide::declared(&kind, readings),
            Err(_) => Vec::new(),
        };
        let report = json!({ "report": {
            "request": request,
            "attempt": attempt,
            "outcome": ended.outcome.word(),
            "readings": readings,
            "evidence": null,
        }});
        let talk = &self.shared.talk;
        let reporting = move || {
            talk.sending(
                RESOURCES,
                &talk.resources_schema,
                report.clone(),
                Landing::Land,
            )
        };
        let reported = again(
            &talk.client,
            self.shared.block_ms,
            &name,
            "report",
            reporting,
        )
        .await;
        if let Err(error) = reported {
            tracing::warn!(
                target: TARGET,
                event = "machine_report_refused",
                run = %name,
                %error,
                "resources took no report of the run's end"
            );
        }
        let _ = phase.send(Phase::Ended(ended));
        if let Ok(mut runs) = self.runs.lock() {
            let let_go = runs
                .get(&name)
                .is_some_and(|held| held.forget.load(Ordering::SeqCst));
            if let_go {
                runs.remove(&name);
            }
        }
    }

    async fn leased(&self, name: &str, requester: u64) -> Result<Option<cache::Lease>, String> {
        let Some(cache) = self.cache.clone() else {
            return Ok(None);
        };
        let run = name.to_owned();
        backend::blocking(move || cache.lease(&run, requester))
            .await
            .map(Some)
    }

    fn wrapping<'a>(
        &'a self,
        lease: Option<&'a cache::Lease>,
        resolv: Option<&'a str>,
    ) -> Wrapping<'a> {
        #[cfg(target_os = "linux")]
        {
            Wrapping::Bubblewrap {
                bwrap: &self.shared.bwrap,
                overlay: lease.map(|lease| &lease.overlay),
                net: self.shared.net.as_deref().zip(resolv),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (lease, resolv);
            Wrapping::Bare
        }
    }

    async fn through(
        &self,
        name: &str,
        held: &api::Held,
        workload: &Workload,
        phase: &watch::Sender<Phase>,
        stop: oneshot::Receiver<Ending>,
    ) -> (Ended, Vec<(String, u64)>) {
        let (requester, meter) = (held.requester, &*held.meter);
        let shared = &self.shared;
        let dir = shared.work.join(&self.machine.name).join(name);
        let leased = self.leased(name, requester).await;
        let started = match &leased {
            Ok(lease) => {
                let resolv = match shared.net {
                    Some(_) => Some(wrap::resolv().await),
                    None => None,
                };
                let wrapping = self.wrapping(lease.as_ref(), resolv.as_deref());
                let (talk, forge) = (&shared.talk, &shared.forge);
                backend::start(&self.machine, &dir, workload, talk, forge, wrapping).await
            }
            Err(error) => Err(error.clone()),
        };
        let (end, ending) = match started {
            Ok((child, kill)) => {
                let lease = leased.as_ref().ok().and_then(Option::as_ref);
                let upper = lease.map(|lease| lease.overlay.upper.clone());
                meter.started(
                    child.id(),
                    [Some(dir.clone()), upper].into_iter().flatten().collect(),
                );
                let _ = phase.send(Phase::Running);
                backend::wait(child, kill, stop).await
            }
            Err(error) => {
                let why = format!("the run did not start: {error}");
                let log = std::fs::OpenOptions::new()
                    .append(true)
                    .open(dir.join("log"));
                let _ = log.and_then(|mut log| writeln!(log, "{why}"));
                (End::Unwaited(why), Ending::Running)
            }
        };
        let compiled = match &leased {
            Ok(Some(lease)) => {
                let upper = lease.overlay.upper.clone();
                let counted = backend::blocking(move || Ok(meter::compiled(&upper))).await;
                counted.ok().flatten()
            }
            _ => None,
        };
        let readings = meter.ended(meter::hz(), compiled);
        let _ = phase.send(Phase::Keeping);
        let (mut outcome, exit_code, line) = decide::ended(&end, ending);
        if let (Ok(Some(lease)), Some(cache)) = (leased, self.cache.clone()) {
            let passed = outcome == Outcome::Passed;
            let run = name.to_owned();
            tokio::task::spawn_blocking(move || {
                if let Err(error) = cache.release(lease, passed) {
                    tracing::warn!(
                        target: TARGET,
                        event = "machine_cache_unkept",
                        %run,
                        %error,
                        "the run's cache layer was neither merged nor cleared"
                    );
                }
            });
        }
        let listed = dir.clone();
        let (packs, mut unpacked) = backend::blocking(move || Ok(backend::packs(&listed)))
            .await
            .unwrap_or_else(|error| (Vec::new(), vec![error]));
        let (talk, at, block_ms) = (&shared.talk, &dir, shared.block_ms);
        let outputs = match &workload.outputs {
            Outputs::Files => None,
            Outputs::Blobs { kind } => {
                let putting = move || out::outputs(talk, at, kind);
                match again(&talk.client, block_ms, name, "outputs", putting).await {
                    Ok(named) => Some(named),
                    Err(error) => {
                        unpacked.push(format!("the outputs were not put: {error}"));
                        outcome = decide::unkept(outcome);
                        None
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
        let message = format!("compute run {name}: {}", outcome.word());
        let with_out = workload.outputs == Outputs::Files;
        let keep = &workload.keep;
        let writing =
            move || out::written(talk, at, keep, message.clone(), packs.clone(), with_out);
        let ended = match again(&talk.client, block_ms, name, "keep", writing).await {
            Ok((written, refused)) => {
                unpacked.extend(refused);
                let gone = dir.clone();
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(gone)).await;
                Ended {
                    outcome,
                    exit_code,
                    line: unpacked_summary(line, &unpacked),
                    kept: Some(written),
                    outputs,
                    tail,
                }
            }
            Err(error) => Ended {
                outcome: decide::unkept(outcome),
                exit_code,
                line: format!(
                    "{line}; its log and out were not kept and stay in {} on machine {}: {error}",
                    dir.display(),
                    self.machine.name
                ),
                kept: None,
                outputs,
                tail,
            },
        };
        (ended, readings)
    }
}

async fn serve(
    workspace: &Workspace,
    client: Client,
    key: ed25519::PrivateKey,
    settings: MachineSettings,
    light: Option<LightSettings>,
) -> Result<(), String> {
    let light = light
        .map(|light| LightNode::open(workspace, &light, &client).map(Arc::new))
        .transpose()?;
    if let Some(light) = light.clone() {
        tokio::spawn(async move {
            if let Err(why) = light.follow().await {
                tracing::warn!(target: TARGET, event = "machine_light_stopped", %why, "the machine's light node stopped following closes");
            }
        });
    }
    let talk = Talk {
        resources_schema: said::interface(workspace, &client, RESOURCES).await?,
        egress_schema: said::interface(workspace, &client, EGRESS).await?,
        files_schema: said::interface(workspace, &client, FILES).await?,
        client: client.clone(),
        key,
    };
    let status = client.status().await.sentence()?;
    let chain = format!("{}-{}", status.network, hex::encode(&status.genesis[..4]));
    let forge = Forge {
        chain,
        node: client.base().to_owned(),
    };
    let account = talk.account().await?;
    let work = work_root(workspace, &settings)?;
    let mut caches = std::collections::BTreeMap::new();
    for machine in &settings.machines {
        if let Some(root) = &machine.cache {
            let opened = cache::Cache::open(root)
                .map_err(|error| format!("machine {}'s cache: {error}", machine.name))?;
            caches.insert(
                machine.name.clone(),
                Arc::new(opened.bounded(machine.cache_bound)),
            );
        }
    }
    confinement(workspace, &work, &settings.machines)?;
    let bwrap = match settings.bwrap.clone() {
        Some(named) if named.is_absolute() => named,
        Some(named) => {
            return Err(format!(
                "[machine] bwrap {} is no absolute path",
                named.display()
            ));
        }
        None if cfg!(target_os = "linux") => backend::on_path("bwrap")
            .ok_or("bwrap is on no folder of the machine's PATH: name it with [machine] bwrap")?,
        None => PathBuf::new(),
    };
    let opened: Vec<Arc<cache::Cache>> = caches.values().cloned().collect();
    let pasta = match settings.pasta.clone() {
        Some(named) if named.is_absolute() => Some(named),
        Some(named) => {
            return Err(format!(
                "[machine] pasta {} is no absolute path",
                named.display()
            ));
        }
        None => backend::on_path("pasta"),
    };
    namespaced(&bwrap, pasta.as_deref(), &opened)?;
    let isolation = isolation()?;
    let shared = Arc::new(Shared {
        talk,
        forge,
        bwrap,
        net: pasta,
        clones: backend::clones(),
        work,
        secret: secret_of(&settings)?,
        alive_ms: (DEFAULT_WAIT / 4).saturating_mul(status.block_time_ms),
        block_ms: status.block_time_ms,
        light,
    });
    let mut servers = JoinSet::new();
    let mut offers = Vec::new();
    for machine in settings.machines {
        let listener = tokio::net::TcpListener::bind(machine.listen)
            .await
            .map_err(|error| {
                format!(
                    "machine {} does not listen on {}: {error}",
                    machine.name, machine.listen
                )
            })?;
        let offered = Arc::new(Offered {
            tag: decide::tag_of(account, &machine.name),
            running: AtomicU64::new(0),
            cache: caches.get(&machine.name).cloned(),
            cpu: std::sync::Mutex::new(load::sample_cpu()),
            runs: api::Runs::default(),
            machine,
            shared: shared.clone(),
        });
        offered.offer(&isolation).await?;
        offered.end_ghosts(account, status.height).await;
        tracing::info!(
            target: TARGET,
            event = "machine_offered",
            machine = %offered.machine.name,
            tag = %offered.tag,
            listen = %offered.machine.listen,
            service = %offered.machine.service,
            "the machine offers itself to resources as kind compute"
        );
        let app = api::router(offered.clone());
        servers.spawn(async move { axum::serve(listener, app).await });
        offers.push(offered);
    }
    let served = beaten(
        &client,
        &offers,
        &mut servers,
        account,
        status.block_time_ms,
    )
    .await;
    for offered in &offers {
        offered.stop_all().await;
        if let Err(error) = offered.withdraw().await {
            tracing::warn!(
                target: TARGET,
                event = "machine_withdraw_refused",
                machine = %offered.machine.name,
                %error,
                "resources took no withdrawal; the offer lapses instead"
            );
        }
    }
    served
}

async fn beaten(
    client: &Client,
    offers: &[Arc<Offered>],
    servers: &mut JoinSet<std::io::Result<()>>,
    provider: u64,
    block_time_ms: u64,
) -> Result<(), String> {
    tokio::select! {
        never = beating(client, offers, block_time_ms) => match never {},
        ended = servers.join_next() => Err(format!("a machine's run API stopped: {ended:?}")),
        () = stopped() => Ok(()),
        () = drained(client, offers, provider, block_time_ms) => Ok(()),
    }
}

async fn drained(client: &Client, offers: &[Arc<Offered>], provider: u64, block_time_ms: u64) {
    drain_asked().await;
    for offered in offers {
        if let Err(error) = offered.withdraw().await {
            tracing::warn!(
                target: TARGET,
                event = "machine_withdraw_refused",
                machine = %offered.machine.name,
                %error,
                "resources took no withdrawal; the machine drains only once its offer holds nothing"
            );
        }
    }
    tracing::info!(
        target: TARGET,
        event = "machine_draining",
        "the machine takes no new work and stops once every run it holds has ended and been told"
    );
    loop {
        if let Ok(mut blocks) = client.changes(RECENT).await {
            while let Some(Ok(_)) = blocks.next().await {
                if all_idle(offers, provider).await {
                    tracing::info!(
                        target: TARGET,
                        event = "machine_drained",
                        "the machine holds no work: it is idle and stops"
                    );
                    return;
                }
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(block_time_ms)).await;
    }
}

async fn all_idle(offers: &[Arc<Offered>], provider: u64) -> bool {
    for offered in offers {
        if !offered.idle(provider).await {
            return false;
        }
    }
    true
}

#[cfg(unix)]
async fn drain_asked() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::user_defined1()) {
        Ok(mut asked) => {
            asked.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn drain_asked() {
    std::future::pending().await
}

async fn again<T, Said>(
    client: &Client,
    block_ms: u64,
    run: &str,
    step: &'static str,
    mut said: impl FnMut() -> Said,
) -> Result<T, String>
where
    Said: Future<Output = Result<T, Unsaid>>,
{
    let mut waited: u64 = 0;
    loop {
        let why = match decide::retried(said().await) {
            decide::Retried::Done(done) => return done,
            decide::Retried::Again(why) => why,
        };
        waited += 1;
        if waited.is_power_of_two() {
            tracing::warn!(
                target: TARGET,
                event = "machine_node_unanswered",
                %run,
                step,
                waited,
                %why,
                "the node did not answer the run's step; the machine tries it again after a block"
            );
        }
        after_a_block(client, block_ms).await;
    }
}

async fn after_a_block(client: &Client, block_ms: u64) {
    let pause = std::time::Duration::from_millis(block_ms);
    let Ok(mut blocks) = client.changes(RECENT).await else {
        return tokio::time::sleep(pause).await;
    };
    let mut first = None;
    while let Some(Ok(change)) = blocks.next().await {
        match first {
            None => first = Some(change.height),
            Some(seen) if change.height > seen => return,
            Some(_) => {}
        }
    }
    tokio::time::sleep(pause).await;
}

async fn beating(
    client: &Client,
    offers: &[Arc<Offered>],
    block_time_ms: u64,
) -> std::convert::Infallible {
    let mut last = 0;
    let mut lost = false;
    loop {
        let why = match client.changes(RECENT).await {
            Ok(mut blocks) => loop {
                let height = match blocks.next().await {
                    Some(Ok(change)) => change.height,
                    Some(Err(error)) => break error.to_string(),
                    None => break "the node closed its block stream".to_owned(),
                };
                let found_again = std::mem::take(&mut lost);
                let due = found_again || decide::beat_due(height, last);
                for offered in offers {
                    offered.sample().await;
                }
                if !due {
                    continue;
                }
                for offered in offers {
                    if let Err(error) = offered.beat().await {
                        tracing::warn!(
                            target: TARGET,
                            event = "machine_beat_unsent",
                            machine = %offered.machine.name,
                            %error,
                            "the machine's beat was not sent"
                        );
                    }
                    if found_again {
                        offered.stop_lost().await;
                    }
                }
                last = height;
            },
            Err(error) => error.to_string(),
        };
        lost = true;
        tracing::warn!(
            target: TARGET,
            event = "machine_node_lost",
            %why,
            "the machine lost its node's block stream; its runs and run API go on, and it follows \
             again after a block"
        );
        tokio::time::sleep(std::time::Duration::from_millis(block_time_ms)).await;
    }
}

#[cfg(unix)]
async fn stopped() {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(mut terminate) = signal(SignalKind::terminate()) else {
        let _ = tokio::signal::ctrl_c().await;
        return;
    };
    tokio::select! {
        _ = terminate.recv() => {}
        _ = tokio::signal::ctrl_c() => {}
    }
}

#[cfg(not(unix))]
async fn stopped() {
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use clap::Parser as _;

    use crate::{Cli, MachineVerb, Verb};

    #[test]
    fn machine_init_and_run_parse_and_run_reads_node_toml_unless_given_a_file() {
        let init = Cli::try_parse_from(["ducktape", "machine", "init"]).unwrap();
        assert!(matches!(init.verb, Verb::Machine(MachineVerb::Init)));
        let run = Cli::try_parse_from(["ducktape", "machine", "run"]).unwrap();
        let Verb::Machine(MachineVerb::Run { config }) = run.verb else {
            panic!("not a machine run");
        };
        assert_eq!(config, None);
        let args = ["ducktape", "machine", "run", "--config", "m.toml"];
        let given = Cli::try_parse_from(args).unwrap();
        let Verb::Machine(MachineVerb::Run { config }) = given.verb else {
            panic!("not a machine run");
        };
        assert_eq!(config, Some("m.toml".into()));
    }

    #[test]
    fn a_machine_serves_only_the_policy_it_names_and_any_requester_unless_told() {
        let text = "[machine]\n[[machine.machines]]\nname = \"d\"\ncapacity = 1\nservice = \"compute-d\"\nlisten = \"127.0.0.1:1\"\nread = [\"/usr\"]\nserves = 152\n";
        let named = super::settings_of(text);
        let terms = serde_json::json!({ "notarizes": false, "serves": 152 });
        assert_eq!(super::terms(&named.machines[0]), terms);
        let open = super::settings_of(&text.replace("serves = 152\n", ""));
        assert_eq!(
            super::terms(&open.machines[0])["serves"],
            serde_json::Value::Null
        );
    }

    #[test]
    fn a_machine_consent_names_its_account_and_never_expires_unless_told() {
        let args = ["ducktape", "machine", "consent", "--account", "64"];
        let parsed = Cli::try_parse_from(args).unwrap();
        let Verb::Machine(MachineVerb::Consent {
            account,
            network,
            expires,
        }) = parsed.verb
        else {
            panic!("not a machine consent");
        };
        assert_eq!((account, network, expires), (64, None, None));
        let unnamed = Cli::try_parse_from(["ducktape", "machine", "consent"]);
        assert!(unnamed.is_err(), "a consent names the account it joins");
    }

    #[test]
    fn a_machine_reads_its_table_from_the_file_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = noded::Workspace::at(dir.path());
        let file = dir.path().join("m.toml");
        let text = "[machine]\n[[machine.machines]]\nname = \"desk\"\ncapacity = 2\nservice = \"compute-desk\"\nlisten = \"127.0.0.1:8850\"\nread = [\"/usr\"]\n";
        std::fs::write(&file, text).unwrap();
        let (read, light) = super::settings(&workspace, Some(file)).unwrap();
        assert_eq!(light, None);
        assert_eq!(read.machines[0].name, "desk");
        assert_eq!(read.machines[0].service, "compute-desk");
        let empty = super::settings(&workspace, None).unwrap_err();
        assert!(empty.contains("no [machine]"), "{empty}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_default_work_root_sits_inside_the_workspace_and_writes_nothing_beside_it() {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("data");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&home)
            .unwrap();
        let workspace = noded::Workspace::at(&home);
        let work = super::work_root(&workspace, &super::settings_of("[machine]\n")).unwrap();
        let inside = std::fs::canonicalize(home.join("machine")).unwrap();
        assert_eq!(work, inside);
        let parent: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(parent, [std::ffi::OsString::from("data")]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_named_work_root_may_sit_inside_the_workspace_but_never_be_or_hold_it() {
        use std::os::unix::fs::DirBuilderExt as _;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".ducktape");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&home)
            .unwrap();
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(dir.path(), private).unwrap();
        let workspace = noded::Workspace::at(&home);
        let mut settings = super::settings_of("[machine]\n");
        settings.work = Some(home.join("runs"));
        let work = super::work_root(&workspace, &settings).unwrap();
        assert_eq!(work, std::fs::canonicalize(home.join("runs")).unwrap());
        let around = dir.path().join("x");
        std::fs::create_dir_all(&around).unwrap();
        for holding in [
            home.clone(),
            around.join("..").join(".ducktape"),
            around.join(".."),
        ] {
            settings.work = Some(holding);
            let refused = super::work_root(&workspace, &settings).unwrap_err();
            assert!(refused.contains("is or holds the workspace"), "{refused}");
        }
    }

    #[test]
    fn a_machine_labels_its_offer_by_key_and_value_and_refuses_any_other_label() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = noded::Workspace::at(dir.path());
        let file = dir.path().join("m.toml");
        let entry = "[machine]\n[[machine.machines]]\nname = \"m\"\ncapacity = 1\nservice = \"s\"\nlisten = \"127.0.0.1:1\"\nread = [\"/usr\"]\n";
        for (labels, refused) in [
            ("[\"builds=yes\"]", None),
            ("[\"builds\"]", Some("no key=value")),
            ("[\"=x\"]", Some("no key=value")),
        ] {
            std::fs::write(&file, format!("{entry}labels = {labels}\n")).unwrap();
            let read = super::settings(&workspace, Some(file.clone()));
            match refused {
                None => assert!(read.is_ok(), "{labels}: {read:?}"),
                Some(words) => {
                    let why = read.unwrap_err();
                    assert!(why.contains(words), "{labels}: {why}");
                }
            }
        }
        assert_eq!(
            super::label_of("a=b=c").unwrap(),
            ("a".into(), "b=c".into())
        );
    }

    #[test]
    fn a_machine_reads_its_secret_trimmed_and_refuses_none_or_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = super::settings_of("[machine]\n");
        assert!(
            super::secret_of(&settings)
                .unwrap_err()
                .contains("names no secret")
        );
        let path = dir.path().join("secret");
        std::fs::write(&path, "\n").unwrap();
        settings.secret = Some(path.clone());
        assert!(
            super::secret_of(&settings)
                .unwrap_err()
                .contains("is empty")
        );
        std::fs::write(&path, "s3cret\n").unwrap();
        assert_eq!(super::secret_of(&settings).unwrap(), b"s3cret");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_shell_machine_starts_only_at_the_landlock_floor_and_reads_neither_keys_nor_runs() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".ducktape");
        let inside = home.join("keys");
        std::fs::create_dir_all(&inside).unwrap();
        let workspace = noded::Workspace::at(&home);
        let work = super::work_root(&workspace, &super::settings_of("[machine]\n")).unwrap();
        let machine = |read: &Path| noded::MachineEntry {
            name: "m".into(),
            labels: Vec::new(),
            capacity: 1,
            serves: None,
            service: "compute-m".into(),
            listen: "127.0.0.1:0".parse().unwrap(),
            read: vec![read.to_path_buf()],
            connect: None,
            cache: Some(std::path::PathBuf::from("/var/cache/ducktape-test")),
            cache_bound: None,
            toolchains: Default::default(),
        };
        for overlapping in [dir.path(), home.as_path(), inside.as_path(), work.as_path()] {
            let refused =
                super::confinement(&workspace, &work, &[machine(overlapping)]).unwrap_err();
            assert!(refused.contains("overlaps"), "{refused}");
        }
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(&tools).unwrap();
        let mut caching = machine(&tools);
        caching.cache = Some(tools.join("cache"));
        let cached = super::confinement(&workspace, &work, &[caching]).unwrap_err();
        assert!(
            cached.contains("overlaps"),
            "a run never reads a cache's layers: {cached}"
        );
        let nowhere = dir.path().join("nowhere");
        let missing = super::confinement(&workspace, &work, &[machine(&nowhere)]).unwrap_err();
        assert!(missing.contains("does not resolve"), "{missing}");
        let plain = super::confinement(&workspace, &work, &[machine(Path::new("/usr"))]);
        match (plain, sandbox::backend()) {
            (Ok(()), Ok(_)) => {}
            (Err(refused), Err(below)) => {
                assert!(refused.contains(&below.to_string()), "{refused}");
            }
            (plain, backend) => {
                panic!("a shell machine reading /usr: {plain:?} under {backend:?}")
            }
        }
    }
}
