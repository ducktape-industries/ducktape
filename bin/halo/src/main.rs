//! `halo`: a halo node, the light end of a ducktape network, holding no consensus and no state:
//! `serve` answers egress for the member relaying it, and `run` runs the halo node a workspace
//! joined as, with the node API its computer's programs attach to.
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use node_home::{Page, Settings, Workspace};

#[derive(Parser)]
#[command(name = "halo", about = "a halo node of a ducktape network", version)]
struct Cli {
    #[arg(
        long,
        global = true,
        help = "the workspace folder [default: the ducktape home]"
    )]
    workspace: Option<PathBuf>,
    #[command(subcommand)]
    verb: Verb,
}

#[derive(Subcommand)]
enum Verb {
    #[command(
        about = "serve what this workspace's egress.toml names with its key, reading and \
                 answering over halo through a member on the ducktape/halo lane"
    )]
    Serve {
        #[arg(
            long,
            help = "the local UDP address halo binds; the halo node only dials out from it"
        )]
        halo: SocketAddr,
        #[command(flatten)]
        bootstrap: BootstrapFlags,
    },
    #[command(
        about = "run the halo node this workspace joined as: its egress, its web app, and the \
                 node API the programs on this computer attach to"
    )]
    Run {
        #[arg(
            long,
            help = "the HTTP address it serves [default: the workspace's node.toml]"
        )]
        http: Option<SocketAddr>,
        #[arg(
            long,
            help = "the UDP address halo binds [default: the workspace's node.toml]"
        )]
        halo: Option<SocketAddr>,
        #[arg(long, help = "the log filter [default: the workspace's node.toml]")]
        log: Option<String>,
        #[arg(long, help = "a folder holding the web app to serve")]
        web: Option<PathBuf>,
        #[command(flatten)]
        bootstrap: BootstrapFlags,
    },
}

#[derive(clap::Args)]
struct BootstrapFlags {
    #[arg(
        long,
        value_delimiter = ',',
        help = "halo addresses, host:port, of peers to reach the network through, \
                comma-delimited [default: the workspace's halo-node.toml, then its peer book]"
    )]
    peers: Option<Vec<String>>,
    #[arg(
        long,
        help = "the chain id: the network's label as /v1/status names it, like duckpond \
                [default: the workspace's halo-node.toml]"
    )]
    chain_id: Option<String>,
}

impl BootstrapFlags {
    fn bootstrap(self) -> halo_node::process::Bootstrap {
        halo_node::process::Bootstrap {
            peers: self.peers,
            chain_id: self.chain_id,
        }
    }
}

fn main() -> ExitCode {
    match execute(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(said) => {
            eprintln!("halo: {said}");
            ExitCode::FAILURE
        }
    }
}

fn execute(cli: Cli) -> Result<(), String> {
    let dir = match cli.workspace {
        Some(dir) => dir,
        None => ducktape_home::root().map_err(|error| error.to_string())?,
    };
    let workspace = Workspace::at(dir);
    match cli.verb {
        Verb::Serve { halo, bootstrap } => {
            halo_node::process::serve(workspace, halo, &bootstrap.bootstrap())
        }
        Verb::Run {
            http,
            halo,
            log,
            web,
            bootstrap,
        } => {
            let flags = Settings {
                http,
                halo,
                log,
                ..Settings::default()
            };
            let page = web.map(Page::Folder);
            halo_node::process::run(
                &workspace,
                page.as_ref(),
                &flags,
                &bootstrap.bootstrap(),
                None,
            )
        }
    }
}
