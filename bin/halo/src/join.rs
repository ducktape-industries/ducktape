//! `halo join '<invite>'`: this computer brought into the network of an invite and its halo kept
//! running, told to whoever sits at the terminal in sentences. Said again there, it starts the halo
//! afresh; said on a computer the network does not list any more, it joins anew under a new key.
use halo_node::Source;
use halo_node::process::{self, Bootstrap, ENDED, Lent, Settled};
use node_home::service::{self, Standing};
use node_home::{Settings, Workspace};

use crate::{install, said};

pub fn join(
    workspace: &Workspace,
    flags: &Settings,
    invite: &str,
    through: Vec<String>,
) -> Result<(), String> {
    if let Some(network) = is_in(workspace)? {
        println!("This computer is in {network} already, so its halo starts afresh.");
        match kept_running(workspace, flags)? {
            Settled::Unlisted(_) => {}
            settled => return told(&network, Lent::Before, settled),
        }
    }
    joined(workspace, invite, through)?;
    let network = is_in(workspace)?.ok_or("the join kept no network")?;
    println!("Joined {network}.");
    told(&network, Lent::Itself, kept_running(workspace, flags)?)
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
    let Err(why) = process::joined(workspace, &bootstrap) else {
        return Ok(());
    };
    if !was_here {
        std::fs::remove_dir_all(workspace.dir()).map_err(said)?;
    }
    Err(why)
}

fn kept_running(workspace: &Workspace, flags: &Settings) -> Result<Settled, String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let id = service::service_id(&dir);
    let started = service::stop(&id).and_then(|()| {
        let bootstrap = Bootstrap::default();
        install(workspace, flags, &bootstrap, None, None, &dir, id.clone())
    });
    let http = started.map_err(|why| {
        format!("nothing on this computer keeps its halo running ({why}): `halo` runs it in this terminal")
    })?;
    match service::standing(&id)? {
        Standing::Running(pid) => {
            let base = format!("http://{http}");
            process::settled(workspace, base, workspace, pid)
        }
        Standing::Stopped | Standing::Absent => process::ended(workspace, ENDED.to_owned()),
    }
}

fn told(network: &str, lent: Lent, settled: Settled) -> Result<(), String> {
    let stands = match settled {
        Settled::Listed(stands) => stands,
        Settled::Unlisted(why) => return Err(why),
        Settled::Ended(why) => return Err(format!("its halo did not stay up: {why}")),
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
    fn a_text_that_is_no_invite_is_refused_and_leaves_nothing_on_the_computer() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path().join("ducktape"));
        for text in ["", "home", "http://127.0.0.1:1"] {
            let refused = join(&workspace, &Settings::default(), text, Vec::new()).unwrap_err();
            assert!(refused.contains("that is no invite"), "{text}: {refused}");
        }
        assert!(!workspace.dir().exists());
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
