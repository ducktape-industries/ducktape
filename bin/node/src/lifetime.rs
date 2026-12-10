//! `ducktape start`, `stop` and `watch`: a workspace's node started in a session of its own, apart
//! from whoever asks, handed its HTTP socket and the workspace's hold; stopped; watched to its end.
use std::fs::OpenOptions;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};

use node_home::service::{self, LOG};
use node_home::{End, Hold, Holder, Keeping, NodeEnded, Record};
use noded::{Settings, Workspace};

pub fn start(workspace: &Workspace) -> Result<(), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    service::uninstall(&service::service_id(&dir))?;
    let hold = match workspace.hold(Holder::Start) {
        Ok(hold) => hold,
        Err(node_home::Error::Held(_)) => return already_running(workspace, &dir),
        Err(error) => return Err(error.to_string()),
    };
    let pid = match launched(workspace, &dir, &hold) {
        Ok(pid) => pid,
        Err(why) => {
            hold.ended(End::Failed { said: why.clone() })
                .map_err(said)?;
            return Err(why);
        }
    };
    drop(hold);
    print_started(workspace, &dir, pid, true)
}

pub fn stop(workspace: &Workspace) -> Result<(), String> {
    let record = match workspace.keeping().map_err(said)? {
        Keeping::Free(record) => return print_ended(workspace, record.as_ref()),
        Keeping::Kept(record) => record,
    };
    let Some(record) = record else {
        return Err("the workspace's hold is being taken and names no process yet".to_owned());
    };
    let kept_by_a_node = record.holder == Holder::Run;
    if !kept_by_a_node {
        let holder = record.holder.name();
        return Err(format!("{holder} keeps this workspace, not a node"));
    }
    let node_ended = record.end.is_some();
    if node_ended {
        return print_ended(workspace, Some(&record));
    }
    let pid = i32::try_from(record.pid).map_err(said)?;
    let pid = rustix::process::Pid::from_raw(pid)
        .ok_or_else(|| "the workspace's hold names no process".to_owned())?;
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).map_err(said)?;
    let record = workspace.let_go().map_err(said)?;
    print_ended(workspace, record.as_ref())
}

pub fn watch(workspace: &Workspace) -> Result<(), String> {
    let record = workspace.let_go().map_err(said)?;
    print_ended(workspace, record.as_ref())
}

fn launched(workspace: &Workspace, dir: &Path, hold: &Hold) -> Result<u32, String> {
    let (http, _) = noded::settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let http = TcpListener::bind(http).map_err(said)?;
    let log = dir.join(LOG);
    service::keep_private(&log)?;
    let output = OpenOptions::new().append(true).open(&log).map_err(said)?;
    let mut command = Command::new(std::env::current_exe().map_err(said)?);
    command
        .args(crate::service::run_arguments(workspace, dir)?)
        .stdin(Stdio::null())
        .stdout(output.try_clone().map_err(said)?)
        .stderr(output);
    service::hand_over(&mut command, &http, hold.handed().map_err(said)?)?;
    let node = command.spawn().map_err(said)?;
    Ok(node.id())
}

fn already_running(workspace: &Workspace, dir: &Path) -> Result<(), String> {
    let Keeping::Kept(Some(record)) = workspace.keeping().map_err(said)? else {
        return Err("the workspace's hold changed hands while start read it".to_owned());
    };
    let kept_by_a_node = record.holder == Holder::Run;
    if !kept_by_a_node {
        let holder = record.holder.name();
        return Err(format!("{holder} keeps this workspace"));
    }
    print_started(workspace, dir, record.pid, false)
}

fn print_started(workspace: &Workspace, dir: &Path, pid: u32, started: bool) -> Result<(), String> {
    let http = workspace.http().map_err(said)?;
    let setup_code = workspace.waiting_setup_code().map_err(said)?;
    let started = serde_json::json!({
        "address": format!("http://{http}"),
        "setup_code": setup_code.map(|code| code.to_string()),
        "workspace": dir.display().to_string(),
        "pid": pid,
        "started": started,
    });
    println!("{started}");
    Ok(())
}

fn print_ended(workspace: &Workspace, record: Option<&Record>) -> Result<(), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    println!("{}", ended(&NodeEnded::of(record), &dir.join(LOG)));
    Ok(())
}

fn ended(node: &NodeEnded, log: &Path) -> serde_json::Value {
    let log = log.display().to_string();
    match node {
        NodeEnded::Asked => serde_json::json!({ "ended": "asked", "log": log }),
        NodeEnded::Crashed => serde_json::json!({ "ended": "crashed", "log": log }),
        NodeEnded::Failed(said) => {
            serde_json::json!({ "ended": "failed", "said": said, "log": log })
        }
    }
}

fn said(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use node_home::NodeEnded;
    use serde_json::json;

    #[test]
    fn each_end_says_itself_and_where_the_log_is() {
        let log = Path::new("/w/service.log");
        let asked = super::ended(&NodeEnded::Asked, log);
        assert_eq!(asked, json!({ "ended": "asked", "log": "/w/service.log" }));
        let crashed = super::ended(&NodeEnded::Crashed, log);
        assert_eq!(
            crashed,
            json!({ "ended": "crashed", "log": "/w/service.log" })
        );
        let failed = super::ended(&NodeEnded::Failed("past the roll height".to_owned()), log);
        let said =
            json!({ "ended": "failed", "said": "past the roll height", "log": "/w/service.log" });
        assert_eq!(failed, said);
    }
}
