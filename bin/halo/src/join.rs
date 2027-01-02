//! `halo join '<invite>'`: this computer brought into the network of an invite and its halo kept
//! running, told to whoever sits at the terminal in sentences. A service manager keeps it, or, where none
//! answers, this process does, until its person stops it or closes the terminal. Said again there, with the invite or
//! without, it starts the halo afresh; said on a computer the network does not list any more, it joins anew under a new
//! key.
use std::path::Path;
use std::sync::mpsc;

use halo_node::process::{self, Bootstrap, ByHand, Ended, KeptBy, Lent, Settled};
use halo_node::{HaloStands, Source};
use node_home::lifetime::Keeper;
use node_home::service::{self, NoManager, Refused, Unit};
use node_home::{NodeEnded, Place, Settings, Workspace};

use crate::{install, said, unit};

/// What came of the halo this line had run.
enum Came {
    /// The network listed it, and it runs on or its person stopped it.
    In,
    /// The network does not list this computer, and why.
    Out(String),
}

const IN_NONE: &str = "this computer is in no network yet: give the invite made for it, in quotes";

pub fn join(
    workspace: &Workspace,
    flags: &Settings,
    invite: Option<&str>,
    through: Vec<String>,
) -> Result<(), Ended> {
    if let Some(network) = is_in(workspace)? {
        println!("This computer is in {network} already, so its halo starts afresh.");
        if let Came::In = kept_running(workspace, flags, &network, Lent::Before)? {
            return Ok(());
        }
    }
    let Some(invite) = invite else {
        return Err(match workspace.unlisted() {
            Some(why) => Ended::Unlisted(why),
            None => Ended::Failed(IN_NONE.to_owned()),
        });
    };
    joined(workspace, invite, through)?;
    let network = is_in(workspace)?.ok_or_else(|| "the join kept no network".to_owned())?;
    println!("Joined {network}.");
    match kept_running(workspace, flags, &network, Lent::Itself)? {
        Came::In => Ok(()),
        Came::Out(why) => Err(Ended::Failed(why)),
    }
}

fn is_in(workspace: &Workspace) -> Result<Option<String>, String> {
    let joined = workspace.listed_halo_node().map_err(said)?;
    Ok(joined.map(|joined| joined.chain_id))
}

fn joined(workspace: &Workspace, invite: &str, through: Vec<String>) -> Result<(), String> {
    if let Ok(Source::Address(_)) = Source::read(invite) {
        return Err(
            "that is no invite: copy the whole text you were given, with the quotes around it"
                .to_owned(),
        );
    }
    if workspace.joined() {
        return Err(format!(
            "{} holds a node of a network already, and that node lends this computer itself: name another folder with --workspace",
            workspace.dir().display()
        ));
    }
    let was_here = workspace.dir().exists();
    let bootstrap = Bootstrap {
        join: Some(invite.to_owned()),
        through,
        ..Bootstrap::default()
    };
    let Err(unjoined) = process::joined(workspace, &bootstrap) else {
        return Ok(());
    };
    let leaves_nothing = !was_here && !unjoined.is_taken;
    if leaves_nothing {
        std::fs::remove_dir_all(workspace.dir()).map_err(said)?;
    }
    Err(unjoined.why)
}

fn kept_running(
    workspace: &Workspace,
    flags: &Settings,
    network: &str,
    lent: Lent,
) -> Result<Came, Ended> {
    let dir = service::workspace_dir(workspace.dir())?;
    let id = service::service_id(&dir);
    service::stop(&id).map_err(not_started)?;
    let bootstrap = Bootstrap::default();
    let unit = unit(workspace, flags, &bootstrap, None, None, &dir, id.clone());
    let (unit, http) = unit.map_err(not_started)?;
    let program = std::env::current_exe().map_err(|error| not_started(error.to_string()))?;
    if node_home::firewall_asks_about(&program) {
        println!("{}", process::press_allow("halo"));
    }
    match install(workspace, &unit) {
        Ok(()) => {}
        Err(Refused::NoManager(none)) => {
            let by_hand = by_hand(&unit, &dir, flags, &none);
            return here(workspace, unit, http, by_hand, network, lent);
        }
        Err(Refused::Failed(why)) => return Err(not_started(why).into()),
    }
    let base = format!("http://{}", unit.http);
    let settled = match service::run(&id) {
        Ok(pid) => process::settled(workspace, base, workspace, move || service::exited(pid)),
        Err(why) => process::ended(workspace, why),
    }?;
    if let Settled::Listed(stands) = &settled {
        let stops_at_logout = node_home::stops_at_logout();
        tell(network, lent, &KeptBy::Service { stops_at_logout }, stands);
    }
    came_of(settled)
}

/// Keeps the halo running at this terminal until it has ended for good, as its person's stop ends it, and says how the
/// computer stands once the network lists it.
fn here(
    workspace: &Workspace,
    unit: Unit,
    http: Place,
    by_hand: ByHand,
    network: &str,
    lent: Lent,
) -> Result<Came, Ended> {
    let log = unit.log.display().to_string();
    let keeper = Keeper::here(workspace, unit, http).map_err(not_started)?;
    let base = format!("http://{}", keeper.address()?);
    let (runs, over) = mpsc::channel::<()>();
    let over = move || {
        let _ = over.recv();
        Ok(())
    };
    let (ended, was_listed) = std::thread::scope(|beside| {
        let listing = beside.spawn(move || {
            let listed = process::listed(workspace, &base, workspace, over);
            match &listed {
                Ok(Some(stands)) => tell(network, lent, &KeptBy::ThisTerminal(by_hand), stands),
                Ok(None) => {}
                Err(why) => eprintln!("halo: {network} does not list this computer: {why}"),
            }
            matches!(listed, Ok(Some(_)))
        });
        let ended = keeper.keeps();
        drop(runs);
        (ended, listing.join())
    });
    let was_listed = was_listed.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    let ended = ended.map_err(not_started)?;
    if keeper.is_asked() {
        return Ok(Came::In);
    }
    if let Some(why) = workspace.unlisted() {
        return match was_listed {
            true => Err(Ended::Unlisted(why)),
            false => Ok(Came::Out(why)),
        };
    }
    match ended {
        NodeEnded::Asked => Ok(Came::In),
        NodeEnded::Failed(why) => Err(Ended::Failed(format!(
            "its halo stopped: {why}. {log} says more"
        ))),
        NodeEnded::Crashed | NodeEnded::Outdated(_) => {
            Err(Ended::Failed(format!("its halo stopped: {log} says why")))
        }
    }
}

fn not_started(why: String) -> String {
    format!("its halo was not started: {why}")
}

/// How the person at this terminal starts the halo again once it stops, as this line had it run.
fn by_hand(unit: &Unit, dir: &Path, flags: &Settings, none: &NoManager) -> ByHand {
    let at = |place: Option<Place>| place.map(|place| place.at().to_string());
    let given = [
        ("--http", at(flags.http)),
        ("--halo", at(flags.halo)),
        ("--log", flags.log.clone()),
    ];
    let given = given
        .into_iter()
        .filter_map(|(flag, value)| Some([flag.to_owned(), value?]));
    let given: Vec<String> = given.flatten().chain(["join".to_owned()]).collect();
    let program = unit.arguments.first().map(Path::new);
    ByHand {
        again: ducktape_home::typed(program.unwrap_or(Path::new("halo")), dir, &given),
        manager_answers_once_they: none.answers_once_they,
    }
}

fn tell(network: &str, lent: Lent, kept: &KeptBy, stands: &HaloStands) {
    let computer = node_home::computer_name();
    for line in process::words(network, &computer, lent, kept, stands) {
        println!("{line}");
    }
}

fn came_of(settled: Settled) -> Result<Came, Ended> {
    match settled {
        Settled::Listed(_) => Ok(Came::In),
        Settled::Unlisted(why) => Ok(Came::Out(why)),
        Settled::Ended(why) => Err(Ended::Failed(format!("its halo did not stay up: {why}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_that_is_no_invite_is_refused_and_leaves_nothing_on_the_computer() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path().join("ducktape"));
        for text in ["", "home", "http://127.0.0.1:1"] {
            let refused = join(&workspace, &Settings::default(), Some(text), Vec::new());
            let refused = refused.unwrap_err().to_string();
            assert!(refused.contains("that is no invite"), "{text}: {refused}");
        }
        let refused = join(&workspace, &Settings::default(), None, Vec::new());
        assert_eq!(refused, Err(Ended::Failed(IN_NONE.to_owned())));
        assert!(!workspace.dir().exists());
        std::fs::create_dir(workspace.dir()).unwrap();
        workspace.mark_unlisted("home took it off").unwrap();
        let refused = join(&workspace, &Settings::default(), None, Vec::new());
        assert_eq!(refused, Err(Ended::Unlisted("home took it off".to_owned())));
    }

    #[test]
    fn a_computer_the_network_took_off_is_in_none_whatever_its_old_settings_say() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let kept = dir.path().join("halo-node.toml");
        std::fs::write(&kept, "chain_id = \"home\"\npeers = []\nowner = 1\n").unwrap();
        assert_eq!(is_in(&workspace), Ok(Some("home".to_owned())));
        std::fs::write(&kept, "damaged").unwrap();
        assert!(is_in(&workspace).is_err());
        workspace.mark_unlisted("the network took it off").unwrap();
        assert_eq!(is_in(&workspace), Ok(None));
    }
}
