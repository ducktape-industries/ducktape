//! Whether this computer runs confined work, read once as its halo starts: Linux, bwrap that gives
//! a run its own /proc, git with git-remote-duck to clone inputs, and the runs cgroup while it evicts.
use std::path::Path;

use super::backend;
use super::cgroup::Eviction;
use super::wrap;

pub struct Found {
    pub bwrap: Option<Result<(), String>>,
    pub git: bool,
    pub remote: bool,
}

pub async fn checked(evicts: bool) -> Eviction {
    let eviction = Eviction::opened(evicts);
    if !cfg!(target_os = "linux") {
        return eviction;
    }
    let bwrap = match backend::on_path("bwrap") {
        Some(bwrap) => Some(mounts_proc(&bwrap).await),
        None => None,
    };
    let found = Found {
        bwrap,
        git: backend::on_path("git").is_some(),
        remote: backend::clones(),
    };
    verdict(found, eviction)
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
    match found.bwrap {
        None => missing.push("bwrap is not on this computer's PATH".to_owned()),
        Some(Err(why)) => missing.push(format!("bwrap gives a run no /proc of its own: {why}")),
        Some(Ok(())) => {}
    }
    if !found.git {
        missing.push("git is not on this computer's PATH".to_owned());
    }
    if !found.remote {
        missing.push("git-remote-duck is not on this computer's PATH".to_owned());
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
            bwrap: Some(Ok(())),
            git: true,
            remote: true,
        }
    }

    #[test]
    fn a_computer_missing_anything_a_run_needs_runs_none_and_names_each_missing() {
        assert!(matches!(verdict(ready(), Eviction::Off), Eviction::Off));
        let lacking = Found {
            bwrap: None,
            git: false,
            remote: false,
        };
        let refused = verdict(lacking, Eviction::Refused("no PSI here".to_owned()));
        let why = refused.refused().unwrap();
        for named in [
            "bwrap is not",
            "git is not",
            "git-remote-duck is not",
            "no PSI here",
        ] {
            assert!(why.contains(named), "{why}");
        }
        let unmounted = Found {
            bwrap: Some(Err("Can't mount proc on /newroot/proc".to_owned())),
            ..ready()
        };
        let refused = verdict(unmounted, Eviction::Off);
        let why = refused.refused().unwrap();
        assert!(why.contains("no /proc of its own"), "{why}");
        assert!(why.contains("Can't mount proc"), "{why}");
    }
}
