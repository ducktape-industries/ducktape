//! Commands run by `bash`: each in its own process group under the working directory, its output
//! kept whole (or in a log file when it runs in the background), reaped by a thread of its own,
//! and killed with its whole group on `stop` or when the service stops.
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Ended {
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Default)]
struct State {
    ended: Option<Ended>,
    beats: u64,
}

pub struct Run {
    pub id: u64,
    pub pid: u32,
    pub log: Option<PathBuf>,
    state: Mutex<State>,
    changed: Condvar,
}

pub enum Waited {
    Beat,
    Ended(Ended),
}

#[derive(Clone, Copy)]
pub enum Pace {
    Every,
    #[cfg(test)]
    Heard,
}

fn text(bytes: &[u8], name: &str, said: &mut serde_json::Map<String, Value>) {
    match std::str::from_utf8(bytes) {
        Ok(text) => said.insert(name.to_owned(), json!(text)),
        Err(_) => {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            said.insert(format!("{name}_hex"), json!(hex))
        }
    };
}

impl Ended {
    pub fn said(&self, id: u64) -> Value {
        let mut said = serde_json::Map::new();
        said.insert("id".into(), json!(id));
        said.insert("exit_code".into(), json!(self.exit_code));
        if let Some(signal) = self.signal {
            said.insert("signal".into(), json!(signal));
        }
        text(&self.stdout, "stdout", &mut said);
        text(&self.stderr, "stderr", &mut said);
        Value::Object(said)
    }
}

impl Run {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn end(&self, ended: Ended) {
        self.state().ended = Some(ended);
        self.changed.notify_all();
    }

    pub fn ended(&self) -> Option<Ended> {
        self.state().ended.clone()
    }

    pub fn wait(&self) -> Ended {
        let state = self.state();
        let state = self
            .changed
            .wait_while(state, |state| state.ended.is_none())
            .unwrap_or_else(PoisonError::into_inner);
        state.ended.clone().expect("the run ended")
    }

    pub fn next(&self, pace: Pace, every: Duration, seen: &mut u64) -> Waited {
        let state = self.state();
        let state = match pace {
            Pace::Every => {
                let pending = |state: &mut State| state.ended.is_none();
                self.changed
                    .wait_timeout_while(state, every, pending)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
            #[cfg(test)]
            Pace::Heard => {
                let pending = |state: &mut State| state.ended.is_none() && state.beats == *seen;
                self.changed
                    .wait_while(state, pending)
                    .unwrap_or_else(PoisonError::into_inner)
            }
        };
        match &state.ended {
            Some(ended) => Waited::Ended(ended.clone()),
            None => {
                *seen = state.beats;
                Waited::Beat
            }
        }
    }

    #[cfg(test)]
    fn beat(&self) {
        self.state().beats += 1;
        self.changed.notify_all();
    }

    fn kill(&self) {
        let group = -(self.pid as libc::pid_t);
        unsafe { libc::kill(group, libc::SIGKILL) };
    }
}

#[derive(Default)]
pub struct Runs {
    runs: Mutex<BTreeMap<u64, Arc<Run>>>,
}

fn drained(mut from: impl Read + Send + 'static) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = from.read_to_end(&mut bytes);
        bytes
    })
}

type Outputs = (thread::JoinHandle<Vec<u8>>, thread::JoinHandle<Vec<u8>>);

fn reaped(run: Arc<Run>, mut child: Child, outputs: Option<Outputs>) {
    thread::spawn(move || {
        let status = child.wait();
        let (stdout, stderr) = match outputs {
            Some((stdout, stderr)) => (
                stdout.join().unwrap_or_default(),
                stderr.join().unwrap_or_default(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let (exit_code, signal) = match status {
            Ok(status) => (status.code(), status.signal()),
            Err(_) => (None, None),
        };
        run.end(Ended {
            exit_code,
            signal,
            stdout,
            stderr,
        });
    });
}

pub fn logs() -> PathBuf {
    std::env::temp_dir().join(format!("local-harness-{}", std::process::id()))
}

impl Runs {
    fn runs(&self) -> MutexGuard<'_, BTreeMap<u64, Arc<Run>>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn start(
        &self,
        id: u64,
        mut shell: Command,
        command: &str,
        logs: &Path,
        background: bool,
    ) -> std::io::Result<Arc<Run>> {
        shell.arg("-c").arg(command).process_group(0);
        let log = match background {
            true => {
                fs::create_dir_all(logs)?;
                let log = logs.join(format!("{id}.log"));
                let file = File::options().write(true).create_new(true).open(&log)?;
                shell.stdout(file.try_clone()?).stderr(file);
                Some(log)
            }
            false => {
                shell.stdout(Stdio::piped()).stderr(Stdio::piped());
                None
            }
        };
        let mut child = shell.spawn()?;
        let outputs = match (child.stdout.take(), child.stderr.take()) {
            (Some(stdout), Some(stderr)) => Some((drained(stdout), drained(stderr))),
            _ => None,
        };
        let run = Arc::new(Run {
            id,
            pid: child.id(),
            log,
            state: Mutex::default(),
            changed: Condvar::new(),
        });
        self.runs().insert(id, Arc::clone(&run));
        reaped(Arc::clone(&run), child, outputs);
        Ok(run)
    }

    pub fn get(&self, id: u64) -> Option<Arc<Run>> {
        self.runs().get(&id).cloned()
    }

    pub fn stop(&self, id: u64) -> Option<Value> {
        let run = self.get(id)?;
        let stopped = match run.ended() {
            Some(_) => false,
            None => {
                run.kill();
                true
            }
        };
        let ended = run.wait();
        Some(
            json!({ "id": id, "stopped": stopped, "exit_code": ended.exit_code, "signal": ended.signal }),
        )
    }

    pub fn stop_all(&self) {
        let running: Vec<Arc<Run>> = self
            .runs()
            .values()
            .filter(|run| run.ended().is_none())
            .cloned()
            .collect();
        for run in &running {
            run.kill();
        }
        for run in running {
            run.wait();
        }
    }

    #[cfg(test)]
    pub fn beat(&self) {
        for run in self.runs().values() {
            run.beat();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::Runs;

    #[test]
    fn a_background_log_opens_in_the_folder_it_is_given_and_never_through_a_link() {
        let root = tempfile::tempdir().unwrap();
        let (logs, outside) = (root.path().join("logs"), root.path().join("outside"));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(&outside, "kept").unwrap();
        std::os::unix::fs::symlink(&outside, logs.join("1.log")).unwrap();
        let runs = Runs::default();
        let planted = runs.start(1, Command::new("bash"), "true", &logs, true);
        assert!(planted.is_err());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "kept");
        let run = runs
            .start(2, Command::new("bash"), "true", &logs, true)
            .unwrap();
        assert_eq!(run.log.as_deref(), Some(logs.join("2.log").as_path()));
        assert!(logs.join("2.log").exists());
        run.wait();
    }
}
