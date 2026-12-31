//! Where a run's work happens: its tree (in its folder, or at its first line's seat) with its files
//! placed, and the command each step's keeper runs: confined by `sandbox` (inside bubblewrap on
//! Linux), seeing the lines it names, its toolchain and the Xcode its halo found first on its PATH.
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use abi::BlobId;
use abi::role::halo::{Content, Place, Step, Steps};
use tokio::sync::watch;

use crate::attached::lent::Lent;
use crate::attached::way::Way;
use crate::placed::opening::Toolchain;

use super::decide::{self, Ending, STOPPED};
use super::wrap::{self, Seen};
use super::{Machine, Sentence as _, Talk};

const READ_DEVICES: [&str; 2] = ["/dev/random", "/dev/urandom"];

const WRITE_DEVICES: [&str; 3] = ["/dev/full", "/dev/null", "/dev/zero"];

const SEEN: &str = "/compute";

pub const TREE: &str = "tree";

const LENT: &str = "lent";

pub const NODE: &str = "DUCKTAPE_NODE";
pub const NETWORK: &str = "DUCKTAPE_NETWORK";
pub const HOST_GIT_UNREAD: (&str, &str) = ("GIT_CONFIG_NOSYSTEM", "1");
const NETWORK_MARK: &str = "${DUCKTAPE_NETWORK}";

const TREE_MARK: &str = "${TREE}";

const ENV_FILE: &str = "env";

pub fn checked(steps: &Steps, machine: &Machine) -> Result<(), String> {
    if steps.steps.is_empty() {
        return Err("the run names no step".into());
    }
    let mut names = BTreeSet::new();
    for line in &steps.lines {
        let named = !line.name.is_empty() && names.insert(line.name.as_str());
        if !named {
            return Err(format!("line {:?} is unnamed or named twice", line.name));
        }
        landed(&line.at, "a line's place")?;
    }
    for place in &steps.places {
        let path = landed(&place.path, "a placed file")?;
        let under_a_line = (steps.lines.iter())
            .filter_map(|line| landed(&line.at, "a line's place").ok())
            .find(|line| path.starts_with(line));
        if under_a_line.is_some() {
            return Err(format!(
                "{} lies in a line's place, which hides it",
                place.path
            ));
        }
    }
    for keep in &steps.keep {
        landed(&keep.folder, "a kept folder")?;
    }
    for step in &steps.steps {
        step_checked(step, steps.lines.len(), machine)?;
    }
    Ok(())
}

fn step_checked(step: &Step, lines: usize, machine: &Machine) -> Result<(), String> {
    if step.argv.is_empty() {
        return Err("a step names no command".into());
    }
    if let Some(named) = &step.toolchain
        && !machine.read.toolchains.contains_key(named)
    {
        return Err(format!("this machine holds no toolchain {named}"));
    }
    if let Some(workdir) = &step.workdir {
        parts(workdir)?;
    }
    let unknown = step.lines.iter().find(|used| used.line as usize >= lines);
    if let Some(used) = unknown {
        return Err(format!(
            "a step names line {}, which the run lacks",
            used.line
        ));
    }
    let unlendable = step.lend.iter().find(|name| !lendable(name));
    if let Some(name) = unlendable {
        return Err(format!(
            "{name:?} is no name to lend: one path part, not . or .., without NUL"
        ));
    }
    for (name, value) in &step.env {
        let named = !name.is_empty() && !name.contains(['=', '\0']);
        if !named || value.contains('\0') {
            return Err(format!(
                "env {name:?} is no NAME=VALUE: a name is not empty and holds no = or NUL, \
                 and a value holds no NUL"
            ));
        }
    }
    Ok(())
}

fn lendable(name: &str) -> bool {
    let dotted = name == "." || name == "..";
    !name.is_empty() && !dotted && !name.contains(['/', '\0'])
}

fn landed(path: &str, what: &str) -> Result<PathBuf, String> {
    let at: PathBuf = parts(path)?.into_iter().collect();
    match at.as_os_str().is_empty() {
        true => Err(format!("{what} names no path in the tree")),
        false => Ok(at),
    }
}

pub fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|found| found.is_file())
}

fn resolved(program: &str, toolchain: Option<&Path>) -> PathBuf {
    let named = program.contains('/');
    if named {
        return PathBuf::from(program);
    }
    let held = toolchain
        .map(|folder| folder.join("bin").join(program))
        .filter(|found| found.is_file());
    held.or_else(|| on_path(program))
        .unwrap_or_else(|| PathBuf::from(program))
}

fn searched(folder: Option<&Path>, lent: Option<&Path>, xcode: Option<&Path>) -> Option<OsString> {
    let toolchain = folder.map(|folder| folder.join("bin"));
    let first: Vec<PathBuf> = (lent.map(Path::to_path_buf).into_iter())
        .chain(toolchain)
        .chain(xcode.map(Path::to_path_buf))
        .collect();
    let searched_at_all = folder.is_some() || lent.is_some();
    let system = ["/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from);
    let bins = first.into_iter().chain(system);
    searched_at_all.then(|| std::env::join_paths(bins).unwrap_or_default())
}

pub fn toolchains_told_no_cache<'a>(machine: &Machine, steps: &'a [Step]) -> BTreeSet<&'a str> {
    (steps.iter())
        .filter_map(|step| step.toolchain.as_deref())
        .filter(|named| {
            let toolchain = machine.read.toolchains.get(*named);
            toolchain.is_some_and(|toolchain| !toolchain.at.join(ENV_FILE).exists())
        })
        .collect()
}

fn toolchained(
    folder: Option<&Path>,
    at: &Path,
    lent: Option<&Path>,
    xcode: Option<&Path>,
) -> Result<Vec<(String, OsString)>, String> {
    let mut env: Vec<(String, OsString)> = searched(folder, lent, xcode)
        .map(|path| ("PATH".to_owned(), path))
        .into_iter()
        .collect();
    let Some(folder) = folder else {
        return Ok(env);
    };
    env.push(("TOOLCHAIN".to_owned(), folder.as_os_str().to_owned()));
    let named = folder.join(ENV_FILE);
    let text = match std::fs::read_to_string(&named) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("{} is not read: {error}", named.display())),
    };
    let places = [
        ("${TOOLCHAIN}", folder.to_path_buf()),
        (TREE_MARK, at.to_path_buf()),
        ("${WORK}", at.join("work")),
        ("${OUT}", at.join("out")),
        ("${TMPDIR}", at.join("tmp")),
        ("${CACHE}", at.join("cache")),
    ];
    let lines = text.lines().map(str::trim);
    for line in lines.filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (name, value) = line
            .split_once('=')
            .ok_or_else(|| format!("{} line {line:?} is no NAME=VALUE", named.display()))?;
        let mut value = value.to_owned();
        for (mark, path) in &places {
            value = value.replace(mark, &path.to_string_lossy());
        }
        env.push((name.to_owned(), value.into()));
    }
    Ok(env)
}

fn parts(path: &str) -> Result<Vec<&std::ffi::OsStr>, String> {
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) => {
                return Err(format!("{path} reaches outside the run's tree"));
            }
        }
    }
    Ok(parts)
}

pub fn inside(root: &Path, path: &str) -> Result<PathBuf, String> {
    Ok(parts(path)?
        .into_iter()
        .fold(root.to_path_buf(), |at, part| at.join(part)))
}

pub fn in_tree(tree: &Path, path: &str) -> Result<PathBuf, String> {
    let mut at = tree.to_path_buf();
    for part in parts(path)? {
        at.push(part);
        let linked = std::fs::symlink_metadata(&at).is_ok_and(|meta| meta.file_type().is_symlink());
        if linked {
            return Err(format!(
                "{} is a symlink, which the machine never follows",
                at.display()
            ));
        }
    }
    Ok(at)
}

pub fn fresh(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.to_string()),
    }
    std::fs::create_dir_all(dir).sentence()
}

pub fn made(tree: &Path, steps: &Steps, lines: &[PathBuf], bound: bool) -> Result<(), String> {
    std::fs::create_dir_all(tree.join("tmp")).sentence()?;
    for keep in &steps.keep {
        std::fs::create_dir_all(in_tree(tree, &keep.folder)?).sentence()?;
    }
    for workdir in steps
        .steps
        .iter()
        .filter_map(|step| step.workdir.as_deref())
    {
        std::fs::create_dir_all(in_tree(tree, workdir)?).sentence()?;
    }
    for (line, from) in steps.lines.iter().zip(lines) {
        let at = in_tree(tree, &line.at)?;
        if bound || at == *from {
            std::fs::create_dir_all(&at).sentence()?;
            continue;
        }
        if let Some(parent) = at.parent() {
            std::fs::create_dir_all(parent).sentence()?;
        }
        std::os::unix::fs::symlink(from, &at).sentence()?;
    }
    Ok(())
}

pub async fn opened(dir: &Path) -> Result<super::log::Log, String> {
    let made = dir.to_path_buf();
    blocking(move || fresh(&made)).await?;
    super::log::Log::create(&dir.join("log")).sentence()
}

pub async fn placed(
    tree: &Path,
    places: &[Place],
    talk: &Talk,
    stop: &mut watch::Receiver<Ending>,
) -> Result<(), String> {
    for place in places {
        let at = in_tree(tree, &place.path)?;
        let bytes = decide::unless_ended(stop, content(&place.content, talk));
        let bytes = bytes.await.map_err(|_| STOPPED.to_owned())??;
        let exec = place.exec;
        blocking(move || written(&at, &bytes, exec)).await?;
    }
    Ok(())
}

async fn content(content: &Content, talk: &Talk) -> Result<Vec<u8>, String> {
    match content {
        Content::Blob(id) => blob_body(*id, talk).await,
        Content::Chunks(chunks) => joined_chunks(chunks, talk).await,
        Content::Bytes(bytes) => Ok(bytes.clone()),
    }
}

async fn joined_chunks(chunks: &[BlobId], talk: &Talk) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    for id in chunks {
        bytes.extend(blob_body(*id, talk).await?);
    }
    Ok(bytes)
}

async fn blob_body(id: BlobId, talk: &Talk) -> Result<Vec<u8>, String> {
    let ask = |ids: Vec<BlobId>| async move {
        let ask = || talk.client.blobs(&ids);
        talk.asked("blobs", ask).await
    };
    let read = talk.blobs.read(&[id], ask).await;
    let held = read.map_err(|refusal| refusal.sentence)?.pop().flatten();
    let held = held.ok_or_else(|| format!("the node holds no blob {}", super::blob_text(&id)))?;
    Ok(held.body)
}

pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| format!("the machine's disk work was lost: {error}"))?
}

fn written(at: &Path, bytes: &[u8], exec: bool) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent).sentence()?;
    }
    std::fs::write(at, bytes).sentence()?;
    let mode = match exec {
        true => 0o755,
        false => 0o644,
    };
    std::fs::set_permissions(at, std::fs::Permissions::from_mode(mode)).sentence()
}

pub enum Wrapping<'a> {
    Bubblewrap {
        bwrap: &'a Path,
        net: Option<(&'a Path, &'a str)>,
    },
    Bare,
}

impl Wrapping<'_> {
    pub(super) fn seen_at(&self, tree: &Path) -> PathBuf {
        match self {
            Wrapping::Bubblewrap { .. } => PathBuf::from(SEEN),
            Wrapping::Bare => tree.to_path_buf(),
        }
    }
}

pub fn log_end(log: &Path) -> std::io::Result<(u64, Vec<u8>)> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = File::open(log)?;
    let size = file.metadata()?.len();
    let from = size.saturating_sub(super::decide::TAIL_BYTES);
    file.seek(SeekFrom::Start(from))?;
    let mut end = Vec::new();
    file.take(super::decide::TAIL_BYTES).read_to_end(&mut end)?;
    Ok((size, end))
}

/// One run as its steps are launched: its folder, its tree, its lines' folders on the host in the
/// order the run names them, the way to its steps' node, the address each step is lent there, none for one that
/// reads nothing of the network, and the network it serves, where known.
pub struct Run<'a> {
    pub machine: &'a Machine,
    pub dir: &'a Path,
    pub tree: &'a Path,
    pub steps: &'a Steps,
    pub lines: &'a [PathBuf],
    pub way: &'a Way,
    pub lent: &'a [Option<Lent>],
    pub network: Option<&'a str>,
}

impl Run<'_> {
    fn url(&self, step: usize) -> Option<String> {
        self.way.url(self.lent[step].as_ref()?)
    }

    fn loopback_port(&self, step: usize) -> Option<u16> {
        self.lent[step].as_ref()?;
        self.way.loopback_port()
    }
}

struct Prepared {
    rules: sandbox::Rules,
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, OsString)>,
    cwd: PathBuf,
}

pub type Confine = fn(&sandbox::Rules, &Path, &[String]) -> Result<std::process::Command, String>;

pub fn launched(
    run: &Run<'_>,
    wrapping: &Wrapping<'_>,
    confine: Confine,
) -> Result<Vec<std::process::Command>, String> {
    let steps = run.steps.steps.iter().enumerate();
    steps
        .map(|(number, step)| launch(run, number, step, wrapping, confine))
        .collect()
}

fn seen_lines(run: &Run<'_>, step: &Step, at: &Path) -> Result<Vec<Seen>, String> {
    let lines = step.lines.iter().map(|used| {
        let index = used.line as usize;
        let line = &run.steps.lines[index];
        Ok(Seen {
            from: run.lines[index].clone(),
            at: inside(at, &line.at)?,
        })
    });
    lines.collect()
}

/// The halo's own program under the names a step is lent: the folder they lie in and what it reads to start one.
struct Lending {
    names: PathBuf,
    image: PathBuf,
}

fn lent_bare(dir: &Path, number: usize, names: &[String]) -> Result<Lending, String> {
    let lent = dir.join(LENT).join(number.to_string());
    std::fs::create_dir_all(&lent).sentence()?;
    let image = super::keep::own_image().sentence()?;
    for name in names {
        let at = lent.join(name);
        let _ = std::fs::remove_file(&at);
        std::os::unix::fs::symlink(&image, &at).sentence()?;
    }
    Ok(Lending {
        names: lent,
        image: std::fs::canonicalize(image).sentence()?,
    })
}

fn launch(
    run: &Run<'_>,
    number: usize,
    step: &Step,
    wrapping: &Wrapping<'_>,
    confine: Confine,
) -> Result<std::process::Command, String> {
    let at = wrapping.seen_at(run.tree);
    let lines = seen_lines(run, step, &at)?;
    let lent = match (step.lend.is_empty(), wrapping) {
        (true, _) => None,
        (false, Wrapping::Bubblewrap { .. }) => Some(Lending {
            names: wrap::lent_seen(),
            image: wrap::image_seen(),
        }),
        (false, Wrapping::Bare) => Some(lent_bare(run.dir, number, &step.lend)?),
    };
    let ruled: Vec<PathBuf> = match wrapping {
        Wrapping::Bubblewrap { .. } => (lines.iter()).map(|line| line.at.clone()).collect(),
        Wrapping::Bare => (lines.iter()).map(|line| line.from.clone()).collect(),
    };
    let prepared = prepared(run, number, &at, &ruled, lent.as_ref())?;
    let Prepared {
        rules,
        program,
        args,
        env,
        cwd,
    } = prepared;
    match wrapping {
        Wrapping::Bubblewrap { bwrap, net } => {
            let env_file = run.dir.join(format!("env.{number}"));
            wrap::env_file(&env_file, &env)?;
            let resolv = run.dir.join("resolv.conf");
            let leads = wrap::Leads::AsItsComputer {
                loopback: run.loopback_port(number),
            };
            let net = match net {
                Some((pasta, text)) => {
                    std::fs::write(&resolv, text).sentence()?;
                    let owner = std::fs::metadata(run.dir).sentence()?;
                    Some(wrap::Net {
                        pasta,
                        leads: &leads,
                        resolv: &resolv,
                        uid: std::os::unix::fs::MetadataExt::uid(&owner),
                        gid: std::os::unix::fs::MetadataExt::gid(&owner),
                    })
                }
                None => None,
            };
            let mounts = wrap::Mounts {
                dir: run.dir,
                tree: run.tree,
                at: &at,
                lines: &lines,
                lent: &step.lend,
                net,
            };
            wrap::wrapped(bwrap, &rules, &mounts, &cwd, &env_file, &program, &args)
        }
        Wrapping::Bare => {
            let mut command = confine(&rules, &program, &args)?;
            command.env_clear().envs(env).current_dir(&cwd);
            Ok(command)
        }
    }
}

fn prepared(
    run: &Run<'_>,
    number: usize,
    at: &Path,
    lines: &[PathBuf],
    lent: Option<&Lending>,
) -> Result<Prepared, String> {
    let machine = run.machine;
    let step = &run.steps.steps[number];
    let cwd = match &step.workdir {
        Some(path) => inside(at, path)?,
        None => at.to_path_buf(),
    };
    let toolchain = match &step.toolchain {
        Some(named) => Some(
            (machine.read.toolchains)
                .get(named)
                .ok_or_else(|| format!("this machine holds no toolchain {named}"))?,
        ),
        None => None,
    };
    let xcode = machine.xcode.as_ref();
    let bin = xcode.map(|xcode| xcode.bin.as_path());
    let names = lent.map(|lent| lent.names.as_path());
    let holds = toolchain.map(|toolchain| toolchain.at.as_path());
    let mut env = toolchained(holds, at, names, bin)?;
    let (program, args) = step.argv.split_first().ok_or("a step names no command")?;
    let tmp = at.join("tmp").into_os_string();
    env.push(("HOME".into(), tmp.clone()));
    env.push(("TMPDIR".into(), tmp));
    env.push(("RES_OPTIONS".into(), "use-vc".into()));
    let (unread, yes) = HOST_GIT_UNREAD;
    env.push((unread.into(), yes.into()));
    if let Some(xcode) = xcode {
        env.push(("DEVELOPER_DIR".into(), xcode.developer.clone().into()));
        env.push(("SDKROOT".into(), xcode.sdk.clone().into()));
    }
    if let Some(url) = run.url(number) {
        env.push((NODE.into(), url.into()));
    }
    if let Some(network) = run.network {
        env.push((NETWORK.into(), network.into()));
    }
    env.push(("TREE".into(), at.as_os_str().to_owned()));
    let seen = at.to_string_lossy();
    let filled = |value: &str| {
        let value = value.replace(TREE_MARK, &seen);
        match run.network {
            Some(network) => value.replace(NETWORK_MARK, network),
            None => value,
        }
    };
    env.extend((step.env.iter()).map(|(name, value)| (name.clone(), filled(value).into())));
    Ok(Prepared {
        rules: rules(run, number, lines, lent, (at, toolchain)),
        program: resolved(program, holds),
        args: args.to_vec(),
        env,
        cwd,
    })
}

fn rules(
    run: &Run<'_>,
    number: usize,
    lines: &[PathBuf],
    lent: Option<&Lending>,
    (at, toolchain): (&Path, Option<&Toolchain>),
) -> sandbox::Rules {
    let machine = run.machine;
    let mut read = machine.read.folders.clone();
    read.extend(machine.opened.iter().cloned());
    read.extend(
        toolchain
            .iter()
            .flat_map(|toolchain| toolchain.read.clone()),
    );
    read.extend(machine.xcode.as_ref().map(|xcode| xcode.developer.clone()));
    if let Some(Lending { names, image }) = lent {
        read.extend([names.clone(), image.clone()]);
    }
    read.extend(READ_DEVICES.iter().map(PathBuf::from));
    let mut write = vec![at.to_path_buf()];
    write.extend(lines.iter().cloned());
    write.extend(machine.opened.iter().cloned());
    let devices = WRITE_DEVICES.iter().map(PathBuf::from);
    write.extend(devices.filter(|device| device.exists()));
    let mut connect = machine.connect.clone().unwrap_or_default();
    connect.extend(run.loopback_port(number));
    sandbox::Rules {
        read,
        write,
        net: sandbox::Net::Ports {
            connect,
            peers: Vec::new(),
            listen: false,
        },
    }
}

#[cfg(test)]
mod confinement;

#[cfg(test)]
mod tests;
