//! `halo`: the light end of a ducktape network, holding no consensus and no state: it reaches the
//! network through a member, serves its computer's programs the node API, and runs what its owner
//! placed on it.
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use node_home::{Page, Settings, Workspace};

#[derive(Parser)]
#[command(name = "halo", about = "a halo of a ducktape network", version)]
struct Cli {
    #[arg(long, help = "the workspace folder [default: the ducktape home]")]
    workspace: Option<PathBuf>,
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
    #[arg(
        long,
        help = "the account that owns this halo and alone places on it \
                [default: the workspace's halo-node.toml]"
    )]
    owner: Option<u64>,
}

#[derive(Parser)]
#[command(name = "halo confine")]
struct Confine {
    #[arg(long)]
    read: Vec<PathBuf>,
    #[arg(long)]
    write: Vec<PathBuf>,
    #[arg(long)]
    connect: Vec<u16>,
    #[arg(long)]
    listen: bool,
    #[arg(long)]
    env: PathBuf,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

fn main() -> ExitCode {
    let confining = std::env::args_os().nth(1).is_some_and(|verb| verb == "confine");
    let done = match confining {
        true => {
            let asked = Confine::parse_from(std::env::args_os().skip(1));
            let Confine {
                read,
                write,
                connect,
                listen,
                env,
                command,
            } = asked;
            halo_node::confine(read, write, connect, listen, env, command)
        }
        false => execute(Cli::parse()),
    };
    match done {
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
    let flags = Settings {
        http: cli.http,
        halo: cli.halo,
        log: cli.log,
        ..Settings::default()
    };
    let page = cli.web.map(Page::Folder);
    let bootstrap = halo_node::process::Bootstrap {
        peers: cli.peers,
        chain_id: cli.chain_id,
        owner: cli.owner,
    };
    halo_node::process::run(&workspace, page.as_ref(), &flags, &bootstrap, None)
}
