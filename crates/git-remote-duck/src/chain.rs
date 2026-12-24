// Which node serves a duck:// link's chain, from what this machine already knows: the node
// `git duck login` recorded in git's config (duck.<label>-<salt>.node), else the node a confined run
// is handed in DUCKTAPE_NODE, else each node in this user's ducktape home that holds a network so named.

use std::path::Path;
use std::process::Command;

use ducklink::{ChainId, Link};
use node_client::Client;
use node_home::Workspace;

const NAMED: &str = "DUCKTAPE_NODE";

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

pub async fn node_of(chain: &ChainId) -> Result<(Client, node_client::wire::Status), String> {
    let recorded = recorded(chain)?;
    let here = ducktape_home::root().map(|home| nodes_here(&home, &chain.label));
    let known = known_nodes(
        recorded,
        std::env::var(NAMED).ok(),
        here.unwrap_or_default(),
    );
    let mut passed = Vec::new();
    for (base, recorded) in known {
        let client = crate::node::client(base.clone())?;
        let status = match client.status().await {
            Ok(status) => status,
            Err(error) => {
                passed.push(format!(
                    "{base} did not answer ({})",
                    crate::with_causes(&error)
                ));
                continue;
            }
        };
        if serves(&status, chain) {
            return Ok((client, status));
        }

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
            "this machine knows no node of {chain}: run `git duck login <node-url>` with one of its nodes' addresses"
        ));
    }
    Err(format!(
        "no node of {chain} answered: {}",
        passed.join("; ")
    ))
}

pub fn serves(status: &node_client::wire::Status, chain: &ChainId) -> bool {
    status.network == chain.label && status.genesis.starts_with(&chain.salt)
}

pub fn config_key(chain: &ChainId) -> String {
    format!("duck.{}.node", chain.authority())
}

pub fn recorded(chain: &ChainId) -> Result<Option<String>, String> {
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
    let workspaces = ducktape_home::workspaces(home).unwrap_or_else(|_| vec![home.to_owned()]);
    let holds_another = |workspace: &Workspace| {
        let held = workspace.descriptor();
        held.is_ok_and(|held| held.network != label)
    };
    workspaces
        .into_iter()
        .map(Workspace::at)
        .filter(|workspace| !holds_another(workspace))
        .filter_map(|workspace| workspace.http().ok())
        .map(|address| format!("http://{address}"))
        .collect()
}

fn known_nodes(
    recorded: Option<String>,
    named: Option<String>,
    here: Vec<String>,
) -> Vec<(String, bool)> {
    let mut nodes: Vec<(String, bool)> = recorded.into_iter().map(|base| (base, true)).collect();
    for base in named.into_iter().chain(here) {
        let base = base.trim_end_matches('/').to_owned();
        if !nodes.iter().any(|(known, _)| *known == base) {
            nodes.push((base, false));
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
        let (first, then) = ((a.to_owned(), true), |base: &str| (base.to_owned(), false));
        assert_eq!(
            known("http://b/", &[c, b]),
            [first.clone(), then(b), then(c)]
        );
        assert_eq!(known(a, &[a]), [first]);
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
