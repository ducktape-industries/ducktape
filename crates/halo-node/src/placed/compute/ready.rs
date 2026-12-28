//! Whether this computer runs confined work, read once as its halo starts: on Linux a
//! kernel whose Landlock and seccomp confine a run, bwrap that gives a run its own /proc and the
//! halo a cgroup apart from its runs', on macOS Seatbelt and any Xcode it finds; on both the folders its operator opens to every run.
use std::path::{Path, PathBuf};
use std::process::Output;

use super::{System, backend, wrap};

pub struct Found {
    pub kernel: Result<(), String>,
    pub confiner: Result<Option<PathBuf>, String>,
    pub xcode: Option<Xcode>,
    pub opened: Vec<PathBuf>,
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
        opened: Vec<PathBuf>,
    },
    /// It confines a shell to a folder, and not a run of its own.
    Refused(String),
    /// It confines nothing.
    Unconfining(String),
}

impl Readiness {
    pub fn refused(&self) -> Option<&str> {
        match self {
            Readiness::Ready { .. } => None,
            Readiness::Refused(why) | Readiness::Unconfining(why) => Some(why),
        }
    }

    pub fn unconfining(&self) -> Option<&str> {
        match self {
            Readiness::Ready { .. } | Readiness::Refused(_) => None,
            Readiness::Unconfining(why) => Some(why),
        }
    }
}

const UNCONFINED: &str = "confined runs need Linux or macOS, where each run's folder is private and \
                          its keeper can stop its process group";

const NO_BUBBLEWRAP: &str = "bubblewrap is not installed: install the package bubblewrap";

pub async fn checked(opened: Vec<PathBuf>) -> Readiness {
    let (confiner, xcode) = match System::THIS {
        System::Linux => (bubblewrap().await, None),
        System::Mac => (Ok(None), xcode().await),
        System::Other => return Readiness::Unconfining(UNCONFINED.to_owned()),
    };
    let kernel = sandbox::backend()
        .map(drop)
        .map_err(|refused| refused.to_string());
    let found = Found {
        kernel,
        confiner,
        xcode,
        opened,
    };
    verdict(found)
}

async fn bubblewrap() -> Result<Option<PathBuf>, String> {
    let bwrap = backend::on_path("bwrap").ok_or(NO_BUBBLEWRAP)?;
    mounts_proc(&bwrap)
        .await
        .map_err(|why| format!("bwrap gives a run no /proc of its own: {why}"))?;
    super::cgroup::keepers_here().await.map(Some)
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
    match ran.status.success() {
        true => Ok(()),
        false => Err(last_said(&ran)),
    }
}

pub(super) fn last_said(ran: &Output) -> String {
    let said = String::from_utf8_lossy(&ran.stderr);
    let line = said.lines().rev().find(|line| !line.trim().is_empty());
    line.map_or_else(|| ran.status.to_string(), str::to_owned)
}

pub fn verdict(found: Found) -> Readiness {
    let Found {
        kernel,
        confiner,
        xcode,
        opened,
    } = found;
    match (kernel, confiner) {
        (Ok(()), Ok(runs)) => Readiness::Ready {
            xcode,
            runs,
            opened,
        },
        (Ok(()), Err(why)) => Readiness::Refused(why),
        (Err(why), _) => Readiness::Unconfining(why),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Found {
        Found {
            kernel: Ok(()),
            confiner: Ok(None),
            xcode: None,
            opened: Vec::new(),
        }
    }

    #[test]
    fn a_computer_missing_its_confiner_runs_none_and_names_why() {
        let Readiness::Ready { xcode, runs, .. } = verdict(ready()) else {
            panic!("a computer holding all a run needs is ready");
        };
        assert_eq!((xcode, runs), (None, None));
        let split = Found {
            confiner: Ok(Some(PathBuf::from("/c/keepers"))),
            ..ready()
        };
        let Readiness::Ready { runs, .. } = verdict(split) else {
            panic!("a computer whose halo split its cgroup is ready");
        };
        assert_eq!(runs, Some(PathBuf::from("/c/keepers")));
        let lacking = Found {
            confiner: Err(NO_BUBBLEWRAP.to_owned()),
            ..ready()
        };
        let refused = verdict(lacking);
        let why = refused.refused().unwrap();
        assert!(why.contains("install the package bubblewrap"), "{why}");
        assert_eq!(refused.unconfining(), None, "a shell needs no bubblewrap");
        let unconfined = Found {
            kernel: Err("this macOS offers no /usr/bin/sandbox-exec".to_owned()),
            ..ready()
        };
        let refused = verdict(unconfined);
        let why = refused.refused().unwrap();
        assert!(why.contains("sandbox-exec"), "{why}");
        let old_kernel = Found {
            kernel: Err(sandbox::Refused::BelowFloor { found: 4 }.to_string()),
            ..ready()
        };
        let refused = verdict(old_kernel);
        let why = refused.refused().unwrap();
        assert!(why.contains("Linux 6.12"), "{why}");
        assert_eq!(refused.unconfining(), Some(why));
    }

    #[test]
    fn a_ready_computer_hands_its_runs_the_folders_its_operator_opens() {
        let Readiness::Ready { opened, .. } = verdict(ready()) else {
            panic!("a computer holding all a run needs is ready");
        };
        assert_eq!(opened, Vec::<PathBuf>::new());
        let folder = PathBuf::from("/private/var/folders/ab/cdef");
        let shared = Found {
            opened: vec![folder.clone()],
            ..ready()
        };
        let Readiness::Ready { opened, .. } = verdict(shared) else {
            panic!("a computer whose operator opens a folder is ready");
        };
        assert_eq!(opened, [folder]);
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
