//! The nodes whose workspaces are on this computer, whatever started them and whether or not they run: the ducktape home
//! itself, those the app makes or takes over in it, and those the service manager keeps, wherever they are. What each
//! says is read from its own workspace, so a node that is down answers as one that runs.
use std::collections::BTreeSet;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};

use crate::service::{self, LOG, Registered};
use crate::{Holder, Keeping, Phase, Record, Workspace, lifetime};

/// A node whose workspace is on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    /// Its workspace, as whoever starts it there spells it.
    pub workspace: PathBuf,
    /// Where its key is, for one that is not in its workspace.
    pub keys: Option<PathBuf>,
    /// The network it holds, by its name and when it was founded in ms.
    pub network: Option<(String, u64)>,
    /// Where it answers, or did last.
    pub address: Option<SocketAddr>,
    pub stands: Stands,
    /// Whether it was stopped to stay so.
    pub stays_stopped: bool,
    /// What the service manager keeps it as.
    pub service: Option<String>,
    /// The program its next start runs; none for one that runs whichever `ducktape` it is started with.
    pub program: Option<PathBuf>,
    pub log: PathBuf,
}

/// Whether a node runs, by whether a process keeps its workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stands {
    /// It serves, as this process; none for a build from before nodes named theirs.
    Runs(Option<u32>),
    /// A process keeps its workspace and does not serve yet, or the service manager runs one that has yet to take it.
    Starts,
    /// Nothing keeps its workspace; what the last one that did left there.
    Down(Option<Record>),
}

/// A workspace that did not read, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unread {
    pub workspace: PathBuf,
    pub why: String,
}

/// Each node on this computer whose ducktape home is `home`, by the order they are looked for in: one that does not
/// read stands among them as why.
pub fn here(home: &Path) -> Vec<Result<Node, Unread>> {
    let unread = |why: String| {
        let workspace = home.to_owned();
        Err(Unread { workspace, why })
    };
    let (made, unmade) = match ducktape_home::made_workspaces(home) {
        Ok(made) => (made, None),
        Err(error) => (Vec::new(), Some(unread(error.to_string()))),
    };
    let (registered, unregistered) = match service::registered() {
        Ok(registered) => (registered, None),
        Err(why) => (Vec::new(), Some(unread(why))),
    };
    let nodes = nodes_of(home, made, registered);
    nodes.chain(unmade).chain(unregistered).collect()
}

fn nodes_of(
    home: &Path,
    made: Vec<PathBuf>,
    registered: Vec<Registered>,
) -> impl Iterator<Item = Result<Node, Unread>> {
    let mut seen = BTreeSet::new();
    let has_node = |home: &Path| {
        let home = Workspace::at(home);
        let is_a_halos = home.holds_a_halo_node() || home.unlisted().is_some();
        let waits_for_a_network = home.was_kept() && !is_a_halos;
        home.joined() || waits_for_a_network
    };
    let home = Some(home.to_owned()).filter(|home| has_node(home));
    let kept: Vec<PathBuf> = registered
        .iter()
        .map(|kept| kept.workspace.clone())
        .collect();
    let workspaces = home.into_iter().chain(made).chain(kept);
    let workspaces: Vec<PathBuf> = workspaces
        .filter(|workspace| seen.insert(real(workspace)))
        .collect();
    workspaces.into_iter().map(move |workspace| {
        let there = real(&workspace);
        let kept = registered
            .iter()
            .find(|kept| real(&kept.workspace) == there);
        node(&workspace, kept).map_err(|why| Unread { workspace, why })
    })
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

fn node(dir: &Path, kept: Option<&Registered>) -> Result<Node, String> {
    let service = kept.map(|kept| service::name(&service::service_id(&kept.workspace)));
    let is_there = dir.is_dir();
    if !is_there {
        return Err(match service {
            Some(service) => format!("there is no such folder, where {service} runs a node"),
            None => "there is no such folder".to_owned(),
        });
    }
    let workspace = Workspace::at(dir);
    let network = match workspace.joined() {
        true => {
            let holds = workspace.descriptor().map_err(said)?;
            Some((holds.network, holds.time))
        }
        false => None,
    };
    let address = workspace.address().map_err(said)?;
    let stands = match workspace.keeping().map_err(said)? {
        Keeping::Free(_) if lifetime::is_on_its_way(&workspace) => Stands::Starts,
        keeping => stands(keeping, address),
    };
    Ok(Node {
        workspace: dir.to_owned(),
        keys: kept.and_then(|kept| kept.keys.clone()),
        network,
        address,
        stands,
        stays_stopped: workspace.stays_stopped(),
        service,
        program: workspace
            .own_program()
            .or_else(|| kept.map(|kept| kept.program.clone())),
        log: dir.join(LOG),
    })
}

fn stands(keeping: Keeping, address: Option<SocketAddr>) -> Stands {
    match keeping {
        Keeping::Kept(Some(record))
            if record.holder == Holder::Run && record.phase == Phase::Serving =>
        {
            Stands::Runs(Some(record.process()))
        }
        Keeping::Kept(_) => Stands::Starts,
        Keeping::Free(None) if address.is_some_and(may_answer) => Stands::Runs(None),
        Keeping::Free(record) => Stands::Down(record),
    }
}

/// Whether something may answer at `at`: a node from before workspaces had a hold leaves no record even while it runs.
fn may_answer(at: SocketAddr) -> bool {
    let is_here = at.ip().is_loopback() || at.ip().is_unspecified();
    let refuses = || {
        TcpStream::connect(at)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::ConnectionRefused)
    };
    !(is_here && refuses())
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::End;

    fn made(dir: &Path) -> Workspace {
        std::fs::create_dir_all(dir).unwrap();
        Workspace::at(dir)
    }

    fn registered(workspace: &Path) -> Registered {
        Registered {
            workspace: workspace.to_owned(),
            keys: Some(PathBuf::from("/keys")),
            program: PathBuf::from("/opt/ducktape"),
        }
    }

    #[test]
    fn a_node_is_found_once_wherever_it_is_and_one_that_does_not_read_hides_none() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let nodes = ducktape_home::nodes(home);
        let (first, second) = (nodes.join("a"), nodes.join("b"));
        let elsewhere = tempfile::tempdir().unwrap();
        let elsewhere = elsewhere.path();
        for workspace in [&first, &second] {
            made(workspace);
        }
        std::fs::write(second.join("hold.toml"), "holder = 7").unwrap();
        let removed = elsewhere.join("removed");
        let kept = vec![
            registered(elsewhere),
            registered(&first),
            registered(&removed),
        ];
        let made_there = ducktape_home::made_workspaces(home).unwrap();
        let read = |kept| -> Vec<Result<Node, Unread>> {
            nodes_of(home, made_there.clone(), kept).collect()
        };
        let [first_node, broken, theirs, gone] = &read(kept)[..] else {
            panic!("the first, the broken, the one elsewhere and the one removed");
        };
        let first_node = first_node.as_ref().unwrap();
        assert_eq!(first_node.workspace, first);
        assert!(first_node.service.is_some());
        assert_eq!(first_node.stands, Stands::Down(None));
        assert_eq!(broken.as_ref().unwrap_err().workspace, second);
        let theirs = theirs.as_ref().unwrap();
        assert_eq!(theirs.program, Some(PathBuf::from("/opt/ducktape")));
        assert_eq!(theirs.keys, Some(PathBuf::from("/keys")));
        assert_eq!(gone.as_ref().unwrap_err().workspace, removed);
        assert!(!removed.exists(), "looking makes no folder");
        assert_eq!(read(Vec::new()).len(), 2, "the home ran none");
        drop(Workspace::at(home).hold(Holder::Run).unwrap());
        assert_eq!(read(Vec::new()).len(), 3);
        std::fs::write(home.join("halo-node.toml"), "").unwrap();
        assert_eq!(read(Vec::new()).len(), 2, "a halo alone runs there");
        std::fs::remove_file(home.join("halo-node.toml")).unwrap();
        Workspace::at(home).mark_unlisted("taken off").unwrap();
        assert_eq!(read(Vec::new()).len(), 2, "and its next join broke off");
    }

    #[test]
    fn a_node_stands_as_its_workspace_says_and_by_its_address_where_that_says_nothing() {
        let home = tempfile::tempdir().unwrap();
        let workspace = made(home.path());
        let own = workspace.programs_dir();
        std::fs::create_dir(&own).unwrap();
        std::fs::write(own.join("ducktape"), "its own").unwrap();
        let read = || node(home.path(), Some(&registered(home.path()))).unwrap();
        let before_holds = TcpListener::bind("127.0.0.1:0").unwrap();
        workspace
            .write_http(before_holds.local_addr().unwrap())
            .unwrap();
        assert_eq!(read().stands, Stands::Runs(None));
        let answers_nobody = tokio::net::TcpSocket::new_v4().unwrap();
        answers_nobody.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        workspace
            .write_http(answers_nobody.local_addr().unwrap())
            .unwrap();
        assert_eq!(read().stands, Stands::Down(None));
        let hold = workspace.hold(Holder::Run).unwrap();
        assert_eq!(read().stands, Stands::Starts);
        hold.serving().unwrap();
        assert_eq!(read().stands, Stands::Runs(Some(std::process::id())));
        hold.ended(End::Asked).unwrap();
        drop(hold);
        workspace.keep_stopped(true).unwrap();
        let node = read();
        let Stands::Down(Some(record)) = &node.stands else {
            panic!("it is down: {node:?}");
        };
        assert_eq!(record.end, Some(End::Asked));
        assert!(node.stays_stopped);
        assert_eq!(node.program, Some(own.join("ducktape")));
        drop(workspace.hold(Holder::Start).unwrap());
        workspace
            .turn()
            .unwrap()
            .starts(std::process::id())
            .unwrap();
        let Stands::Down(Some(_)) = read().stands else {
            panic!("no manager runs one, whatever process has the number of the last");
        };
    }
}
