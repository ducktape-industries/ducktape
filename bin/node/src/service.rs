//! `ducktape service`: a workspace's node kept running by the OS's service manager (launchd on
//! macOS, systemd --user elsewhere) under a name of that workspace's own, which holds the node's
//! HTTP socket so the node answers from the moment install returns, and starts it at each login.
use std::net::SocketAddr;
use std::path::Path;

use clap::Subcommand;
use node_home::service::{self, LOG, Refused, Unit};
use noded::{Settings, Workspace};

#[derive(Subcommand)]
pub enum ServiceVerb {
    #[command(
        about = "register this workspace's node with the service manager and start it; it starts \
                 again at each login, and one already running as this would install it is left \
                 running. Prints JSON: the address the node answers at, until a network is \
                 founded or joined there the setup code it waits under, and `stops_at_logout`: \
                 why it would stop when this account logs out, or null"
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
    let http = http.at();
    let setup_code = workspace.waiting_setup_code().map_err(said)?;
    let setup_code = setup_code.map(|code| code.to_string());
    let unit = unit_of(workspace, dir, http, id)?;
    service::keep_private(&unit.log)?;
    service::install(&unit).map_err(not_installed)?;
    let address = format!("http://{http}");
    let installed = serde_json::json!({
        "address": address,
        "setup_code": setup_code,
        "workspace": dir.display().to_string(),
        "stops_at_logout": node_home::stops_at_logout(),
    });
    println!("{installed}");
    Ok(())
}

fn not_installed(refused: Refused) -> String {
    match refused {
        Refused::NoManager(why) => format!(
            "no service was installed. {why}. `ducktape start` keeps this node running without one, until this computer \
             restarts"
        ),
        Refused::Failed(said) => said,
    }
}

fn unit_of(
    workspace: &Workspace,
    dir: &Path,
    http: SocketAddr,
    id: String,
) -> Result<Unit, String> {
    let binary = std::env::current_exe().map_err(said)?;
    let mut arguments = vec![binary.display().to_string()];
    arguments.extend(run_arguments(workspace, dir)?);
    Ok(Unit {
        id,
        arguments,
        http,
        log: dir.join(LOG),
    })
}

pub fn run_arguments(workspace: &Workspace, dir: &Path) -> Result<Vec<String>, String> {
    let keys = service::workspace_dir(workspace.keys_dir())?;
    let mut arguments = vec!["--workspace".to_owned(), dir.display().to_string()];
    let keys_elsewhere = keys != dir;
    if keys_elsewhere {
        arguments.extend(["--node-keys".to_owned(), keys.display().to_string()]);
    }
    arguments.push("run".to_owned());
    Ok(arguments)
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}
