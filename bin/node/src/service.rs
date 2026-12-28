//! `ducktape service`: a workspace's node kept running by the OS's service manager (launchd on
//! macOS, systemd --user elsewhere) under a name of that workspace's own, which holds the node's
//! HTTP socket so the node answers from the moment install returns, and starts it at each login.
use clap::Subcommand;
use node_home::service::{self, Refused, Standing};
use node_home::{Workspace, lifetime};

use super::lifetime::{said_running, this_program};

#[derive(Subcommand)]
pub enum ServiceVerb {
    #[command(
        about = "register this workspace's node with the service manager and start it; it starts \
                 again at each login. One already running as this would install it is left \
                 running, and one that `start` or a terminal runs ends only once its service is \
                 defined. It runs the workspace's own bin/ducktape, or this ducktape where there is \
                 none. Prints JSON: the address the node answers at, until a network is \
                 founded or joined there the setup code it waits under, and `stops_at_logout`: \
                 why it would stop when this account logs out, or null"
    )]
    Install,
    #[command(about = "print whether the service manager runs this workspace's node")]
    Status,
    #[command(about = "stop this workspace's node until the next login, install or start")]
    Stop,
    #[command(
        about = "stop this workspace's node and remove it from the service manager; the \
                 workspace stays"
    )]
    Uninstall,
}

pub fn execute(workspace: &Workspace, verb: ServiceVerb) -> Result<(), String> {
    match verb {
        ServiceVerb::Install => install(workspace),
        ServiceVerb::Status => {
            let dir = service::workspace_dir(workspace.dir())?;
            println!("{}", service::status(&service::service_id(&dir))?);
            Ok(())
        }
        ServiceVerb::Stop => stop(workspace),
        ServiceVerb::Uninstall => lifetime::uninstall(workspace),
    }
}

fn install(workspace: &Workspace) -> Result<(), String> {
    let installed = lifetime::install(workspace, &this_program()?).map_err(not_installed)?;
    println!("{}", said_running(&installed));
    Ok(())
}

fn stop(workspace: &Workspace) -> Result<(), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    match service::standing(&service::service_id(&dir))? {
        Standing::Absent => Ok(()),
        Standing::Stopped | Standing::Running(_) => lifetime::stop(workspace).map(drop),
    }
}

pub fn not_installed(refused: Refused) -> String {
    match refused {
        Refused::NoManager(why) => format!(
            "no service was installed. {why}. `ducktape start` keeps this node running without one, until this computer \
             restarts"
        ),
        Refused::Failed(said) => said,
    }
}
