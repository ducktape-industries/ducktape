//! `ducktape start`, `stop`, `watch`, `remove`, `nodes` and `get`, said as JSON: what this computer does for a node that
//! no frame reaches, each done by `node_home` for whoever asks.
use std::fmt::Display;
use std::path::Path;

use node_home::lifetime::{self, Ended, Running};
use node_home::nodes::{self, Node, Stands, Unread};
use node_home::release::{Channel, Placed};
use node_home::removal::{self, Over};
use node_home::{NodeEnded, Record, Workspace};
use serde_json::json;

pub fn start(workspace: &Workspace, renew: bool) -> Result<(), String> {
    let renewed = match renew {
        true => renewed(workspace)?,
        false => false,
    };
    let start = match renewed {
        true => lifetime::start_anew,
        false => lifetime::start,
    };
    let running = start(workspace, &this_program()?)?;
    let mut said = said_running(&running);
    said["renewed"] = renewed.into();
    println!("{said}");
    Ok(())
}

pub fn stop(workspace: &Workspace) -> Result<(), String> {
    println!("{}", said_ended(&lifetime::stop(workspace)?));
    Ok(())
}

pub fn watch(workspace: &Workspace) -> Result<(), String> {
    ends_with_its_asker()?;
    println!("{}", said_ended(&lifetime::watch(workspace)?));
    Ok(())
}

pub fn remove(workspace: &Workspace, ends_network: bool, anyway: bool) -> Result<(), String> {
    let over = match (anyway, ends_network) {
        (true, _) => Over::Anything,
        (false, true) => Over::ItsNetwork,
        (false, false) => Over::Nothing,
    };
    let mut waits = false;
    let removing = removal::remove(workspace, over, || {
        if !std::mem::replace(&mut waits, true) {
            eprintln!("the open epoch still needs this node's votes; waiting for its close");
        }
    });
    let removed = super::client_runtime()?.block_on(removing).map_err(said)?;
    let left = removed.left.iter().map(|path| path.display().to_string());
    let removed = json!({
        "workspace": removed.workspace.display().to_string(),
        "left": left.collect::<Vec<_>>(),
    });
    println!("{removed}");
    Ok(())
}

pub fn nodes() -> Result<(), String> {
    for node in nodes::here(&ducktape_home::root()?) {
        println!("{}", said_node(&node));
    }
    Ok(())
}

pub fn get(folder: &Path) -> Result<(), String> {
    let channel = Channel::of_this_build();
    let (placed, commit) = super::client_runtime()?.block_on(async {
        let release = channel.newest().await.map_err(said)?;
        let placed = release.commands(folder, |_, _| {}).await.map_err(said)?;
        Ok::<_, String>((placed, release.commit().map(str::to_owned)))
    })?;
    let folder = node_home::service::workspace_dir(folder)?;
    let got = json!({
        "folder": folder.display().to_string(),
        "commit": commit,
        "placed": placed == Placed::Now,
        "newer_there": placed == Placed::Newer,
    });
    println!("{got}");
    Ok(())
}

/// The program a node runs where its workspace has none of its own: the one this command is.
pub fn this_program() -> Result<std::path::PathBuf, String> {
    std::env::current_exe().map_err(|error| format!("this program's own path: {error}"))
}

pub fn said_running(running: &Running) -> serde_json::Value {
    json!({
        "address": format!("http://{}", running.address),
        "setup_code": running.setup_code,
        "workspace": running.workspace.display().to_string(),
        "pid": running.pid,
        "started": running.started,
        "stops_at_logout": node_home::stops_at_logout(),
    })
}

fn renewed(workspace: &Workspace) -> Result<bool, String> {
    let channel = Channel::of_this_build();
    let renewing = lifetime::renew(workspace, &channel, |_, _| {});
    let placed = super::client_runtime()?.block_on(renewing).map_err(said)?;
    Ok(placed == Some(Placed::Now))
}

fn ends_with_its_asker() -> Result<(), String> {
    let stdin = std::io::stdin();
    let kind = rustix::fs::fstat(&stdin).map_err(|error| format!("stdin: {error}"))?;
    let asker_holds_a_pipe =
        rustix::fs::FileType::from_raw_mode(kind.st_mode) == rustix::fs::FileType::Fifo;
    if asker_holds_a_pipe {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stdin.lock(), &mut std::io::sink());
            std::process::exit(0)
        });
    }
    Ok(())
}

fn said_ended(ended: &Ended) -> serde_json::Value {
    let mut said = said_end(&ended.node);
    said["log"] = ended.log.display().to_string().into();
    said
}

fn said_end(node: &NodeEnded) -> serde_json::Value {
    match node {
        NodeEnded::Asked => json!({ "ended": "asked" }),
        NodeEnded::Crashed => json!({ "ended": "crashed" }),
        NodeEnded::Failed(said) => json!({ "ended": "failed", "said": said }),
        NodeEnded::Outdated(version) => json!({ "ended": "outdated", "version": version }),
    }
}

fn said_node(node: &Result<Node, Unread>) -> serde_json::Value {
    let node = match node {
        Ok(node) => node,
        Err(unread) => {
            let workspace = unread.workspace.display().to_string();
            return json!({ "workspace": workspace, "unread": unread.why });
        }
    };
    let ended = |record: &Option<Record>| match record {
        Some(record) => said_end(&NodeEnded::of(Some(record))),
        None => json!({}),
    };
    let (stands, mut said) = match &node.stands {
        Stands::Runs(pid) => ("runs", json!({ "pid": pid })),
        Stands::Starts => ("starts", json!({})),
        Stands::Down(record) => ("down", ended(record)),
    };
    let network = node.network.as_ref();
    said["workspace"] = node.workspace.display().to_string().into();
    said["network"] = network.map(|(network, _)| network.as_str()).into();
    said["time"] = network.map(|(_, time)| *time).into();
    said["address"] = node.address.map(|at| format!("http://{at}")).into();
    said["stands"] = stands.into();
    said["stopped"] = node.stays_stopped.into();
    said["service"] = node.service.as_deref().into();
    said["program"] = shown(node.program.as_deref());
    said["node_keys"] = shown(node.keys.as_deref());
    said["log"] = node.log.display().to_string().into();
    said
}

fn shown(path: Option<&Path>) -> serde_json::Value {
    path.map(|path| path.display().to_string()).into()
}

fn said(error: impl Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use node_home::{End, Holder, Phase};

    use super::*;

    #[test]
    fn each_end_says_itself_and_where_the_log_is() {
        let ended = |node| {
            let log = PathBuf::from("/w/service.log");
            said_ended(&Ended { node, log })
        };
        let log = "/w/service.log";
        assert_eq!(
            ended(NodeEnded::Asked),
            json!({ "ended": "asked", "log": log })
        );
        assert_eq!(
            ended(NodeEnded::Crashed),
            json!({ "ended": "crashed", "log": log })
        );
        let said = "the disk is full";
        assert_eq!(
            ended(NodeEnded::Failed(said.to_owned())),
            json!({ "ended": "failed", "said": said, "log": log })
        );
        assert_eq!(
            ended(NodeEnded::Outdated(3)),
            json!({ "ended": "outdated", "version": 3, "log": log })
        );
    }

    #[test]
    fn a_node_says_where_it_is_whether_it_runs_and_how_the_last_one_ended() {
        let said = "the disk is full";
        let record = Record {
            holder: Holder::Run,
            pid: 7,
            keeper: None,
            phase: Phase::Serving,
            end: Some(End::Failed {
                said: said.to_owned(),
            }),
        };
        let node = |stands| {
            said_node(&Ok(Node {
                workspace: PathBuf::from("/w"),
                keys: None,
                network: Some(("pond".to_owned(), 9)),
                address: Some("127.0.0.1:8080".parse().unwrap()),
                stands,
                stays_stopped: false,
                service: None,
                program: Some(PathBuf::from("/w/bin/ducktape")),
                log: PathBuf::from("/w/service.log"),
            }))
        };
        let same = json!({
            "workspace": "/w", "network": "pond", "time": 9, "address": "http://127.0.0.1:8080",
            "stopped": false, "service": null, "program": "/w/bin/ducktape", "node_keys": null,
            "log": "/w/service.log",
        });
        let with = |said: serde_json::Value| {
            let mut all = same.clone();
            let all_of = all.as_object_mut().unwrap();
            all_of.extend(said.as_object().unwrap().clone());
            all
        };
        let runs = with(json!({ "stands": "runs", "pid": 8 }));
        assert_eq!(node(Stands::Runs(Some(8))), runs);
        let down = with(json!({ "stands": "down", "ended": "failed", "said": said }));
        assert_eq!(node(Stands::Down(Some(record))), down);
        assert_eq!(node(Stands::Down(None)), with(json!({ "stands": "down" })));
        let unread = said_node(&Err(Unread {
            workspace: PathBuf::from("/gone"),
            why: "there is no such folder".to_owned(),
        }));
        assert_eq!(
            unread,
            json!({ "workspace": "/gone", "unread": "there is no such folder" })
        );
    }
}
