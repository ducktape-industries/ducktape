//! An env: a persistent command's folder under its placement's (the placement's own when unconfined),
//! the paths opened to it, its background logs and how far it is confined: unconfined, to its folder,
//! or fully as a compute run; every confinement of a command, its keeper and the file child is built here.
#[cfg(test)]
mod tests;

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use abi::role::halo::{Env, Isolation, Opened, Scope};
use abi::{Refusal, reason};
use sandbox::{Net, Rules};
use seating::endpoint::{Endpoint, Scheme};

use crate::attached::{Node, OwnApi};

use super::asks::Asking;
use super::compute::keep::{self, Within};
use super::compute::ready::Readiness;
use super::compute::run::{self as confined_run, Network};
use super::compute::{Sentence, System, Talk, backend, wrap};
use super::secrets::SECRETS;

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
    rules: Rules,
}

pub(crate) struct Made {
    located: Located,
    how: How,
    node: Option<Node>,
}

enum How {
    Unconfined,
    Folder,
    Full(Full),
}

struct Full {
    rules: Rules,
    env: Vec<(String, OsString)>,
    loopback: Option<u16>,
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

struct Inside<'a> {
    rules: &'a Rules,
    loopback: Option<u16>,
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
    let into_secrets = matches!(first, Some(Component::Normal(name)) if name == SECRETS);
    let plain = first.is_some() && named && !into_secrets;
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

fn opened_at(opened: &Opened) -> Result<Option<PathBuf>, Refusal> {
    let asked = Path::new(&opened.path);
    if !asked.is_absolute() {
        return Err(invalid(format!(
            "a path opened to an env is absolute, not {:?}",
            opened.path
        )));
    }
    match fs::metadata(asked) {
        Ok(_) => Ok(Some(asked.to_owned())),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(unopened(asked, error)),
    }
}

pub(crate) fn located(dir: &Path, logs: &Path, env: &Env) -> Result<Located, Refusal> {
    let root = canonical(dir)?;
    let is_placements_own = env.scope.folder.is_empty();
    let is_unconfined = env.isolation == Isolation::Unconfined;
    if is_placements_own {
        return match is_unconfined {
            true => Ok(Located {
                placement: root.clone(),
                folder: root,
                logs: logs.to_owned(),
                kept_as: None,
                rules: Rules::default(),
            }),
            false => Err(invalid(
                "a confined env's folder is a plain path inside its placement's folder, not the placement's own".into(),
            )),
        };
    }
    let folder = folder_of(&root, &env.scope.folder)?;
    let logs = made_folder(&logs.join(LOGS).join(&env.scope.folder))?;
    let system = sandbox::system();
    let mut read = system.read;
    read.push(logs.clone());
    let mut write = system.write;
    write.push(folder.clone());
    for opened in &env.scope.opened {
        let Some(path) = opened_at(opened)? else {
            continue;
        };
        match opened.writable {
            true => write.push(path),
            false => read.push(path),
        }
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
        rules,
    })
}

pub(crate) async fn located_apart(dir: &Path, logs: &Path, env: &Env) -> Result<Located, Refusal> {
    let (dir, logs, env) = (dir.to_owned(), logs.to_owned(), env.clone());
    let done = tokio::task::spawn_blocking(move || located(&dir, &logs, &env)).await;
    done.map_err(|error| failed(error.to_string()))?
}

pub(crate) async fn made(
    located: Located,
    isolation: Isolation,
    ready: &Readiness,
    talk: &Talk,
) -> Result<Made, Refusal> {
    let how = match isolation {
        Isolation::Unconfined => How::Unconfined,
        Isolation::Folder => How::Folder,
        Isolation::Full { connect } => How::Full(full(&located, connect, ready, talk).await?),
    };
    let node = match &how {
        How::Full(_) => None,
        How::Unconfined | How::Folder => {
            let closed = confined_run::closed(talk).await;
            talk.own_api.node(None, closed.unwrap_or(false))
        }
    };
    Ok(Made { located, how, node })
}

async fn full(
    located: &Located,
    mut connect: Vec<u16>,
    ready: &Readiness,
    talk: &Talk,
) -> Result<Full, Refusal> {
    let wrapper = wrapper(ready, backend::on_path("bwrap"), backend::on_path("pasta"))?;
    let network = confined_run::asked(talk).await.map_err(|why| {
        failed(format!(
            "a fully confined env reaches its node, which did not answer: {why}"
        ))
    })?;
    let node = node_reached(&talk.own_api, &network, &mut connect);
    let mut env = kept_env(&located.folder);
    let url = node.as_ref().map(Node::url);
    env.extend(url.map(|url| (backend::NODE.to_owned(), OsString::from(url))));
    let link = network.link;
    env.extend(link.map(|link| (backend::NETWORK.to_owned(), OsString::from(link))));
    Ok(Full {
        rules: full_rules(&located.rules, connect),
        env,
        loopback: node.as_ref().and_then(Node::loopback_port),
        wrapper,
    })
}

fn wrapper(
    ready: &Readiness,
    bwrap: Option<PathBuf>,
    pasta: Option<PathBuf>,
) -> Result<Wrapper, Refusal> {
    let runs = match ready {
        Readiness::Ready { runs, .. } => runs,
        Readiness::Refused(why) => return Err(unconfinable(why)),
    };
    match System::THIS {
        System::Linux => {
            let bwrap =
                bwrap.ok_or_else(|| unconfinable("bwrap is not on this computer's PATH"))?;
            runs.as_ref()
                .ok_or_else(|| unconfinable("the halo made no cgroup for its runs to enter"))?;
            Ok(Wrapper::Bubblewrap { bwrap, pasta })
        }
        System::Mac | System::Other => Ok(Wrapper::Seatbelt),
    }
}

fn node_reached(own: &OwnApi, network: &Network, connect: &mut Vec<u16>) -> Option<Node> {
    let members = &network.members;
    let web = (members.iter())
        .filter_map(|address| address.parse::<Endpoint>().ok())
        .find(|endpoint| matches!(endpoint.scheme, Scheme::Wss | Scheme::Ws))
        .map(|endpoint| endpoint.port);
    let listed = confined_run::reached(members, connect);
    let unlisted = web.filter(|_| listed.is_none());
    let public = listed.or_else(|| confined_run::reached(members, unlisted.as_slice()));
    let node = own.node(public, network.closed)?;
    connect.extend(node.loopback_port().or(unlisted));
    Some(node)
}

fn kept_env(folder: &Path) -> Vec<(String, OsString)> {
    let kept =
        (KEPT_ENV.iter()).filter_map(|name| Some(((*name).to_owned(), std::env::var_os(name)?)));
    let home = ["HOME", "TMPDIR"].map(|name| (name.to_owned(), folder.as_os_str().to_owned()));
    let (unread, yes) = backend::HOST_GIT_UNREAD;
    let git = (unread.to_owned(), OsString::from(yes));
    kept.chain(home).chain([git]).collect()
}

fn full_rules(folder_rules: &Rules, connect: Vec<u16>) -> Rules {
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
            listen: false,
        },
    }
}

fn answerer(rules: &Rules, exe: &Path) -> Rules {
    let mut rules = rules.clone();
    rules.read.push(exe.to_owned());
    rules.net = Net::default();
    rules
}

pub(crate) fn file_child(
    dir: &Path,
    logs: &Path,
    scope: &Scope,
    image: &Path,
    verb: &str,
) -> Result<tokio::process::Command, Refusal> {
    let env = Env {
        scope: scope.clone(),
        isolation: Isolation::Folder,
    };
    let located = located(dir, logs, &env)?;
    let rules = answerer(&located.rules, image);
    confined(&rules, &located.folder, image, &[verb]).map(tokio::process::Command::from)
}

fn unconfined(folder: &Path, program: &Path, args: &[String]) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(folder)
        .stdin(Stdio::null())
        .process_group(0);
    command
}

fn confined<A: AsRef<OsStr>>(
    rules: &Rules,
    folder: &Path,
    program: &Path,
    args: &[A],
) -> Result<Command, Refusal> {
    let made = rules.confined().map(|confined| confined.command(program));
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
    keep::imaged(placement, inside.kept)?;
    let resolv = inside.kept.join(RESOLV);
    let net = match pasta {
        Some(pasta) => {
            let text = wrap::resolv().unwrap_or_else(|why| {
                wrap::unresolved(&format!("this env resolves no name: {why}"))
            });
            fs::write(&resolv, text).sentence()?;
            let owner = fs::metadata(inside.kept).sentence()?;
            Some(wrap::Net {
                pasta,
                loopback: inside.loopback,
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
    let connect: &[u16] = match &inside.rules.net {
        Net::Ports { connect, .. } => connect,
        Net::Own | Net::Host => &[],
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
        asking: Option<&Asking>,
        argv: &[String],
    ) -> Result<Vec<OsString>, String> {
        let (program, args) = argv
            .split_first()
            .ok_or("a command names its program first")?;
        let mut rules = self.rules.clone();
        let mut env = self.env.clone();
        if let Some(asking) = asking {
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
            loopback: self.loopback,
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

impl Made {
    pub(crate) fn logs(&self) -> &Path {
        &self.located.logs
    }

    pub(crate) fn kept_as(&self) -> Option<&Path> {
        self.located.kept_as()
    }

    pub(crate) fn command(&self, argv: &[String]) -> Result<Option<Command>, Refusal> {
        let Some((program, args)) = argv.split_first() else {
            return Err(invalid("a command names its program first".into()));
        };
        let (folder, program) = (&self.located.folder, Path::new(program));
        let mut command = match &self.how {
            How::Unconfined => unconfined(folder, program, args),
            How::Folder => confined(&self.located.rules, folder, program, args)?,
            How::Full(_) => return Ok(None),
        };
        self.told_its_node(&mut command);
        Ok(Some(command))
    }

    fn told_its_node(&self, command: &mut Command) {
        if let Some(node) = &self.node {
            command.env(backend::NODE, node.url());
        }
    }

    pub(crate) fn keeper(
        &self,
        image: &Path,
        kept: &Path,
        asking: Option<&Asking>,
        argv: &[String],
    ) -> Result<Keeper, Refusal> {
        let folder = &self.located.folder;
        let asked: Vec<OsString> = argv.iter().map(OsString::from).collect();
        match &self.how {
            How::Unconfined => {
                let mut keeper = std::process::Command::new(image);
                keeper.current_dir(folder);
                self.told_its_node(&mut keeper);
                if let Some(asking) = asking {
                    asking.told(&mut keeper);
                }
                Ok(Keeper {
                    keeper,
                    within: None,
                    argv: asked,
                })
            }
            How::Folder => {
                let image_command = std::process::Command::new(image);
                let mut keeper = commanded::<&str>(Ok(image_command), folder, &[])?;
                self.told_its_node(&mut keeper);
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
                let wrapped = full.wrapped(&self.located, kept, image, asking, argv);
                Ok(Keeper {
                    keeper,
                    within: None,
                    argv: wrapped.map_err(failed)?,
                })
            }
        }
    }
}
