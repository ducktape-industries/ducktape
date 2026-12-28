//! `ducktape join '<invite>' '<node invite>'`: this computer made a full node of the invite's network, its node kept
//! running and the computer lent to the account the invite is for, told at the terminal in sentences. Said again there, it
//! starts the node afresh, or the copy over where that was cut off.
use halo_node::process::{self, Bootstrap, Lent, Settled};
use node_home::{Holder, Workspace, lifetime, service};
use noded::{Joining, Settings, Source};

use crate::lifetime::this_program;
use crate::service::not_installed;
use crate::{JoinArgs, Sentence as _, at_most, joined_first};

const ERRORS_ALONE: &str = "error";

pub fn join(
    workspace: &Workspace,
    invite: &str,
    node_invite: &str,
    through: Vec<String>,
) -> Result<(), String> {
    let lent = if workspace.joined() {
        let network = network(workspace)?;
        println!("This computer keeps a copy of {network} already, so its node starts afresh.");
        Lent::Before
    } else {
        copied(workspace, invite, node_invite, through)?;
        Lent::WithACopy
    };
    workspace.forget_unlisted().sentence()?;
    told(&network(workspace)?, lent, kept_running(workspace)?)
}

fn network(workspace: &Workspace) -> Result<String, String> {
    Ok(workspace.descriptor().sentence()?.network)
}

fn copied(
    workspace: &Workspace,
    invite: &str,
    node_invite: &str,
    through: Vec<String>,
) -> Result<(), String> {
    if let Source::Address(_) = Source::read(invite).sentence()? {
        return Err(
            "that is no invite: copy the whole line you were given, with the quotes around each text"
                .to_owned(),
        );
    }
    let sources = Source::handed(invite, &through).sentence()?;
    crate::decode_invite(node_invite)?;
    gives_way(workspace)?;
    let was_here = workspace.dir().exists();
    let hold = workspace.hold(Holder::Join).sentence()?;
    if let Err(why) = lent(workspace, invite, through) {
        if !was_here {
            std::fs::remove_dir_all(workspace.dir()).sentence()?;
        }
        return Err(why);
    }
    let join = JoinArgs {
        invite: Some(node_invite.to_owned()),
        ..JoinArgs::default()
    };
    let flags = Settings {
        log: Some(ERRORS_ALONE.to_owned()),
        ..Settings::default()
    };
    let told = |stage| println!("{}", copying(&stage));
    let stopped = joined_first(workspace, sources, join, &flags, told)?;
    drop(hold);
    match stopped {
        true => {
            Err("stopped before the network was copied: run this line again to go on".to_owned())
        }
        false => Ok(()),
    }
}

fn copying(stage: &Joining) -> String {
    match stage {
        Joining::Seating { network, within } => format!(
            "{network} lets this computer in within {}.",
            at_most(*within)
        ),
        Joining::Receiving => {
            "Copying the network to this computer, which can take some minutes.".to_owned()
        }
        Joining::Joined { network, .. } => format!("Copied {network}."),
    }
}

fn gives_way(workspace: &Workspace) -> Result<(), String> {
    if let Some(halo) = workspace.listed_halo_node().sentence()? {
        return Err(format!(
            "{} is lent to {} without a copy of it already: take it off that network first, or keep the copy in another folder, named with --workspace",
            node_home::computer_name(),
            halo.chain_id
        ));
    }
    match workspace.holds_a_halo_node() {
        true => process::left(workspace),
        false => Ok(()),
    }
}

fn lent(workspace: &Workspace, invite: &str, through: Vec<String>) -> Result<(), String> {
    let halo = workspace.halo();
    if halo.dir().exists() {
        std::fs::remove_dir_all(halo.dir()).sentence()?;
    }
    let bootstrap = Bootstrap {
        join: Some(invite.to_owned()),
        through,
        ..Bootstrap::default()
    };
    process::joined(&halo, &bootstrap)
}

fn kept_running(workspace: &Workspace) -> Result<Settled, String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let program = this_program()?;
    let kept = service::stop(&service::service_id(&dir))
        .and_then(|()| lifetime::install(workspace, &program).map_err(not_installed));
    let kept = kept.map_err(|why| format!("the copy of the network is here, but {why}"))?;
    let base = format!("http://{}", kept.address);
    process::settled(workspace, base, &workspace.halo(), kept.pid)
}

fn told(network: &str, lent: Lent, settled: Settled) -> Result<(), String> {
    let stands = match settled {
        Settled::Listed(stands) => stands,
        Settled::Unlisted(why) | Settled::Ended(why) => {
            return Err(format!(
                "the copy of {network} is here, but {network} does not list this computer: {why}"
            ));
        }
    };
    let computer = node_home::computer_name();
    let stops = node_home::stops_at_logout();
    for line in process::words(network, &computer, lent, stops, &stands) {
        println!("{line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_that_is_not_whole_is_refused_and_leaves_nothing_on_the_computer() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path().join("ducktape"));
        for (invite, node_invite, why) in [
            ("http://127.0.0.1:1", "00", "that is no invite"),
            ("home", "00", "that is no invite"),
        ] {
            let refused = join(&workspace, invite, node_invite, Vec::new()).unwrap_err();
            assert!(refused.contains(why), "{invite}: {refused}");
        }
        assert!(!workspace.dir().exists());
    }

    #[test]
    fn the_copy_says_how_long_the_wait_is_and_when_it_is_whole() {
        let network = || "home".to_owned();
        let seating = Joining::Seating {
            network: network(),
            within: std::time::Duration::from_secs(64),
        };
        let joined = Joining::Joined {
            network: network(),
            height: 268,
        };
        assert_eq!(
            [seating, Joining::Receiving, joined].map(|stage| copying(&stage)),
            [
                "home lets this computer in within 64 seconds.",
                "Copying the network to this computer, which can take some minutes.",
                "Copied home.",
            ]
        );
    }

    #[test]
    fn a_computer_lent_from_the_same_folder_keeps_its_halo_and_one_taken_off_gives_way() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(dir.path());
        let [kept, key] = ["halo-node.toml", "identity.key"].map(|name| dir.path().join(name));
        let halo = "chain_id = \"home\"\npeers = []\nowner = 1\n";
        std::fs::write(&kept, halo).unwrap();
        let refused = gives_way(&workspace).unwrap_err();
        assert!(refused.contains("is lent to home"), "{refused}");
        workspace.mark_unlisted("the network took it off").unwrap();
        for left in [&kept, &key] {
            std::fs::write(left, "damaged").unwrap();
        }
        gives_way(&workspace).unwrap();
        assert!([&kept, &key].iter().all(|left| !left.exists()));
        std::fs::write(&key, "the key the copy enrolled by").unwrap();
        gives_way(&workspace).unwrap();
        assert!(key.exists(), "a copy that is gone on with keeps its key");
        assert!(workspace.unlisted().is_some());
    }
}
