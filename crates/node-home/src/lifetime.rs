//! A workspace's node from its start to its end, as this computer keeps it: started in a session of its own, apart from
//! whoever asks, or by the service manager where that keeps it; run again by its keeper for as long as a new start may
//! mend it; stopped; watched to its end. Starts, stops and installs of one workspace go one at a time.
//!
//! Its keeper is the process `start` started, on the same program: it holds the workspace and the HTTP socket for good,
//! runs the node as its own child and hands it both, so a node that goes away comes back at the address it had. A
//! process at a terminal keeps a halo the same way, where no service manager does.
use std::cell::Cell;
use std::ffi::OsString;
use std::fmt::Display;
use std::fs::OpenOptions;
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use node_seal::SetupCode;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, waitid};

use crate::adopted::Role;
use crate::adopted::moves::{self, Moves};
use crate::hold::{Turn, is_there};
use crate::release::{self, Channel, Placed};
use crate::service::{self, LOG, Standing, Unit};
use crate::{
    End, Error, Hold, Holder, Keeping, NodeEnded, Phase, Place, Record, Settings, Workspace,
    settle_sockets, signal,
};

/// A workspace's node that runs, as whoever asked for it reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub workspace: PathBuf,
    pub address: SocketAddr,
    /// What its founding asks for; none once it holds a network.
    pub setup_code: Option<String>,
    /// The process a stop goes to.
    pub pid: u32,
    /// Whether it was started now, or ran before.
    pub started: bool,
}

/// How a workspace's node ended, and the log that says more.
#[derive(Debug, PartialEq, Eq)]
pub struct Ended {
    pub node: NodeEnded,
    pub log: PathBuf,
}

/// Has the workspace's node run: by the service manager where that keeps it, else apart from whoever asks. It runs the
/// workspace's own `ducktape`, or `program` where the workspace has none.
pub fn start(workspace: &Workspace, program: &Path) -> Result<Running, String> {
    let turn = workspace.turn().map_err(said)?;
    started(workspace, program, &turn, Found::Stays)
}

/// As [`start`], for a workspace that was just given another program: a node that runs there without serving still runs
/// the one before, so it is ended and started on the new one.
pub fn start_anew(workspace: &Workspace, program: &Path) -> Result<Running, String> {
    let turn = workspace.turn().map_err(said)?;
    started(workspace, program, &turn, Found::MakesWay)
}

/// What becomes of a node that a start finds running and not serving.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    Stays,
    MakesWay,
}

fn started(
    workspace: &Workspace,
    program: &Path,
    turn: &Turn,
    found: Found,
) -> Result<Running, String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let id = service::service_id(&dir);
    loop {
        if let Some(record) = kept_by(workspace, turn)? {
            let stays = found == Found::Stays || record.phase == Phase::Serving;
            if stays {
                let address = workspace.address().map_err(said)?;
                let unsaid = || {
                    format!(
                        "{}: its node has not said yet where it answers",
                        dir.display()
                    )
                };
                return Ok(Running {
                    address: address.ok_or_else(unsaid)?,
                    workspace: dir,
                    setup_code: written(workspace.waiting_setup_code())?,
                    pid: record.process(),
                    started: false,
                });
            }
            workspace.starts_again(record.process()).map_err(said)?;
        }
        if let Some(arguments) = service::arguments(&id)? {
            return served(workspace, dir, id, arguments, turn, found);
        }
        if found == Found::MakesWay {
            makes_way(workspace, turn, None)?;
        }
        match workspace.hold(Holder::Start) {
            Ok(hold) => return apart(workspace, dir, program, hold, turn),
            Err(Error::Held(_)) => {}
            Err(error) => return Err(said(error)),
        }
    }
}

/// Stops the workspace's node, where one runs, to stay stopped until somebody starts it. A workspace that is gone stays
/// gone, and a service that still ran a node there is stopped.
pub fn stop(workspace: &Workspace) -> Result<Ended, String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let id = service::service_id(&dir);
    let Some(turn) = workspace.turn_to_end().map_err(said)? else {
        service::stop(&id)?;
        return left(workspace);
    };
    let ran = kept_by(workspace, &turn)?.is_some() || is_on_its_way(workspace);
    service::stop(&id)?;
    if let Some(record) = kept_by(workspace, &turn)? {
        ends(workspace, &record)?;
    }
    stopped(workspace, ran)
}

/// Has the workspace of a node that was stopped stay down, and say that it was asked to where the node that `ran` there
/// did not.
fn stopped(workspace: &Workspace, ran: bool) -> Result<Ended, String> {
    let record = workspace.let_go().map_err(said)?;
    let left_unsaid = ran && record.is_none_or(|record| record.end.is_none());
    if left_unsaid {
        says(workspace, Some(End::Asked))?;
    }
    let ended = left(workspace)?;
    workspace.keep_stopped(true).map_err(said)?;
    Ok(ended)
}

/// Waits until no process keeps the workspace and none that the service manager runs for it is on its way there, and
/// answers how its node ended.
pub fn watch(workspace: &Workspace) -> Result<Ended, String> {
    watched(workspace, || on_its_way(workspace))
}

fn watched(
    workspace: &Workspace,
    on_its_way: impl Fn() -> Result<Option<u32>, String>,
) -> Result<Ended, String> {
    loop {
        let record = workspace.let_go().map_err(said)?;
        let is_awaited = record.is_some_and(|record| record.awaits_its_node());
        if !is_awaited {
            return left(workspace);
        }
        let start_that_goes_now = workspace.turn_to_end().map_err(said)?;
        let node = on_its_way()?;
        drop(start_that_goes_now);
        match node {
            Some(pid) => service::exited(pid)?,
            None => return left(workspace),
        }
    }
}

/// The process the service manager runs as the workspace's node where that has yet to take the workspace, which the
/// manager does not hand it. A node that runs apart was handed it, so none of those is on its way.
fn on_its_way(workspace: &Workspace) -> Result<Option<u32>, String> {
    let record = workspace.written().map_err(said)?;
    match record.is_some_and(|record| record.awaits_its_node()) {
        true => the_managers(workspace),
        false => Ok(None),
    }
}

/// The process the service manager runs as the workspace's node now, where it keeps it.
fn the_managers(workspace: &Workspace) -> Result<Option<u32>, String> {
    let id = service::service_id(&service::workspace_dir(workspace.dir())?);
    if service::arguments(&id)?.is_none() {
        return Ok(None);
    }
    Ok(match service::standing(&id)? {
        Standing::Running(pid) => Some(pid),
        Standing::Absent | Standing::Stopped => None,
    })
}

/// Whether a node is on its way to the workspace, as far as the service manager answers whoever asks.
pub(crate) fn is_on_its_way(workspace: &Workspace) -> bool {
    on_its_way(workspace).is_ok_and(|node| node.is_some())
}

/// How the node that had the workspace last ended, once no process keeps it.
fn left(workspace: &Workspace) -> Result<Ended, String> {
    let record = workspace.let_go().map_err(said)?;
    let dir = service::workspace_dir(workspace.dir())?;
    Ok(Ended {
        node: NodeEnded::of(record.as_ref()),
        log: dir.join(LOG),
    })
}

/// Has the service manager keep the workspace's node, from now on and at each login. A node that runs apart ends only
/// once its service is defined, and runs apart again where the manager then does not take it.
pub fn install(workspace: &Workspace, program: &Path) -> Result<Running, service::Refused> {
    let turn = workspace.turn().map_err(said)?;
    let ran = kept_by(workspace, &turn)?.is_some();
    let dir = service::workspace_dir(workspace.dir())?;
    let program = workspace.own_program().unwrap_or(program.to_owned());
    let mut arguments = vec![program.display().to_string()];
    arguments.extend(run_arguments(workspace, &dir)?);
    let (http, _) = settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let unit = Unit {
        id: service::service_id(&dir),
        arguments,
        http: http.at(),
        log: dir.join(LOG),
    };
    service::keep_private(&unit.log)?;
    let (awaited, ran_apart) = (Awaited::of(workspace), Cell::new(false));
    let make_way = || {
        ran_apart.set(makes_way(workspace, &turn, None)?);
        awaited.says_so()
    };
    if let Err(refused) = service::install(&unit, make_way) {
        awaited.never_came(&refused)?;
        let down = match ran_apart.get() {
            true => service::uninstall(&unit.id)
                .and_then(|()| started(workspace, &program, &turn, Found::Stays))
                .err(),
            false => None,
        };
        return Err(match down {
            Some(why) => service::Refused::Failed(format!(
                "{refused}. The node that ran here is down now: {why}"
            )),
            None => refused,
        });
    }
    if !awaited.said_so.get() {
        awaited.says_so()?;
    }
    let pid = awaited.ran(service::run(&unit.id))?;
    turn.starts(pid).map_err(said)?;
    Ok(Running {
        workspace: dir,
        address: unit.http,
        setup_code: written(workspace.waiting_setup_code())?,
        pid,
        started: !ran,
    })
}

/// Stops the workspace's node and takes it from the service manager, also where the workspace itself is gone.
pub fn uninstall(workspace: &Workspace) -> Result<(), String> {
    let _turn = workspace.turn_to_end().map_err(said)?;
    let dir = service::workspace_dir(workspace.dir())?;
    service::uninstall(&service::service_id(&dir))
}

/// Ends the workspace's node for good, the service manager's as well as one that runs apart, and keeps the workspace, and
/// that of the halo beside it, so that neither starts there again while what this answers lasts.
pub(crate) fn ended_for_good(workspace: &Workspace) -> Result<(Turn, Vec<Hold>), String> {
    let turn = workspace.turn().map_err(said)?;
    let dir = service::workspace_dir(workspace.dir())?;
    service::uninstall(&service::service_id(&dir))?;
    if let Some(record) = kept_by(workspace, &turn)? {
        ends(workspace, &record)?;
    }
    let halo = workspace.halo();
    let beside = halo.dir().is_dir().then_some(&halo);
    let mut holds = Vec::new();
    for home in [Some(workspace), beside].into_iter().flatten() {
        holds.push(home.hold(Holder::Remove).map_err(said)?);
        home.keep_stopped(true).map_err(said)?;
    }
    Ok((turn, holds))
}

/// Gives the workspace the channel's release for its node's next start ([`release::Release::place`]), which is
/// [`start_anew`] where it was placed now. None where its node serves: that one takes another program only as its
/// network votes for it. One that whoever keeps it starts again and again without it ever serving is given it. A
/// workspace that is gone is refused, and not made again.
pub async fn renew(
    workspace: &Workspace,
    channel: &Channel,
    told: impl FnMut(u64, Option<u64>),
) -> Result<Option<Placed>, release::Refused> {
    let serves = match workspace.keeping()? {
        Keeping::Kept(Some(record)) => record.phase == Phase::Serving && !record.is_over(),
        Keeping::Kept(None) | Keeping::Free(_) => false,
    };
    if serves {
        return Ok(None);
    }
    let release = channel.newest().await?;
    release
        .place(&workspace.programs_dir(), told)
        .await
        .map(Some)
}

/// Whether `start` started this process, as the keeper of the workspace's node. Anything else starts the node itself.
pub fn is_keeper(workspace: &Workspace) -> Result<bool, String> {
    if !service::hands_a_hold() {
        return Ok(false);
    }
    let record = workspace.written().map_err(said)?;
    Ok(record.is_some_and(|record| record.holder == Holder::Start))
}

/// Keeps the workspace's node running until it has ended for good.
pub fn keep(workspace: &Workspace) -> Result<(), String> {
    let program = std::env::current_exe().map_err(on("this program's own path"))?;
    let handed = service::handed()?;
    let (Some(http), Some(hold)) = (handed.http, handed.hold) else {
        return Err("nobody handed this process a node to keep".to_owned());
    };
    let stops = signal::HandedOn::from_now().map_err(said)?;
    let hold = workspace.handed_hold(hold).map_err(said)?;
    let keeper = Keeper {
        workspace,
        role: Role::Node,
        program,
        arguments: std::env::args_os().skip(1).collect(),
        log: None,
        http,
        hold,
        _stops: stops,
    };
    keeper.keeps().map(drop)
}

/// Runs a workspace's node or halo as its own child, and again for as long as a new start may mend it. A stop that this
/// process is asked for goes on to that child.
pub struct Keeper<'a> {
    workspace: &'a Workspace,
    role: Role,
    program: PathBuf,
    arguments: Vec<OsString>,
    /// Where the child's words go, for a keeper whose own go to a person.
    log: Option<PathBuf>,
    http: TcpListener,
    hold: Hold,
    _stops: signal::HandedOn,
}

impl<'a> Keeper<'a> {
    /// This process as the keeper of the workspace's halo, for as long as it lasts, at the terminal of whoever started it:
    /// it runs `unit`, whose words go to its log. A halo that ran there ends first.
    pub fn here(workspace: &'a Workspace, unit: Unit, http: Place) -> Result<Self, String> {
        let turn = workspace.turn().map_err(said)?;
        make_way_for_a_halo(workspace, &turn)?;
        let hold = taken_by_a_halo(workspace, &turn)?;
        let mut words = unit.arguments.into_iter();
        let program = words.next().ok_or("the halo's line names no program")?;
        Ok(Self {
            workspace,
            role: Role::Halo,
            program: PathBuf::from(program),
            arguments: words.map(OsString::from).collect(),
            log: Some(unit.log),
            http: bound(workspace, http)?,
            hold,
            _stops: signal::HandedOn::from_now().map_err(said)?,
        })
    }

    pub fn address(&self) -> Result<SocketAddr, String> {
        self.http.local_addr().map_err(said)
    }

    /// Runs it until it has ended for good, and answers how.
    pub fn keeps(&self) -> Result<NodeEnded, String> {
        let kept = self.kept();
        if let Err(why) = &kept {
            let said_so = self.hold.ended(End::Failed { said: why.clone() });
            said_so.map_err(said)?;
        }
        kept
    }

    /// Whether this process was asked to stop, and what it keeps with it.
    pub fn is_asked(&self) -> bool {
        signal::is_asked()
    }

    fn cores(&self) -> Result<Option<Moves>, String> {
        moves::read(self.workspace.dir(), self.role).map_err(said)
    }

    fn kept(&self) -> Result<NodeEnded, String> {
        loop {
            let began = self.cores()?;
            let child = self.started()?;
            if !self.goes_on(child, began)? {
                let record = self.workspace.written().map_err(said)?;
                return Ok(NodeEnded::of(record.as_ref()));
            }
        }
    }

    fn started(&self) -> Result<Child, String> {
        self.hold.starts().map_err(said)?;
        let mut command = Command::new(&self.program);
        command.args(&self.arguments);
        if let Some(log) = &self.log {
            written_to(&mut command, log)?;
        }
        service::kept_by_this(&mut command);
        service::hand_over(&mut command, &self.http, self.hold.handed().map_err(said)?)?;
        let child = command.spawn().map_err(on(self.program.display()))?;
        signal::keeps(Some(child.id()));
        Ok(child)
    }

    /// Waits until the child, started on the record `began`, has ended, and answers whether it is to be started again.
    fn goes_on(&self, mut child: Child, began: Option<Moves>) -> Result<bool, String> {
        ended(&child).map_err(on(self.program.display()))?;
        signal::keeps(None);
        child.wait().map_err(on(self.program.display()))?;
        let record = self.workspace.written().map_err(said)?;
        let is_asked = signal::is_asked();
        let is_over = record.as_ref().is_some_and(Record::is_over);
        let goes_on = match NodeEnded::of(record.as_ref()) {
            _ if is_asked => !is_over,
            NodeEnded::Crashed | NodeEnded::Outdated(_) => true,
            NodeEnded::Failed(_) => moves::next_is_another(began, self.cores()?.as_ref()),
            NodeEnded::Asked => false,
        };
        let is_kept_on = goes_on && self.hold.is_kept_on().map_err(said)?;
        if !is_kept_on {
            return Ok(false);
        }
        if is_asked {
            self.hold.ended(End::Asked).map_err(said)?;
        }
        Ok(!is_asked)
    }
}

/// Waits until the child has ended, and leaves it to be read, so that its pid is no other process's meanwhile.
pub(crate) fn ended(child: &Child) -> rustix::io::Result<()> {
    let pid = Pid::from_child(child);
    let left = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    rustix::io::retry_on_intr(|| waitid(WaitId::Pid(pid), left)).map(drop)
}

/// The record of the node that runs in the workspace, none where none does. One that has said its end is waited out,
/// or until its keeper, which knows what its next start runs, runs it again or goes too; a record of one that is gone,
/// where the workspace is kept, is about to be written over by whoever keeps it now.
fn kept_by(workspace: &Workspace, turn: &Turn) -> Result<Option<Record>, String> {
    kept_among(workspace, turn, || the_managers(workspace))
}

/// As [`kept_by`]. A node takes the workspace a moment before it writes its own record, so where the record names no
/// process that is there, the node is the one that was started last: by a start, or by the service manager by itself.
fn kept_among(
    workspace: &Workspace,
    turn: &Turn,
    the_managers: impl Fn() -> Result<Option<u32>, String>,
) -> Result<Option<Record>, String> {
    let dir = workspace.dir().display();
    loop {
        let record = match workspace.keeping().map_err(said)? {
            Keeping::Free(_) => return Ok(None),
            Keeping::Kept(record) => record,
        };
        let record = record
            .ok_or_else(|| format!("{dir}: its hold is being taken and names no process yet"))?;
        let holder = record.holder;
        let is_said = match holder {
            Holder::Run if record.is_over() => {
                let is_kept = record.keeper.is_some_and(is_there);
                match !is_kept && is_there(record.pid) {
                    true => _ = workspace.let_go().map_err(said)?,
                    false => std::thread::yield_now(),
                }
                continue;
            }
            Holder::Run => is_there(record.process()),
            Holder::Start => false,
            Holder::Join | Holder::Remove | Holder::Unknown => true,
        };
        let started = match is_said {
            true => None,
            false => started_last(turn, &the_managers)?,
        };
        return match started {
            Some(pid) => Ok(Some(Record::starting(pid))),
            None if holder == Holder::Run => Ok(Some(record)),
            None => {
                let holder = holder.name();
                Err(format!("{dir}: {holder} keeps this workspace, not a node"))
            }
        };
    }
}

fn started_last(
    turn: &Turn,
    the_managers: impl Fn() -> Result<Option<u32>, String>,
) -> Result<Option<u32>, String> {
    match turn.started().map_err(said)? {
        Some(pid) => Ok(Some(pid)),
        None => the_managers(),
    }
}

/// Takes the workspace for the halo that this process runs, and nothing beside it.
pub fn hold_for_a_halo(workspace: &Workspace) -> Result<Hold, String> {
    let turn = workspace.turn().map_err(said)?;
    taken_by_a_halo(workspace, &turn)
}

fn taken_by_a_halo(workspace: &Workspace, turn: &Turn) -> Result<Hold, String> {
    let hold = workspace.hold(Holder::Run).map_err(said)?;
    turn.starts(std::process::id()).map_err(said)?;
    Ok(hold)
}

/// Ends the halo that still runs in the workspace, for another start to come right after. Only one whose process runs
/// nothing beside it is ended, as [`hold_for_a_halo`] says it does: an app or a node that hosts its halo is in use for
/// more than that.
pub fn make_way_for_a_halo(workspace: &Workspace, turn: &Turn) -> Result<(), String> {
    let record = match workspace.keeping().map_err(said)? {
        Keeping::Free(_) => return Ok(()),
        Keeping::Kept(record) => record,
    };
    let dir = workspace.dir().display();
    let record =
        record.ok_or_else(|| format!("{dir}: its hold is being taken and names no process yet"))?;
    match turn.started_last(&record).map_err(said)? {
        true => ends(workspace, &record),
        false => Err(format!(
            "process {} uses {dir} already: stop that one first",
            record.process()
        )),
    }
}

/// Ends the node that still runs in the workspace, for another start to come right after: whether one did. One that
/// the service manager runs as `service` is left for that to end.
fn makes_way(workspace: &Workspace, turn: &Turn, service: Option<&str>) -> Result<bool, String> {
    let Some(record) = kept_by(workspace, turn)? else {
        return Ok(false);
    };
    let is_the_services = match service {
        Some(id) => service::standing(id)? == Standing::Running(record.process()),
        None => false,
    };
    if is_the_services {
        return Ok(false);
    }
    workspace.starts_again(record.process()).map_err(said)?;
    ends(workspace, &record)?;
    Ok(true)
}

/// Asks the node that wrote `record` to stop, and waits until nothing keeps the workspace.
fn ends(workspace: &Workspace, record: &Record) -> Result<(), String> {
    let pid = record.process();
    let process = format!("process {pid}");
    let pid = i32::try_from(pid).map_err(on(&process))?;
    let pid = Pid::from_raw(pid)
        .ok_or_else(|| format!("{}: its hold names no process", workspace.dir().display()))?;
    kill_process(pid, Signal::TERM).map_err(on(&process))?;
    workspace.let_go().map(drop).map_err(said)
}

/// Has the workspace say what a start or a stop knows and no node says: `end`, or, where there is none, that a node is
/// awaited, with the setup code it is to wait under there. One that is kept says what its keeper does, and its code stays.
fn says(workspace: &Workspace, end: Option<End>) -> Result<(), String> {
    let hold = match workspace.hold(Holder::Start) {
        Err(Error::Held(_)) => return Ok(()),
        hold => hold.map_err(said)?,
    };
    match end {
        Some(end) => hold.ended(end),
        None => workspace.starting_setup_code(&hold).map(drop),
    }
    .map_err(said)
}

/// The node that the service manager is asked to run in a workspace, which it hands to none.
struct Awaited<'a> {
    workspace: &'a Workspace,
    said_so: Cell<bool>,
}

impl<'a> Awaited<'a> {
    fn of(workspace: &'a Workspace) -> Self {
        let said_so = Cell::new(false);
        Self { workspace, said_so }
    }

    /// Has the workspace say that a node is awaited, in place of how the last one ended.
    fn says_so(&self) -> Result<(), String> {
        says(self.workspace, None)?;
        self.said_so.set(true);
        Ok(())
    }

    /// The process the manager ran; where it ran none, the workspace says why.
    fn ran(&self, ran: Result<u32, String>) -> Result<u32, String> {
        if let Err(why) = &ran {
            self.never_came(why)?;
        }
        ran
    }

    fn never_came(&self, why: impl Display) -> Result<(), String> {
        let record = self.workspace.written().map_err(said)?;
        let is_awaited = record.is_some_and(|record| record.awaits_its_node());
        let said = why.to_string();
        match self.said_so.get() && is_awaited {
            true => says(self.workspace, Some(End::Failed { said })),
            false => Ok(()),
        }
    }
}

/// Has the service manager run the node anew, on the workspace's own program.
fn served(
    workspace: &Workspace,
    dir: PathBuf,
    id: String,
    mut arguments: Vec<String>,
    turn: &Turn,
    found: Found,
) -> Result<Running, String> {
    let (http, _) = settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let address = service::kept_http(workspace).unwrap_or(http.at());
    let own = workspace.own_program().map(|own| own.display().to_string());
    let another = own.filter(|own| arguments.first() != Some(own));
    let awaited = Awaited::of(workspace);
    let make_way = |service: Option<&str>| {
        if found == Found::MakesWay {
            makes_way(workspace, turn, service)?;
        }
        awaited.says_so()
    };
    let ran = match another {
        None => service::start(&id, || make_way(Some(&id))),
        Some(own) => {
            arguments[0] = own;
            let unit = Unit {
                id: id.clone(),
                arguments,
                http: address,
                log: dir.join(LOG),
            };
            let installed = service::install(&unit, || make_way(None));
            installed.map_err(said).and_then(|()| service::run(&id))
        }
    };
    let pid = awaited.ran(ran)?;
    turn.starts(pid).map_err(said)?;
    Ok(Running {
        workspace: dir,
        address,
        setup_code: written(workspace.waiting_setup_code())?,
        pid,
        started: true,
    })
}

fn apart(
    workspace: &Workspace,
    dir: PathBuf,
    program: &Path,
    hold: Hold,
    turn: &Turn,
) -> Result<Running, String> {
    let program = workspace.own_program().unwrap_or(program.to_owned());
    let launched = written(workspace.starting_setup_code(&hold)).and_then(|setup_code| {
        let (address, node) = launched(workspace, &dir, &program, &hold)?;
        Ok((address, setup_code, node))
    });
    let (address, setup_code, mut node) = match launched {
        Ok(launched) => launched,
        Err(why) => {
            let said_so = hold.ended(End::Failed { said: why.clone() });
            said_so.map_err(said)?;
            return Err(why);
        }
    };
    let pid = node.id();
    hold.left_to_another_process();
    std::thread::spawn(move || node.wait());
    turn.starts(pid).map_err(said)?;
    Ok(Running {
        workspace: dir,
        address,
        setup_code,
        pid,
        started: true,
    })
}

fn launched(
    workspace: &Workspace,
    dir: &Path,
    program: &Path,
    hold: &Hold,
) -> Result<(SocketAddr, Child), String> {
    let (http, _) = settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let http = bound(workspace, http)?;
    let address = http.local_addr().map_err(said)?;
    let mut command = Command::new(program);
    command.args(run_arguments(workspace, dir)?);
    written_to(&mut command, &dir.join(LOG))?;
    service::set_apart(&mut command);
    service::hand_over(&mut command, &http, hold.handed().map_err(said)?)?;
    let node = command.spawn().map_err(on(program.display()))?;
    Ok((address, node))
}

/// The socket the workspace answers on from now on, which whoever asks there finds written.
fn bound(workspace: &Workspace, http: Place) -> Result<TcpListener, String> {
    let bound = http.tcp().map_err(on(http.at()))?;
    let address = bound.local_addr().map_err(on(http.at()))?;
    workspace
        .write_http(address)
        .map_err(on(workspace.dir().display()))?;
    Ok(bound)
}

/// Has the program read nothing, and write all it says to `log`.
fn written_to(command: &mut Command, log: &Path) -> Result<(), String> {
    service::keep_private(log)?;
    let output = OpenOptions::new()
        .append(true)
        .open(log)
        .map_err(on(log.display()))?;
    let errors = output.try_clone().map_err(on(log.display()))?;
    command.stdin(Stdio::null()).stdout(output).stderr(errors);
    Ok(())
}

fn written(code: crate::Result<Option<SetupCode>>) -> Result<Option<String>, String> {
    let code = code.map_err(said)?;
    Ok(code.map(|code| code.to_string()))
}

fn run_arguments(workspace: &Workspace, dir: &Path) -> Result<Vec<String>, String> {
    let keys = service::workspace_dir(workspace.keys_dir())?;
    let mut arguments = vec!["--workspace".to_owned(), dir.display().to_string()];
    let keys_elsewhere = keys != dir;
    if keys_elsewhere {
        arguments.extend(["--node-keys".to_owned(), keys.display().to_string()]);
    }
    arguments.push("run".to_owned());
    Ok(arguments)
}

fn on<E: Display>(object: impl Display) -> impl FnOnce(E) -> String {
    move |error| format!("{object}: {error}")
}

fn said(error: impl Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;
    use crate::names::HOLD_RECORD;

    fn home(program: &str) -> (tempfile::TempDir, Workspace) {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        std::fs::create_dir(workspace.programs_dir()).unwrap();
        let own = workspace.programs_dir().join(release::DUCKTAPE);
        std::fs::write(&own, program).unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755)).unwrap();
        (dir, workspace)
    }

    #[test]
    fn a_fresh_workspace_is_answered_before_its_node_runs_and_hears_that_it_never_did() {
        let (_dir, workspace) = home("#!/bin/sh\necho \"$*\"\n");
        let running = start(&workspace, Path::new("/none")).unwrap();
        assert!(running.started);
        assert!(running.setup_code.is_some());
        assert_eq!(workspace.http().unwrap(), running.address);
        let ended = watch(&workspace).unwrap();
        assert!(matches!(ended.node, NodeEnded::Failed(_)), "{ended:?}");
        let log = std::fs::read_to_string(ended.log).unwrap();
        let dir = running.workspace.display();
        assert_eq!(log, format!("--workspace {dir} run\n"));
    }

    #[test]
    fn a_start_beside_a_node_that_wrote_no_address_yet_answers_the_one_its_settings_keep() {
        let (_dir, workspace) = home("#!/bin/sh\n");
        let (kept, _) = settle_sockets(&workspace, &Settings::default()).unwrap();
        let _waits_for_its_founding = workspace.hold(Holder::Run).unwrap();
        assert!(workspace.http().is_err());
        let running = start(&workspace, Path::new("/none")).unwrap();
        assert!(!running.started);
        assert_eq!(running.address, kept.at());
    }

    #[test]
    fn a_start_whose_usual_port_another_program_has_answers_where_the_node_is() {
        let (_dir, workspace) = home("#!/bin/sh\n");
        let another_programs = TcpListener::bind("127.0.0.1:0").unwrap();
        let usual = another_programs.local_addr().unwrap();
        workspace.keep_picked(&[("http", usual)]).unwrap();
        let running = start(&workspace, Path::new("/none")).unwrap();
        assert_ne!(running.address, usual);
        assert_eq!(workspace.http().unwrap(), running.address);
        watch(&workspace).unwrap();
    }

    #[test]
    fn a_program_that_does_not_start_is_said_and_keeps_no_later_start_out() {
        let (_dir, workspace) = home("");
        let own = workspace.own_program().unwrap();
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o644)).unwrap();
        let refused = start(&workspace, Path::new("/none")).unwrap_err();
        assert!(refused.contains(&own.display().to_string()), "{refused}");
        assert_eq!(watch(&workspace).unwrap().node, NodeEnded::Failed(refused));
        std::fs::remove_file(&own).unwrap();
        assert!(start(&workspace, Path::new("/bin/true")).is_ok());
        watch(&workspace).unwrap();
    }

    /// A workspace whose node was stopped, and awaits another.
    fn awaiting() -> (tempfile::TempDir, Workspace) {
        let (dir, workspace) = home("");
        let node = workspace.hold(Holder::Run).unwrap();
        node.ended(End::Asked).unwrap();
        drop(node);
        workspace.keep_stopped(true).unwrap();
        Awaited::of(&workspace).says_so().unwrap();
        assert!(!workspace.stays_stopped());
        (dir, workspace)
    }

    #[test]
    fn a_node_that_has_yet_to_take_its_workspace_is_watched_to_its_own_end() {
        let (_dir, workspace) = awaiting();
        let mut node = Command::new("cat").stdin(Stdio::piped()).spawn().unwrap();
        let pid = node.id();
        let on_its_way = || Ok(is_there(pid).then_some(pid));
        let ended = std::thread::scope(|scope| {
            let watches = scope.spawn(|| watched(&workspace, on_its_way).unwrap());
            let hold = workspace.hold(Holder::Run).unwrap();
            hold.serving().unwrap();
            drop(hold);
            drop(node.stdin.take());
            node.wait().unwrap();
            watches.join().unwrap()
        });
        assert_eq!(ended.node, NodeEnded::Crashed);
    }

    /// The process of a node that is gone.
    fn gone() -> u32 {
        let mut ended = Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        ended.id()
    }

    #[test]
    fn a_node_the_manager_ran_by_itself_is_found_from_when_it_takes_its_workspace() {
        let (_dir, workspace) = awaiting();
        let turn = workspace.turn().unwrap();
        turn.starts(gone()).unwrap();
        let its_node = std::process::id();
        let runs = |pid| kept_among(&workspace, &turn, || Ok(pid));
        let taken = workspace.hold(Holder::Start).unwrap();
        assert_eq!(runs(Some(its_node)), Ok(Some(Record::starting(its_node))));
        assert!(runs(None).is_err(), "nobody was asked to run a node");
        let said = "the last one did not start".to_owned();
        taken.ended(End::Failed { said }).unwrap();
        assert_eq!(runs(Some(its_node)), Ok(Some(Record::starting(its_node))));
        let last = Record {
            phase: Phase::Serving,
            ..Record::starting(gone())
        };
        let written = toml::to_string(&last).unwrap();
        std::fs::write(workspace.dir().join(HOLD_RECORD), written).unwrap();
        assert_eq!(runs(Some(its_node)), Ok(Some(Record::starting(its_node))));
        assert_eq!(
            runs(None),
            Ok(Some(last)),
            "its process is not to be seen from here"
        );
    }

    #[test]
    fn a_code_an_earlier_core_left_stays_while_its_node_answers_under_it() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let unchecked = "AAAAAAAA".repeat(4);
        std::fs::write(dir.path().join("setup-code"), &unchecked).unwrap();
        let waits_under = || workspace.waiting_setup_code().unwrap().unwrap();
        let before = waits_under();
        let answering = workspace.hold(Holder::Run).unwrap();
        Awaited::of(&workspace).says_so().unwrap();
        assert!(waits_under() == before);
        drop(answering);
        Awaited::of(&workspace).says_so().unwrap();
        assert!(waits_under() != before && waits_under().is_checked());
    }

    #[test]
    fn a_node_that_never_took_its_workspace_ended_whatever_process_has_its_number_now() {
        let (_dir, workspace) = awaiting();
        let another_programs = std::process::id();
        workspace.turn().unwrap().starts(another_programs).unwrap();
        assert_eq!(on_its_way(&workspace), Ok(None));
        let ended = watch(&workspace).unwrap();
        assert!(matches!(ended.node, NodeEnded::Failed(_)), "{ended:?}");
    }

    #[test]
    fn a_node_stopped_before_it_took_its_workspace_was_asked_to_whoever_hears_it() {
        let (_dir, workspace) = awaiting();
        assert_eq!(stopped(&workspace, true).unwrap().node, NodeEnded::Asked);
        assert_eq!(watch(&workspace).unwrap().node, NodeEnded::Asked);
        assert!(workspace.stays_stopped());
    }

    #[test]
    fn a_node_the_manager_never_ran_ended_as_that_says_and_one_that_ran_as_it_said_itself() {
        let (_dir, workspace) = awaiting();
        let why = || "the manager runs no more".to_owned();
        Awaited::of(&workspace).ran(Err(why())).unwrap_err();
        let ended = watch(&workspace).unwrap().node;
        assert_ne!(ended, NodeEnded::Failed(why()), "it was asked of nobody");
        let awaited = Awaited::of(&workspace);
        awaited.says_so().unwrap();
        assert_eq!(awaited.ran(Err(why())), Err(why()));
        let ended = watch(&workspace).unwrap().node;
        assert_eq!(ended, NodeEnded::Failed(why()));
        awaited.says_so().unwrap();
        let node = workspace.hold(Holder::Run).unwrap();
        let said = "the disk is full".to_owned();
        node.ended(End::Failed { said: said.clone() }).unwrap();
        drop(node);
        awaited.ran(Err(why())).unwrap_err();
        assert_eq!(watch(&workspace).unwrap().node, NodeEnded::Failed(said));
    }

    #[test]
    fn a_workspace_another_keeps_starts_and_stops_no_node() {
        let (_dir, workspace) = home("");
        let _joining = workspace.hold(Holder::Join).unwrap();
        for refused in [
            start(&workspace, Path::new("/none")).unwrap_err(),
            stop(&workspace).unwrap_err(),
        ] {
            assert!(refused.contains("join keeps this workspace"), "{refused}");
        }
        assert!(!workspace.stays_stopped());
    }

    #[test]
    fn a_node_that_never_ran_is_stopped_so_that_none_starts_it() {
        let (_dir, workspace) = home("");
        let ended = stop(&workspace).unwrap();
        assert!(matches!(ended.node, NodeEnded::Failed(_)), "{ended:?}");
        assert!(workspace.stays_stopped());
    }

    #[tokio::test]
    async fn a_workspace_that_is_gone_is_ended_and_looked_at_and_stays_gone() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path().join("gone"));
        let ended = stop(&workspace).unwrap();
        assert!(matches!(ended.node, NodeEnded::Failed(_)), "{ended:?}");
        watch(&workspace).unwrap();
        uninstall(&workspace).unwrap();
        let unasked = Channel::new("http://127.0.0.1:1", "");
        assert!(renew(&workspace, &unasked, |_, _| {}).await.is_err());
        assert!(!workspace.dir().exists());
    }

    #[tokio::test]
    async fn a_node_that_serves_is_given_no_other_program_and_one_that_never_does_is() {
        let (_dir, workspace) = home("runs");
        let unasked = Channel::new("http://127.0.0.1:1", "");
        let renewed = async || renew(&workspace, &unasked, |_, _| {}).await;
        let hold = workspace.hold(Holder::Run).unwrap();
        assert!(renewed().await.is_err(), "the channel was not asked");
        hold.serving().unwrap();
        assert_eq!(renewed().await.unwrap(), None);
        hold.ended(End::Asked).unwrap();
        assert!(renewed().await.is_err(), "the channel was not asked");
        drop(hold);
        assert!(renewed().await.is_err(), "the channel was not asked");
        let own = std::fs::read_to_string(workspace.own_program().unwrap());
        assert_eq!(own.unwrap(), "runs");
    }
}
