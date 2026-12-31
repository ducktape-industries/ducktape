//! One preparation: `ducktape prepare`, the node's own binary compiling one code within a bound on
//! its memory, spoken to over its stdin, which ends when the node does or drops it.
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};

use runtime::heap;
use runtime::prepare::{Job, TOO_DEEP, UNMADE};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

use super::TARGET;

/// How a panic ends a process.
const PANICKED: i32 = 101;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Ended {
    /// Every engine kept what it made of the code.
    Kept,
    /// It ends so each time it runs within this bound on these engines.
    Hopeless(Past),
    /// It ended for what the machine did, not the code.
    Cut,
}

/// What a code asks for that this node does not give it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Past {
    /// More memory to compile than the validators allow.
    Memory,
    /// A deeper stack to run than each counted run has.
    Stack,
    /// More than this computer's compiler takes on.
    Compiler,
}

pub(super) async fn prepare(binary: PathBuf, images: PathBuf, job: Job) -> Ended {
    let code = job.code.clone();
    match prepared(&binary, &images, job).await {
        Ok(ended) => ended,
        Err(error) => {
            tracing::warn!(target: TARGET, event = "preparation_cut", reason = "machine_refused", code, %error, "the node could not run the process that prepares a code; it runs again in its turn");
            Ended::Cut
        }
    }
}

async fn prepared(binary: &Path, images: &Path, job: Job) -> io::Result<Ended> {
    let (kept, job) = is_kept(job, images).await?;
    if kept {
        return Ok(Ended::Kept);
    }
    let status = run(binary, images, &job).await?;
    let (kept, _) = is_kept(job, images).await?;
    Ok(match kept {
        true => Ended::Kept,
        false => ended(status),
    })
}

fn ended(status: ExitStatus) -> Ended {
    match status.code() {
        Some(heap::PAST | PANICKED) => Ended::Hopeless(Past::Memory),
        Some(TOO_DEEP) => Ended::Hopeless(Past::Stack),
        Some(UNMADE) => Ended::Hopeless(Past::Compiler),
        _ => Ended::Cut,
    }
}

async fn is_kept(job: Job, images: &Path) -> io::Result<(bool, Job)> {
    let images = images.to_path_buf();
    Ok(disk::cpus::spawn_computing(move || (job.is_kept(&images), job)).await?)
}

async fn run(binary: &Path, images: &Path, job: &Job) -> io::Result<ExitStatus> {
    let mut command = Command::new(binary);
    command
        .arg("prepare")
        .arg(images)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = disk::cpus::computing(|| command.spawn())?;
    let mut asked = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    asked.write_all(&abi::encode(job)).await?;
    asked.flush().await?;
    let status = child.wait().await;
    drop(asked);
    status
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;

    use super::*;

    #[test]
    fn only_an_end_the_code_itself_brings_is_not_run_again() {
        let exited = |code: i32| ended(ExitStatus::from_raw(code << 8));
        assert_eq!(exited(heap::PAST), Ended::Hopeless(Past::Memory));
        assert_eq!(exited(PANICKED), Ended::Hopeless(Past::Memory));
        assert_eq!(exited(TOO_DEEP), Ended::Hopeless(Past::Stack));
        assert_eq!(exited(UNMADE), Ended::Hopeless(Past::Compiler));
        for code in [0, 1, 2] {
            assert_eq!(exited(code), Ended::Cut);
        }
        const KILLED: i32 = 9;
        assert_eq!(ended(ExitStatus::from_raw(KILLED)), Ended::Cut);
    }
}
