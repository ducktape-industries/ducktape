//! The verbs a halo runs its own program image with, answered before the program that hosts the
//! halo reads its own command line: git's duck remote for a placed run, a run's keeper, a confined
//! command, a cgroup's entry, a delegated scope's lead, a confined file call and a run's asks.
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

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
#[command(name = "halo lead")]
struct Lead {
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

const CONFINE: &str = "confine";
const ENTER: &str = "enter";
pub(crate) const LEAD: &str = "lead";

pub const CHILD_VERBS: [&str; 5] = [crate::KEEP, CONFINE, ENTER, LEAD, crate::FILE_CHILD];

pub fn child_verb() -> Option<ExitCode> {
    if let Some(code) = git_remote_duck::helped() {
        return Some(code);
    }
    if let Some(code) = crate::placed::ducktape() {
        return Some(code);
    }
    let verb = std::env::args_os().nth(1)?;
    let done = match verb.to_str()? {
        crate::KEEP => return Some(crate::keep()),
        CONFINE => confined(Confine::parse_from(std::env::args_os().skip(1))),
        #[cfg(target_os = "linux")]
        ENTER => entered(Enter::parse_from(std::env::args_os().skip(1))),
        #[cfg(target_os = "linux")]
        LEAD => crate::lead(Lead::parse_from(std::env::args_os().skip(1)).command),
        crate::FILE_CHILD => crate::answer_confined(),
        _ => return None,
    };
    Some(exit_of(done))
}

fn exit_of(done: Result<(), String>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("halo: {why}");
            ExitCode::FAILURE
        }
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
    crate::confine(read, write, connect, listen, own_net, env, command)
}

#[cfg(target_os = "linux")]
fn entered(asked: Enter) -> Result<(), String> {
    let Enter {
        procs,
        oom,
        command,
    } = asked;
    crate::enter(procs, oom, command)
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

    #[cfg(target_os = "linux")]
    #[test]
    fn lead_hands_on_every_word_after_its_split_the_line_the_process_was_started_with() {
        let line = [
            "lead",
            "--",
            "/home/kim/.ducktape/bin/ducktape",
            "--workspace",
            "/home/kim/.ducktape/w",
            "run",
        ];
        let asked = Lead::parse_from(line);
        let words: Vec<&str> = asked
            .command
            .iter()
            .filter_map(|word| word.to_str())
            .collect();
        assert_eq!(words, line[2..]);
    }

    #[test]
    fn a_confined_command_is_every_word_after_the_split() {
        let line = [
            "confine",
            "--read",
            "/w/in",
            "--write",
            "/w/out",
            "--connect",
            "443",
            "--env",
            "/w/env",
            "--",
            "/bin/sh",
            "-c",
            "true",
        ];
        let asked = Confine::parse_from(line);
        assert_eq!(asked.read, [PathBuf::from("/w/in")]);
        assert_eq!(asked.connect, [443]);
        assert!(!asked.listen);
        assert_eq!(asked.command, ["/bin/sh", "-c", "true"].map(OsString::from));
    }
}
