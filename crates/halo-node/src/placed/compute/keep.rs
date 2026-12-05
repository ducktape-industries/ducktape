//! A macOS run's first process: it starts the run's confined command in the run's process group,
//! kills that group the moment the halo that started it exits, and else ends as the command ends.
use std::convert::Infallible;
use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Child, Command};

enum Ended {
    Halo,
    Command,
}

struct Queue(OwnedFd);

pub fn keep(parent: u32, command: Vec<OsString>) -> Result<Infallible, String> {
    let (program, args) = command.split_first().ok_or("keep names no command")?;
    let parent = libc::pid_t::try_from(parent).map_err(|_| format!("{parent} is no process id"))?;
    let queue = Queue::opened()?;
    let halo_watched = queue.watched(parent).is_ok();
    let orphaned = unsafe { libc::getppid() } != parent;
    if !halo_watched || orphaned {
        group_killed();
    }
    let child = Command::new(program)
        .args(args)
        .spawn()
        .map_err(|error| format!("{} does not start: {error}", program.to_string_lossy()))?;
    let command_watched = libc::pid_t::try_from(child.id())
        .ok()
        .is_some_and(|pid| queue.watched(pid).is_ok());
    let ended = match command_watched {
        true => queue.ended(parent)?,
        false => Ended::Command,
    };
    match ended {
        Ended::Halo => group_killed(),
        Ended::Command => exited(child),
    }
}

impl Queue {
    fn opened() -> Result<Queue, String> {
        let made = unsafe { libc::kqueue() };
        if made < 0 {
            return Err(format!(
                "the keeper opens no kqueue: {}",
                io::Error::last_os_error()
            ));
        }
        // SAFETY: kqueue answered a new descriptor this process alone owns.
        Ok(Queue(unsafe { OwnedFd::from_raw_fd(made) }))
    }

    fn watched(&self, pid: libc::pid_t) -> io::Result<()> {
        let change = libc::kevent {
            ident: pid as libc::uintptr_t,
            filter: libc::EVFILT_PROC,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_EXIT,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        let none = std::ptr::null_mut();
        let forever = std::ptr::null();
        let made = unsafe { libc::kevent(self.0.as_raw_fd(), &change, 1, none, 0, forever) };
        match made {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn ended(&self, parent: libc::pid_t) -> Result<Ended, String> {
        // SAFETY: a kevent is plain data, and all zeros is a valid one to be filled.
        let mut event: libc::kevent = unsafe { std::mem::zeroed() };
        let forever = std::ptr::null();
        let got = unsafe {
            libc::kevent(
                self.0.as_raw_fd(),
                std::ptr::null(),
                0,
                &mut event,
                1,
                forever,
            )
        };
        if got != 1 {
            return Err(format!(
                "the keeper heard no exit: {}",
                io::Error::last_os_error()
            ));
        }
        let halo_ended = event.ident == parent as libc::uintptr_t;
        match halo_ended {
            true => Ok(Ended::Halo),
            false => Ok(Ended::Command),
        }
    }
}

fn group_killed() -> ! {
    unsafe {
        libc::killpg(libc::getpgrp(), libc::SIGKILL);
    }
    std::process::abort()
}

fn exited(mut child: Child) -> ! {
    let status = match child.wait() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("halo keep: the command's end was not read: {error}");
            std::process::exit(1)
        }
    };
    if let Some(code) = status.code() {
        std::process::exit(code)
    }
    let signal = status.signal().unwrap_or(libc::SIGKILL);
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
    std::process::exit(128 + signal)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};

    const PARENT: &str = "KEEP_PROBE_PARENT";
    const SCRIPT: &str = "KEEP_PROBE_SCRIPT";
    const HALO: &str = "KEEP_PROBE_HALO";

    fn probe(name: &str) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        let test = format!("placed::compute::keep::tests::{name}");
        command.args(["--exact", test.as_str(), "--ignored", "--nocapture"]);
        command
    }

    #[test]
    #[ignore = "runs only as the keeper a test starts"]
    fn probe_keeper() {
        let (Ok(parent), Ok(script)) = (std::env::var(PARENT), std::env::var(SCRIPT)) else {
            return;
        };
        let command = vec!["/bin/sh".into(), "-c".into(), script.into()];
        let _ = super::keep(parent.parse().unwrap(), command);
    }

    #[test]
    #[ignore = "runs only as the halo a test starts and ends"]
    fn probe_halo() {
        if std::env::var(HALO).is_err() {
            return;
        }
        probe("probe_keeper")
            .env(PARENT, std::process::id().to_string())
            .env(SCRIPT, "echo started; exec /usr/bin/tail -f /dev/null")
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        std::process::exit(0);
    }

    #[test]
    fn a_kept_command_ends_the_keeper_with_its_own_code() {
        let ran = probe("probe_keeper")
            .env(PARENT, std::process::id().to_string())
            .env(SCRIPT, "exit 7")
            .status()
            .unwrap();
        assert_eq!(ran.code(), Some(7));
    }

    #[test]
    fn a_kept_commands_group_dies_the_moment_its_halo_exits() {
        let (reader, writer) = std::io::pipe().unwrap();
        let mut halo = {
            let mut halo = probe("probe_halo");
            halo.env(HALO, "1")
                .stdin(Stdio::piped())
                .stdout(writer)
                .stderr(Stdio::null());
            halo.spawn().unwrap()
        };
        let mut reader = BufReader::new(reader);
        let mut line = String::new();
        while !line.contains("started") {
            line.clear();
            let read = reader.read_line(&mut line).unwrap();
            assert_ne!(read, 0, "the kept command never started");
        }
        drop(halo.stdin.take());
        halo.wait().unwrap();
        let mut rest = String::new();
        reader.read_to_string(&mut rest).unwrap();
    }
}
