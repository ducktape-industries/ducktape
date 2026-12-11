//! Whether this computer runs confined work, read once as its halo starts: on Linux bwrap that
//! gives a run its own /proc and the halo a cgroup apart from its runs', on macOS Seatbelt, its
//! Xcode and whether the helper gives another account's run a user of its own; on both git.
use std::path::{Path, PathBuf};

use super::{System, backend, wrap};

pub struct Found {
    pub confiner: Result<Option<PathBuf>, String>,
    pub git: bool,
    pub xcode: Option<Xcode>,
    pub users: Result<(), String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xcode {
    pub developer: PathBuf,
    pub sdk: PathBuf,
    pub bin: PathBuf,
}

pub enum Readiness {
    Ready {
        xcode: Option<Xcode>,
        runs: Option<PathBuf>,
        users: Result<(), String>,
    },
    Refused(String),
}

impl Readiness {
    pub fn refused(&self) -> Option<&str> {
        match self {
            Readiness::Ready { .. } => None,
            Readiness::Refused(why) => Some(why),
        }
    }
}

const UNCONFINED: &str = "confined runs need Linux or macOS, where each run's folder is private and \
                          its process group dies with the halo";

pub async fn checked() -> Readiness {
    let (confiner, xcode, users) = match System::THIS {
        System::Linux => (bubblewrap().await, None, Ok(())),
        System::Mac => (seatbelt().map(|()| None), xcode().await, own_users().await),
        System::Other => return Readiness::Refused(UNCONFINED.to_owned()),
    };
    let found = Found {
        confiner,
        git: backend::on_path("git").is_some(),
        xcode,
        users,
    };
    verdict(found)
}

async fn bubblewrap() -> Result<Option<PathBuf>, String> {
    let bwrap = backend::on_path("bwrap").ok_or("bwrap is not on this computer's PATH")?;
    mounts_proc(&bwrap)
        .await
        .map_err(|why| format!("bwrap gives a run no /proc of its own: {why}"))?;
    super::cgroup::split_here().map(Some)
}

fn seatbelt() -> Result<(), String> {
    sandbox::backend()
        .map(|_| ())
        .map_err(|refused| refused.to_string())
}

async fn own_users() -> Result<(), String> {
    let helper = super::group::RUN_AS;
    let allowed = answered("sudo", &["-n", "-l", helper]).await;
    allowed.map(|_| ()).map_err(|why| {
        format!(
            "this Mac gives no run a user of its own: {why}; {helper} is a root-owned copy of \
             halo that sudoers lets this user run"
        )
    })
}

async fn xcode() -> Option<Xcode> {
    let (developer, sdk, clang) = tokio::join!(
        answered("xcode-select", &["-p"]),
        answered("xcrun", &["--sdk", "macosx", "--show-sdk-path"]),
        answered("xcrun", &["--find", "clang"]),
    );
    match xcode_of(developer, sdk, clang) {
        Ok(xcode) => Some(xcode),
        Err(why) => {
            tracing::info!(
                target: super::TARGET,
                event = "xcode_unfound",
                %why,
                "runs find Xcode's tools themselves"
            );
            None
        }
    }
}

async fn answered(program: &str, args: &[&str]) -> Result<String, String> {
    let asked = format!("{program} {}", args.join(" "));
    let ran = tokio::process::Command::new(program)
        .args(args)
        .output()
        .await
        .map_err(|error| format!("{asked} does not start: {error}"))?;
    if !ran.status.success() {
        return Err(format!("{asked} ended {}", ran.status));
    }
    String::from_utf8(ran.stdout).map_err(|_| format!("{asked} answered no text"))
}

pub fn xcode_of(
    developer: Result<String, String>,
    sdk: Result<String, String>,
    clang: Result<String, String>,
) -> Result<Xcode, String> {
    let clang = absolute(clang?)?;
    let bin = clang.parent().map(Path::to_path_buf);
    Ok(Xcode {
        developer: absolute(developer?)?,
        sdk: absolute(sdk?)?,
        bin: bin.ok_or_else(|| format!("{} lies in no folder", clang.display()))?,
    })
}

fn absolute(said: String) -> Result<PathBuf, String> {
    let path = PathBuf::from(said.trim());
    match path.is_absolute() {
        true => Ok(path),
        false => Err(format!("{said:?} is no absolute path")),
    }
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

pub fn verdict(found: Found) -> Readiness {
    let Found {
        confiner,
        git,
        xcode,
        users,
    } = found;
    let mut missing = Vec::new();
    let runs = confiner.unwrap_or_else(|why| {
        missing.push(why);
        None
    });
    if !git {
        missing.push("git is not on this computer's PATH".to_owned());
    }
    match missing.is_empty() {
        true => Readiness::Ready { xcode, runs, users },
        false => Readiness::Refused(missing.join("; ")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Found {
        Found {
            confiner: Ok(None),
            git: true,
            xcode: None,
            users: Ok(()),
        }
    }

    #[test]
    fn a_computer_missing_anything_a_run_needs_runs_none_and_names_each_missing() {
        let Readiness::Ready { xcode, runs, users } = verdict(ready()) else {
            panic!("a computer holding all a run needs is ready");
        };
        assert_eq!((xcode, runs, users), (None, None, Ok(())));
        let split = Found {
            confiner: Ok(Some(PathBuf::from("/c/runs/cgroup.procs"))),
            ..ready()
        };
        let Readiness::Ready { runs, .. } = verdict(split) else {
            panic!("a computer whose halo split its cgroup is ready");
        };
        assert_eq!(runs, Some(PathBuf::from("/c/runs/cgroup.procs")));
        let lacking = Found {
            confiner: Err("bwrap is not on this computer's PATH".to_owned()),
            git: false,
            ..ready()
        };
        let refused = verdict(lacking);
        let why = refused.refused().unwrap();
        for named in ["bwrap is not", "git is not"] {
            assert!(why.contains(named), "{why}");
        }
        let unconfined = Found {
            confiner: Err("this macOS offers no /usr/bin/sandbox-exec".to_owned()),
            ..ready()
        };
        let refused = verdict(unconfined);
        let why = refused.refused().unwrap();
        assert!(why.contains("sandbox-exec"), "{why}");
    }

    #[test]
    fn a_mac_without_the_helper_still_runs_confined_work_and_carries_why_to_each_run() {
        let unlent = Found {
            users: Err("sudo -n -l ended exit status: 1".to_owned()),
            ..ready()
        };
        let ready = verdict(unlent);
        assert!(ready.refused().is_none());
        assert!(matches!(ready, Readiness::Ready { users: Err(why), .. } if why.contains("sudo")));
    }

    #[test]
    fn the_xcode_a_mac_found_is_its_developer_folder_its_sdk_and_the_folder_clang_lies_in() {
        let said = |text: &str| Ok(format!("{text}\n"));
        let developer = "/Applications/Xcode.app/Contents/Developer";
        let sdk = format!("{developer}/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk");
        let bin = format!("{developer}/Toolchains/XcodeDefault.xctoolchain/usr/bin");
        let found = xcode_of(said(developer), said(&sdk), said(&format!("{bin}/clang")));
        let xcode = Xcode {
            developer: developer.into(),
            sdk: sdk.clone().into(),
            bin: bin.clone().into(),
        };
        assert_eq!(found, Ok(xcode.clone()));
        let mac = Found {
            xcode: Some(xcode.clone()),
            ..ready()
        };
        let Readiness::Ready { xcode: kept, .. } = verdict(mac) else {
            panic!("a mac that found its xcode is ready");
        };
        assert_eq!(kept, Some(xcode));
        let unselected = Err("xcode-select -p ended exit status: 2".to_owned());
        let why = xcode_of(unselected, said(&sdk), said(&bin)).unwrap_err();
        assert!(why.contains("xcode-select"), "{why}");
        let why = xcode_of(said(""), said(&sdk), said(&bin)).unwrap_err();
        assert!(why.contains("no absolute path"), "{why}");
    }
}
