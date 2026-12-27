//! What the halo answers a command itself. What an env's earlier commands left running, which a
//! confined command may not signal: the processes whose environment names the env's folder as home and
//! the asks of a command that has ended. A process writes its own environment, so what that names is
//! matched and never opened. And the halo's own log: over HTTP a halo passes every read on to a node,
//! which answers with the log of the computer that node is on.
use std::collections::BTreeSet;
use std::path::Path;

use node_home::Logs;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const NO_LOG: &str = "the halo that runs this command keeps no log of its own: the app it runs in keeps one, with the lines of every network that app has a halo on";
const UNCONFINED: &str =
    "this command is not confined to a folder, so ps and kill reach what an earlier one left";

/// An ask the halo answers itself, that no placed program hears.
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OfHalo {
    Left,
    End(End),
    /// This many of its newest lines, oldest first, as one text.
    Logs {
        newest: usize,
    },
}

/// Asks a process that was left to end, or with `now` ends it.
#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct End {
    pub(crate) pid: u32,
    pub(crate) now: bool,
}

/// What earlier commands left running, or with `end` that one of those was signalled.
pub(crate) fn earlier(
    end: Option<&End>,
    folder: Option<&Path>,
    asker_kept_in: &Path,
    still_run: &BTreeSet<u64>,
) -> Result<Value, String> {
    let folder = folder.ok_or(UNCONFINED)?;
    here::answer(end, folder, asker_kept_in, still_run)
}

pub(crate) fn logged(newest: usize) -> Result<Value, String> {
    let logs = Logs::kept().ok_or(NO_LOG)?;
    let lines = logs.lines();
    let older = lines.len().saturating_sub(newest);
    Ok(json!(lines[older..].join("\n")))
}

#[cfg(target_os = "linux")]
mod here {
    use std::collections::BTreeSet;
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
    use serde::Serialize;
    use serde_json::{Value, json};

    use super::super::ENV;
    use super::End;

    const HOMES: [&str; 2] = ["HOME", "TMPDIR"];

    /// Whose processes are looked for, and which commands beside the asker have not ended.
    pub(super) struct Finder<'a> {
        pub(super) folder: &'a Path,
        pub(super) asker_kept_in: &'a Path,
        pub(super) still_run: &'a BTreeSet<u64>,
    }

    #[derive(Serialize)]
    pub(super) struct Left {
        pub(super) pid: u32,
        pub(super) command: String,
    }

    pub(super) fn answer(
        end: Option<&End>,
        folder: &Path,
        asker_kept_in: &Path,
        still_run: &BTreeSet<u64>,
    ) -> Result<Value, String> {
        let finder = Finder {
            folder,
            asker_kept_in,
            still_run,
        };
        match end {
            None => finder.all().map(|left| json!({ "left": left })),
            Some(End { pid, now }) => {
                (finder.signal(*pid, *now)).map(|()| json!({ "signalled": pid }))
            }
        }
    }

    impl Finder<'_> {
        pub(super) fn all(&self) -> Result<Vec<Left>, String> {
            let unread = |error| format!("/proc is not read: {error}");
            let mut left: Vec<Left> = std::fs::read_dir("/proc")
                .map_err(unread)?
                .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
                .filter_map(|pid| self.one(pid))
                .collect();
            left.sort_by_key(|left| left.pid);
            Ok(left)
        }

        fn one(&self, pid: u32) -> Option<Left> {
            let at = Path::new("/proc").join(pid.to_string());
            let environ = std::fs::read(at.join("environ")).ok()?;
            self.was_left(&environ).then(|| {
                let said = std::fs::read(at.join("cmdline")).unwrap_or_default();
                let words = String::from_utf8_lossy(&said).replace('\0', " ");
                Left {
                    pid,
                    command: words.trim_end().to_owned(),
                }
            })
        }

        pub(super) fn signal(&self, pid: u32, now: bool) -> Result<(), String> {
            let named = i32::try_from(pid).ok().and_then(Pid::from_raw);
            let held_first = named.and_then(|pid| pidfd_open(pid, PidfdFlags::empty()).ok());
            let Some(held) = held_first.filter(|_| self.one(pid).is_some()) else {
                return Err(format!(
                    "{pid} is no process an earlier command here left running"
                ));
            };
            let signal = match now {
                true => Signal::KILL,
                false => Signal::TERM,
            };
            pidfd_send_signal(&held, signal)
                .map_err(|error| format!("{pid} was not signalled: {error}"))
        }

        fn was_left(&self, environ: &[u8]) -> bool {
            let value = |name: &str| {
                let mut entries = environ.split(|byte| *byte == 0);
                let named = entries.find_map(|entry| {
                    let value = entry.strip_prefix(name.as_bytes())?;
                    value.strip_prefix(b"=")
                });
                named.map(|value| Path::new(OsStr::from_bytes(value)))
            };
            let started_there = (HOMES.iter()).any(|name| value(name) == Some(self.folder));
            let command = value(ENV).and_then(|asks| self.command_beside_the_asker(asks));
            started_there && command.is_some_and(|id| !self.still_run.contains(&id))
        }

        fn command_beside_the_asker(&self, asks: &Path) -> Option<u64> {
            let kept = asks.parent()?;
            let is_beside = kept.parent() == self.asker_kept_in.parent();
            let id = kept.file_name()?.to_str()?.parse().ok();
            id.filter(|_| is_beside)
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod here {
    use std::collections::BTreeSet;
    use std::path::Path;

    use serde_json::Value;

    use super::End;

    pub(super) fn answer(
        _: Option<&End>,
        _: &Path,
        _: &Path,
        _: &BTreeSet<u64>,
    ) -> Result<Value, String> {
        Err("a halo finds what an earlier command left running on Linux alone".to_owned())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::path::PathBuf;
    use std::process::{Child, Command};

    use super::super::{ENV, FOLDER};
    use super::here::Finder;
    use super::*;

    fn started(home: &Path, kept: &Path) -> Child {
        let mut command = Command::new("sleep");
        command.arg("600").env("HOME", home).env_remove("TMPDIR");
        command.env(ENV, kept.join(FOLDER)).spawn().unwrap()
    }

    fn pids(finder: &Finder<'_>) -> Vec<u32> {
        let left = finder.all().unwrap();
        assert!(left.iter().all(|left| left.command == "sleep 600"));
        left.into_iter().map(|left| left.pid).collect()
    }

    #[test]
    fn what_an_ended_command_of_the_env_left_is_listed_and_ended_and_nothing_else_is() {
        let root = tempfile::tempdir().unwrap();
        let (home, anothers) = (root.path().join("21"), root.path().join("66"));
        let kept = |slot: &str, id: &str| -> PathBuf { root.path().join(slot).join(id) };
        let running = BTreeSet::from([2, 3]);
        let finder = Finder {
            folder: &home,
            asker_kept_in: &kept("kept", "3"),
            still_run: &running,
        };
        let mut left = started(&home, &kept("kept", "1"));
        let mut others = [
            started(&home, &kept("kept", "2")),
            started(&anothers, &kept("kept", "1")),
            started(&home, &kept("elsewhere", "1")),
        ];
        assert_eq!(pids(&finder), [left.id()]);
        for other in &others {
            assert!(finder.signal(other.id(), true).is_err());
        }
        finder.signal(left.id(), false).unwrap();
        assert_eq!(left.wait().unwrap().signal(), Some(15));
        assert!(pids(&finder).is_empty());
        assert!(finder.signal(left.id(), true).is_err());
        for other in &mut others {
            other.kill().unwrap();
            other.wait().unwrap();
        }
    }
}
