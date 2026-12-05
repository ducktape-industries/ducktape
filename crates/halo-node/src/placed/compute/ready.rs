//! Whether this computer runs confined work, read once as its halo starts: on Linux bwrap that
//! gives a run its own /proc and the runs cgroup while it evicts, on macOS Seatbelt's sandbox-exec,
//! and on both git to clone inputs (the node is its own git-remote-duck).
use std::path::Path;

use super::cgroup::Eviction;
use super::{System, backend, wrap};

pub struct Found {
    pub confiner: Result<(), String>,
    pub git: bool,
}

pub async fn checked(evicts: bool) -> Eviction {
    let eviction = Eviction::opened(evicts);
    let confiner = match System::THIS {
        System::Linux => bubblewrap().await,
        System::Mac => seatbelt(),
        System::Other => return eviction,
    };
    let found = Found {
        confiner,
        git: backend::on_path("git").is_some(),
    };
    verdict(found, eviction)
}

async fn bubblewrap() -> Result<(), String> {
    let bwrap = backend::on_path("bwrap").ok_or("bwrap is not on this computer's PATH")?;
    mounts_proc(&bwrap)
        .await
        .map_err(|why| format!("bwrap gives a run no /proc of its own: {why}"))
}

fn seatbelt() -> Result<(), String> {
    sandbox::backend()
        .map(|_| ())
        .map_err(|refused| refused.to_string())
}

async fn mounts_proc(bwrap: &Path) -> Result<(), String> {
    let mut probe = tokio::process::Command::from(wrap::proc_probe(bwrap));
    let ran = probe.output().await.map_err(|error| error.to_string())?;
    if ran.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&ran.stderr);
    let line = said.lines().rev().find(|line| !line.trim().is_empty());
    Err(line.map_or_else(|| ran.status.to_string(), str::to_owned))
}

pub fn verdict(found: Found, eviction: Eviction) -> Eviction {
    let mut missing = Vec::new();
    if let Err(why) = found.confiner {
        missing.push(why);
    }
    if !found.git {
        missing.push("git is not on this computer's PATH".to_owned());
    }
    if let Some(why) = eviction.refused() {
        missing.push(why.to_owned());
    }
    match missing.is_empty() {
        true => eviction,
        false => Eviction::Refused(missing.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Found {
        Found {
            confiner: Ok(()),
            git: true,
        }
    }

    #[test]
    fn a_computer_missing_anything_a_run_needs_runs_none_and_names_each_missing() {
        assert!(matches!(verdict(ready(), Eviction::Off), Eviction::Off));
        let lacking = Found {
            confiner: Err("bwrap is not on this computer's PATH".to_owned()),
            git: false,
        };
        let refused = verdict(lacking, Eviction::Refused("no PSI here".to_owned()));
        let why = refused.refused().unwrap();
        for named in ["bwrap is not", "git is not", "no PSI here"] {
            assert!(why.contains(named), "{why}");
        }
        let unconfined = Found {
            confiner: Err("this macOS offers no /usr/bin/sandbox-exec".to_owned()),
            ..ready()
        };
        let refused = verdict(unconfined, Eviction::Off);
        let why = refused.refused().unwrap();
        assert!(why.contains("sandbox-exec"), "{why}");
    }
}
