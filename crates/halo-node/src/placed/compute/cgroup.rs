//! The halo and its runs in sibling cgroups of one delegated to it, by its service or by a scope of
//! the user's systemd: the halo's leaf keeps all it uses out of reclaim, each run's own leaf gives it
//! an equal share of the CPU and goes first when memory runs out; and a run's `run_cpus`. All that one
//! halo starts lies in one group, which is held to what its computer's owner lends its network. A halo
//! in a process that is another program's leaves it where it is: its runs get a scope of their own,
//! whose `halo` leaf an anchor keeps. Every start brings a new scope, so a halo whose runs go on in an
//! earlier start's goes on there, or each of the two would hold as much as the owner lends.
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use abi::role::halo::Share;
use node_home::adopted::{self, Role};
use node_home::cpus::pin;
use node_home::{CpuList, Workspace};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::{Child, Command as Spawned};
use tokio::sync::Mutex;

use super::keep::{entering, own_image};
use crate::verb::{ANCHOR, LEAD};

const MOUNT: &str = "/sys/fs/cgroup";
const OWN: &str = "/proc/self/cgroup";
pub(crate) const OOM_SCORE_ADJ: &str = "/proc/self/oom_score_adj";
const OOM_SCORE_ADJ_MAX: &str = "1000";
const HALO: &str = "halo";
const SCOPE: &str = "scope";
const KEEPERS: &str = "keepers";
const CONTROL: &str = ".control";
const PROCS: &str = "cgroup.procs";
const EVENTS: &str = "cgroup.events";
const GOES_ON: &str = "populated 1";
const SUBTREE_CONTROL: &str = "cgroup.subtree_control";
const CPU: &str = "+cpu";
const MEMORY: &str = "+memory";
const CPU_MAX: &str = "cpu.max";
const MEMORY_MAX: &str = "memory.max";
const SWAP_MAX: &str = "memory.swap.max";
const UNLIMITED: &str = "max";
const PERIOD_US: u64 = 100_000;
const WHOLE_CPU: u64 = 100;
const COMMAND: &str = "command-";
const DELEGATE: &str = "start it where systemd's user manager runs, or as its service with \
                        Delegate=yes and DelegateSubgroup=halo";
const SYSTEMD_RUN: &str = "systemd-run";
const DELEGATED_SCOPE: [&str; 6] = [
    "--user",
    "--scope",
    "--quiet",
    "--collect",
    "-p",
    "Delegate=yes",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Runs {
    pub keepers: Option<PathBuf>,
    pub cpus: Option<CpuList>,
}

pub(crate) fn own(listed: &str) -> Result<PathBuf, String> {
    let path = listed
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .ok_or("this computer gives the halo no cgroup v2 of its own")?;
    Ok(PathBuf::from(path.trim()))
}

fn at(mount: &Path, own: &Path) -> PathBuf {
    mount.join(own.strip_prefix("/").unwrap_or(own))
}

fn in_halo_leaf(own: &Path) -> bool {
    own.file_name().is_some_and(|name| name == HALO)
}

fn taken(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|error| {
        format!(
            "the halo does not write {text} to {}: {error}",
            path.display()
        )
    })
}

fn written(path: &Path, text: &str) -> Result<(), String> {
    taken(path, text).map_err(|why| format!("{why}; {DELEGATE}"))
}

fn made(cgroup: &Path) -> Result<(), String> {
    std::fs::create_dir_all(cgroup).map_err(|error| {
        format!(
            "the halo makes no cgroup {}: {error}; {DELEGATE}",
            cgroup.display()
        )
    })
}

fn handed_down(controller: &str, from: &[&Path]) -> Result<(), String> {
    (from.iter()).try_for_each(|cgroup| taken(&cgroup.join(SUBTREE_CONTROL), controller))
}

pub(crate) fn split(mount: &Path, own: &Path) -> Result<PathBuf, String> {
    let halo = at(mount, own);
    let delegated = match (in_halo_leaf(own), halo.parent()) {
        (true, Some(delegated)) => delegated.to_path_buf(),
        _ => {
            return Err(format!(
                "the halo started in {}, not in a {HALO} leaf; {DELEGATE}",
                own.display()
            ));
        }
    };
    let keepers = delegated.join(KEEPERS);
    made(&keepers)?;
    written(&delegated.join(SUBTREE_CONTROL), MEMORY)?;
    written(&halo.join("memory.min"), UNLIMITED)?;
    Ok(keepers)
}

/// The cgroup in `keepers` of what one halo starts, by the halo's name: the halos of one process share
/// `keepers`, and each has a network of its own that its computer's owner lends something else.
fn group_of(keepers: &Path, halo: &str) -> Result<PathBuf, String> {
    if let Err(error) = left_empty_removed(keepers, is_a_leaf) {
        tracing::info!(target: super::TARGET, event = "leaves_left", %error, "the cgroups of runs that ended stay until the next start");
    }
    let group = keepers.join(halo);
    made(&group)?;
    let delegated = keepers.parent().unwrap_or(keepers);
    if let Err(why) = handed_down(CPU, &[delegated, keepers, &group]) {
        tracing::warn!(
            target: super::TARGET,
            event = "cpu_shared_by_thread",
            %why,
            "runs share this computer's CPU by thread, so a run of one thread gets little beside a run of many, and no limit of its CPU is kept"
        );
    }
    if let Err(why) = handed_down(MEMORY, &[keepers, &group]) {
        tracing::warn!(
            target: super::TARGET,
            event = "memory_undivided",
            %why,
            "the memory of this computer's runs is not measured, and no limit of it is kept"
        );
    }
    Ok(group)
}

fn limited(group: &Path, file: &str, limit: Option<String>) -> Result<(), String> {
    let at = group.join(file);
    match limit {
        None if !at.exists() => Ok(()),
        limit => taken(&at, limit.as_deref().unwrap_or(UNLIMITED)),
    }
}

/// Holds a halo's group to what its computer's owner lends. Memory gets no swap beside it, or what goes
/// past the limit would slow the owner's disk in place of ending.
pub(crate) fn held_to(group: &Path, share: &Share) -> Result<(), String> {
    let quota = |hundredths| u64::from(hundredths) * PERIOD_US / WHOLE_CPU;
    let cpu = (share.cpu).map(|hundredths| format!("{} {PERIOD_US}", quota(hundredths)));
    let has_swap = group.join(SWAP_MAX).exists();
    let swap = share.memory.filter(|_| has_swap).map(|_| "0".to_owned());
    let memory = share.memory.map(|bytes| bytes.to_string());
    let limits = [(CPU_MAX, cpu), (SWAP_MAX, swap), (MEMORY_MAX, memory)];
    let unkept: Vec<String> = (limits.into_iter())
        .filter_map(|(file, limit)| limited(group, file, limit).err())
        .collect();
    match unkept.is_empty() {
        true => Ok(()),
        false => Err(unkept.join("; ")),
    }
}

fn hundredths_in(limit: &str) -> Option<u64> {
    let (quota, period) = limit.trim().split_once(' ')?;
    let quota: u64 = quota.parse().ok()?;
    (quota * WHOLE_CPU).checked_div(period.parse().ok()?)
}

fn bytes_in(limit: &str) -> Option<u64> {
    limit.trim().parse().ok()
}

/// The least that `group` is held to by those it lies in.
fn bounded(group: &Path, file: &str, read: fn(&str) -> Option<u64>) -> Option<u64> {
    (group.ancestors().skip(1))
        .filter_map(|cgroup| read(&std::fs::read_to_string(cgroup.join(file)).ok()?))
        .min()
}

/// The most that `group` can be held to on a computer of so many CPUs and so much memory, none of a kind
/// whose controller it has not.
pub(crate) fn most_of(group: &Path, cpus: usize, memory: Option<u64>) -> Share {
    let whole = u64::try_from(cpus)
        .unwrap_or(u64::MAX)
        .saturating_mul(WHOLE_CPU);
    let cpu = bounded(group, CPU_MAX, hundredths_in).map_or(whole, |bound| bound.min(whole));
    let memory = (bounded(group, MEMORY_MAX, bytes_in).into_iter())
        .chain(memory)
        .min();
    Share {
        cpu: (u32::try_from(cpu).ok()).filter(|_| group.join(CPU_MAX).exists()),
        memory: memory.filter(|_| group.join(MEMORY_MAX).exists()),
        disk: None,
    }
}

fn own_here() -> Result<PathBuf, String> {
    let listed = std::fs::read_to_string(OWN).map_err(|error| format!("{OWN}: {error}"))?;
    own(&listed)
}

/// The scope beside the one of `leaf` that the runs of this halo go on in, unless some do in its own, and
/// every further one that holds runs of it.
fn earlier(mount: &Path, leaf: &Path, halo: &str) -> (Option<PathBuf>, Vec<PathBuf>) {
    let is_a_scope = |path: &Path| path.extension().is_some_and(|kind| kind == SCOPE);
    let goes_on = |scope: &Path| {
        let events = at(mount, scope).join(KEEPERS).join(halo).join(EVENTS);
        std::fs::read_to_string(events)
            .is_ok_and(|events| events.lines().any(|line| line == GOES_ON))
    };
    let Some((own, slice)) =
        (leaf.parent().filter(|own| is_a_scope(own))).and_then(|own| Some((own, own.parent()?)))
    else {
        return (None, Vec::new());
    };
    let beside = std::fs::read_dir(at(mount, slice)).into_iter().flatten();
    let mut going: Vec<PathBuf> = (beside.flatten())
        .map(|entry| slice.join(entry.file_name()))
        .filter(|scope| scope != own && is_a_scope(scope) && goes_on(scope))
        .collect();
    going.sort();
    let joins = !going.is_empty() && !goes_on(own);
    let joined = joins.then(|| going.remove(0));
    (joined, going)
}

fn held_apart(why: &str) {
    tracing::warn!(
        target: super::TARGET,
        event = "runs_held_apart",
        %why,
        "runs an earlier start left go on in a cgroup of their own until they end, and are not held to one limit with the others"
    );
}

/// A scope that no halo's process sits in. Its anchor does, in the `halo` leaf, until this process drops it
/// or ends, whatever cgroup this process is in or is moved to.
struct Lent {
    leaf: PathBuf,
    anchor: Child,
}

impl Lent {
    fn stands(&mut self) -> bool {
        matches!(self.anchor.try_wait(), Ok(None))
    }
}

/// The scopes lent to the runs of this process's halos: one that they share where the process leads none,
/// and, for a halo whose runs go on in an earlier start's, that one.
struct Scopes {
    shared: Option<Lent>,
    earlier: BTreeMap<String, Lent>,
}

impl Scopes {
    const fn none() -> Scopes {
        Scopes {
            shared: None,
            earlier: BTreeMap::new(),
        }
    }
}

static LENT: Mutex<Scopes> = Mutex::const_new(Scopes::none());

async fn lend(mut anchor: Spawned) -> Result<Lent, String> {
    let unlent = |why: String| format!("no scope is lent to the halo's runs: {why}; {DELEGATE}");
    let mut anchor = anchor
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| unlent(format!("{SYSTEMD_RUN} does not start: {error}")))?;
    let mut leaf = String::new();
    if let Some(says) = anchor.stdout.take() {
        let said = BufReader::new(says).read_line(&mut leaf).await;
        said.map_err(|error| unlent(error.to_string()))?;
    }
    if leaf.trim().is_empty() {
        let ended = anchor.wait_with_output().await;
        let ended = ended.map_err(|error| unlent(error.to_string()))?;
        return Err(unlent(super::ready::last_said(&ended)));
    }
    let leaf = PathBuf::from(leaf.trim());
    Ok(Lent { leaf, anchor })
}

/// Moves an anchor out of the scope it was started in, which ends with that, into another.
async fn lend_again(mount: &Path, scope: &Path, anchor: Spawned) -> Result<Lent, String> {
    let Lent { anchor, .. } = lend(anchor).await?;
    let pid = anchor.id().ok_or("its anchor has ended")?;
    let leaf = scope.join(HALO);
    taken(&at(mount, &leaf).join(PROCS), &pid.to_string())?;
    Ok(Lent { leaf, anchor })
}

async fn leaf_shared(shared: &mut Option<Lent>, anchor: Spawned) -> Result<PathBuf, String> {
    if let Some(lent) = shared
        && lent.stands()
    {
        return Ok(lent.leaf.clone());
    }
    Ok(shared.insert(lend(anchor).await?).leaf.clone())
}

async fn keepers_beside(
    mount: &Path,
    own: &Path,
    halo: &str,
    lent: &mut Scopes,
    anchor: impl Fn() -> Spawned,
) -> Result<PathBuf, String> {
    if let Some(earlier) = lent.earlier.get_mut(halo)
        && earlier.stands()
    {
        return split(mount, &earlier.leaf);
    }
    let leaf = match in_halo_leaf(own) {
        true => own.to_path_buf(),
        false => leaf_shared(&mut lent.shared, anchor()).await?,
    };
    let (scope, apart) = earlier(mount, &leaf, halo);
    for scope in apart {
        held_apart(&format!("another holds some too: {}", scope.display()));
    }
    let Some(scope) = scope else {
        return split(mount, &leaf);
    };
    let again = lend_again(mount, &scope, anchor()).await;
    match again.and_then(|again| Ok((split(mount, &again.leaf)?, again))) {
        Ok((keepers, again)) => {
            lent.earlier.insert(halo.to_owned(), again);
            Ok(keepers)
        }
        Err(why) => {
            held_apart(&why);
            split(mount, &leaf)
        }
    }
}

async fn takes_a_run(image: &Path, group: &Path) -> Result<(), String> {
    let mut run = Command::new(image);
    let runs = Runs {
        keepers: Some(group.to_path_buf()),
        cpus: None,
    };
    entering(&mut run, &runs);
    run.arg(ANCHOR).stdin(Stdio::null());
    let ran = Spawned::from(run).output().await;
    let ran = ran.map_err(|error| format!("the halo's own program does not start: {error}"))?;
    match ran.status.success() {
        true => Ok(()),
        false => Err(super::ready::last_said(&ran)),
    }
}

pub(crate) async fn group_here(halo: &str) -> Result<PathBuf, String> {
    let image = own_image()
        .map_err(|error| format!("this program does not find its own image: {error}"))?;
    let anchor = || {
        let mut anchor = Spawned::new(SYSTEMD_RUN);
        anchor.args(delegated_scope(&image, [ANCHOR.into()]));
        anchor
    };
    let mut lent = LENT.lock().await;
    let mount = Path::new(MOUNT);
    let keepers = keepers_beside(mount, &own_here()?, halo, &mut lent, anchor).await?;
    let group = group_of(&keepers, halo)?;
    takes_a_run(&image, &group).await?;
    Ok(group)
}

/// This process's cgroup, where it entered one of its own as a keeper does.
pub(crate) fn leaf_here() -> Option<PathBuf> {
    let own = own_here().ok()?;
    let is_its_leaf = own.file_name()? == std::process::id().to_string().as_str();
    is_its_leaf.then(|| at(Path::new(MOUNT), &own))
}

/// Says the cgroup it is in, then keeps it until whoever started it closes its stdin.
pub fn anchor() -> Result<(), String> {
    println!("{}", own_here()?.display());
    io::copy(&mut io::stdin().lock(), &mut io::sink())
        .map(drop)
        .map_err(|error| format!("the anchor does not hear when to end: {error}"))
}

fn handed_down_no_more(cgroup: &Path) -> Result<(), String> {
    let control = cgroup.join(SUBTREE_CONTROL);
    let on = std::fs::read_to_string(&control)
        .map_err(|error| format!("{}: {error}", control.display()))?;
    let off: Vec<String> = on
        .split_whitespace()
        .map(|controller| format!("-{controller}"))
        .collect();
    if off.is_empty() {
        return Ok(());
    }
    taken(&control, &off.join(" "))
}

fn unsplit(mount: &Path, own: &Path) -> Result<(), String> {
    let stop_post = at(mount, own);
    let in_control_leaf = own.file_name().is_some_and(|name| name == CONTROL);
    let delegated = match (in_control_leaf, stop_post.parent()) {
        (true, Some(delegated)) => delegated,
        _ => {
            return Err(format!(
                "unsplit started in {}, not in a {CONTROL} leaf; it is the ExecStopPost of a \
                 service with Delegate=yes",
                own.display()
            ));
        }
    };
    let keepers = delegated.join(KEEPERS);
    if keepers.is_dir() {
        for group in
            groups_in(&keepers).map_err(|error| format!("{}: {error}", keepers.display()))?
        {
            handed_down_no_more(&group)?;
        }
        handed_down_no_more(&keepers)?;
    }
    handed_down_no_more(delegated)
}

fn groups_in(keepers: &Path) -> io::Result<Vec<PathBuf>> {
    let mut groups = Vec::new();
    for entry in std::fs::read_dir(keepers)? {
        let entry = entry?;
        let is_a_group = entry.file_type()?.is_dir() && !is_a_leaf(&entry.file_name());
        if is_a_group {
            groups.push(entry.path());
        }
    }
    Ok(groups)
}

pub fn unsplit_here() -> Result<(), String> {
    unsplit(Path::new(MOUNT), &own_here()?)
}

fn delegated_scope(image: &Path, line: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut words: Vec<OsString> = DELEGATED_SCOPE.into_iter().map(OsString::from).collect();
    words.extend([
        OsString::from("--"),
        image.into(),
        LEAD.into(),
        "--".into(),
        image.into(),
    ]);
    words.extend(line);
    words
}

fn user_manager_delegates_a_scope() -> bool {
    Command::new(SYSTEMD_RUN)
        .args(DELEGATED_SCOPE)
        .arg("true")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

pub fn delegated(workspace: &Workspace, role: Role) -> Result<(), String> {
    let linux = cfg!(target_os = "linux");
    if !linux {
        return Ok(());
    }
    let Ok(own) = own_here() else {
        return Ok(());
    };
    if in_halo_leaf(&own) {
        return Ok(());
    }
    if !user_manager_delegates_a_scope() {
        return Ok(());
    }
    let image = std::env::current_exe()
        .map_err(|error| format!("this program does not find its own image: {error}"))?;
    let mut scope = Command::new(SYSTEMD_RUN);
    scope.args(delegated_scope(&image, std::env::args_os().skip(1)));
    match adopted::through_another(workspace, role, || scope.exec())? {
        Some(error) => Err(format!("{SYSTEMD_RUN} does not start: {error}")),
        None => Ok(()),
    }
}

fn led(mount: &Path, own: &Path) -> Result<PathBuf, String> {
    let leaf = at(mount, own).join(HALO);
    made(&leaf)?;
    let procs = leaf.join(PROCS);
    written(&procs, &std::process::id().to_string())?;
    Ok(procs)
}

pub fn lead(command: Vec<OsString>) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("lead names no command")?;
    led(Path::new(MOUNT), &own_here()?)?;
    let error = Command::new(program).args(args).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

pub(crate) fn onto(cpus: Option<&CpuList>) -> std::io::Result<()> {
    match cpus {
        Some(cpus) => pin(cpus.cpus()),
        None => Ok(()),
    }
}

fn held_alone(group: &Path) -> io::Result<File> {
    let entrance = File::open(group)?;
    entrance.lock()?;
    Ok(entrance)
}

/// A keeper's leaf is named by its pid, and a halo's group by its key.
fn is_a_leaf(name: &OsStr) -> bool {
    (name.to_str()).is_some_and(|name| name.parse::<u32>().is_ok() || name.starts_with(COMMAND))
}

fn left_empty_removed(cgroup: &Path, removes: fn(&OsStr) -> bool) -> io::Result<()> {
    for entry in std::fs::read_dir(cgroup)? {
        let entry = entry?;
        if removes(&entry.file_name()) {
            let _still_held = std::fs::remove_dir(entry.path());
        }
    }
    Ok(())
}

/// Runs a command that ends with the halo and has no keeper, in a leaf of its own in `group`.
pub(crate) fn output_in(group: &Path, mut command: Command) -> io::Result<Output> {
    static STARTED: AtomicU64 = AtomicU64::new(0);
    let started = STARTED.fetch_add(1, Ordering::Relaxed);
    let leaf = group.join(format!("{COMMAND}{started}"));
    let entrance = held_alone(group)?;
    left_empty_removed(group, is_a_leaf)?;
    std::fs::create_dir_all(&leaf)?;
    let procs = File::create(leaf.join(PROCS))?;
    // SAFETY: the hook calls only write, which is async-signal-safe.
    unsafe {
        command.pre_exec(move || Ok(rustix::io::write(&procs, b"0").map(drop)?));
    }
    let piped = (command.stdin(Stdio::null()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let running = piped.spawn();
    drop(entrance);
    let output = running?.wait_with_output();
    let _still_held = std::fs::remove_dir(&leaf);
    output
}

fn in_a_leaf_of_its_own(keepers: &Path, oom: &Path) -> Result<(), String> {
    let unentered = |error: io::Error| {
        format!(
            "no run enters the cgroup {}: {error}; {DELEGATE}",
            keepers.display()
        )
    };
    let pid = std::process::id().to_string();
    let own = keepers.join(&pid);
    let entrance = held_alone(keepers).map_err(unentered)?;
    left_empty_removed(keepers, is_a_leaf).map_err(unentered)?;
    made(&own)?;
    written(&own.join(PROCS), &pid)?;
    drop(entrance);
    std::fs::write(oom, OOM_SCORE_ADJ_MAX).map_err(|error| {
        format!(
            "the run is not marked the first the kernel takes when memory runs out: {}: {error}",
            oom.display()
        )
    })
}

fn entered(leaf: Option<(&Path, &Path)>, cpus: Option<&CpuList>) -> Result<(), String> {
    if let Some((keepers, oom)) = leaf {
        in_a_leaf_of_its_own(keepers, oom)?;
    }
    onto(cpus).map_err(|error| format!("the run does not move onto the run_cpus: {error}"))
}

pub fn enter(
    leaf: Option<(PathBuf, PathBuf)>,
    cpus: Option<CpuList>,
    command: Vec<OsString>,
) -> Result<(), String> {
    let (program, args) = command.split_first().ok_or("enter names no command")?;
    let leaf = leaf.as_ref().map(|(keepers, oom)| (&**keepers, &**oom));
    entered(leaf, cpus.as_ref())?;
    let error = Command::new(program).args(args).exec();
    Err(format!(
        "{} does not start: {error}",
        program.to_string_lossy()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn the_halos_own_cgroup_is_its_cgroup_v2_line_and_a_v1_only_list_names_none() {
        let listed = "1:name=systemd:/old\n0::/system.slice/halo-f2.service\n";
        assert_eq!(
            own(listed).unwrap(),
            Path::new("/system.slice/halo-f2.service")
        );
        assert!(own("1:name=systemd:/old\n").is_err());
    }

    #[test]
    fn a_halo_started_in_its_services_halo_leaf_protects_it_beside_runs_that_share_the_cpu_alike() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(HALO)).unwrap();
        let own = Path::new("/system.slice/halo-f2.service/halo");
        let keepers = split(mount.path(), own).unwrap();
        assert!(!unit.join("halo/cgroup.procs").exists());
        assert_eq!(read(&unit.join("halo/memory.min")), "max");
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "+memory");
        assert_eq!(keepers, unit.join("keepers"));
        let left = keepers.join("4021");
        std::fs::create_dir(&left).unwrap();
        let group = group_of(&keepers, HALO_KEY).unwrap();
        assert_eq!(group, keepers.join(HALO_KEY));
        assert!(!left.exists(), "a leaf an earlier halo left is removed");
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), CPU);
        for cgroup in [&keepers, &group] {
            assert_eq!(read(&cgroup.join(SUBTREE_CONTROL)), MEMORY);
        }
    }

    const HALO_KEY: &str = "0f3a";

    #[test]
    fn a_group_is_held_to_what_the_owner_lends_and_let_go_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let limits = [CPU_MAX, SWAP_MAX, MEMORY_MAX];
        let now = || limits.map(|file| read(&dir.path().join(file)));
        for file in limits {
            std::fs::write(dir.path().join(file), "").unwrap();
        }
        let lent = Share {
            cpu: Some(1920),
            memory: Some(64 << 30),
            disk: Some(200 << 30),
        };
        held_to(dir.path(), &lent).unwrap();
        assert_eq!(now(), ["1920000 100000", "0", "68719476736"]);
        held_to(dir.path(), &Share::default()).unwrap();
        assert_eq!(now(), [UNLIMITED; 3]);
    }

    #[test]
    fn a_group_without_a_controller_is_lent_whole_and_says_a_limit_it_does_not_keep() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("group");
        std::fs::create_dir(&bare).unwrap();
        held_to(&bare, &Share::default()).unwrap();
        assert_eq!(std::fs::read_dir(&bare).unwrap().count(), 0);
        let lent = Share {
            cpu: Some(100),
            ..Share::default()
        };
        std::fs::create_dir(bare.join(CPU_MAX)).unwrap();
        assert!(held_to(&bare, &lent).unwrap_err().contains(CPU_MAX));
    }

    #[test]
    fn the_most_a_group_can_be_held_to_is_the_computer_or_what_holds_the_cgroups_it_lies_in() {
        let dir = tempfile::tempdir().unwrap();
        let service = dir.path().join("halo.service");
        let group = service.join(KEEPERS).join(HALO_KEY);
        std::fs::create_dir_all(&group).unwrap();
        let most = || most_of(&group, 24, Some(125 << 30));
        assert_eq!(most(), Share::default(), "no controller, no limit to keep");
        std::fs::write(group.join(CPU_MAX), "max 100000\n").unwrap();
        std::fs::write(group.join(MEMORY_MAX), "max\n").unwrap();
        let whole = Share {
            cpu: Some(2400),
            memory: Some(125 << 30),
            disk: None,
        };
        assert_eq!(most(), whole);
        std::fs::write(service.join(CPU_MAX), "1920000 100000\n").unwrap();
        std::fs::write(service.join(MEMORY_MAX), "1073741824\n").unwrap();
        let bounded = Share {
            cpu: Some(1920),
            memory: Some(1 << 30),
            disk: None,
        };
        assert_eq!(most(), bounded);
    }

    #[test]
    fn a_command_without_a_keeper_runs_in_a_leaf_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "echo said; exit 3"]);
        let ran = output_in(dir.path(), command).unwrap();
        assert_eq!(ran.status.code(), Some(3));
        assert_eq!(ran.stdout, b"said\n");
        let leaves: Vec<PathBuf> = (std::fs::read_dir(dir.path()).unwrap())
            .map(|entry| entry.unwrap().path())
            .collect();
        let [leaf] = &leaves[..] else {
            panic!("{leaves:?}");
        };
        assert!(is_a_leaf(leaf.file_name().unwrap()));
        assert_eq!(read(&leaf.join(PROCS)), "0", "it moves itself");
    }

    #[test]
    fn a_computer_that_hands_the_halo_no_cpu_controller_still_runs_beside_a_protected_halo() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(HALO)).unwrap();
        std::fs::create_dir_all(unit.join("keepers").join(SUBTREE_CONTROL)).unwrap();
        let own = Path::new("/system.slice/halo-f2.service/halo");
        let keepers = split(mount.path(), own).unwrap();
        assert_eq!(keepers, unit.join("keepers"));
        assert!(handed_down(CPU, &[&unit, &keepers]).is_err());
        assert!(group_of(&keepers, HALO_KEY).unwrap().is_dir());
        assert_eq!(read(&unit.join("halo/memory.min")), "max");
    }

    #[test]
    fn a_halo_that_ended_beside_a_live_keeper_leaves_a_cgroup_that_takes_the_next_one() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        let keepers = unit.join(KEEPERS);
        let group = keepers.join(HALO_KEY);
        let living = holding(&group, "11");
        holding(&keepers, "12");
        std::fs::write(group.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        std::fs::write(keepers.join(SUBTREE_CONTROL), "cpu\n").unwrap();
        std::fs::write(unit.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service/.control");
        unsplit(mount.path(), own).unwrap();
        assert_eq!(read(&group.join(SUBTREE_CONTROL)), "-cpu -memory");
        assert_eq!(read(&keepers.join(SUBTREE_CONTROL)), "-cpu");
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "-cpu -memory");
        assert_eq!(read(&living.join(PROCS)), "11");
    }

    #[test]
    fn a_cgroup_is_unsplit_from_its_keepers_up_as_the_kernel_takes_it() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(unit.join(KEEPERS).join(SUBTREE_CONTROL)).unwrap();
        std::fs::write(unit.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service/.control");
        assert!(unsplit(mount.path(), own).is_err());
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "cpu memory\n");
    }

    #[test]
    fn a_halo_that_ended_before_it_split_leaves_nothing_to_undo() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(&unit).unwrap();
        std::fs::write(unit.join(SUBTREE_CONTROL), "\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service/.control");
        unsplit(mount.path(), own).unwrap();
        assert_eq!(read(&unit.join(SUBTREE_CONTROL)), "\n");
    }

    #[test]
    fn unsplit_outside_a_services_control_leaf_turns_nothing_off() {
        let mount = tempfile::tempdir().unwrap();
        let slice = mount.path().join("system.slice");
        std::fs::create_dir_all(slice.join("halo-f2.service")).unwrap();
        std::fs::write(slice.join(SUBTREE_CONTROL), "cpu memory\n").unwrap();
        let own = Path::new("/system.slice/halo-f2.service");
        let refused = unsplit(mount.path(), own).unwrap_err();
        assert!(refused.contains("ExecStopPost"), "{refused}");
        assert_eq!(read(&slice.join(SUBTREE_CONTROL)), "cpu memory\n");
    }

    #[test]
    fn a_halo_whose_service_delegates_it_no_cgroup_is_told_so() {
        let mount = tempfile::tempdir().unwrap();
        let own = Path::new("/system.slice/halo-f2.service/halo");
        std::fs::write(mount.path().join("system.slice"), "").unwrap();
        let refused = split(mount.path(), own).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[test]
    fn a_halo_its_service_starts_outside_the_halo_leaf_is_told_the_subgroup_it_needs() {
        let mount = tempfile::tempdir().unwrap();
        let unit = mount.path().join("system.slice/halo-f2.service");
        std::fs::create_dir_all(&unit).unwrap();
        let own = Path::new("/system.slice/halo-f2.service");
        let refused = split(mount.path(), own).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
        assert_eq!(std::fs::read_dir(&unit).unwrap().count(), 0);
    }

    #[test]
    fn a_process_the_user_manager_scopes_leads_itself_into_the_leaf_its_halo_splits() {
        let mount = tempfile::tempdir().unwrap();
        let scope = Path::new("/user.slice/user-1000.slice/user@1000.service/run-u7.scope");
        std::fs::create_dir_all(at(mount.path(), scope)).unwrap();
        assert!(!in_halo_leaf(scope));
        let procs = led(mount.path(), scope).unwrap();
        assert_eq!(read(&procs), std::process::id().to_string());
        let leaf = scope.join(HALO);
        assert!(in_halo_leaf(&leaf));
        let keepers = split(mount.path(), &leaf).unwrap();
        assert_eq!(keepers, at(mount.path(), scope).join(KEEPERS));
    }

    fn says(script: String) -> Spawned {
        let mut anchor = Spawned::new("sh");
        anchor.arg("-c").arg(script);
        anchor
    }

    const SLICE: &str = "/user.slice/user-1000.slice/user@1000.service/app.slice";
    const APP: &str = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-org.chromium.Chromium-7684.scope";

    fn anchor_in(scope: &str) -> impl Fn() -> Spawned {
        let leaf = format!("{SLICE}/{scope}/{HALO}");
        move || says(format!("echo {leaf}; read _"))
    }

    fn refuses() -> Spawned {
        says("exit 1".to_owned())
    }

    #[tokio::test]
    async fn runs_beside_another_programs_process_get_a_scope_an_anchor_keeps_while_it_lives() {
        let mount = tempfile::tempdir().unwrap();
        let mount = mount.path();
        let app = Path::new(APP);
        let mut lent = Scopes::none();
        for scope in ["run-u7.scope", "run-u9.scope"] {
            let runs = at(mount, Path::new(SLICE)).join(scope).join(KEEPERS);
            std::fs::create_dir_all(runs.with_file_name(HALO)).unwrap();
            let keepers = keepers_beside(mount, app, HALO_KEY, &mut lent, anchor_in(scope)).await;
            assert_eq!(keepers.unwrap(), runs);
            let again = keepers_beside(mount, app, "77aa", &mut lent, refuses).await;
            assert_eq!(
                again.unwrap(),
                runs,
                "one scope for every halo of a process"
            );
            let anchor = &mut lent.shared.as_mut().unwrap().anchor;
            drop(anchor.stdin.take());
            anchor.wait().await.unwrap();
        }
        assert!(!at(mount, app).exists(), "the app stays as it is");
    }

    /// The scope of an earlier start of a halo, with runs of it that go on or none.
    fn started_before(mount: &Path, scope: &str, halo: &str, goes_on: bool) -> PathBuf {
        let scope = at(mount, Path::new(SLICE)).join(scope);
        let group = scope.join(KEEPERS).join(halo);
        std::fs::create_dir_all(&group).unwrap();
        std::fs::create_dir_all(scope.join(HALO)).unwrap();
        let events = format!("populated {}\nfrozen 0\n", u8::from(goes_on));
        std::fs::write(group.join(EVENTS), events).unwrap();
        scope
    }

    #[tokio::test]
    async fn each_halo_of_a_process_goes_on_in_the_scope_where_its_own_runs_do() {
        let mount = tempfile::tempdir().unwrap();
        let mount = mount.path();
        started_before(mount, "run-u3.scope", HALO_KEY, false);
        let of_one = started_before(mount, "run-u4.scope", HALO_KEY, true);
        let of_another = started_before(mount, "run-u5.scope", "77aa", true);
        let now = at(mount, Path::new(SLICE)).join("run-u9.scope");
        std::fs::create_dir_all(now.join(HALO)).unwrap();
        let leading = format!("{SLICE}/run-u9.scope/{HALO}");
        for own in [Path::new(&leading), Path::new(APP)] {
            let mut lent = Scopes::none();
            for (halo, scope) in [("0001", &now), (HALO_KEY, &of_one), ("77aa", &of_another)] {
                let anchor = anchor_in("run-u9.scope");
                let keepers = keepers_beside(mount, own, halo, &mut lent, anchor).await;
                assert_eq!(keepers.unwrap(), scope.join(KEEPERS), "{halo}");
                let Some(again) = lent.earlier.get(halo) else {
                    assert_eq!(halo, "0001");
                    continue;
                };
                let anchor = again.anchor.id().unwrap().to_string();
                assert_eq!(read(&scope.join(HALO).join(PROCS)), anchor);
                let kept = keepers_beside(mount, own, halo, &mut lent, refuses).await;
                assert_eq!(kept.unwrap(), scope.join(KEEPERS), "it stays there");
            }
        }
    }

    #[tokio::test]
    async fn a_halo_that_reaches_its_earlier_scope_no_more_goes_on_in_its_own() {
        let mount = tempfile::tempdir().unwrap();
        let going = started_before(mount.path(), "run-u4.scope", HALO_KEY, true);
        std::fs::remove_dir(going.join(HALO)).unwrap();
        let leaf = format!("{SLICE}/run-u9.scope/{HALO}");
        let own = Path::new(&leaf);
        let now = at(mount.path(), own);
        std::fs::create_dir_all(&now).unwrap();
        let mut lent = Scopes::none();
        let anchor = anchor_in("run-u9.scope");
        let keepers = keepers_beside(mount.path(), own, HALO_KEY, &mut lent, anchor).await;
        assert_eq!(keepers.unwrap(), now.with_file_name(KEEPERS));
        assert!(lent.earlier.is_empty());
    }

    #[test]
    fn every_scope_a_halos_runs_are_left_apart_in_is_named_and_a_service_joins_none() {
        let mount = tempfile::tempdir().unwrap();
        let mount = mount.path();
        for scope in ["run-u5.scope", "run-u4.scope"] {
            started_before(mount, scope, HALO_KEY, true);
        }
        let of = |scope: &str| Path::new(SLICE).join(scope);
        let from = |unit: &str| earlier(mount, &of(unit).join(HALO), HALO_KEY);
        let (first, second) = (of("run-u4.scope"), of("run-u5.scope"));
        assert_eq!(
            from("run-u9.scope"),
            (Some(first.clone()), vec![second.clone()])
        );
        assert_eq!(
            from("run-u5.scope"),
            (None, vec![first]),
            "its own runs keep it"
        );
        assert_eq!(from("compute-halo.service"), (None, Vec::new()));
    }

    #[tokio::test]
    async fn a_computer_whose_systemd_lends_no_scope_says_what_it_answered() {
        let mount = tempfile::tempdir().unwrap();
        let app = Path::new("/user.slice/user-1000.slice/session-3.scope");
        let refuses = || says("echo Failed to connect to user scope bus >&2; exit 1".to_owned());
        let lent = &mut Scopes::none();
        let refused = keepers_beside(mount.path(), app, HALO_KEY, lent, refuses).await;
        let refused = refused.unwrap_err();
        assert!(refused.contains("connect to user scope bus"), "{refused}");
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[test]
    fn a_process_whose_scope_is_not_delegated_to_it_is_told_where_to_start() {
        let mount = tempfile::tempdir().unwrap();
        let scope = Path::new("/user.slice/user-1000.slice/session-3.scope");
        std::fs::write(mount.path().join("user.slice"), "").unwrap();
        let refused = led(mount.path(), scope).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[test]
    fn a_scoped_start_runs_the_same_image_through_lead_with_every_word_it_was_started_with() {
        let image = Path::new("/home/kim/.ducktape/bin/ducktape");
        let line = ["--workspace", "/home/kim/.ducktape/w", "run"].map(OsString::from);
        let words = delegated_scope(image, line);
        let expected: Vec<OsString> = [
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "-p",
            "Delegate=yes",
            "--",
            "/home/kim/.ducktape/bin/ducktape",
            "lead",
            "--",
            "/home/kim/.ducktape/bin/ducktape",
            "--workspace",
            "/home/kim/.ducktape/w",
            "run",
        ]
        .map(OsString::from)
        .into();
        assert_eq!(words, expected);
    }

    fn holding(keepers: &Path, pid: &str) -> PathBuf {
        let cgroup = keepers.join(pid);
        std::fs::create_dir_all(&cgroup).unwrap();
        std::fs::write(cgroup.join(PROCS), pid).unwrap();
        cgroup
    }

    #[test]
    fn a_run_enters_a_leaf_of_its_own_marked_the_first_the_kernel_takes_and_removes_those_left() {
        let dir = tempfile::tempdir().unwrap();
        let (keepers, oom) = (dir.path().join(KEEPERS), dir.path().join("oom_score_adj"));
        let going = holding(&keepers, "11");
        let left = keepers.join("12");
        std::fs::create_dir(&left).unwrap();
        std::fs::write(keepers.join(SUBTREE_CONTROL), "+cpu").unwrap();
        entered(Some((&keepers, &oom)), None).unwrap();
        let pid = std::process::id().to_string();
        assert_eq!(read(&keepers.join(&pid).join(PROCS)), pid);
        assert_eq!(read(&oom), OOM_SCORE_ADJ_MAX);
        assert!(going.is_dir());
        assert!(!left.exists());
        assert_eq!(read(&keepers.join(SUBTREE_CONTROL)), "+cpu");
        let nowhere = dir.path().join("gone");
        let refused = entered(Some((&nowhere, &oom)), None).unwrap_err();
        assert!(refused.contains(DELEGATE), "{refused}");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_run_enters_onto_its_cpus_with_a_leaf_or_none_though_its_halo_is_kept_off_them() {
        use node_home::cpus::usable;
        let dir = tempfile::tempdir().unwrap();
        let (keepers, oom) = (dir.path().join(KEEPERS), dir.path().join("oom_score_adj"));
        std::fs::create_dir(&keepers).unwrap();
        let first = usable().unwrap()[0];
        let runs = CpuList::of(vec![first]);
        for leaf in [None, Some((&*keepers, &*oom))] {
            let entering = || {
                pin(&runs.others().unwrap()).unwrap();
                entered(leaf, Some(&runs)).unwrap();
                usable().unwrap()
            };
            let on = std::thread::scope(|scope| scope.spawn(entering).join().unwrap());
            assert_eq!(on, [first]);
        }
        let pid = std::process::id().to_string();
        assert_eq!(read(&keepers.join(&pid).join(PROCS)), pid);
    }
}
