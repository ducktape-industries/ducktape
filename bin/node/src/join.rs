//! `ducktape join '<invite>' '<node invite>'`: this computer made a full node of the invite's network, its node kept
//! running and the computer lent to the account the invite is for, told at the terminal in sentences. Where no service
//! manager answers, the node runs as `ducktape start` runs it, until the computer restarts. Said again there, it starts
//! the node afresh, or the copy over where that was cut off.
use halo_node::process::{self, Bootstrap, ByHand, KeptBy, Lent, Settled, Unjoined};
use node_home::service::{self, Refused};
use node_home::{Holder, Workspace, lifetime};
use noded::{Joining, Settings, Source};

use crate::lifetime::this_program;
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
    let (by_hand, settled) = kept_running(workspace)?;
    told(&network(workspace)?, lent, by_hand, settled)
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
    let sources = crate::leading_back(Source::handed(invite, &through).sentence()?)?;
    crate::decode_invite(node_invite)?;
    gives_way(workspace)?;
    let was_here = workspace.dir().exists();
    let hold = workspace.hold(Holder::Join).sentence()?;
    let lent = lent(workspace, &sources, invite, through)?;
    if let Err(unjoined) = lent {
        let leaves_nothing = !was_here && !unjoined.is_taken;
        if leaves_nothing {
            std::fs::remove_dir_all(workspace.dir()).sentence()?;
        }
        return Err(unjoined.why);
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

/// Whether the halo here goes on: a link's invite took its key as it joined, or as it began to.
fn goes_on(joined: Option<&str>, sources: &[Source]) -> bool {
    sources.iter().any(|source| match joined {
        Some(network) => source.leads_to(network),
        None => matches!(source, Source::Network(_)),
    })
}

fn lent(
    workspace: &Workspace,
    sources: &[Source],
    invite: &str,
    through: Vec<String>,
) -> Result<Result<(), Unjoined>, String> {
    let halo = workspace.halo();
    let joined = halo.listed_halo_node().sentence()?;
    let joined = joined.as_ref().map(|joined| joined.chain_id.as_str());
    let starts_over = halo.dir().exists() && !goes_on(joined, sources);
    if starts_over {
        std::fs::remove_dir_all(halo.dir()).sentence()?;
    }
    let bootstrap = Bootstrap {
        join: Some(invite.to_owned()),
        through,
        ..Bootstrap::default()
    };
    Ok(process::joined(&halo, &bootstrap))
}

/// Has the node run on, and answers what its person does to start it again, where no service manager does.
fn kept_running(workspace: &Workspace) -> Result<(Option<ByHand>, Settled), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let program = this_program()?;
    if node_home::firewall_asks_about(&program) {
        println!("{}", process::press_allow("ducktape"));
    }
    let installed = service::stop(&service::service_id(&dir))
        .map_err(Refused::from)
        .and_then(|()| lifetime::install(workspace, &program));
    let (by_hand, running) = match installed {
        Err(Refused::NoManager(none)) => {
            let by_hand = ByHand {
                again: ducktape_home::typed(&program, &dir, &["start".to_owned()]),
                manager_answers_once_they: none.answers_once_they,
            };
            let ended = lifetime::stop(workspace);
            let started = ended.and_then(|_| lifetime::start(workspace, &program));
            (Some(by_hand), started)
        }
        installed => (None, installed.map_err(|why| why.to_string())),
    };
    let node = running.map_err(|why| format!("the copy of the network is here, but {why}"))?;
    let base = format!("http://{}", node.address);
    let exited = move || service::exited(node.pid);
    let settled = process::settled(workspace, base, &workspace.halo(), exited)?;
    Ok((by_hand, settled))
}

fn told(
    network: &str,
    lent: Lent,
    by_hand: Option<ByHand>,
    settled: Settled,
) -> Result<(), String> {
    let stands = match settled {
        Settled::Listed(stands) => stands,
        Settled::Unlisted(why) | Settled::Ended(why) => {
            return Err(format!(
                "the copy of {network} is here, but {network} does not list this computer: {why}"
            ));
        }
    };
    let computer = node_home::computer_name();
    let stops_at_logout = node_home::stops_at_logout();
    let kept = match by_hand {
        None => KeptBy::Service { stops_at_logout },
        Some(by_hand) => KeptBy::Itself {
            stops_at_logout,
            by_hand,
        },
    };
    for line in process::words(network, &computer, lent, &kept, &stands) {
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
    fn a_line_said_again_goes_on_with_the_halo_its_link_let_in() {
        let link = Source::handed("duck://home-01020304", &[]).unwrap();
        let address = Source::handed("http://127.0.0.1:1", &[]).unwrap();
        for (joined, sources, stays) in [
            (Some("home"), &link, true),
            (None, &link, true),
            (Some("office"), &link, false),
            (Some("home"), &address, false),
            (None, &address, false),
        ] {
            assert_eq!(goes_on(joined, sources), stays, "{joined:?}");
        }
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
