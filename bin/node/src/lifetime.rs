//! `ducktape start`, `stop` and `watch`: a workspace's node started in a session of its own, apart
//! from whoever asks, handed its HTTP socket and the workspace's hold; stopped; watched to its end.
use std::fmt::Display;
use std::fs::OpenOptions;
use std::net::{SocketAddr, TcpListener};
use std::path::Path;
use std::process::{Command, Stdio};

use node_home::service::{self, LOG};
use node_home::{End, Hold, Holder, Keeping, NodeEnded, Record};
use noded::{Settings, Workspace};

#[derive(Debug, PartialEq, Eq)]
struct Answer {
    address: SocketAddr,
    setup_code: Option<String>,
}

pub fn start(workspace: &Workspace) -> Result<(), String> {
    let dir = service::workspace_dir(workspace.dir())?;
    service::uninstall(&service::service_id(&dir))?;
    let hold = match workspace.hold(Holder::Start) {
        Ok(hold) => hold,
        Err(node_home::Error::Held(_)) => return already_running(workspace, &dir),
        Err(error) => return Err(error.to_string()),
    };
    let (answer, pid) = match launched(workspace, &dir, &hold) {
        Ok(launched) => launched,
        Err(why) => {
            hold.ended(End::Failed { said: why.clone() })
                .map_err(said)?;
            return Err(why);
        }
    };
    hold.left_to_another_process();
    print_started(&dir, &answer, pid, true);
    Ok(())
}

pub fn stop(workspace: &Workspace) -> Result<(), String> {
    let record = match workspace.keeping().map_err(said)? {
        Keeping::Free(record) => return print_ended(workspace, record.as_ref()),
        Keeping::Kept(record) => record,
    };
    let dir = workspace.dir().display();
    let Some(record) = record else {
        return Err(format!(
            "{dir}: its hold is being taken and names no process yet"
        ));
    };
    let kept_by_a_node = record.holder == Holder::Run;
    if !kept_by_a_node {
        let holder = record.holder.name();
        return Err(format!("{dir}: {holder} keeps this workspace, not a node"));
    }
    let node_ended = record.end.is_some();
    if node_ended {
        return print_ended(workspace, Some(&record));
    }
    let process = format!("process {}", record.pid);
    let pid = i32::try_from(record.pid).map_err(on(&process))?;
    let pid = rustix::process::Pid::from_raw(pid)
        .ok_or_else(|| format!("{dir}: its hold names no process"))?;
    rustix::process::kill_process(pid, rustix::process::Signal::TERM).map_err(on(&process))?;
    let record = workspace.let_go().map_err(said)?;
    print_ended(workspace, record.as_ref())
}

pub fn watch(workspace: &Workspace) -> Result<(), String> {
    ends_with_its_asker()?;
    let record = workspace.let_go().map_err(said)?;
    print_ended(workspace, record.as_ref())
}

fn ends_with_its_asker() -> Result<(), String> {
    let stdin = std::io::stdin();
    let kind = rustix::fs::fstat(&stdin).map_err(on("stdin"))?.st_mode;
    let asker_holds_a_pipe =
        rustix::fs::FileType::from_raw_mode(kind) == rustix::fs::FileType::Fifo;
    if asker_holds_a_pipe {
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut stdin.lock(), &mut std::io::sink());
            std::process::exit(0)
        });
    }
    Ok(())
}

fn launched(workspace: &Workspace, dir: &Path, hold: &Hold) -> Result<(Answer, u32), String> {
    let (answer, http) = settled(workspace)?;
    let log = dir.join(LOG);
    service::keep_private(&log)?;
    let output = OpenOptions::new()
        .append(true)
        .open(&log)
        .map_err(on(log.display()))?;
    let errors = output.try_clone().map_err(on(log.display()))?;
    let program = std::env::current_exe().map_err(on("this program's own path"))?;
    let mut command = Command::new(&program);
    command
        .args(crate::service::run_arguments(workspace, dir)?)
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(errors);
    service::hand_over(&mut command, &http, hold.handed().map_err(said)?)?;
    let node = command.spawn().map_err(on(program.display()))?;
    Ok((answer, node.id()))
}

fn settled(workspace: &Workspace) -> Result<(Answer, TcpListener), String> {
    let (http, _) = noded::settle_sockets(workspace, &Settings::default()).map_err(said)?;
    let named = http.at();
    let http = http.tcp().map_err(on(named))?;
    let address = http.local_addr().map_err(on(named))?;
    workspace
        .write_http(address)
        .map_err(on(workspace.dir().display()))?;
    let setup_code = workspace.waiting_setup_code().map_err(said)?;
    let setup_code = setup_code.map(|code| code.to_string());
    Ok((
        Answer {
            address,
            setup_code,
        },
        http,
    ))
}

fn already_running(workspace: &Workspace, dir: &Path) -> Result<(), String> {
    let shown = dir.display();
    let Keeping::Kept(Some(record)) = workspace.keeping().map_err(said)? else {
        return Err(format!(
            "{shown}: its hold changed hands while start read it"
        ));
    };
    let kept_by_a_node = record.holder == Holder::Run;
    if !kept_by_a_node {
        let holder = record.holder.name();
        return Err(format!("{shown}: {holder} keeps this workspace"));
    }
    let answer = adopted(workspace)?;
    print_started(dir, &answer, record.pid, false);
    Ok(())
}

fn adopted(workspace: &Workspace) -> Result<Answer, String> {
    let address = workspace.http().map_err(on(workspace.dir().display()))?;
    let setup_code = workspace.waiting_setup_code().map_err(said)?;
    let setup_code = setup_code.map(|code| code.to_string());
    Ok(Answer {
        address,
        setup_code,
    })
}

fn print_started(dir: &Path, answer: &Answer, pid: u32, started: bool) {
    let started = serde_json::json!({
        "address": format!("http://{}", answer.address),
        "setup_code": answer.setup_code,
        "workspace": dir.display().to_string(),
        "pid": pid,
        "started": started,
        "stops_at_logout": node_home::stops_at_logout(),
    });
    println!("{started}");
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
        NodeEnded::Outdated(version) => {
            serde_json::json!({ "ended": "outdated", "version": version, "log": log })
        }
    }
}

fn on<E: Display>(object: impl Display) -> impl FnOnce(E) -> String {
    move |error| format!("{object}: {error}")
}

fn said(error: impl Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use node_home::NodeEnded;
    use noded::Workspace;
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
        let failed = super::ended(&NodeEnded::Failed("the disk is full".to_owned()), log);
        let said =
            json!({ "ended": "failed", "said": "the disk is full", "log": "/w/service.log" });
        assert_eq!(failed, said);
        let outdated = super::ended(&NodeEnded::Outdated(3), log);
        let adopted = json!({ "ended": "outdated", "version": 3, "log": "/w/service.log" });
        assert_eq!(outdated, adopted);
    }

    #[test]
    fn a_fresh_workspace_is_answered_from_what_start_settles_before_the_node_runs() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path());
        let (answer, http) = super::settled(&workspace).unwrap();
        assert_eq!(http.local_addr().unwrap(), answer.address);
        assert!(answer.setup_code.is_some());
        assert_eq!(workspace.http().unwrap(), answer.address);
        assert_eq!(super::adopted(&workspace).unwrap(), answer);
    }

    #[test]
    fn a_start_whose_usual_port_another_program_has_answers_where_the_node_is() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path());
        let (usual, _another_programs) = super::settled(&workspace).unwrap();
        let (answer, http) = super::settled(&workspace).unwrap();
        assert_ne!(answer.address, usual.address);
        assert_eq!(http.local_addr().unwrap(), answer.address);
        assert_eq!(super::adopted(&workspace).unwrap(), answer);
    }

    #[test]
    fn a_node_that_has_bound_no_socket_yet_is_refused_naming_its_workspace() {
        let home = tempfile::tempdir().unwrap();
        let workspace = Workspace::at(home.path());
        let refused = super::adopted(&workspace).unwrap_err();
        let dir = home.path().display().to_string();
        assert!(refused.starts_with(&dir), "{refused}");
    }
}
