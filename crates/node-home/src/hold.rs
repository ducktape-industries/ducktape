//! A workspace's hold: the lock on its `hold` file that one process keeps while it works there,
//! and the record beside it, `hold.toml`, of who keeps it, how far a node came and how it ended.
use std::fs::File;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::FlockOperation;
use serde::{Deserialize, Serialize};

use crate::{Error, On as _, Result, Workspace, whole};

const HOLD: &str = "hold";
const RECORD: &str = "hold.toml";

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
    /// Serving its HTTP.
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
    serving: AtomicBool,
}

/// A lock on the hold, unlocked as it ends: a child process carries a closed file until its exec.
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
            Holder::Unknown => "a process of another build",
        }
    }
}

impl NodeEnded {
    pub fn of(record: Option<&Record>) -> NodeEnded {
        let Some(record) = record else {
            return NodeEnded::Failed("no process has kept this workspace".to_owned());
        };
        match record.holder {
            Holder::Run => NodeEnded::of_node(record),
            Holder::Start => NodeEnded::of_start(record),
            Holder::Join | Holder::Unknown => {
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
            Some(End::Asked)
            | Some(End::Lost { .. })
            | Some(End::Outdated { .. })
            | Some(End::Unknown)
            | None => NodeEnded::Failed(
                "the node ended before it took the workspace; its log says why".to_owned(),
            ),
        }
    }
}

impl Workspace {
    pub fn hold(&self, holder: Holder) -> Result<Hold> {
        match Lock::taken(self.hold_file()?, FlockOperation::NonBlockingLockExclusive) {
            Ok(lock) => self.kept(lock, holder),
            Err(rustix::io::Errno::WOULDBLOCK) => Err(Error::Held(self.dir().join(HOLD))),
            Err(errno) => Err(Error::io(self.dir().join(HOLD).display(), errno.into())),
        }
    }

    pub fn handed_hold(&self, handed: OwnedFd) -> Result<Hold> {
        rustix::io::fcntl_setfd(&handed, rustix::io::FdFlags::CLOEXEC)
            .map_err(|errno| Error::io("the hold this node was handed", errno.into()))?;
        self.kept(Lock::of(File::from(handed)), Holder::Run)
    }

    pub fn keeping(&self) -> Result<Keeping> {
        let looked = Lock::taken(self.hold_file()?, FlockOperation::NonBlockingLockShared);
        let record = read_record(&self.dir().join(RECORD))?;
        match looked {
            Ok(_) => Ok(Keeping::Free(record)),
            Err(rustix::io::Errno::WOULDBLOCK) => Ok(Keeping::Kept(record)),
            Err(errno) => Err(Error::io(self.dir().join(HOLD).display(), errno.into())),
        }
    }

    pub fn let_go(&self) -> Result<Option<Record>> {
        let path = self.dir().join(HOLD);
        let _looked = Lock::taken(self.hold_file()?, FlockOperation::LockShared)
            .map_err(|errno| Error::io(path.display(), errno.into()))?;
        read_record(&self.dir().join(RECORD))
    }

    fn kept(&self, lock: Lock, holder: Holder) -> Result<Hold> {
        let hold = Hold {
            lock,
            record: self.dir().join(RECORD),
            holder,
            serving: AtomicBool::new(false),
        };
        hold.write(None)?;
        Ok(hold)
    }

    fn hold_file(&self) -> Result<File> {
        std::fs::create_dir_all(self.dir()).on(self.dir().display())?;
        let path = self.dir().join(HOLD);
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .on(path.display())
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

    use super::{End, FlockOperation, Holder, Keeping, Lock, NodeEnded, Phase, Record};
    use crate::{Error, Workspace};

    fn home() -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let home = Workspace::at(dir.path().join("home"));
        (dir, home)
    }

    fn record(holder: Holder, phase: Phase, end: Option<End>) -> Record {
        let pid = 1;
        Record {
            holder,
            pid,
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
            let file = home.hold_file().unwrap();
            let carried = file.try_clone().unwrap();
            drop(Lock::taken(file, how).unwrap());
            home.hold(Holder::Run).unwrap();
            drop(carried);
        }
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
            phase: Phase::Serving,
            end: Some(End::Asked),
        };
        assert_eq!(home.keeping().unwrap(), Keeping::Free(Some(asked.clone())));
        assert_eq!(home.let_go().unwrap(), Some(asked));
        let joining = home.hold(Holder::Join).unwrap();
        let fresh = Record {
            holder: Holder::Join,
            pid,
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
        let file = home.hold_file().unwrap();
        rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty()).unwrap();
        let held = home.handed_hold(OwnedFd::from(file)).unwrap();
        let flags = rustix::io::fcntl_getfd(&held.lock.file).unwrap();
        assert!(flags.contains(rustix::io::FdFlags::CLOEXEC));
    }
}
