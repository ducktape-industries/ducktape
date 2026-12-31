//! An env: a persistent command's folder under its placement's (the placement's own when unconfined),
//! the paths opened to it, its background logs and how far it is confined: unconfined, to its folder,
//! or fully as a compute run; every confinement of a command, its keeper and the file child is built here.
#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use abi::role::halo::{Approved, Env, Isolation, Scope};
use abi::{Refusal, reason};
use sandbox::{Net, Pids, Rules};

use crate::attached::OwnApi;
use crate::attached::lent::Lent;
use crate::attached::way::{Network, Told, Way};

use super::approved::Found;
use super::asks::Asking;
use super::beyond::{self, Beyond};
use super::compute::keep::{self, Image, Within};
use super::compute::ready::{Readiness, Ready};
use super::compute::wrap::Leads;
use super::compute::{Sentence, System, Talk, backend, wrap};
use super::opening::{Opening, PlaceNow, Shown};
use super::process;

const KEPT_ENV: [&str; 2] = ["PATH", "LANG"];
const LOGS: &str = "within";
const READ_DEVICES: [&str; 2] = ["/dev/random", "/dev/urandom"];
const ENV_FILE: &str = "env";
const RESOLV: &str = "resolv.conf";
const CONFINE: &str = "confine";

#[derive(Debug)]
pub(crate) struct Located {
    placement: PathBuf,
    folder: PathBuf,
    logs: PathBuf,
    kept_as: Option<PathBuf>,
    /// None for a command its computer's owner approved, which its approval alone lets go on.
    shown: Option<Shown>,
    rules: Rules,
}

pub(crate) struct Made {
    located: Located,
    how: How,
}

enum How {
    Unconfined(Told),
    Folder(Told),
    Full(Box<Full>),
}

struct Full {
    rules: Rules,
    env: Vec<(String, OsString)>,
    told: Told,
    leads: Leads,
    wrapper: Wrapper,
}

#[derive(Debug)]
enum Wrapper {
    Bubblewrap {
        bwrap: PathBuf,
        pasta: Option<PathBuf>,
    },
    Seatbelt,
}

pub(crate) struct Keeper {
    pub(crate) keeper: std::process::Command,
    pub(crate) within: Option<Within>,
    pub(crate) argv: Vec<OsString>,
}

/// What a command is given as it starts: where its asks go, and the address it finds its node at.
#[derive(Clone, Copy, Default)]
pub(crate) struct Given<'a> {
    pub(crate) asking: Option<&'a Asking>,
    pub(crate) lent: Option<&'a Lent>,
}

struct Inside<'a> {
    rules: &'a Rules,
    leads: &'a Leads,
    folder: &'a Path,
    kept: &'a Path,
    env_file: &'a Path,
}

fn invalid(why: String) -> Refusal {
    Refusal::new(reason::INVALID_INPUT, why)
}

fn failed(why: String) -> Refusal {
    Refusal::new(reason::WRONG_STATE, why)
}

fn unconfinable(why: &str) -> Refusal {
    failed(format!("this computer confines no env fully: {why}"))
}

fn unopened(path: &Path, error: std::io::Error) -> Refusal {
    invalid(format!("{}: {error}", path.display()))
}

fn canonical(path: &Path) -> Result<PathBuf, Refusal> {
    fs::canonicalize(path).map_err(|error| unopened(path, error))
}

fn made_folder(path: &Path) -> Result<PathBuf, Refusal> {
    fs::create_dir_all(path).map_err(|error| unopened(path, error))?;
    canonical(path)
}

fn folder_of(root: &Path, folder: &str) -> Result<PathBuf, Refusal> {
    let asked = Path::new(folder);
    let named = asked
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let first = asked.components().next();
    let into_the_halos =
        matches!(first, Some(Component::Normal(name)) if process::is_the_halos(name));
    let plain = first.is_some() && named && !into_the_halos;
    if !plain {
        return Err(invalid(format!(
            "a confined env's folder is a plain path inside its placement's folder, not {folder:?}"
        )));
    }
    let found = made_folder(&root.join(asked))?;
    match found.starts_with(root) {
        true => Ok(found),
        false => Err(Refusal::new(
            reason::UNAUTHORIZED,
            format!("{folder} leads out of the placement's folder"),
        )),
    }
}

/// The folder of an env something was started in, none for the placement's own.
fn started_in(dir: &Path, env: &Env) -> Result<Option<PathBuf>, Refusal> {
    let is_placements_own = env.isolation == Isolation::Unconfined && env.scope.folder.is_empty();
    match is_placements_own {
        true => Ok(None),
        false => folder_of(&canonical(dir)?, &env.scope.folder).map(Some),
    }
}

/// Where a command asked for in `env` starts, and what of this computer `opening` lets it be shown.
pub(crate) fn located(
    dir: &Path,
    logs: &Path,
    env: &Env,
    opening: &Opening,
) -> Result<Located, Refusal> {
    let root = canonical(dir)?;
    let is_placements_own = env.scope.folder.is_empty();
    let is_unconfined = env.isolation == Isolation::Unconfined;
    let runs_as_the_owner = matches!(opening, Opening::Whole);
    if is_unconfined && !runs_as_the_owner {
        return Err(Refusal::new(
            reason::UNAUTHORIZED,
            "this computer's owner lets the program run no command as the owner, only ones confined to a folder of the program's own: name an env that confines it",
        ));
    }
    if is_placements_own {
        return match is_unconfined {
            true => Ok(Located {
                placement: root.clone(),
                folder: root,
                logs: logs.to_owned(),
                kept_as: None,
                shown: Some(Shown::unconfined()),
                rules: Rules::default(),
            }),
            false => Err(invalid(
                "a confined env's folder is a plain path inside its placement's folder, not the placement's own".into(),
            )),
        };
    }
    if !opening.names_an_env(Path::new(&env.scope.folder)) {
        return Err(invalid(format!(
            "an env's folder has one plain name where every command of the program is confined, and none the halo uses there itself, not {:?}",
            env.scope.folder
        )));
    }
    let folder = folder_of(&root, &env.scope.folder)?;
    let logs = made_folder(&logs.join(LOGS).join(&env.scope.folder))?;
    let mut read = opening.system();
    read.push(logs.clone());
    let mut write = sandbox::system().write;
    write.push(folder.clone());
    let mut shown = Vec::new();
    for asked in &env.scope.opened {
        let Some(found) = opening.opened(Path::new(&asked.path), asked.writable)? else {
            continue;
        };
        match asked.writable {
            true => write.extend(found.told),
            false => read.extend(found.told),
        }
        shown.push(found.leads_to);
    }
    let rules = Rules {
        read,
        write,
        net: Net::Host,
    };
    Ok(Located {
        placement: root,
        kept_as: Some(folder.clone()),
        folder,
        logs,
        shown: Some(match is_unconfined {
            true => Shown::unconfined(),
            false => Shown::in_an_env(shown),
        }),
        rules,
    })
}

pub(crate) async fn located_apart(
    place: &PlaceNow,
    logs: &Path,
    env: &Env,
) -> Result<Located, Refusal> {
    let (place, logs, env) = (place.clone(), logs.to_owned(), env.clone());
    apart(move || {
        let opening = place.now(|place| Opening::of(&place))?;
        located(&place.dir, &logs, &env, &opening)
    })
    .await
}

pub(crate) async fn started_in_apart(dir: &Path, env: &Env) -> Result<Option<PathBuf>, Refusal> {
    let (dir, env) = (dir.to_owned(), env.clone());
    apart(move || started_in(&dir, &env)).await
}

async fn apart<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|error| failed(error.to_string()))?
}

pub(crate) async fn made(
    located: Located,
    isolation: Isolation,
    ready: &Readiness,
    talk: &Talk,
) -> Result<Made, Refusal> {
    let how = match isolation {
        Isolation::Unconfined => How::Unconfined(told_here(talk).await),
        Isolation::Folder => How::Folder(told_here(talk).await),
        Isolation::Full { connect } => {
            How::Full(Box::new(full(&located, connect, ready, talk).await?))
        }
    };
    Ok(Made { located, how })
}

async fn told_here(talk: &Talk) -> Told {
    (talk.own_api.told_through_this_door(&talk.client, &talk.key)).await
}

/// The env a command its computer's owner approved runs in, taken whole from the approval: as fully
/// confined as an env is, in `folder`, with no way to its node, in a network that leads `beyond` its
/// computer where the system has such, and to `place` alone of what lies before.
pub(crate) fn approved(
    dir: &Path,
    approved: &Approved,
    place: Option<SocketAddrV4>,
    found: &Found,
    folder: PathBuf,
    beyond: &Beyond,
    ready: &Readiness,
) -> Result<Made, Refusal> {
    if let Some(why) = ready.starts_none_approved() {
        return Err(unconfinable(why));
    }
    let wrapper = wrapper(ready, backend::on_path("bwrap"), backend::on_path("pasta"))?;
    let shares_the_network = matches!(&wrapper, Wrapper::Bubblewrap { pasta: None, .. });
    if shares_the_network {
        return Err(unconfinable("pasta is not on this computer's PATH"));
    }
    if let Some(place) = place {
        led_to(place, &wrapper)?;
    }
    let here = (beyond.here())
        .map_err(|error| failed(format!("this computer's addresses are not read: {error}")))?;
    Ok(of_an_approval(
        canonical(dir)?,
        approved,
        place,
        found,
        folder,
        here,
        wrapper,
    ))
}

fn led_to(place: SocketAddrV4, wrapper: &Wrapper) -> Result<(), Refusal> {
    match wrapper {
        Wrapper::Bubblewrap { .. } => Ok(()),
        Wrapper::Seatbelt => Err(failed(format!(
            "this command may reach {place} alone, and macOS tells no address from another: it starts on a Linux computer"
        ))),
    }
}

fn of_an_approval(
    placement: PathBuf,
    approved: &Approved,
    place: Option<SocketAddrV4>,
    found: &Found,
    folder: PathBuf,
    here: Vec<Ipv4Addr>,
    wrapper: Wrapper,
) -> Made {
    let mut system = sandbox::system();
    system.read.push(found.file.clone());
    system.read.extend(found.parts.clone());
    system.write.push(folder.clone());
    system.write.push(sandbox::TERMINALS.into());
    let serves_itself = true;
    let ports = approved.connect.clone();
    let opened = (ports.iter().copied()).chain(place.map(|place| place.port()));
    let full = Full {
        rules: full_rules(&system, opened.collect(), serves_itself),
        env: kept_env(&folder),
        told: Told {
            way: Way::NOWHERE,
            network: None,
        },
        leads: Leads::beyond(here, ports, place),
        wrapper,
    };
    let located = Located {
        placement,
        logs: folder.clone(),
        folder,
        kept_as: None,
        shown: None,
        rules: system,
    };
    let how = How::Full(Box::new(full));
    Made { located, how }
}

/// How a command finds its node and names its network.
fn names(told: &Told, lent: Option<&Lent>) -> impl Iterator<Item = (String, OsString)> {
    let node = lent.and_then(|lent| told.way.url(lent));
    let node = node.map(|url| (backend::NODE, url));
    let network = (told.network.clone()).map(|link| (backend::NETWORK, link));
    let named = node.into_iter().chain(network);
    named.map(|(name, value)| (name.to_owned(), OsString::from(value)))
}

async fn full(
    located: &Located,
    mut connect: Vec<u16>,
    ready: &Readiness,
    talk: &Talk,
) -> Result<Full, Refusal> {
    let wrapper = wrapper(ready, backend::on_path("bwrap"), backend::on_path("pasta"))?;
    let network = talk.network().await.map_err(|why| {
        failed(format!(
            "a fully confined env reaches its node, which did not answer: {why}"
        ))
    })?;
    let way = way_opened(&talk.own_api, &network, &mut connect);
    Ok(Full {
        rules: full_rules(&located.rules, connect, false),
        env: kept_env(&located.folder),
        leads: Leads::AsItsComputer {
            loopback: way.loopback_port(),
        },
        told: Told {
            way,
            network: network.link().map(str::to_owned),
        },
        wrapper,
    })
}

fn wrapper(
    ready: &Readiness,
    bwrap: Option<PathBuf>,
    pasta: Option<PathBuf>,
) -> Result<Wrapper, Refusal> {
    let confining = ready.shells.as_ref().and(ready.runs.as_ref());
    let Ready { keepers, .. } = confining.map_err(|why| unconfinable(why))?;
    match System::THIS {
        System::Linux => {
            let bwrap =
                bwrap.ok_or_else(|| unconfinable("bwrap is not on this computer's PATH"))?;
            keepers
                .as_ref()
                .ok_or_else(|| unconfinable("the halo made no cgroup for its runs to enter"))?;
            Ok(Wrapper::Bubblewrap { bwrap, pasta })
        }
        System::Mac | System::Other => Ok(Wrapper::Seatbelt),
    }
}

fn way_opened(own: &OwnApi, network: &Network, connect: &mut Vec<u16>) -> Way {
    let beside = network.web_port_where_none_is_listed(connect);
    let reaching: Vec<u16> = connect.iter().copied().chain(beside).collect();
    let way = own.way(network, &reaching);
    connect.extend(way.loopback_port().or(beside));
    way
}

fn kept_env(folder: &Path) -> Vec<(String, OsString)> {
    let kept =
        (KEPT_ENV.iter()).filter_map(|name| Some(((*name).to_owned(), std::env::var_os(name)?)));
    let home = ["HOME", "TMPDIR"].map(|name| (name.to_owned(), folder.as_os_str().to_owned()));
    let (unread, yes) = backend::HOST_GIT_UNREAD;
    let git = (unread.to_owned(), OsString::from(yes));
    kept.chain(home).chain([git]).collect()
}

/// Whether it may `listen` on its computer's loopback counts on macOS alone: on Linux it listens on one
/// of its own.
fn full_rules(folder_rules: &Rules, connect: Vec<u16>, listen: bool) -> Rules {
    let devices = (READ_DEVICES.iter())
        .map(PathBuf::from)
        .filter(|device| device.exists());
    let mut read = folder_rules.read.clone();
    read.extend(devices);
    Rules {
        read,
        write: folder_rules.write.clone(),
        net: Net::Ports {
            connect,
            peers: Vec::new(),
            listen,
        },
    }
}

fn answerer(rules: &Rules, image: &Image) -> Rules {
    let mut rules = rules.clone();
    rules.read.push(image.read.clone());
    rules.net = Net::default();
    rules
}

pub(crate) fn file_child(
    dir: &Path,
    logs: &Path,
    scope: &Scope,
    opening: &Opening,
    image: &Image,
    verb: &str,
) -> Result<tokio::process::Command, Refusal> {
    let env = Env {
        scope: scope.clone(),
        isolation: Isolation::Folder,
    };
    let located = located(dir, logs, &env, opening)?;
    let rules = answerer(&located.rules, image);
    confined(&rules, &located.folder, &image.program, &[verb]).map(tokio::process::Command::from)
}

fn confined<A: AsRef<OsStr>>(
    rules: &Rules,
    folder: &Path,
    program: &Path,
    args: &[A],
) -> Result<Command, Refusal> {
    let confined = rules.confined(Pids::Shared);
    let made = confined.map(|confined| confined.command(program));
    let mut command = commanded(made.map_err(|why| why.to_string()), folder, args)?;
    command.process_group(0);
    Ok(command)
}

fn commanded<A: AsRef<OsStr>>(
    made: Result<std::process::Command, String>,
    folder: &Path,
    args: &[A],
) -> Result<std::process::Command, Refusal> {
    let mut command =
        made.map_err(|why| failed(format!("this computer confines no shell: {why}")))?;
    command.env_clear();
    for name in KEPT_ENV {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
        .env("HOME", folder)
        .env("TMPDIR", folder)
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null());
    Ok(command)
}

fn bubblewrapped(
    bwrap: &Path,
    pasta: Option<&Path>,
    placement: &Path,
    inside: &Inside<'_>,
    program: &str,
    args: &[String],
) -> Result<std::process::Command, String> {
    keep::image_kept(placement, inside.kept)?;
    let resolv = inside.kept.join(RESOLV);
    let net = match pasta {
        Some(pasta) => {
            let text = wrap::resolv().unwrap_or_else(|why| {
                wrap::unresolved(&format!("this env resolves no name: {why}"))
            });
            fs::write(&resolv, text).sentence()?;
            if let Leads::Beyond { .. } = inside.leads {
                beyond::made(inside.kept).sentence()?;
            }
            let owner = fs::metadata(inside.kept).sentence()?;
            Some(wrap::Net {
                pasta,
                leads: inside.leads,
                resolv: &resolv,
                uid: owner.uid(),
                gid: owner.gid(),
            })
        }
        None => None,
    };
    let mounts = wrap::Mounts {
        dir: inside.kept,
        tree: inside.folder,
        at: inside.folder,
        lines: &[],
        lent: &[],
        net,
    };
    let program = Path::new(program);
    wrap::wrapped(
        bwrap,
        inside.rules,
        &mounts,
        inside.folder,
        inside.env_file,
        program,
        args,
    )
}

fn seatbelted(
    image: &Path,
    inside: &Inside<'_>,
    program: &str,
    args: &[String],
) -> std::process::Command {
    let (connect, listen): (&[u16], bool) = match &inside.rules.net {
        Net::Ports {
            connect, listen, ..
        } => (connect, *listen),
        Net::Own | Net::Host => (&[], false),
    };
    let mut command = std::process::Command::new(image);
    command.arg(CONFINE);
    for path in &inside.rules.read {
        command.arg("--read").arg(path);
    }
    for path in &inside.rules.write {
        command.arg("--write").arg(path);
    }
    for port in connect {
        command.arg("--connect").arg(port.to_string());
    }
    if listen {
        command.arg("--listen");
    }
    command.arg("--mark").arg(keep::mark(inside.kept));
    command.arg("--env").arg(inside.env_file).arg("--");
    command.arg(program).args(args);
    command
}

fn argv_of(command: &std::process::Command) -> Vec<OsString> {
    let program = std::iter::once(command.get_program().to_owned());
    program
        .chain(command.get_args().map(OsStr::to_owned))
        .collect()
}

impl Located {
    pub(crate) fn kept_as(&self) -> Option<&Path> {
        self.kept_as.as_deref()
    }
}

impl Full {
    fn wrapped(
        &self,
        located: &Located,
        kept: &Path,
        image: &Path,
        given: &Given<'_>,
        argv: &[String],
    ) -> Result<Vec<OsString>, String> {
        let (program, args) = argv
            .split_first()
            .ok_or("a command names its program first")?;
        let mut rules = self.rules.clone();
        let mut env = self.env.clone();
        env.extend(names(&self.told, given.lent));
        if let Some(asking) = given.asking {
            let within = asking.opened(Within {
                read: rules.read,
                write: rules.write,
            });
            rules.read = within.read;
            rules.write = within.write;
            let told = asking.env();
            env.retain(|(name, _)| told.iter().all(|(said, _)| said != name));
            env.extend(told);
        }
        let env_file = kept.join(ENV_FILE);
        wrap::env_file(&env_file, &env)?;
        let inside = Inside {
            rules: &rules,
            leads: &self.leads,
            folder: &located.folder,
            kept,
            env_file: &env_file,
        };
        let command = match &self.wrapper {
            Wrapper::Bubblewrap { bwrap, pasta } => {
                let placement = &located.placement;
                bubblewrapped(bwrap, pasta.as_deref(), placement, &inside, program, args)?
            }
            Wrapper::Seatbelt => seatbelted(image, &inside, program, args),
        };
        Ok(argv_of(&command))
    }
}

fn told(told: &Told, lent: Option<&Lent>, mut command: Command) -> Command {
    command.envs(names(told, lent));
    command
}

impl Made {
    pub(crate) fn logs(&self) -> &Path {
        &self.located.logs
    }

    pub(crate) fn kept_as(&self) -> Option<&Path> {
        self.located.kept_as()
    }

    pub(crate) fn shown(&self) -> Option<&Shown> {
        self.located.shown.as_ref()
    }

    pub(crate) fn keeper(
        &self,
        image: &Path,
        kept: &Path,
        given: &Given<'_>,
        argv: &[String],
    ) -> Result<Keeper, Refusal> {
        let Given { asking, lent } = *given;
        let folder = &self.located.folder;
        let asked: Vec<OsString> = argv.iter().map(OsString::from).collect();
        match &self.how {
            How::Unconfined(here) => {
                let mut keeper = told(here, lent, std::process::Command::new(image));
                keeper.current_dir(folder);
                if let Some(asking) = asking {
                    asking.told(&mut keeper);
                }
                Ok(Keeper {
                    keeper,
                    within: None,
                    argv: asked,
                })
            }
            How::Folder(here) => {
                let image_command = std::process::Command::new(image);
                let command = commanded::<&str>(Ok(image_command), folder, &[])?;
                let mut keeper = told(here, lent, command);
                let within = Within {
                    read: self.located.rules.read.clone(),
                    write: self.located.rules.write.clone(),
                };
                let within = match asking {
                    Some(asking) => {
                        asking.told(&mut keeper);
                        asking.opened(within)
                    }
                    None => within,
                };
                Ok(Keeper {
                    keeper,
                    within: Some(within),
                    argv: asked,
                })
            }
            How::Full(full) => {
                let image_command = std::process::Command::new(image);
                let keeper = commanded::<&str>(Ok(image_command), folder, &[])?;
                let wrapped = full.wrapped(&self.located, kept, image, given, argv);
                Ok(Keeper {
                    keeper,
                    within: None,
                    argv: wrapped.map_err(failed)?,
                })
            }
        }
    }
}
