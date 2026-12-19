//! `halo`: the light end of a ducktape network, holding no consensus and no state: it reaches the
//! network through a member, serves its computer's programs the node API, and runs what its owner
//! placed on it.
use std::ffi::{OsStr, OsString};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use halo_node::process::{Bootstrap, Ended};
use node_home::service::{self, LOG, Unit};
use node_home::{End, Holder, Page, Settings, Workspace};

#[derive(Parser)]
#[command(
    name = "halo",
    about = "the worker that runs a ducktape network's off-chain work on this computer",
    long_about = concat!(
        "halo lends this computer to a ducktape network. It keeps no chain state and takes no\n",
        "part in consensus: it reaches the network through a member node and runs the off-chain\n",
        "part of the programs placed on it, such as builds and tests, web requests, model calls\n",
        "or a shell, serving them the node API. Its owner decides which programs it runs."
    ),
    after_help = concat!(
        "To start:\n",
        "  halo --join <member-address> --owner <account>   join a network through a member node and run\n",
        "  halo service install                             keep this workspace's halo running\n",
        "  halo                                             run with this workspace's saved settings"
    ),
    version = node_home::build_version()
)]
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
    #[arg(
        long,
        help = "an HTTP address it serves halo's own WebSocket relay on and nothing else, for a \
                tunnel to carry other keys' halo links to it [default: none]"
    )]
    relay: Option<SocketAddr>,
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
    #[arg(
        long,
        help = "a member node's HTTP address to join its network through, when this workspace \
                has joined none: it keeps the peers, chain id and owner (--owner) in \
                halo-node.toml and the validators its light node trusts in node.toml"
    )]
    join: Option<String>,
    #[command(subcommand)]
    verb: Option<Verb>,
}

#[derive(Subcommand)]
enum Verb {
    #[command(
        subcommand,
        about = "keep this workspace's halo running under the OS's service manager"
    )]
    Service(ServiceVerb),
    #[command(
        about = "run as a coordinator on the UDP address --halo names, under the workspace's key: \
                 any network's nodes link to it, it tells each where it sees it and passes their \
                 introductions on with that address; it joins no network and carries no traffic"
    )]
    Coordinate,
}

#[derive(Subcommand)]
enum ServiceVerb {
    #[command(
        about = "register this workspace's halo with the service manager, run with the peers, \
                 chain id and owner given here, and start it; it starts again at each login. \
                 Prints JSON: the address the halo answers at"
    )]
    Install,
    #[command(about = "print whether the service manager runs this workspace's halo")]
    Status,
    #[command(about = "stop this workspace's halo until the next login or install")]
    Stop,
    #[command(
        about = "stop this workspace's halo and remove it from the service manager; the \
                 workspace stays"
    )]
    Uninstall,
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
    own_net: bool,
    #[arg(long)]
    env: PathBuf,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

#[cfg(target_os = "linux")]
#[derive(Parser)]
#[command(name = "halo enter")]
struct Enter {
    #[arg(long)]
    procs: PathBuf,
    #[arg(long)]
    oom: PathBuf,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

fn main() -> ExitCode {
    if let Some(code) = git_remote_duck::helped() {
        return code;
    }
    if let Some(code) = halo_node::ducktape() {
        return code;
    }
    let verb = std::env::args_os().nth(1);
    let keeps_a_run = verb.as_deref() == Some(OsStr::new(halo_node::KEEP));
    if keeps_a_run {
        return halo_node::keep();
    }
    let done = match verb.as_deref().and_then(OsStr::to_str) {
        Some("confine") => {
            confined(Confine::parse_from(std::env::args_os().skip(1))).map_err(Ended::from)
        }
        #[cfg(target_os = "linux")]
        Some("enter") => {
            entered(Enter::parse_from(std::env::args_os().skip(1))).map_err(Ended::from)
        }
        Some(halo_node::FILE_CHILD) => halo_node::answer_confined().map_err(Ended::from),
        _ => execute(Cli::parse()),
    };
    if let Err(ended) = &done {
        eprintln!("halo: {ended}");
    }
    ExitCode::from(exit_of(&done))
}

const ENDPOINT_LOST: u8 = 75;

fn exit_of(done: &Result<(), Ended>) -> u8 {
    match done {
        Ok(()) => 0,
        Err(Ended::EndpointLost) => ENDPOINT_LOST,
        Err(Ended::Failed(_)) => 1,
    }
}

fn confined(asked: Confine) -> Result<(), String> {
    let Confine {
        read,
        write,
        connect,
        listen,
        own_net,
        env,
        command,
    } = asked;
    halo_node::confine(read, write, connect, listen, own_net, env, command)
}

#[cfg(target_os = "linux")]
fn entered(asked: Enter) -> Result<(), String> {
    let Enter {
        procs,
        oom,
        command,
    } = asked;
    halo_node::enter(procs, oom, command)
}

fn execute(cli: Cli) -> Result<(), Ended> {
    let dir = match cli.workspace {
        Some(dir) => dir,
        None => ducktape_home::root().map_err(said)?,
    };
    let workspace = Workspace::at(dir);
    let flags = Settings {
        http: cli.http,
        halo: cli.halo,
        log: cli.log,
        ..Settings::default()
    };
    let bootstrap = Bootstrap {
        peers: cli.peers,
        chain_id: cli.chain_id,
        owner: cli.owner,
    };
    if let Some(node) = cli.join {
        joined(&workspace, node, bootstrap.owner)?;
    }
    match cli.verb {
        Some(Verb::Service(verb)) => Ok(serviced(
            &workspace,
            &flags,
            &bootstrap,
            cli.web.as_deref(),
            cli.relay,
            verb,
        )?),
        Some(Verb::Coordinate) => {
            let hold = workspace.hold(Holder::Run).map_err(said)?;
            let ran = halo_node::process::coordinate(&workspace, &flags, &hold);
            hold.ended(end_of(&ran)).map_err(said)?;
            ran
        }
        None => {
            let page = cli.web.map(Page::Folder);
            let handed = service::handed()?;
            let hold = match handed.hold {
                Some(hold) => workspace.handed_hold(hold),
                None => workspace.hold(Holder::Run),
            }
            .map_err(said)?;
            let ran = halo_node::process::run(
                &workspace,
                page.as_ref(),
                &flags,
                &bootstrap,
                handed.http,
                cli.relay,
                None,
                &hold,
            );
            hold.ended(end_of(&ran)).map_err(said)?;
            ran
        }
    }
}

fn joined(workspace: &Workspace, node: String, owner: Option<u64>) -> Result<(), String> {
    let unjoined = workspace.halo_node().map_err(said)?.is_none();
    if !unjoined {
        return Ok(());
    }
    let Some(owner) = owner else {
        return Err("--join needs --owner: the account that owns this halo".to_owned());
    };
    halo_node::process::join(workspace, node, owner).map(drop)
}

fn serviced(
    workspace: &Workspace,
    flags: &Settings,
    bootstrap: &Bootstrap,
    web: Option<&Path>,
    relay: Option<SocketAddr>,
    verb: ServiceVerb,
) -> Result<(), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    let id = service::service_id(&dir);
    match verb {
        ServiceVerb::Install => install(workspace, flags, bootstrap, web, relay, &dir, id),
        ServiceVerb::Status => service::status(&id).map(|standing| println!("{standing}")),
        ServiceVerb::Stop => service::stop(&id),
        ServiceVerb::Uninstall => service::uninstall(&id),
    }
}

fn install(
    workspace: &Workspace,
    flags: &Settings,
    bootstrap: &Bootstrap,
    web: Option<&Path>,
    relay: Option<SocketAddr>,
    dir: &Path,
    id: String,
) -> Result<(), String> {
    bootstrap.over(workspace.halo_node().map_err(said)?)?;
    let (http, _) = node_home::settle_sockets(workspace, flags).map_err(said)?;
    let binary = std::env::current_exe().map_err(said)?;
    let mut arguments = vec![
        binary.display().to_string(),
        "--workspace".to_owned(),
        dir.display().to_string(),
    ];
    if let Some(peers) = &bootstrap.peers {
        arguments.extend(["--peers".to_owned(), peers.join(",")]);
    }
    if let Some(chain_id) = &bootstrap.chain_id {
        arguments.extend(["--chain-id".to_owned(), chain_id.clone()]);
    }
    if let Some(owner) = bootstrap.owner {
        arguments.extend(["--owner".to_owned(), owner.to_string()]);
    }
    if let Some(halo) = flags.halo {
        arguments.extend(["--halo".to_owned(), halo.to_string()]);
    }
    if let Some(relay) = relay {
        arguments.extend(["--relay".to_owned(), relay.to_string()]);
    }
    if let Some(log) = &flags.log {
        arguments.extend(["--log".to_owned(), log.clone()]);
    }
    if let Some(web) = web {
        let web = service::workspace_dir(web)?;
        arguments.extend(["--web".to_owned(), web.display().to_string()]);
    }
    let unit = Unit {
        id,
        arguments,
        http,
        log: dir.join(LOG),
    };
    service::keep_private(&unit.log)?;
    service::install(&unit)?;
    println!("{{\"address\":\"http://{http}\"}}");
    Ok(())
}

fn end_of(ran: &Result<(), Ended>) -> End {
    match ran {
        Ok(()) => End::Asked,
        Err(Ended::EndpointLost) => End::Lost {
            said: Ended::EndpointLost.to_string(),
        },
        Err(Ended::Failed(said)) => End::Failed { said: said.clone() },
    }
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn enter_hands_on_every_word_after_its_first_split_a_keepers_own_split_included() {
        let line = [
            "enter",
            "--procs",
            "/c/runs/cgroup.procs",
            "--oom",
            "/proc/self/oom_score_adj",
            "--",
            "/proc/self/exe",
            "keep",
            "/w/runs/r",
            "run",
            "--",
            "/opt/bwrap",
            "--unshare-pid",
        ];
        let asked = Enter::parse_from(line);
        let words: Vec<&str> = asked
            .command
            .iter()
            .filter_map(|word| word.to_str())
            .collect();
        assert_eq!(words, line[6..]);
        assert_eq!(asked.procs, PathBuf::from("/c/runs/cgroup.procs"));
    }

    #[test]
    fn a_lost_endpoint_exits_apart_from_every_other_end() {
        assert_eq!(exit_of(&Ok(())), 0);
        assert_eq!(exit_of(&Err(Ended::EndpointLost)), ENDPOINT_LOST);
        assert_eq!(exit_of(&Err(Ended::Failed("no owner".to_owned()))), 1);
    }
}
