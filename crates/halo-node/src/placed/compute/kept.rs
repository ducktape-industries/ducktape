//! `halo-run-kept`, the keeper a Mac's halo starts each run of its owner's work through: the run,
//! as the halo's own user, in a process group of its own that ends with everything in it once the
//! run ends or the halo closes the keeper's stdin.
use std::ffi::{OsStr, OsString};
use std::os::fd::RawFd;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};

use super::run_as::{Queue, mirrored};

pub const NAME: &str = "halo-run-kept";

pub fn helped() -> Option<ExitCode> {
    let first = std::env::args_os().next()?;
    if Path::new(&first).file_name() != Some(OsStr::new(NAME)) {
        return None;
    }
    let command: Vec<OsString> = std::env::args_os().skip(1).collect();
    let done = started(&command).and_then(|run| kept(run, libc::STDIN_FILENO));
    Some(match done {
        Ok(status) => mirrored(status),
        Err(why) => {
            eprintln!("{NAME}: {why}");
            ExitCode::from(1)
        }
    })
}

fn started(command: &[OsString]) -> Result<Child, String> {
    let (program, args) = command.split_first().ok_or("no command")?;
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|error| format!("{} does not start: {error}", program.to_string_lossy()))
}

fn kept(mut run: Child, halo: RawFd) -> Result<ExitStatus, String> {
    let heard = ended(run.id(), halo);
    let _ = super::group::kill_group(run.id());
    let status = (run.wait()).map_err(|error| format!("the run's end was not read: {error}"))?;
    heard.map(|()| status)
}

fn ended(pid: u32, halo: RawFd) -> Result<(), String> {
    let queue = Queue::opened()?;
    queue.watched(halo as libc::uintptr_t, libc::EVFILT_READ, 0)?;
    let running = queue
        .watched(pid as libc::uintptr_t, libc::EVFILT_PROC, libc::NOTE_EXIT)
        .is_ok();
    if running {
        queue.heard()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::run_as::Heard;
    use super::*;
    use std::io::{BufRead as _, BufReader};
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::process::ExitStatusExt as _;

    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut ends = [0; 2];
        assert_eq!(unsafe { libc::pipe(ends.as_mut_ptr()) }, 0);
        unsafe { (OwnedFd::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) }
    }

    fn leaving(script: &str) -> (Child, u32) {
        let mut run = Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = String::new();
        let said = run.stdout.take().unwrap();
        BufReader::new(said).read_line(&mut line).unwrap();
        (run, line.trim().parse().unwrap())
    }

    fn watching(pid: u32) -> Queue {
        let queue = Queue::opened().unwrap();
        let exit = (pid as libc::uintptr_t, libc::EVFILT_PROC, libc::NOTE_EXIT);
        queue.watched(exit.0, exit.1, exit.2).unwrap();
        queue
    }

    #[test]
    fn a_halo_that_closes_the_keepers_pipe_ends_the_run_and_all_it_started() {
        let (run, left) = leaving("sleep 600 & echo $!; wait");
        let gone = watching(left);
        let (halo, closed) = pipe();
        drop(closed);
        let status = kept(run, halo.as_raw_fd()).unwrap();
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        assert_eq!(gone.heard(), Ok(Heard::Exited));
    }

    #[test]
    fn a_run_that_ends_takes_what_it_left_running_with_it_and_answers_its_own_status() {
        let (run, left) = leaving("sleep 600 & echo $!; exit 3");
        let gone = watching(left);
        let (halo, _open) = pipe();
        let status = kept(run, halo.as_raw_fd()).unwrap();
        assert_eq!(status.code(), Some(3));
        assert_eq!(gone.heard(), Ok(Heard::Exited));
    }
}
