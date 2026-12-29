//! A workspace's hold: the lock on its `hold` file that one process keeps while it works there,
//! and the record beside it, `hold.toml`, of who keeps it, how far a node came and how it ended.
//! Beside them stand `turn`, the lock whoever starts, stops or installs the node or halo keeps while it does,
//! with the process started last, and two words about a node that is down: `stopped-in-app`, that it was
//! stopped to stay so, and `starts-again`, the process that whoever stopped it is about to start anew.
//! A node that `start` started runs under a keeper: the hold is that process's, which hands it to each node it runs.
use std::fs::File;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::FlockOperation;
use serde::{Deserialize, Serialize};

use crate::names::{HOLD, HOLD_RECORD as RECORD, STARTS_AGAIN, STOPPED, TURN};
use crate::{Error, On as _, Result, Workspace, service, whole};

/// Who keeps a workspace's hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Holder {
    /// A node or a halo serving the workspace.
    Run,
    /// `ducktape start`, until the node it starts takes the hold over.
    Start,
    /// A halo joining a network.
    Join,
    /// Whoever takes the workspace's node off this computer.
    Remove,
    /// A holder this build does not know, as a build older or newer than this one named it.
    #[serde(other)]
    Unknown,
}

/// How far the process keeping the hold came.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// Started, and not serving yet.
    Starting,
    /// Serving its HTTP, which answers nobody before the record says this.
    Serving,
    /// A phase this build does not know.
    #[serde(other)]
    Unknown,
}

/// How the process keeping the hold said it ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "as", rename_all = "kebab-case")]
pub enum End {
    /// A signal or a shutdown asked it to stop.
    Asked,
    /// It stopped on an error it said.
    Failed { said: String },
    /// It lost what it serves on, or broke after it got on, so its keeper starts it again.
    Lost { said: String },
    /// It stopped for a core its network adopted, as builds before nodes moved to it in place did.
    Outdated { version: u64 },
    /// An end this build does not know.
    #[serde(other)]
    Unknown,
}

/// The record of the hold's keeper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub holder: Holder,
    pub pid: u32,
    /// The process that runs a node again once it is gone, where one does, else the app the node runs under, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keeper: Option<u32>,
    pub phase: Phase,
    pub end: Option<End>,
}

/// Whether a process keeps a workspace's hold now, with the record its last keeper left.
#[derive(Debug, PartialEq, Eq)]
pub enum Keeping {
    /// No process keeps it.
    Free(Option<Record>),
    /// A process keeps it.
    Kept(Option<Record>),
}

/// How a node that ran in a workspace ended, read from the record it left.
#[derive(Debug, PartialEq, Eq)]
pub enum NodeEnded {
    /// It stopped because it was asked to.
    Asked,
    /// It went away after it began serving, or ended for its keeper to start it again.
    Crashed,
    /// It could not start or stopped on an error, said here.
    Failed(String),
    /// It stopped to run the core binaries its network adopted for this protocol version.
    Outdated(u64),
}

pub struct Hold {
    lock: Lock,
    record: PathBuf,
    holder: Holder,
    keeper: Option<u32>,
    serving: AtomicBool,
}

/// The one start, stop or install of a workspace's node that goes now.
pub struct Turn {
    lock: Lock,
    path: PathBuf,
}

/// A lock on a file, unlocked as it ends: a child process carries a closed file until its exec.
struct Lock {
    file: File,
    left: bool,
}

impl Holder {
    pub fn name(self) -> &'static str {
        match self {
            Holder::Run => "run",
            Holder::Start => "start",
            Holder::Join => "join",
            Holder::Remove => "remove",
            Holder::Unknown => "a process of another build",
        }
    }
}

impl Record {
    /// Of a node that has yet to write its own.
    pub(crate) fn starting(pid: u32) -> Record {
        Record {
            holder: Holder::Run,
            pid,
            keeper: None,
            phase: Phase::Starting,
            end: None,
        }
    }

    /// The process a stop goes to: the node's keeper, which outlives it, else the node.
    pub fn process(&self) -> u32 {
        self.keeper
            .filter(|keeper| is_there(*keeper))
            .unwrap_or(self.pid)
    }

    /// Whether its process said that it ended, and not for its keeper to start it again. A keeper runs one that failed
    /// again all the same where the next start runs another core.
    pub fn is_over(&self) -> bool {
        match self.end {
            Some(End::Asked) | Some(End::Failed { .. }) | Some(End::Unknown) => true,
            Some(End::Lost { .. }) | Some(End::Outdated { .. }) | None => false,
        }
    }

    /// Whether a start wrote it, and no node has taken the hold since.
    pub(crate) fn awaits_its_node(&self) -> bool {
        self.holder == Holder::Start && self.end.is_none()
    }

    fn names(&self, process: &str) -> bool {
        let named = [Some(self.pid), self.keeper];
        process.parse().is_ok_and(|pid| named.contains(&Some(pid)))
    }
}

/// Whether the process is there, or is one that ended and nobody has read yet.
pub(crate) fn is_there(pid: u32) -> bool {
    let pid = i32::try_from(pid)
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    pid.is_some_and(|pid| rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH))
}

impl NodeEnded {
    pub fn of(record: Option<&Record>) -> NodeEnded {
        let Some(record) = record else {
            return NodeEnded::Failed("no process has kept this workspace".to_owned());
        };
        match record.holder {
            Holder::Run => NodeEnded::of_node(record),
            Holder::Start => NodeEnded::of_start(record),
            Holder::Join | Holder::Remove | Holder::Unknown => {
                let holder = record.holder.name();
                NodeEnded::Failed(format!("{holder} kept this workspace last"))
            }
        }
    }

    fn of_node(record: &Record) -> NodeEnded {
        match (&record.end, record.phase) {
            (Some(End::Asked), _) => NodeEnded::Asked,
            (Some(End::Failed { said }), _) => NodeEnded::Failed(said.clone()),
            (Some(End::Lost { .. }), _) => NodeEnded::Crashed,
            (Some(End::Outdated { version }), _) => NodeEnded::Outdated(*version),
            (Some(End::Unknown), _) => {
                NodeEnded::Failed("a newer build ended it; its log says why".to_owned())
            }
            (None, Phase::Serving) => NodeEnded::Crashed,
            (None, Phase::Starting | Phase::Unknown) => {
                NodeEnded::Failed("it ended before it began serving; its log says why".to_owned())
            }
        }
    }

    fn of_start(record: &Record) -> NodeEnded {
        match &record.end {
            Some(End::Failed { said }) => NodeEnded::Failed(said.clone()),
            Some(End::Asked) => NodeEnded::Asked,
            Some(End::Lost { .. }) | Some(End::Outdated { .. }) | Some(End::Unknown) | None => {
                NodeEnded::Failed(
                    "the node ended before it took the workspace; its log says why".to_owned(),
                )
            }
        }
    }
}

impl Workspace {
    pub fn hold(&self, holder: Holder) -> Result<Hold> {
        let path = self.dir().join(HOLD);
        let file = self.lock_file(HOLD)?;
        let taken = taken_alone(&file).map_err(|errno| Error::io(path.display(), errno.into()))?;
        let keeper = match holder {
            Holder::Run => service::keeper(),
            Holder::Start | Holder::Join | Holder::Remove | Holder::Unknown => None,
        };
        match taken {
            true => self.kept(Lock::of(file), holder, keeper),
            false => Err(Error::Held(path)),
        }
    }

    pub fn handed_hold(&self, handed: OwnedFd) -> Result<Hold> {
        rustix::io::fcntl_setfd(&handed, rustix::io::FdFlags::CLOEXEC)
            .map_err(|errno| Error::io("the hold this node was handed", errno.into()))?;
        let keeper = service::keeper();
        let lock = Lock {
            file: File::from(handed),
            left: keeper.is_some(),
        };
        self.kept(lock, Holder::Run, keeper)
    }

    /// Whether a process keeps the hold now. A look makes nothing: a workspace that is gone is free, and stays gone.
    pub fn keeping(&self) -> Result<Keeping> {
        let Some(file) = self.hold_there()? else {
            return Ok(Keeping::Free(self.record()?));
        };
        let looked = Lock::taken(file, FlockOperation::NonBlockingLockShared);
        let record = self.record()?;
        match looked {
            Ok(_) => Ok(Keeping::Free(record)),
            Err(rustix::io::Errno::WOULDBLOCK) => Ok(Keeping::Kept(record)),
            Err(errno) => Err(Error::io(self.dir().join(HOLD).display(), errno.into())),
        }
    }

    /// Waits until no process keeps the hold, and answers the record its last keeper left. It makes nothing either.
    pub fn let_go(&self) -> Result<Option<Record>> {
        let path = self.dir().join(HOLD);
        let looked = self
            .hold_there()?
            .map(|file| Lock::taken(file, FlockOperation::LockShared));
        let _looked = looked
            .transpose()
            .map_err(|errno| Error::io(path.display(), errno.into()))?;
        self.record()
    }

    /// Waits until nobody else starts, stops or installs this workspace's node, and keeps them waiting. It is for whoever
    /// has a node run here, so it makes the workspace where there is none.
    pub fn turn(&self) -> Result<Turn> {
        self.turn_of(self.lock_file(TURN)?)
    }

    /// As [`Workspace::turn`], for whoever ends the node: none where the workspace is gone, which stays gone.
    pub fn turn_to_end(&self) -> Result<Option<Turn>> {
        let path = self.dir().join(TURN);
        there(opened(&path, true))
            .on(path.display())?
            .map(|file| self.turn_of(file))
            .transpose()
    }

    fn turn_of(&self, file: File) -> Result<Turn> {
        let path = self.dir().join(TURN);
        let lock = Lock::taken(file, FlockOperation::LockExclusive)
            .map_err(|errno| Error::io(path.display(), errno.into()))?;
        Ok(Turn { lock, path })
    }

    /// Whether a process ever kept this workspace.
    pub fn was_kept(&self) -> bool {
        self.dir().join(RECORD).exists()
    }

    /// Whether the node was stopped to stay so. The next one to take the hold ends that.
    pub fn stays_stopped(&self) -> bool {
        self.dir().join(STOPPED).exists()
    }

    pub fn keep_stopped(&self, stopped: bool) -> Result<()> {
        let path = self.dir().join(STOPPED);
        match stopped {
            true => std::fs::write(&path, b"").on(path.display()),
            false => gone(&path),
        }
    }

    /// Says that the process `pid`, about to be asked to stop, is stopped only to be started again, so whoever hears
    /// it end asked reads that it was lost.
    pub(crate) fn starts_again(&self, pid: u32) -> Result<()> {
        whole::replace(&self.dir().join(STARTS_AGAIN), pid.to_string().as_bytes())
    }

    /// The record as its holder wrote it.
    pub(crate) fn written(&self) -> Result<Option<Record>> {
        read_record(&self.dir().join(RECORD))
    }

    fn record(&self) -> Result<Option<Record>> {
        let Some(record) = self.written()? else {
            return Ok(None);
        };
        let starts_again = std::fs::read_to_string(self.dir().join(STARTS_AGAIN));
        let is_started_again = starts_again.is_ok_and(|pid| record.names(&pid));
        let end = match record.end {
            Some(End::Asked) if is_started_again => Some(End::Lost {
                said: "it was stopped to be started again".to_owned(),
            }),
            end => end,
        };
        Ok(Some(Record { end, ..record }))
    }

    fn kept(&self, lock: Lock, holder: Holder, keeper: Option<u32>) -> Result<Hold> {
        let hold = Hold {
            lock,
            record: self.dir().join(RECORD),
            holder,
            keeper,
            serving: AtomicBool::new(false),
        };
        hold.write(None)?;
        self.keep_stopped(false)?;
        gone(&self.dir().join(STARTS_AGAIN))?;
        Ok(hold)
    }

    fn lock_file(&self, name: &str) -> Result<File> {
        std::fs::create_dir_all(self.dir()).on(self.dir().display())?;
        let path = self.dir().join(name);
        opened(&path, true).on(path.display())
    }

    fn hold_there(&self) -> Result<Option<File>> {
        let path = self.dir().join(HOLD);
        there(opened(&path, false)).on(path.display())
    }
}

fn opened(path: &Path, make: bool) -> std::io::Result<File> {
    std::fs::OpenOptions::new()
        .create(make)
        .truncate(false)
        .write(true)
        .open(path)
}

fn there(opened: std::io::Result<File>) -> std::io::Result<Option<File>> {
    match opened {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        opened => opened.map(Some),
    }
}

/// Locks `file` for its process alone, or answers that another keeps it so: one that only looks is gone in a moment.
fn taken_alone(file: &File) -> rustix::io::Result<bool> {
    loop {
        match rustix::fs::flock(file, FlockOperation::NonBlockingLockExclusive) {
            Err(rustix::io::Errno::WOULDBLOCK) => {}
            answered => return answered.map(|()| true),
        }
        match rustix::fs::flock(file, FlockOperation::NonBlockingLockShared) {
            Err(rustix::io::Errno::WOULDBLOCK) => return Ok(false),
            answered => answered?,
        }
        rustix::fs::flock(file, FlockOperation::Unlock)?;
        std::thread::yield_now();
    }
}

fn gone(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(Error::io(path.display(), error))
        }
        _ => Ok(()),
    }
}

impl Turn {
    /// Keeps which process the node was started as, until that one takes the hold and says so itself.
    pub(crate) fn starts(&self, pid: u32) -> Result<()> {
        use std::os::unix::fs::FileExt as _;
        let pid = pid.to_string();
        let emptied = self.lock.file.set_len(0);
        let kept = emptied.and_then(|()| self.lock.file.write_all_at(pid.as_bytes(), 0));
        kept.on(self.path.display())
    }

    /// The process started last, while it is there.
    pub(crate) fn started(&self) -> Result<Option<u32>> {
        let kept = std::fs::read_to_string(&self.path).on(self.path.display())?;
        Ok(kept.parse().ok().filter(|pid| is_there(*pid)))
    }

    /// Whether the process started last is one that `record` names, there still or gone.
    pub(crate) fn started_last(&self, record: &Record) -> Result<bool> {
        let kept = std::fs::read_to_string(&self.path).on(self.path.display())?;
        Ok(record.names(&kept))
    }
}

impl Lock {
    fn of(file: File) -> Lock {
        let left = false;
        Lock { file, left }
    }

    fn taken(file: File, how: FlockOperation) -> rustix::io::Result<Lock> {
        rustix::fs::flock(&file, how)?;
        Ok(Lock::of(file))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        if !self.left {
            let _ = rustix::fs::flock(&self.file, FlockOperation::Unlock);
        }
    }
}

impl Hold {
    pub fn handed(&self) -> Result<OwnedFd> {
        let path = self.record.with_file_name(HOLD);
        let held = self.lock.file.try_clone().on(path.display())?;
        Ok(OwnedFd::from(held))
    }

    pub fn left_to_another_process(mut self) {
        self.lock.left = true;
    }

    pub fn serving(&self) -> Result<()> {
        self.serving.store(true, Ordering::Relaxed);
        self.write(None)
    }

    /// Has the record say that a node starts, for one the holder runs.
    pub(crate) fn starts(&self) -> Result<()> {
        self.write(None)
    }

    /// Whether this holder still keeps the hold once a process it handed it to ended, which may have let it go.
    pub(crate) fn is_kept_on(&self) -> Result<bool> {
        let path = self.record.with_file_name(HOLD);
        taken_alone(&self.lock.file).map_err(|errno| Error::io(path.display(), errno.into()))
    }

    pub fn ended(&self, end: End) -> Result<()> {
        self.write(Some(end))
    }

    fn write(&self, end: Option<End>) -> Result<()> {
        let phase = match self.serving.load(Ordering::Relaxed) {
            true => Phase::Serving,
            false => Phase::Starting,
        };
        let record = Record {
            holder: self.holder,
            pid: std::process::id(),
            keeper: self.keeper,
            phase,
            end,
        };
        let text = toml::to_string(&record)
            .map_err(|error| Error::io(self.record.display(), std::io::Error::other(error)))?;
        whole::replace(&self.record, text.as_bytes())
    }
}

fn read_record(path: &Path) -> Result<Option<Record>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(path.display(), error)),
    };
    let record = toml::from_str(&text)
        .map_err(|error| Error::Corrupt(format!("{}: {error}", path.display())))?;
    Ok(Some(record))
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;

    use super::{End, FlockOperation, HOLD, Holder, Keeping, Lock, NodeEnded, Phase, Record};
    use crate::{Error, Workspace};

    fn home() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let home = Workspace::at(dir.path().join("home"));
        (dir, home)
    }

    fn record(holder: Holder, phase: Phase, end: Option<End>) -> Record {
        let (pid, keeper) = (1, None);
        Record {
            holder,
            pid,
            keeper,
            phase,
            end,
        }
    }

    #[test]
    fn a_home_is_held_by_one_holder_at_a_time_and_free_once_it_lets_go() {
        let (dir, home) = home();
        let held = home.hold(Holder::Run).unwrap();
        let path = dir.path().join("home").join("hold");
        assert!(matches!(home.hold(Holder::Join), Err(Error::Held(refused)) if refused == path));
        drop(held);
        home.hold(Holder::Join).unwrap();
    }

    #[test]
    fn a_hold_that_ended_lets_the_next_in_though_a_child_process_still_carries_it() {
        let (_dir, home) = home();
        let held = home.hold(Holder::Run).unwrap();
        let carried = held.handed().unwrap();
        drop(held);
        home.hold(Holder::Run).unwrap();
        drop(carried);
    }

    #[test]
    fn a_look_that_ended_keeps_nobody_out_though_a_child_process_still_carries_it() {
        for how in [
            FlockOperation::NonBlockingLockShared,
            FlockOperation::LockShared,
        ] {
            let (_dir, home) = home();
            let file = home.lock_file(HOLD).unwrap();
            let carried = file.try_clone().unwrap();
            drop(Lock::taken(file, how).unwrap());
            home.hold(Holder::Run).unwrap();
            drop(carried);
        }
    }

    #[test]
    fn a_look_makes_neither_a_workspace_nor_a_hold() {
        let (dir, home) = home();
        let looks_free = || {
            assert_eq!(home.keeping().unwrap(), Keeping::Free(None));
            assert_eq!(home.let_go().unwrap(), None);
        };
        looks_free();
        assert!(home.turn_to_end().unwrap().is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        std::fs::create_dir(home.dir()).unwrap();
        looks_free();
        assert_eq!(std::fs::read_dir(home.dir()).unwrap().count(), 0);
        assert!(home.turn_to_end().unwrap().is_some());
    }

    #[test]
    fn each_holder_writes_the_record_afresh_and_whole_and_a_look_writes_nothing() {
        let (_dir, home) = home();
        let held = home.hold(Holder::Run).unwrap();
        held.serving().unwrap();
        held.ended(End::Asked).unwrap();
        drop(held);
        let pid = std::process::id();
        let asked = Record {
            holder: Holder::Run,
            pid,
            keeper: None,
            phase: Phase::Serving,
            end: Some(End::Asked),
        };
        assert_eq!(home.keeping().unwrap(), Keeping::Free(Some(asked.clone())));
        assert_eq!(home.let_go().unwrap(), Some(asked));
        let joining = home.hold(Holder::Join).unwrap();
        let fresh = Record {
            holder: Holder::Join,
            pid,
            keeper: None,
            phase: Phase::Starting,
            end: None,
        };
        assert_eq!(home.keeping().unwrap(), Keeping::Kept(Some(fresh)));
        drop(joining);
    }

    #[test]
    fn a_node_taking_a_handed_hold_names_itself_where_start_named_only_start() {
        let (_dir, home) = home();
        let starting = home.hold(Holder::Start).unwrap();
        let Keeping::Kept(Some(record)) = home.keeping().unwrap() else {
            panic!("start keeps the hold and names itself");
        };
        assert_eq!(record.holder, Holder::Start);
        let handed = starting.handed().unwrap();
        starting.left_to_another_process();
        let node = home.handed_hold(handed).unwrap();
        let Keeping::Kept(Some(record)) = home.keeping().unwrap() else {
            panic!("the node keeps the hold and names itself");
        };
        assert_eq!(record.holder, Holder::Run);
        assert_eq!(record.pid, std::process::id());
        drop(node);
    }

    #[test]
    fn a_watcher_hears_how_the_node_ended_once_it_lets_go() {
        let (_dir, home) = home();
        let held = home.hold(Holder::Run).unwrap();
        let watching = {
            let home = home.clone();
            std::thread::spawn(move || home.let_go().unwrap())
        };
        let said = "the disk is full".to_owned();
        held.ended(End::Failed { said: said.clone() }).unwrap();
        drop(held);
        let record = watching.join().unwrap();
        assert_eq!(NodeEnded::of(record.as_ref()), NodeEnded::Failed(said));
    }

    #[test]
    fn a_hold_is_taken_past_whoever_only_looks_at_it() {
        let (_dir, home) = home();
        let look = Lock::taken(
            home.lock_file(HOLD).unwrap(),
            FlockOperation::NonBlockingLockShared,
        );
        let taking = {
            let home = home.clone();
            std::thread::spawn(move || home.hold(Holder::Run).map(drop))
        };
        drop(look.unwrap());
        taking.join().unwrap().unwrap();
    }

    #[test]
    fn a_node_stopped_to_be_started_again_is_heard_as_lost_and_the_next_one_as_it_ends() {
        let (_dir, home) = home();
        let asked = |home: &Workspace| {
            let held = home.hold(Holder::Run).unwrap();
            held.ended(End::Asked).unwrap();
            drop(held);
        };
        home.hold(Holder::Run).unwrap();
        home.starts_again(std::process::id()).unwrap();
        let record = Record {
            end: Some(End::Asked),
            ..record(Holder::Run, Phase::Serving, None)
        };
        let of = |pid| {
            let text = toml::to_string(&Record {
                pid,
                ..record.clone()
            });
            std::fs::write(home.dir().join("hold.toml"), text.unwrap()).unwrap();
            NodeEnded::of(home.let_go().unwrap().as_ref())
        };
        assert_eq!(of(std::process::id()), NodeEnded::Crashed);
        assert_eq!(of(std::process::id() + 1), NodeEnded::Asked);
        asked(&home);
        let next = home.let_go().unwrap();
        assert_eq!(NodeEnded::of(next.as_ref()), NodeEnded::Asked);
    }

    #[test]
    fn a_stop_goes_to_the_keeper_while_that_is_there_and_else_to_the_node() {
        let (_dir, home) = home();
        let of = |keeper| Record {
            pid: std::process::id(),
            keeper,
            ..record(Holder::Run, Phase::Serving, Some(End::Asked))
        };
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        let (gone, there) = (gone.id(), gone.wait().map(|_| std::process::id()).unwrap());
        assert_eq!(of(None).process(), there);
        assert_eq!(of(Some(1)).process(), 1);
        assert_eq!(of(Some(gone)).process(), there);
        drop(home.hold(Holder::Run).unwrap());
        home.starts_again(1).unwrap();
        for (keeper, ended) in [(Some(1), NodeEnded::Crashed), (None, NodeEnded::Asked)] {
            let text = toml::to_string(&of(keeper)).unwrap();
            std::fs::write(home.dir().join("hold.toml"), text).unwrap();
            assert_eq!(NodeEnded::of(home.let_go().unwrap().as_ref()), ended);
        }
    }

    #[test]
    fn a_turn_names_the_process_started_last_while_that_is_there() {
        let (_dir, home) = home();
        assert_eq!(home.turn().unwrap().started().unwrap(), None);
        let mut gone = std::process::Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        for (pid, there) in [(std::process::id(), true), (gone.id(), false)] {
            home.turn().unwrap().starts(pid).unwrap();
            let started = home.turn().unwrap().started().unwrap();
            assert_eq!(started, there.then_some(pid));
        }
    }

    #[test]
    fn a_node_stays_stopped_until_one_takes_the_hold() {
        let (_dir, home) = home();
        drop(home.turn().unwrap());
        assert!(!home.stays_stopped());
        home.keep_stopped(true).unwrap();
        assert!(home.stays_stopped());
        drop(home.hold(Holder::Start).unwrap());
        assert!(!home.stays_stopped());
    }

    #[test]
    fn one_turn_is_waited_for_by_the_next() {
        let (_dir, home) = home();
        let first = home.turn().unwrap();
        let (told, hears) = std::sync::mpsc::channel();
        let second = {
            let (home, told) = (home.clone(), told.clone());
            std::thread::spawn(move || {
                let _turn = home.turn().unwrap();
                told.send("second").unwrap();
            })
        };
        told.send("first").unwrap();
        drop(first);
        second.join().unwrap();
        assert_eq!(hears.try_iter().collect::<Vec<_>>(), ["first", "second"]);
    }

    #[test]
    fn a_node_ends_as_its_record_says() {
        let lost = End::Lost {
            said: "the endpoint stopped".to_owned(),
        };
        let failed = End::Failed {
            said: "refused".to_owned(),
        };
        let unbound = End::Failed {
            said: "address in use".to_owned(),
        };
        let cases = [
            (
                record(Holder::Run, Phase::Serving, Some(End::Asked)),
                NodeEnded::Asked,
            ),
            (
                record(Holder::Run, Phase::Starting, Some(End::Asked)),
                NodeEnded::Asked,
            ),
            (
                record(Holder::Run, Phase::Serving, Some(lost)),
                NodeEnded::Crashed,
            ),
            (
                record(Holder::Run, Phase::Serving, None),
                NodeEnded::Crashed,
            ),
            (
                record(Holder::Run, Phase::Serving, Some(failed)),
                NodeEnded::Failed("refused".to_owned()),
            ),
            (
                record(Holder::Start, Phase::Starting, Some(unbound)),
                NodeEnded::Failed("address in use".to_owned()),
            ),
        ];
        for (record, ended) in cases {
            assert_eq!(NodeEnded::of(Some(&record)), ended);
        }
        let unserved = record(Holder::Run, Phase::Starting, None);
        assert!(matches!(
            NodeEnded::of(Some(&unserved)),
            NodeEnded::Failed(_)
        ));
        let untaken = record(Holder::Start, Phase::Starting, None);
        assert!(matches!(
            NodeEnded::of(Some(&untaken)),
            NodeEnded::Failed(_)
        ));
        let joined = record(Holder::Join, Phase::Starting, Some(End::Asked));
        assert!(matches!(NodeEnded::of(Some(&joined)), NodeEnded::Failed(_)));
        assert!(matches!(NodeEnded::of(None), NodeEnded::Failed(_)));
    }

    #[test]
    fn a_record_of_another_build_reads_past_the_words_this_one_does_not_know() {
        let (dir, home) = home();
        let recorded = |text: &str| {
            std::fs::create_dir_all(dir.path().join("home")).unwrap();
            std::fs::write(dir.path().join("home").join("hold.toml"), text).unwrap();
            NodeEnded::of(home.let_go().unwrap().as_ref())
        };
        let ended = recorded(
            "holder = \"run\"\npid = 1\nphase = \"serving\"\nsince = 9\n\n[end]\nas = \"moved\"\nto = 4\n",
        );
        assert!(matches!(ended, NodeEnded::Failed(_)), "{ended:?}");
        for holder in ["roll", "restore-archives", "mend"] {
            let kept = recorded(&format!(
                "holder = \"{holder}\"\npid = 1\nphase = \"mending\"\n"
            ));
            assert!(matches!(kept, NodeEnded::Failed(_)), "{kept:?}");
        }
    }

    #[test]
    fn a_handed_hold_is_not_passed_on_to_what_the_node_starts() {
        let (_dir, home) = home();
        let file = home.lock_file(HOLD).unwrap();
        rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).unwrap();
        let held = home.handed_hold(OwnedFd::from(file)).unwrap();
        let flags = rustix::io::fcntl_getfd(&held.lock.file).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    }
}
