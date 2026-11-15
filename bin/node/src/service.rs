//! `ducktape service`: a workspace's node kept running by the OS's service manager (launchd on
//! macOS, systemd --user elsewhere) under a name of that workspace's own, which holds the node's
//! HTTP socket so the node answers from the moment install returns, and starts it at each login.
use std::net::SocketAddr;
use std::path::Path;

use clap::Subcommand;
use node_home::service::{self, LOG, Unit};
use noded::{Settings, Workspace};

#[derive(Subcommand)]
pub enum ServiceVerb {
    #[command(
        about = "register this workspace's node with the service manager and start it; it starts \
                 again at each login, and one already running as this would install it is left \
                 running. Prints JSON: the address the node answers at and, until a \
                 network is founded or joined there, the setup code it waits under"
    )]
    Install,
    #[command(about = "print whether the service manager runs this workspace's node")]
    Status,
    #[command(about = "stop this workspace's node until the next login or install")]
    Stop,
    #[command(
        about = "stop this workspace's node and remove it from the service manager; the \
                 workspace stays"
    )]
    Uninstall,
}

pub fn execute(workspace: &Workspace, verb: ServiceVerb) -> Result<(), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let id = service::service_id(&dir);
    match verb {
        ServiceVerb::Install => install(workspace, &dir, id),
        ServiceVerb::Status => service::status(&id).map(|standing| println!("{standing}")),
        ServiceVerb::Stop => service::stop(&id),
        ServiceVerb::Uninstall => service::uninstall(&id),
    }
}

fn install(workspace: &Workspace, dir: &Path, id: String) -> Result<(), String> {
    let (http, _) = noded::settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let halo_node = workspace.halo_node().map_err(said)?.is_some();
    let waits_to_be_set_up = !workspace.joined() && !halo_node;
    let setup_code = match waits_to_be_set_up {
        true => Some(workspace.setup_code().map_err(said)?.to_string()),
        false => None,
    };
    let unit = unit_of(workspace, dir, http, id)?;
    service::keep_private(&unit.log)?;
    service::install(&unit)?;
    let address = format!("http://{http}");
    let installed = serde_json::json!({
        "address": address,
        "setup_code": setup_code,
        "workspace": dir.display().to_string(),
    });
    println!("{installed}");
    Ok(())
}

fn unit_of(
    workspace: &Workspace,
    dir: &Path,
    http: SocketAddr,
    id: String,
) -> Result<Unit, String> {
    let binary = std::env::current_exe().map_err(said)?;
    let keys = service::workspace_dir(workspace.keys_dir())?;
    let mut arguments = vec![
        binary.display().to_string(),
        "--workspace".to_owned(),
        dir.display().to_string(),
    ];
    let keys_elsewhere = keys != dir;
    if keys_elsewhere {
        arguments.extend(["--node-keys".to_owned(), keys.display().to_string()]);
    }
    arguments.push("run".to_owned());
    Ok(Unit {
        id,
        arguments,
        http,
        log: dir.join(LOG),
    })
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}
