//! The confined process a led session runs in: `ducktape session`, started with the node's own
//! binary under the sandbox's rules (its folder to write, the binary and system libraries to
//! read, no socket), spoken to over its stdin and stdout (`session::wire`).
use std::path::{Path, PathBuf};
use std::process::Stdio;

use abi::session::{Input, Log, Write};
use abi::{ProgramId, Root};
use runtime::Limits;
use session::Replayed;
use session::wire::{self, Answer, Ask};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::{Error, Result};

pub(crate) struct Process {
    _child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
}

const SYSTEM_LIBRARIES: [&str; 4] = ["/lib", "/lib64", "/usr/lib", "/usr/lib64"];

fn readable(exe: &Path) -> Vec<PathBuf> {
    let libraries = SYSTEM_LIBRARIES
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.exists());
    std::iter::once(exe.to_path_buf())
        .chain(libraries)
        .collect()
}

impl Process {
    pub(crate) fn spawn(dir: &Path) -> Result<Process> {
        std::fs::create_dir_all(dir)?;
        let exe = std::env::current_exe()?;
        let rules = sandbox::Rules {
            read: readable(&exe),
            write: vec![dir.to_path_buf()],
            connect: Vec::new(),
            listen: false,
        };
        let confined = rules
            .confined()
            .map_err(|refused| Error::Session(refused.to_string()))?;
        let mut command = tokio::process::Command::from(confined.command(&exe));
        command
            .arg("session")
            .current_dir(dir)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Session("no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Session("no stdout".into()))?;
        Ok(Process {
            _child: child,
            stdin,
            stdout,
        })
    }

    async fn ask(&mut self, ask: &Ask) -> Result<Answer> {
        wire::send(&mut self.stdin, ask).await?;
        wire::receive(&mut self.stdout)
            .await?
            .ok_or_else(|| Error::Session("the session process ended".into()))
    }

    pub(crate) async fn start(
        &mut self,
        code: Vec<u8>,
        network: Vec<u8>,
        program: ProgramId,
        limits: Limits,
        state: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<Root> {
        let ask = Ask::Start {
            code,
            network,
            program,
            fuel: limits.fuel,
            memory_bytes: limits.memory_bytes,
            state,
        };
        match self.ask(&ask).await? {
            Answer::Started { root } => Ok(root),
            Answer::Failed(why) => Err(Error::Session(why)),
            Answer::Stepped { .. } | Answer::Replayed(_) => {
                Err(Error::Session("a start answered as something else".into()))
            }
        }
    }

    pub(crate) async fn step(
        &mut self,
        tick: u64,
        inputs: Vec<Input>,
    ) -> Result<(Vec<Write>, Root)> {
        match self.ask(&Ask::Step { tick, inputs }).await? {
            Answer::Stepped { writes, root } => Ok((writes, root)),
            Answer::Failed(why) => Err(Error::Session(why)),
            Answer::Started { .. } | Answer::Replayed(_) => {
                Err(Error::Session("a step answered as something else".into()))
            }
        }
    }

    pub(crate) async fn replay(
        &mut self,
        code: Vec<u8>,
        network: Vec<u8>,
        program: ProgramId,
        limits: Limits,
        prev_root: Root,
        log: Log,
    ) -> Result<Replayed> {
        let ask = Ask::Replay {
            code,
            network,
            program,
            fuel: limits.fuel,
            memory_bytes: limits.memory_bytes,
            prev_root,
            log,
        };
        match self.ask(&ask).await? {
            Answer::Replayed(replayed) => Ok(replayed),
            Answer::Failed(why) => Err(Error::Session(why)),
            Answer::Started { .. } | Answer::Stepped { .. } => {
                Err(Error::Session("a replay answered as something else".into()))
            }
        }
    }
}
