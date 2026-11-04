//! The commands a service's endpoint runs through `process`: each in its own process group under
//! the service's folder, kept by the request that started it until its end is answered, and
//! killed with its group when the node lets its services go.
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use abi::role::egress::{Ended, ProcessAsk, Started, Stopped, Waited};
use abi::{Refusal, reason};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::sync::watch;

struct Run {
    pid: u32,
    ended: watch::Receiver<Option<Ended>>,
}

type Key = (String, u64);

#[derive(Default)]
struct Table {
    runs: Mutex<BTreeMap<Key, Arc<Run>>>,
}

#[derive(Clone, Default)]
pub struct Processes(Arc<Table>);

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

fn kill(pid: u32) {
    let group = -(pid as libc::pid_t);
    unsafe { libc::kill(group, libc::SIGKILL) };
}

impl Drop for Table {
    fn drop(&mut self) {
        let runs = self.runs.get_mut().unwrap_or_else(PoisonError::into_inner);
        for run in runs.values() {
            let running = run.ended.borrow().is_none();
            if running {
                kill(run.pid);
            }
        }
    }
}

fn command(dir: &Path, argv: &[String]) -> Result<Command, Refusal> {
    let Some((program, args)) = argv.split_first() else {
        return Err(Refusal::new(
            reason::INVALID_INPUT,
            "a command names its program first",
        ));
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .process_group(0);
    Ok(command)
}

async fn drained(from: Option<impl AsyncRead + Unpin>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut from) = from {
        let _ = from.read_to_end(&mut bytes).await;
    }
    bytes
}

async fn reaped(mut child: Child) -> Ended {
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let (status, stdout, stderr) = futures::join!(child.wait(), drained(stdout), drained(stderr));
    let (exit_code, signal) = match status {
        Ok(status) => (status.code(), status.signal()),
        Err(_) => (None, None),
    };
    Ended {
        exit_code,
        signal,
        stdout,
        stderr,
    }
}

fn log_for(logs: &Path, id: u64) -> std::io::Result<(PathBuf, File)> {
    std::fs::create_dir_all(logs)?;
    let log = logs.join(format!("{id}.log"));
    let file = File::options().write(true).create_new(true).open(&log)?;
    Ok((log, file))
}

impl Processes {
    fn runs(&self) -> MutexGuard<'_, BTreeMap<Key, Arc<Run>>> {
        self.0.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, service: &str, id: u64) -> Result<Arc<Run>, Refusal> {
        let run = self.runs().get(&(service.to_owned(), id)).cloned();
        run.ok_or_else(|| {
            Refusal::new(
                reason::NOT_FOUND,
                format!("no command {id} on this computer"),
            )
        })
    }

    pub async fn asked(
        &self,
        service: &str,
        id: u64,
        dir: &Path,
        logs: &Path,
        ask: ProcessAsk,
    ) -> Result<Vec<u8>, Refusal> {
        match ask {
            ProcessAsk::Run { argv } => {
                let mut command = command(dir, &argv)?;
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                let child = command
                    .spawn()
                    .map_err(|error| failed(format!("{} could not run: {error}", argv[0])))?;
                Ok(abi::encode(&reaped(child).await))
            }
            ProcessAsk::Start { argv, background } => {
                let started = self.started(service, id, dir, logs, &argv, background)?;
                Ok(abi::encode(&started))
            }
            ProcessAsk::Next { id, every_ms } => {
                let waited = self.next(service, id, every_ms).await?;
                Ok(abi::encode(&waited))
            }
            ProcessAsk::Stop { id } => Ok(abi::encode(&self.stop(service, id).await)),
        }
    }

    fn started(
        &self,
        service: &str,
        id: u64,
        dir: &Path,
        logs: &Path,
        argv: &[String],
        background: bool,
    ) -> Result<Started, Refusal> {
        let key = (service.to_owned(), id);
        let again = self.runs().contains_key(&key);
        if again {
            return Err(Refusal::new(
                reason::DUPLICATE,
                format!("request {id} started its command already"),
            ));
        }
        let mut command = command(dir, argv)?;
        let log = match background {
            true => {
                let (log, file) = log_for(logs, id)
                    .map_err(|error| failed(format!("the command's log was not made: {error}")))?;
                let copy = file
                    .try_clone()
                    .map_err(|error| failed(format!("the command's log was not made: {error}")))?;
                command.stdout(copy).stderr(file);
                Some(log.display().to_string())
            }
            false => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                None
            }
        };
        let child = command
            .spawn()
            .map_err(|error| failed(format!("{} could not start: {error}", argv[0])))?;
        let pid = child.id().unwrap_or_default();
        let (sent, ended) = watch::channel(None);
        tokio::spawn(async move {
            let _ = sent.send(Some(reaped(child).await));
        });
        self.runs().insert(key, Arc::new(Run { pid, ended }));
        Ok(Started { id, pid, log })
    }

    async fn next(&self, service: &str, id: u64, every_ms: Option<u64>) -> Result<Waited, Refusal> {
        let run = self.run(service, id)?;
        let mut ended = run.ended.clone();
        let waited = ended.wait_for(Option::is_some);
        let heard = match every_ms {
            Some(every) => match tokio::time::timeout(Duration::from_millis(every), waited).await {
                Ok(heard) => heard,
                Err(_) => return Ok(Waited::Beat),
            },
            None => waited.await,
        };
        let said = heard
            .map_err(|_| failed(format!("command {id} was let go before it ended")))?
            .clone();
        let ended = said.ok_or_else(|| failed(format!("command {id} ended unread")))?;
        self.runs().remove(&(service.to_owned(), id));
        Ok(Waited::Ended(ended))
    }

    async fn stop(&self, service: &str, id: u64) -> Option<Stopped> {
        let run = self.run(service, id).ok()?;
        let running = run.ended.borrow().is_none();
        if running {
            kill(run.pid);
        }
        let mut ended = run.ended.clone();
        let said = ended.wait_for(Option::is_some).await.ok()?.clone()?;
        self.runs().remove(&(service.to_owned(), id));
        Some(Stopped {
            stopped: running,
            exit_code: said.exit_code,
            signal: said.signal,
        })
    }
}
