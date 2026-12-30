//! Whether this computer runs confined work, read once as its halo starts: on Linux a kernel whose Landlock and
//! seccomp confine a run, bwrap that gives it its own /proc, where Landlock has no scopes pasta that gives it its own
//! network, and a cgroup apart from the halo's; on macOS Seatbelt and any Xcode; on both the folders its operator opens.
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use node_home::names::COMMAND_CHECK;

use super::{System, backend, wrap};

pub struct Found {
    pub kernel: sandbox::Backend,
    pub confiner: Result<Option<PathBuf>, String>,
    pub xcode: Option<Xcode>,
    pub opened: Vec<PathBuf>,
    pub led_beyond: Result<(), String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xcode {
    pub developer: PathBuf,
    pub sdk: PathBuf,
    pub bin: PathBuf,
}

/// What a computer confines, or why it does not: a run in namespaces of its own, and a shell among
/// the computer's other processes, which asks more of the kernel.
pub struct Readiness {
    pub runs: Result<Ready, String>,
    pub shells: Result<(), String>,
}

/// What a computer that confines runs has for each.
#[derive(Clone, Debug, Default)]
pub struct Ready {
    pub xcode: Option<Xcode>,
    /// The cgroup of all this halo starts, which each keeper enters in a leaf of its own.
    pub keepers: Option<PathBuf>,
    pub opened: Vec<PathBuf>,
    /// Why no network here leads past this computer alone, as an approved command's does on Linux.
    pub unled: Option<String>,
}

impl Readiness {
    fn of_none(why: String) -> Readiness {
        Readiness {
            runs: Err(why.clone()),
            shells: Err(why),
        }
    }

    pub fn runs_none(&self) -> Option<&str> {
        self.runs.as_ref().err().map(String::as_str)
    }

    pub fn confines_no_shell(&self) -> Option<&str> {
        self.shells.as_ref().err().map(String::as_str)
    }

    /// An approved command is confined as a run is and as a shell is, in a network that leads past its
    /// computer alone.
    pub fn starts_none_approved(&self) -> Option<&str> {
        let unled = (self.runs.as_ref().ok()).and_then(|ready| ready.unled.as_deref());
        (self.runs_none()).or(self.confines_no_shell()).or(unled)
    }
}

const UNCONFINED: &str = "confined runs need Linux or macOS, where each run's folder is private and \
                          its keeper can stop its process group";

const NO_BUBBLEWRAP: &str = "bubblewrap is not installed: install the package bubblewrap";

const NO_PASTA: &str = "pasta is not installed: install the package passt, which gives each run a \
                        network of its own, as a command its owner approved needs, and every run \
                        on a kernel older than Linux 6.12";

const NAMESPACES_BY_PROFILE: &str = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";

/// `halo` names this halo beside any other of its process.
pub async fn checked(opened: Vec<PathBuf>, home: &Path, halo: &str) -> Readiness {
    let kernel = match System::THIS {
        System::Linux | System::Mac => sandbox::backend().map_err(|refused| refused.to_string()),
        System::Other => Err(UNCONFINED.to_owned()),
    };
    let kernel = match kernel {
        Ok(kernel) => kernel,
        Err(why) => return Readiness::of_none(why),
    };
    let (confiner, led_beyond, xcode) = match System::THIS {
        System::Linux => {
            let bwrap = bubblewrap().await;
            let networked = networked(&bwrap).await;
            let led = match &networked {
                Ok(()) => led_beyond(&bwrap, home).await,
                Err(why) => Err(why.clone()),
            };
            let confiner = entered(kernel, bwrap, &networked, halo).await;
            (confiner, led, None)
        }
        System::Mac | System::Other => (Ok(None), Ok(()), xcode().await),
    };
    let found = Found {
        kernel,
        confiner,
        xcode,
        opened,
        led_beyond,
    };
    verdict(found)
}

async fn bubblewrap() -> Result<PathBuf, String> {
    let bwrap = backend::on_path("bwrap").ok_or(NO_BUBBLEWRAP)?;
    started(&bwrap, wrap::proc_probe(&bwrap))
        .await
        .map_err(|why| format!("bwrap gives a run no /proc of its own: {why}"))?;
    Ok(bwrap)
}

async fn networked(bwrap: &Result<PathBuf, String>) -> Result<(), String> {
    let bwrap = bwrap.as_ref().map_err(String::clone)?;
    let pasta = backend::on_path("pasta").ok_or(NO_PASTA)?;
    started(&pasta, wrap::net_probe(&pasta, None, bwrap))
        .await
        .map_err(|why| format!("pasta gives a run no network of its own: {why}"))
}

/// Tries it with the halo's own program in its home, from where an approved command starts it too: a
/// profile that lets pasta start what the system installed may not let it start that.
async fn led_beyond(bwrap: &Result<PathBuf, String>, home: &Path) -> Result<(), String> {
    let bwrap = bwrap.as_ref().map_err(String::clone)?;
    let pasta = backend::on_path("pasta").ok_or(NO_PASTA)?;
    let at = home.join(COMMAND_CHECK);
    let folder = at.clone();
    let image = backend::blocking(move || super::keep::image_shown(&folder)).await?;
    let led = ran(wrap::net_probe(&pasta, Some(&image.program), bwrap)).await;
    if let Err(error) = std::fs::remove_dir_all(&at) {
        tracing::info!(target: super::TARGET, event = "command_check_left", %error, "the program tried for approved commands was not removed");
    }
    led.map_err(|why| {
        format!(
            "no network here leads past this computer alone, as an approved command needs: {why}"
        )
    })
}

async fn entered(
    kernel: sandbox::Backend,
    bwrap: Result<PathBuf, String>,
    networked: &Result<(), String>,
    halo: &str,
) -> Result<Option<PathBuf>, String> {
    bwrap?;
    if kernel.scoped().is_err() {
        networked.clone()?;
    }
    super::cgroup::group_here(halo).await.map(Some)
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

async fn started(program: &Path, probe: std::process::Command) -> Result<(), String> {
    ran(probe).await.map_err(|why| {
        let by_profile = std::fs::read_to_string(NAMESPACES_BY_PROFILE).unwrap_or_default();
        unprofiled(program, why, &by_profile)
    })
}

/// Ends the probe's process group before it reads what the probe said: a pasta that fails leaves a child
/// that holds its stderr for good.
async fn ran(mut probe: std::process::Command) -> Result<(), String> {
    super::group::own_group(&mut probe);
    let mut probe = tokio::process::Command::from(probe);
    probe.stdin(Stdio::null()).stdout(Stdio::null());
    let spawned = probe.stderr(Stdio::piped()).spawn();
    let mut probed = spawned.map_err(|error| error.to_string())?;
    let group = probed.id();
    probed.wait().await.map_err(|error| error.to_string())?;
    if let Some(group) = group {
        let _ = super::group::kill_group(group);
    }
    let ran = probed.wait_with_output().await;
    let ran = ran.map_err(|error| error.to_string())?;
    match ran.status.success() {
        true => Ok(()),
        false => Err(last_said(&ran)),
    }
}

/// Names the program as the file it is, which a profile attaches to whatever link led there.
fn unprofiled(program: &Path, why: String, by_profile: &str) -> String {
    if by_profile.trim() != "1" {
        return why;
    }
    let file = std::fs::canonicalize(program).unwrap_or_else(|_| program.to_path_buf());
    format!(
        "{why}. AppArmor here lets a program make namespaces only under a profile that allows it userns, \
         so give {} one",
        file.display()
    )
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
        led_beyond,
    } = found;
    Readiness {
        runs: confiner.map(|keepers| Ready {
            xcode,
            keepers,
            opened,
            unled: led_beyond.err(),
        }),
        shells: kernel.scoped().map_err(|refused| refused.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Found {
        Found {
            kernel: sandbox::Backend::Landlock {
                abi: sandbox::SCOPES_FROM,
            },
            confiner: Ok(None),
            xcode: None,
            opened: Vec::new(),
            led_beyond: Ok(()),
        }
    }

    #[test]
    fn a_computer_missing_its_confiner_runs_none_and_names_why() {
        let split = Found {
            confiner: Ok(Some(PathBuf::from("/c/keepers"))),
            ..ready()
        };
        let Ready { xcode, keepers, .. } = verdict(split).runs.unwrap();
        assert_eq!((xcode, keepers), (None, Some("/c/keepers".into())));
        let lacking = Found {
            confiner: Err(NO_BUBBLEWRAP.to_owned()),
            ..ready()
        };
        let refused = verdict(lacking);
        assert_eq!(refused.runs_none(), Some(NO_BUBBLEWRAP));
        assert_eq!(
            refused.confines_no_shell(),
            None,
            "a shell needs no bubblewrap"
        );
        let below = sandbox::Refused::BelowFloor { found: 3 }.to_string();
        let refused = Readiness::of_none(below.clone());
        assert_eq!(refused.runs_none(), Some(below.as_str()));
        assert_eq!(refused.confines_no_shell(), Some(below.as_str()));
    }

    #[test]
    fn a_kernel_without_scopes_confines_the_runs_its_namespaces_keep_apart_and_no_shell() {
        let on = |confiner| {
            verdict(Found {
                kernel: sandbox::Backend::Landlock {
                    abi: sandbox::FLOOR,
                },
                confiner,
                ..ready()
            })
        };
        let confining = on(Ok(None));
        assert_eq!(confining.runs_none(), None);
        let why = confining.confines_no_shell().unwrap();
        assert!(why.contains("Linux 6.12"), "{why}");
        let lacking = on(Err(NO_PASTA.to_owned()));
        assert_eq!(lacking.runs_none(), Some(NO_PASTA));
        assert_eq!(lacking.confines_no_shell(), Some(why));
    }

    #[test]
    fn an_approved_command_needs_what_a_run_needs_and_a_shell_and_a_network_led_beyond() {
        assert_eq!(verdict(ready()).starts_none_approved(), None);
        let unstarted = "pasta may not start the halo's own program";
        let unled = verdict(Found {
            led_beyond: Err(unstarted.to_owned()),
            ..ready()
        });
        assert_eq!(unled.runs_none(), None);
        assert_eq!(unled.starts_none_approved(), Some(unstarted));
        let unscoped = verdict(Found {
            kernel: sandbox::Backend::Landlock {
                abi: sandbox::FLOOR,
            },
            ..ready()
        });
        assert_eq!(
            unscoped.starts_none_approved(),
            unscoped.confines_no_shell()
        );
        assert!(unscoped.starts_none_approved().is_some());
        let unconfined = verdict(Found {
            confiner: Err(NO_BUBBLEWRAP.to_owned()),
            ..ready()
        });
        assert_eq!(unconfined.starts_none_approved(), Some(NO_BUBBLEWRAP));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_probe_that_fails_and_leaves_a_child_is_refused_with_what_it_said() {
        let mut probe = std::process::Command::new("sh");
        probe.args(["-c", "sleep 86400 & echo 'no tap device' >&2; exit 1"]);
        let why = started(Path::new("sh"), probe).await.unwrap_err();
        assert!(why.starts_with("no tap device"), "{why}");
    }

    #[test]
    fn a_program_apparmor_keeps_from_namespaces_is_named_only_where_it_does() {
        let bwrap = Path::new("/none/bwrap");
        let why = "bwrap: setting up uid map: Permission denied";
        let told = |by_profile| unprofiled(bwrap, why.to_owned(), by_profile);
        assert!(told("1\n").contains("userns, so give /none/bwrap one"));
        assert!(told("1\n").starts_with(why));
        assert_eq!(told("0\n"), why);
        assert_eq!(told(""), why);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_reached_through_a_link_is_named_as_the_file_a_profile_attaches_to() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().canonicalize().unwrap().join("bwrap");
        std::fs::write(&file, b"").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let said = unprofiled(&link, "refused".to_owned(), "1");
        assert!(
            said.ends_with(&format!("so give {} one", file.display())),
            "{said}"
        );
    }

    #[test]
    fn a_ready_computer_hands_its_runs_the_folders_its_operator_opens() {
        assert_eq!(verdict(ready()).runs.unwrap().opened, Vec::<PathBuf>::new());
        let folder = PathBuf::from("/private/var/folders/ab/cdef");
        let shared = Found {
            opened: vec![folder.clone()],
            ..ready()
        };
        assert_eq!(verdict(shared).runs.unwrap().opened, [folder]);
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
            kernel: sandbox::Backend::Seatbelt,
            xcode: Some(xcode.clone()),
            ..ready()
        };
        assert_eq!(verdict(mac).runs.unwrap().xcode, Some(xcode));
        let unselected = Err("xcode-select -p ended exit status: 2".to_owned());
        let why = xcode_of(unselected, said(&sdk), said(&bin)).unwrap_err();
        assert!(why.contains("xcode-select"), "{why}");
        let why = xcode_of(said(""), said(&sdk), said(&bin)).unwrap_err();
        assert!(why.contains("no absolute path"), "{why}");
    }
}
