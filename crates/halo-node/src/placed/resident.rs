//! Residents: a placement's long-lived processes by name, each kept to the spec of the newest
//! `Resident` ask under its own lock, on a network of its own inbound only on the Listen ports,
//! killed with its group once retired or its placement goes; an end of its own is told `Gone`.
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use std::os::unix::fs::PermissionsExt as _;

use abi::role::halo::{PlacementId, Port, Resident, Residing, Stopped};
use abi::{BlobId, Refusal, reason};
use node_client::Client;
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

use super::compute::{backend, group, wrap};
use super::run::fetched;

const RESIDENTS: &str = "resident";
const SEEN: &str = "run";
const PARTS: [&str; 4] = ["work", "out", "tmp", "cache"];
const NULL: &str = "/dev/null";
const LOADER: [&str; 3] = ["/usr", "/lib", "/lib64"];

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Gone {
    pub(crate) placement: PlacementId,
    pub(crate) why: String,
}

#[derive(Clone, Copy)]
pub(crate) struct Placing<'a> {
    pub(crate) placement: PlacementId,
    pub(crate) folder: &'a Path,
    pub(crate) listen: &'a [Port],
    pub(crate) gone: &'a mpsc::UnboundedSender<Gone>,
}

type Key = (PlacementId, String);
type Done = oneshot::Sender<()>;
type Slot = Arc<tokio::sync::Mutex<Option<Running>>>;

struct Running {
    spec: Resident,
    stop: oneshot::Sender<Done>,
}

pub(crate) trait Launch: Send + Sync {
    fn launch(
        &self,
        placing: &Placing<'_>,
        spec: &Resident,
    ) -> impl Future<Output = Result<(Child, PathBuf), String>> + Send;
}

pub(crate) struct Residents<L = Sandboxed> {
    slots: Mutex<BTreeMap<Key, Slot>>,
    launch: L,
}

impl<L: Launch> Residents<L> {
    pub(crate) fn new(launch: L) -> Self {
        Residents {
            slots: Mutex::default(),
            launch,
        }
    }

    fn slots(&self) -> MutexGuard<'_, BTreeMap<Key, Slot>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) async fn keep(
        &self,
        placing: Placing<'_>,
        spec: Resident,
    ) -> Result<Residing, Refusal> {
        let key = (placing.placement, spec.name.clone());
        let slot = self.slots().entry(key).or_default().clone();
        let mut running = slot.lock().await;
        match running.as_ref() {
            Some(kept) if kept.stop.is_closed() => {
                return Err(Refusal::new(
                    reason::WRONG_STATE,
                    format!(
                        "resident {} ended by itself, which ends its placement",
                        spec.name
                    ),
                ));
            }
            Some(kept) if kept.spec == spec => return Ok(Residing::Left),
            _ => {}
        }
        let restarting = match running.take() {
            Some(Running { stop, .. }) => ended(stop).await,
            None => false,
        };
        let launched = self.launch.launch(&placing, &spec).await;
        let (child, log) = launched.map_err(|why| {
            Refusal::new(
                reason::WRONG_STATE,
                format!("resident {} did not start: {why}", spec.name),
            )
        })?;
        let pid = child.id().unwrap_or_default();
        let log = Some(log.display().to_string());
        let stop = watch(child, &placing, spec.name.clone());
        *running = Some(Running { spec, stop });
        Ok(match restarting {
            true => Residing::Restarted { pid, log },
            false => Residing::Started { pid, log },
        })
    }

    pub(crate) async fn retire(&self, placement: PlacementId, name: String) -> Option<Stopped> {
        let slot = self.slots().get(&(placement, name)).cloned()?;
        let Running { stop, .. } = slot.lock().await.take()?;
        Some(Stopped {
            stopped: ended(stop).await,
            exit_code: None,
            signal: None,
        })
    }

    pub(crate) fn let_go(&self, running: &BTreeSet<PlacementId>) {
        self.slots()
            .retain(|(placement, _), _| running.contains(placement));
    }
}

async fn ended(stop: oneshot::Sender<Done>) -> bool {
    let (done, waited) = oneshot::channel();
    if stop.send(done).is_err() {
        return false;
    }
    waited.await.is_ok()
}

fn watch(child: Child, placing: &Placing<'_>, name: String) -> oneshot::Sender<Done> {
    let (stop, stopping) = oneshot::channel();
    let told = (placing.placement, placing.gone.clone());
    tokio::spawn(watched(child, stopping, told, name));
    stop
}

async fn watched(
    mut child: Child,
    stopping: oneshot::Receiver<Done>,
    (placement, gone): (PlacementId, mpsc::UnboundedSender<Gone>),
    name: String,
) {
    let group = child.id();
    let woke = tokio::select! {
        status = child.wait() => Woke::Ended(status),
        asked = stopping => Woke::Stopped(asked.ok()),
    };
    match woke {
        Woke::Ended(status) => {
            let how = match status {
                Ok(status) => status.to_string(),
                Err(error) => error.to_string(),
            };
            let why = format!("resident {name} ended by itself: {how}");
            let _ = gone.send(Gone { placement, why });
        }
        Woke::Stopped(done) => {
            if let Some(group) = group {
                let _ = group::kill_group(group);
            }
            let _ = child.wait().await;
            if let Some(done) = done {
                let _ = done.send(());
            }
        }
    }
}

enum Woke {
    Ended(std::io::Result<std::process::ExitStatus>),
    Stopped(Option<Done>),
}

fn component(name: &str) -> Result<&str, String> {
    let mut parts = Path::new(name).components();
    let single = matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(_)), None)
    );
    match single {
        true => Ok(name),
        false => Err(format!("{name:?} is no single folder name")),
    }
}

async fn installed(client: &Client, work: &Path, program: BlobId) -> Result<PathBuf, String> {
    let name = abi::hex(program.digest());
    let at = work.join(&name);
    if at.exists() {
        return Ok(PathBuf::from(name));
    }
    let blob = (fetched(client, program).await).map_err(|refusal| refusal.sentence)?;
    let blob = blob.ok_or_else(|| format!("no node serves the program blob {name}"))?;
    let unwritten = |error: std::io::Error| error.to_string();
    let part = work.join(format!("{name}.part"));
    std::fs::write(&part, &blob.body).map_err(unwritten)?;
    let executable = std::fs::Permissions::from_mode(0o755);
    std::fs::set_permissions(&part, executable).map_err(unwritten)?;
    std::fs::rename(&part, &at).map_err(unwritten)?;
    Ok(PathBuf::from(name))
}

pub(crate) struct Sandboxed {
    client: Client,
}

impl Sandboxed {
    pub(crate) fn new(client: Client) -> Sandboxed {
        Sandboxed { client }
    }
}

impl Launch for Sandboxed {
    async fn launch(
        &self,
        placing: &Placing<'_>,
        spec: &Resident,
    ) -> Result<(Child, PathBuf), String> {
        let unwritten = |error: std::io::Error| error.to_string();
        let dir = placing.folder.join(RESIDENTS).join(component(&spec.name)?);
        for part in PARTS {
            std::fs::create_dir_all(dir.join(part)).map_err(unwritten)?;
        }
        for file in &spec.files {
            let at = dir.join("work").join(component(&file.name)?);
            std::fs::write(at, &file.bytes).map_err(unwritten)?;
        }
        let at = dir.with_file_name(SEEN);
        let work = at.join("work");
        let tmp = at.join("tmp");
        let program = work.join(installed(&self.client, &dir.join("work"), spec.program).await?);
        let bwrap = backend::on_path("bwrap")
            .ok_or("bwrap is not on this computer's PATH: a resident starts only inside it")?;
        let pasta = backend::on_path("pasta").ok_or(
            "pasta is not on this computer's PATH: a resident's network is its own only under it",
        )?;
        let resolv = dir.join("resolv.conf");
        std::fs::write(&resolv, wrap::resolv().await).map_err(unwritten)?;
        let env_file = dir.join("env");
        let env = [
            ("HOME".to_owned(), tmp.clone().into_os_string()),
            ("TMPDIR".to_owned(), tmp.clone().into_os_string()),
        ];
        wrap::env_file(&env_file, &env)?;
        let owner = std::fs::metadata(&dir).map_err(unwritten)?;
        let rules = sandbox::Rules {
            read: LOADER
                .iter()
                .map(PathBuf::from)
                .filter(|path| path.exists())
                .chain([work.clone()])
                .collect(),
            write: vec![work.clone(), tmp, PathBuf::from(NULL)],
            net: sandbox::Net::Own,
        };
        let mounts = wrap::Mounts {
            dir: &dir,
            at: &at,
            cache: None,
            net: Some(wrap::Net {
                pasta: &pasta,
                resolv: &resolv,
                uid: std::os::unix::fs::MetadataExt::uid(&owner),
                gid: std::os::unix::fs::MetadataExt::gid(&owner),
                forwards: placing.listen,
            }),
        };
        let command = wrap::wrapped(
            &bwrap, &rules, &mounts, &work, &env_file, &program, &spec.args,
        )?;
        let log = dir.join("log");
        let file = (File::options().create(true).append(true))
            .open(&log)
            .map_err(unwritten)?;
        let mut command = Command::from(command);
        command
            .stdin(Stdio::null())
            .stdout(file.try_clone().map_err(unwritten)?)
            .stderr(file)
            .kill_on_drop(true);
        group::own_group(&mut command);
        let child = command
            .spawn()
            .map_err(|error| format!("{} does not start: {error}", bwrap.display()))?;
        Ok((child, log))
    }
}
