// Which node serves a duck:// link's chain, from what this computer already knows: the node git's config
// records (duck.<label>-<salt>.node), else the node a confined run is handed in DUCKTAPE_NODE, else each
// node and each halo in this user's ducktape home that is on a network so named.

use std::path::Path;
use std::process::Command;

use ducklink::{ChainId, Link};
use futures::StreamExt as _;
use futures::stream::{self, FuturesUnordered};
use node_client::Client;
use node_client::wire::Status;
use node_home::Workspace;

const NAMED: &str = "DUCKTAPE_NODE";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Knows {
    Config,
    Run,
    Home,
}

/// Where a node, or a halo for the member it goes through, answers the node API on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Door {
    base: String,
    network: Option<String>,
}

/// What came of asking the node at `base` for its status; a halo away from its network gives none until it is back.
struct Answer {
    base: String,
    knows: Knows,
    client: Client,
    status: Result<Status, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    pub chain: ChainId,
    pub program: String,
    pub repo: String,
}

impl Remote {
    pub fn parse(url: &str) -> Result<Remote, String> {
        let link = Link::parse(url).map_err(|refused| refused.sentence)?;
        match crate::forge::repo_in(&link.tail) {
            Some((repo, [])) => Ok(Remote {
                chain: link.chain,
                program: link.program,
                repo,
            }),
            _ => Err(format!(
                "{url} is no forge repository: a git remote is {}",
                forge_link("<label>-<salt>", None, "<repo>")
            )),
        }
    }

    pub fn of(chain: &ChainId, forge: &str, repo: &str) -> Result<Remote, String> {
        Remote::parse(&forge_link(chain.authority(), Some(forge), repo))
    }

    pub fn link(&self) -> String {
        let segments = crate::forge::repo_segments(&self.repo);
        let segments = segments.into_iter().map(str::to_owned).collect();
        Link::new(self.chain.clone(), &self.program, segments)
            .expect("a parsed remote prints")
            .to_string()
    }
}

pub fn forge_link(authority: impl std::fmt::Display, forge: Option<&str>, repo: &str) -> String {
    let forge = forge.and_then(|program| ducklink::path(program, &[]));
    let forge = forge.as_deref().unwrap_or("<forge>");
    format!("duck://{authority}/{forge}/{repo}")
}

pub async fn node_of(chain: &ChainId) -> Result<(Client, Status), String> {
    let recorded = recorded(chain)?;
    let here = ducktape_home::root().map(|home| nodes_here(&home, &chain.label));
    let known = known_nodes(
        recorded,
        std::env::var(NAMED).ok(),
        here.unwrap_or_default(),
    );
    serving(chain, known).await
}

async fn serving(chain: &ChainId, known: Vec<(String, Knows)>) -> Result<(Client, Status), String> {
    let (here, named): (Vec<_>, Vec<_>) =
        (known.into_iter()).partition(|(_, knows)| *knows == Knows::Home);
    let named = stream::iter(named).then(|(base, knows)| asked(base, knows));
    let here: FuturesUnordered<_> = (here.into_iter())
        .map(|(base, knows)| asked(base, knows))
        .collect();
    let mut answers = std::pin::pin!(named.chain(here));
    let name_one = format!("`git config --global {} <node-url>`", config_key(chain));
    let mut passed = Vec::new();
    let mut silent_here = false;
    while let Some(answer) = answers.next().await {
        let Answer {
            base,
            knows,
            client,
            status,
        } = answer?;
        let status = match status {
            Ok(status) => status,
            Err(why) => {
                silent_here |= knows == Knows::Home;
                passed.push(format!("{base} did not answer ({why})"));
                continue;
            }
        };
        if serves(&status, chain) {
            return Ok((client, status));
        }

        let recorded = knows == Knows::Config;
        if recorded || status.network == chain.label {
            let theirs = ChainId::of(&status.network, &status.genesis)
                .map_or_else(|| status.network.clone(), |id| id.to_string());
            let another = format!(
                "{base} serves {theirs}, not {chain}: a network founded again under its name is another chain"
            );
            if recorded {
                return Err(another);
            }
            passed.push(another);
        }
    }
    if passed.is_empty() {
        return Err(format!(
            "this computer knows no node of {chain}: open Ducktape on it and join the network there, or name one of the network's nodes with {name_one}"
        ));
    }
    let passed = passed.join("; ");
    let open = match silent_here {
        true => format!(
            ". Open Ducktape on this computer if it is closed, or name another node with {name_one}"
        ),
        false => String::new(),
    };
    Err(format!("no node of {chain} answered: {passed}{open}"))
}

async fn asked(base: String, knows: Knows) -> Result<Answer, String> {
    let client = crate::node::client(base.clone())?;
    let status = client.status().await;
    Ok(Answer {
        base,
        knows,
        client,
        status: status.map_err(|error| crate::with_causes(&error)),
    })
}

fn serves(status: &Status, chain: &ChainId) -> bool {
    status.network == chain.label && status.genesis.starts_with(&chain.salt)
}

pub fn config_key(chain: &ChainId) -> String {
    format!("duck.{}.node", chain.authority())
}

fn recorded(chain: &ChainId) -> Result<Option<String>, String> {
    let output = Command::new("git")
        .args(["config", "--get", &config_key(chain)])
        .output()
        .map_err(|error| format!("git config: {error}"))?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout)
                .trim()
                .trim_end_matches('/')
                .to_owned(),
        )),

        Some(1) => Ok(None),
        _ => Err(format!(
            "git config: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

fn nodes_here(home: &Path, label: &str) -> Vec<String> {
    let of_another = |door: &Door| door.network.as_ref().is_some_and(|on| on != label);
    let mut doors = doors(home);
    doors.retain(|door| !of_another(door));
    doors.into_iter().map(|door| door.base).collect()
}

fn doors(home: &Path) -> Vec<Door> {
    let workspaces = ducktape_home::workspaces(home).unwrap_or_else(|_| vec![home.to_owned()]);
    let workspaces = workspaces.into_iter().map(Workspace::at);
    workspaces
        .filter_map(|workspace| match workspace.halo_node() {
            Ok(Some(joined)) => halo_door(&workspace, joined.chain_id),
            Ok(None) | Err(_) => node_door(&workspace),
        })
        .collect()
}

fn node_door(workspace: &Workspace) -> Option<Door> {
    let at = workspace.http().ok()?;
    let held = workspace.descriptor().ok();
    Some(Door {
        base: format!("http://{at}"),
        network: held.map(|held| held.network),
    })
}

/// A halo from before it wrote where it answers binds the address its settings name, or nothing.
fn halo_door(workspace: &Workspace, network: String) -> Option<Door> {
    let bound = |workspace: &Workspace| Some(workspace.settings().ok()?.http?.at());
    let at = workspace.http().ok().or_else(|| bound(workspace))?;
    Some(Door {
        base: format!("http://{at}"),
        network: Some(network),
    })
}

fn known_nodes(
    recorded: Option<String>,
    named: Option<String>,
    here: Vec<String>,
) -> Vec<(String, Knows)> {
    let recorded = recorded.into_iter().map(|base| (base, Knows::Config));
    let named = named.into_iter().map(|base| (base, Knows::Run));
    let here = here.into_iter().map(|base| (base, Knows::Home));
    let mut nodes: Vec<(String, Knows)> = Vec::new();
    for (base, knows) in recorded.chain(named).chain(here) {
        let base = base.trim_end_matches('/').to_owned();
        if !nodes.iter().any(|(known, _)| *known == base) {
            nodes.push((base, knows));
        }
    }
    nodes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_is_one_repository_of_the_program_its_link_names() {
        let remote = Remote::parse("duck://dognet-b5b6ea90/forge/app").unwrap();
        assert_eq!(remote.chain.to_string(), "dognet#b5b6ea90");
        assert_eq!(
            (remote.program.as_str(), remote.repo.as_str()),
            ("forge", "app")
        );
        assert_eq!(remote.link(), "duck://dognet-b5b6ea90/forge/app");
        let named = "duck://dognet-b5b6ea90/@ducktape-industries/forge/app";
        let remote = Remote::parse(named).unwrap();
        assert_eq!(remote.program, "ducktape-industries/forge");
        assert_eq!(remote.link(), named);
        for (forge, link) in [
            ("forge", "duck://dognet-b5b6ea90/forge/app"),
            ("ducktape-industries/forge", named),
        ] {
            let minted = Remote::of(&remote.chain, forge, "app").unwrap();
            assert_eq!(
                (minted.program.as_str(), minted.repo.as_str()),
                (forge, "app")
            );
            assert_eq!(minted.link(), link);
        }
        let unknown = forge_link("dognet-b5b6ea90", None, "app");
        assert_eq!(unknown, "duck://dognet-b5b6ea90/<forge>/app");
        for url in [
            "duck://dognet-b5b6ea90/forge",
            "duck://dognet-b5b6ea90/forge/app/7",
            "duck://dognet-b5b6ea90/forge/~21",
            "duck://dognet-b5b6ea90/forge/~021/notes",
            "duck://dognet-b5b6ea90/forge/~21/notes/7",
            "duck://dognet-b5b6ea90/forge/.hidden",
            "duck://dognet/forge/app",
            "ducktape://dognet-b5b6ea90/forge/app",
        ] {
            assert!(Remote::parse(url).is_err(), "{url}");
        }
    }

    #[test]
    fn a_remote_in_an_accounts_space_is_two_segments_of_its_link() {
        let spaced = "duck://dognet-b5b6ea90/forge/~21/notes";
        let remote = Remote::parse(spaced).unwrap();
        assert_eq!(remote.repo, "~21/notes");
        assert_eq!(remote.link(), spaced);
        let minted = Remote::of(&remote.chain, "forge", "~21/notes").unwrap();
        assert_eq!(minted.repo, "~21/notes");
    }

    #[test]
    fn the_node_a_run_is_handed_is_asked_after_the_recorded_one_and_once() {
        let (a, b, c) = ("http://a", "http://b", "http://c");
        let known = |named: &str, here: &[&str]| {
            let here = here.iter().map(|base| (*base).to_owned()).collect();
            known_nodes(Some(a.into()), Some(named.into()), here)
        };
        let by = |base: &str, knows| (base.to_owned(), knows);
        let first = by(a, Knows::Config);
        assert_eq!(
            known("http://b/", &[c, b]),
            [first.clone(), by(b, Knows::Run), by(c, Knows::Home)]
        );
        assert_eq!(known(a, &[a]), [first]);
    }

    #[tokio::test]
    async fn a_halo_away_from_its_network_keeps_nobody_from_the_one_that_serves_the_chain() {
        let bound = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = |of: &std::net::TcpListener| format!("http://{}", of.local_addr().unwrap());
        let (away, there) = (bound(), bound());
        let status = Status {
            network: "dognet".into(),
            time: 0,
            block_time_ms: 1000,
            epoch_length: 64,
            height: 7,
            tip: [7; 32],
            root: abi::Root([0; 32]),
            epoch: 0,
            identity: Vec::new(),
            contract: 0,
            genesis: [0xb5; 32],
            roles: abi::Roles::default(),
        };
        let answer = abi::encode(&status);
        let route = axum::routing::get(move || std::future::ready(answer.clone()));
        let router = axum::Router::new().route(node_client::wire::route::STATUS, route);
        let known = [&away, &there].map(|door| (base(door), Knows::Home));
        there.set_nonblocking(true).unwrap();
        let listener = tokio::net::TcpListener::from_std(there).unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let chain: ChainId = "dognet-b5b5b5b5".parse().unwrap();
        let (client, answered) = serving(&chain, known.to_vec()).await.unwrap();
        assert_eq!((client.base(), answered), (known[1].0.as_str(), status));
    }

    #[test]
    fn a_halo_the_app_runs_is_asked_for_its_network_where_it_answers() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let run = |network: &str| {
            let workspace = Workspace::at(ducktape_home::halo_workspace(home, network, 7));
            let joined = node_home::HaloNode {
                chain_id: network.to_owned(),
                peers: Vec::new(),
                owner: 1,
                accepts: None,
                opens: Vec::new(),
                run_cpus: None,
                light: None,
                invited: None,
            };
            workspace.join_as_halo_node(&joined).unwrap();
            let flags = node_home::Settings {
                halo: Some(node_home::Place::Only(([0, 0, 0, 0], 0).into())),
                ..node_home::Settings::default()
            };
            let (http, _) = node_home::settle_sockets(&workspace, &flags).unwrap();
            (workspace, format!("http://{}", http.at()))
        };
        let ((_, dognet), (moved, catnet)) = (run("dognet"), run("catnet"));
        assert_eq!(nodes_here(home, "dognet"), [dognet]);
        assert_eq!(nodes_here(home, "catnet"), [catnet]);
        moved.write_http("127.0.0.1:4".parse().unwrap()).unwrap();
        assert_eq!(nodes_here(home, "catnet"), ["http://127.0.0.1:4"]);
        assert_eq!(nodes_here(home, "birdnet"), Vec::<String>::new());
    }

    #[test]
    fn a_node_founded_in_the_app_is_asked_for_its_network_and_no_other() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let runs = |folder: std::path::PathBuf, network: Option<&str>, address: &str| {
            std::fs::create_dir_all(&folder).unwrap();
            let workspace = Workspace::at(folder);
            workspace.write_http(address.parse().unwrap()).unwrap();
            let Some(network) = network else { return };
            let descriptor = node_home::Descriptor {
                network: network.into(),
                time: 7,
                block_time_ms: 500,
            };
            workspace
                .mark_founded::<node_home::Descriptor>(&descriptor, None)
                .unwrap();
        };
        let made = |name: &str| ducktape_home::nodes(home).join(name);
        runs(made("a"), Some("dognet"), "127.0.0.1:1");
        runs(made("b"), Some("catnet"), "127.0.0.1:2");
        assert_eq!(nodes_here(home, "dognet"), ["http://127.0.0.1:1"]);
        assert_eq!(nodes_here(home, "catnet"), ["http://127.0.0.1:2"]);
        assert_eq!(nodes_here(home, "birdnet"), Vec::<String>::new());
        runs(home.to_owned(), None, "127.0.0.1:3");
        assert_eq!(
            nodes_here(home, "dognet"),
            ["http://127.0.0.1:3", "http://127.0.0.1:1"]
        );
    }
}
