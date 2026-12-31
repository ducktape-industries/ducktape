//! `halo`: the light end of a ducktape network, holding no consensus and no state: it reaches the
//! network through a member, serves its computer's programs the node API, and runs what its owner
//! placed on it.
#[macro_use]
extern crate node_home;

mod join;

use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use halo_node::process::{Bootstrap, Coordinating, Ended, RunBy};
use halo_node::renewing::{self, Daily};
use node_home::adopted::{self, Role};
use node_home::service::{self, LOG, Refused, Unit};
use node_home::{Holder, Place, Settings, Workspace, lifetime};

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
        "  halo join '<invite>'                              join the network of an invite and keep running\n",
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
        help = "the network to join when this workspace has joined none, by its link with the \
                invite made for this computer, or a member node of it by its HTTP address: it \
                keeps the peers, chain id, owner (--owner) and the validators its light node \
                trusts in halo-node.toml"
    )]
    join: Option<String>,
    #[command(subcommand)]
    verb: Option<Verb>,
}

#[derive(Subcommand)]
enum Verb {
    #[command(
        about = "bring this computer into the network of an invite and keep its halo running \
                 under the OS's service manager, or, where none answers, in this terminal until \
                 it is stopped: it is a computer of the account the invite is for from then on, at \
                 once or once that account says yes. Said again on a computer that is in, with the \
                 invite or without, it starts the halo afresh, which looks again at what the \
                 computer can do"
    )]
    Join {
        #[arg(
            long,
            value_name = "NODE@ADDRESS",
            value_delimiter = ',',
            help = "members of the network to join it through, comma-delimited: each its node's key \
                    in hex, @ and the wss:// address it registered. The line made for a computer \
                    names them, and the network's coordinators lead to the others"
        )]
        through: Vec<String>,
        #[arg(
            value_name = "INVITE",
            help = "the text of the invite made for this computer, in quotes; a computer that is \
                    in a network needs none"
        )]
        invite: Option<String>,
    },
    #[command(
        subcommand,
        about = "keep this workspace's halo running under the OS's service manager"
    )]
    Service(ServiceVerb),
    #[command(
        about = "print the newest lines of the log this computer keeps of what a program placed on it \
                 said here, once its owner placed it so"
    )]
    Logs {
        #[arg(help = "the program's name on its network, like ducktape-industries/model")]
        program: String,
        #[arg(long, default_value_t = 200, help = "how many lines")]
        lines: usize,
    },
    #[command(
        about = "run as a coordinator on the UDP address --halo names, under the workspace's key: \
                 any network's nodes link to it, it tells each where it sees it and passes their \
                 introductions on with that address. It joins no network and reads nothing it \
                 carries. With --keeps and --carries it opens networks by their short links too, \
                 each only once that network chose this coordinator for it"
    )]
    Coordinate {
        #[arg(
            long,
            value_name = "LINKS",
            default_value_t = 0,
            help = "how many devices' first links to a network it carries at once, each until a \
                    computer there lets the device in and at most 8 MiB: past that many, the one \
                    it carried longest gives way. 0 carries none"
        )]
        carries: usize,
        #[arg(
            long,
            value_name = "MIB",
            default_value_t = 1024,
            help = "how many MiB all such links take together from one midnight (UTC) to the next: \
                    past that no other begins that day, though it starts again, and everything \
                    else goes on"
        )]
        carries_a_day: u64,
        #[arg(
            long,
            value_name = "NETWORKS",
            default_value_t = 0,
            help = "how many networks that registered themselves it keeps, each in at most 1 MiB \
                    and until none of its computers came for 90 days: past that many, a new one \
                    takes the place of the last that came. 0 keeps none. Those `halo introduce` \
                    entered are kept beside them"
        )]
        keeps: usize,
        #[arg(
            long,
            value_name = "HH:MM",
            help = "when it moves to a later release by itself, a time of day in UTC [default: \
                    never]. An hour before, it takes the release its publisher signed last, tries it \
                    beside itself and says which it is in its log and in updates.json in its \
                    workspace. It moves in its own process, under the same key and line, and goes \
                    back once if most of its networks, or one that `halo introduce` entered, do not \
                    come back within five minutes. `follow_core = false` in its node.toml holds it \
                    where it is until `halo accept` names that release. Without this it runs the \
                    file it is started with"
        )]
        updates_at: Option<Daily>,
    },
    #[command(
        about = "let this workspace's coordinator, which `follow_core = false` in its node.toml holds, \
                 move to the release that waits there, at the next time its --updates-at names. It \
                 goes on running meanwhile"
    )]
    Accept {
        #[arg(
            value_name = "COMMIT",
            required_unless_present = "none",
            help = "the commit of that release, whole, as updates.json in the workspace names it \
                    under `waits`. A later release waits for a word of its own"
        )]
        commit: Option<String>,
        #[arg(
            long,
            conflicts_with = "commit",
            help = "take back every release accepted before, up to the moment the coordinator moves"
        )]
        none: bool,
    },
    #[command(
        name = renewing::TRIES,
        hide = true,
        about = "run a coordinator's line in a copy of its workspace until a device was answered there; \
                 the coordinator that is to become this core asks"
    )]
    Tries {
        #[arg(long = "in", value_name = "FOLDER")]
        copy: PathBuf,
        #[arg(
            last = true,
            help = "what the coordinator was started with, without its program"
        )]
        line: Vec<OsString>,
    },
    #[command(
        about = "enter a network whose first block names no computers into this workspace's \
                 coordinator, which then finds it by its short link: such a network cannot \
                 register itself. The coordinator is stopped first, and started again after"
    )]
    Introduce {
        #[arg(
            value_name = "CARD",
            help = "the network's card, as `ducktape card` prints it on a computer that runs the \
                    network. Take it from the people of that network: the computers it names are \
                    the network's from then on"
        )]
        card: String,
    },
    #[command(
        name = adopted::TAKES_OVER,
        hide = true,
        about = "say whether this core runs by the line it is given, and nothing else; the halo that is \
                 to become it asks"
    )]
    TakesOver {
        #[arg(
            last = true,
            help = "what the halo was started with, without its program"
        )]
        line: Vec<OsString>,
    },
}

#[derive(Subcommand)]
enum ServiceVerb {
    #[command(
        about = "register this workspace's halo with the service manager, run with the peers, \
                 chain id and owner given here, and start it; it starts again at each login. One \
                 that a terminal runs ends only once its service is defined. \
                 Prints JSON: the address the halo answers at and `stops_at_logout`: why it \
                 would stop when this account logs out, or null"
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

fn main() -> ExitCode {
    if let Some(code) = halo_node::child_verb() {
        return code;
    }
    node_home::raise_open_file_limit();
    let done = execute(Cli::parse());
    if let Err(ended) = &done {
        eprintln!("halo: {ended}");
    }
    ExitCode::from(exit_of(&done))
}

const ENDPOINT_LOST: u8 = 75;

fn exit_of(done: &Result<(), Ended>) -> u8 {
    match done {
        Ok(()) | Err(Ended::Unlisted(_)) => 0,
        Err(Ended::EndpointLost | Ended::AskedAgain { .. }) => ENDPOINT_LOST,
        Err(Ended::Failed(_)) => 1,
    }
}

/// What the line of a running halo, without its program, says to this one.
fn read(line: Vec<OsString>) -> Result<Cli, String> {
    let line = std::iter::once("halo".into()).chain(line);
    Cli::try_parse_from(line).map_err(said)
}

fn takes_over(line: Vec<OsString>) -> Result<(), String> {
    let cli = read(line)?;
    match cli.verb.is_none() || cli.renews() {
        true => Ok(()),
        false => Err("this line runs no halo".to_owned()),
    }
}

fn tries(copy: PathBuf, line: Vec<OsString>) -> Result<(), String> {
    match read(line)?.verb {
        Some(Verb::Coordinate {
            carries,
            carries_a_day,
            keeps,
            ..
        }) => {
            let carries = halo_node::introducing::carries(carries, carries_a_day);
            renewing::tries(&Workspace::at(copy), carries, keeps)
        }
        _ => Err("this line runs no coordinator".to_owned()),
    }
}

impl Cli {
    /// Whether it runs a coordinator that moves to later releases by itself.
    fn renews(&self) -> bool {
        matches!(
            self.verb,
            Some(Verb::Coordinate {
                updates_at: Some(_),
                ..
            })
        )
    }
}

fn execute(cli: Cli) -> Result<(), Ended> {
    match cli.verb {
        Some(Verb::TakesOver { line }) => return Ok(takes_over(line)?),
        Some(Verb::Tries { copy, line }) => return Ok(tries(copy, line)?),
        _ => {}
    }
    service::reserves_what_it_hands_on_at().map_err(said)?;
    let (serves, renews) = (cli.verb.is_none(), cli.renews());
    let dir = match cli.workspace {
        Some(dir) => dir,
        None => ducktape_home::root().map_err(said)?,
    };
    let workspace = Workspace::at(dir);
    if renews {
        let built = node_home::build_time();
        adopted::runs_a_later_file(&workspace, Role::Halo, built).map_err(said)?;
        adopted::become_at_start(&workspace, Role::Halo, halo_node::EXECUTES)?;
    }
    if serves {
        adopted::become_at_start(&workspace, Role::Halo, halo_node::EXECUTES)?;
        halo_node::delegated(&workspace, Role::Halo)?;
    }
    let http = match serves {
        true => cli.http.or_else(|| service::kept_http(&workspace)),
        false => cli.http,
    };
    let flags = Settings {
        http: http.map(Place::Only),
        halo: cli.halo.map(Place::Only),
        log: cli.log,
        ..Settings::default()
    };
    let bootstrap = Bootstrap {
        peers: cli.peers,
        chain_id: cli.chain_id,
        owner: cli.owner,
        join: cli.join,
        through: Vec::new(),
    };
    let joins_first = cli.verb.is_some() && bootstrap.join.is_some();
    if joins_first {
        halo_node::process::joined(&workspace, &bootstrap).map_err(|unjoined| unjoined.why)?;
    }
    match cli.verb {
        Some(Verb::Join { through, invite }) => {
            join::join(&workspace, &flags, invite.as_deref(), through)
        }
        Some(Verb::Service(verb)) => Ok(serviced(
            &workspace,
            &flags,
            &bootstrap,
            cli.web.as_deref(),
            cli.relay,
            verb,
        )?),
        Some(Verb::Logs { program, lines }) => {
            let logs = node_home::program_logs::told(workspace.dir(), &program, lines)?;
            print!("{logs}");
            Ok(())
        }
        Some(Verb::TakesOver { .. } | Verb::Tries { .. }) => {
            unreachable!("answered before the workspace is found")
        }
        Some(Verb::Coordinate {
            carries,
            carries_a_day,
            keeps,
            updates_at,
        }) => {
            let hold = workspace.hold(Holder::Run).map_err(said)?;
            let lets = Coordinating {
                carries: halo_node::introducing::carries(carries, carries_a_day),
                keeps,
                updates_at,
            };
            halo_node::process::coordinate(&workspace, &flags, lets, &hold)
        }
        Some(Verb::Accept { commit: None, .. }) => Ok(renewing::accept_none(&workspace)?),
        Some(Verb::Accept {
            commit: Some(commit),
            ..
        }) => {
            let at = renewing::accept(&workspace, &commit)?;
            println!("the coordinator moves to {commit} at the next {at} (UTC)");
            Ok(())
        }
        Some(Verb::Introduce { card }) => {
            let _stopped = workspace.hold(Holder::Run).map_err(said)?;
            let entered = halo_node::introducing::enter(&workspace, &card)?;
            println!("{entered}");
            Ok(())
        }
        None => {
            let handed = service::handed()?;
            let hold = match handed.hold {
                Some(hold) => workspace.handed_hold(hold).map_err(said)?,
                None => lifetime::hold_for_a_halo(&workspace)?,
            };
            halo_node::process::run(
                &workspace,
                cli.web.as_deref(),
                &flags,
                &bootstrap,
                handed.http,
                cli.relay,
                RunBy::Process,
                &hold,
            )
        }
    }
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
        ServiceVerb::Install => {
            let (unit, _) = unit(workspace, flags, bootstrap, web, relay, &dir, id)?;
            install(workspace, &unit).map_err(said)?;
            let installed = serde_json::json!({
                "address": format!("http://{}", unit.http),
                "stops_at_logout": node_home::stops_at_logout(),
            });
            println!("{installed}");
            Ok(())
        }
        ServiceVerb::Status => service::status(&id).map(|standing| println!("{standing}")),
        ServiceVerb::Stop => service::stop(&id),
        ServiceVerb::Uninstall => service::uninstall(&id),
    }
}

/// The workspace's halo as whatever keeps it runs it, and where it is to answer.
fn unit(
    workspace: &Workspace,
    flags: &Settings,
    bootstrap: &Bootstrap,
    web: Option<&Path>,
    relay: Option<SocketAddr>,
    dir: &Path,
    id: String,
) -> Result<(Unit, Place), String> {
    if let Some(why) = workspace.unlisted() {
        return Err(why);
    }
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
        arguments.extend(["--halo".to_owned(), halo.at().to_string()]);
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
        http: http.at(),
        log: dir.join(LOG),
    };
    Ok((unit, http))
}

/// Has the service manager keep the halo; one that runs in a terminal ends only once its service is defined.
fn install(workspace: &Workspace, unit: &Unit) -> Result<(), Refused> {
    let turn = workspace.turn().map_err(said)?;
    service::keep_private(&unit.log)?;
    service::install(unit, || lifetime::make_way_for_a_halo(workspace, &turn))
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
#[path = "../../node/src/written/commands.rs"]
#[allow(dead_code)]
mod commands;

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;

    use super::commands::{self, Place, stands_in};
    use super::*;

    #[test]
    fn a_lost_endpoint_exits_apart_from_every_other_end() {
        assert_eq!(exit_of(&Ok(())), 0);
        let taken_off = Ended::Unlisted(halo_node::GONE.to_owned());
        assert_eq!(exit_of(&Err(taken_off)), 0, "its service starts it no more");
        assert_eq!(exit_of(&Err(Ended::EndpointLost)), ENDPOINT_LOST);
        assert_eq!(exit_of(&Err(Ended::Failed("no owner".to_owned()))), 1);
    }

    #[test]
    fn every_halo_command_in_the_documents_is_one_this_binary_takes() {
        let written = commands::of("halo");
        assert!(!written.is_empty());
        let refused: Vec<String> = written
            .iter()
            .filter(|one| {
                let verb = one.words.first().map(String::as_str);
                !verb.is_some_and(|verb| halo_node::CHILD_VERBS.contains(&verb))
            })
            .filter_map(|one| {
                let line = std::iter::once("halo").chain(one.words.iter().map(String::as_str));
                let error = Cli::try_parse_from(line).err()?;
                let sample = one.place == Place::Sample;
                let left_to_the_reader = one.words.iter().any(|word| stands_in(word));
                let stands = match error.kind() {
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => true,
                    ErrorKind::ValueValidation => left_to_the_reader,
                    ErrorKind::InvalidValue
                    | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => !sample,
                    _ => false,
                };
                (!stands).then(|| format!("{} halo {}: {error}", one.at, one.words.join(" ")))
            })
            .collect();
        assert!(refused.is_empty(), "{}", refused.join("\n"));
    }
}
