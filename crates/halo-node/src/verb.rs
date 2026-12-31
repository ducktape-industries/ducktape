//! The verbs a halo runs its own program image with, answered before the program that hosts the
//! halo reads its own command line: git's duck remote for a placed run, a run's keeper, the app a
//! Mac's node runs under, a confined command, a network led beyond its computer, a cgroup's entry, a delegated
//! scope's lead, the anchor of a scope lent to runs, the undoing of a service's cgroup split, a confined
//! file call and a run's asks.
//! The word a halo starts its program with says what a process is before its name and env do: a keeper's file may be named
//! `ducktape`, as it is on a Mac, and it carries the env of the command it keeps, just as the
//! `ducktape` lent to that command does.
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
#[cfg(target_os = "linux")]
use node_home::CpuList;
use node_home::mac_app::ANSWERS;
use node_home::service::UNSPLIT;

#[derive(Parser)]
#[command(name = "halo confine")]
struct Confine {
    #[arg(long)]
    read: Vec<PathBuf>,
    #[arg(long)]
    write: Vec<PathBuf>,
    #[arg(long)]
    connect: Vec<u16>,
    #[command(flatten)]
    namespaces: crate::Namespaces,
    #[arg(long)]
    env: PathBuf,
    /// What a Mac finds the command and all it starts by.
    #[arg(long)]
    mark: Option<String>,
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
    #[arg(long, requires = "oom")]
    keepers: Option<PathBuf>,
    #[arg(long, requires = "keepers")]
    oom: Option<PathBuf>,
    #[arg(long, value_parser = CpuList::parse)]
    cpus: Option<CpuList>,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

#[cfg(target_os = "linux")]
#[derive(Parser)]
#[command(name = "halo beyond")]
struct Beyond {
    #[arg(long)]
    here: Vec<std::net::Ipv4Addr>,
    #[arg(long)]
    names: Vec<std::net::Ipv4Addr>,
    #[arg(long)]
    connect: Vec<u16>,
    /// What its computer's owner lets the command reach, wherever it stands.
    #[arg(long)]
    place: Option<std::net::SocketAddrV4>,
    /// The FIFO the halo writes each further address of its computer to.
    #[arg(long)]
    further: Option<PathBuf>,
    #[arg(last = true, required = true)]
    command: Vec<OsString>,
}

const CONFINE: &str = "confine";
const ENTER: &str = "enter";
pub(crate) const LEAD: &str = "lead";
pub(crate) const ANCHOR: &str = "anchor";

pub const CHILD_VERBS: [&str; 9] = [
    crate::KEEP,
    ANSWERS,
    CONFINE,
    crate::placed::BEYOND,
    ENTER,
    LEAD,
    ANCHOR,
    UNSPLIT,
    crate::FILE_CHILD,
];

/// That the word this process was started with is none of [`CHILD_VERBS`], which only reading it tells.
pub(crate) struct NoVerb(());

fn verb_of(first: Option<&OsStr>) -> Result<&'static str, NoVerb> {
    let word = first.and_then(OsStr::to_str);
    let own = CHILD_VERBS.into_iter().find(|verb| Some(*verb) == word);
    own.ok_or(NoVerb(()))
}

pub fn child_verb() -> Option<ExitCode> {
    if let Some(code) = git_remote_duck::helped() {
        return Some(code);
    }
    let first = std::env::args_os().nth(1);
    let verb = match verb_of(first.as_deref()) {
        Ok(verb) => verb,
        Err(no_verb) => return crate::placed::ducktape(no_verb),
    };
    let done = match verb {
        crate::KEEP => return Some(crate::keep()),
        ANSWERS => return Some(node_home::mac_app::answers()),
        CONFINE => confined(Confine::parse_from(std::env::args_os().skip(1))),
        #[cfg(target_os = "linux")]
        crate::placed::BEYOND => {
            return Some(led(Beyond::parse_from(std::env::args_os().skip(1))));
        }
        #[cfg(target_os = "linux")]
        ENTER => entered(Enter::parse_from(std::env::args_os().skip(1))),
        #[cfg(target_os = "linux")]
        LEAD => crate::lead(Lead::parse_from(std::env::args_os().skip(1)).command),
        #[cfg(target_os = "linux")]
        ANCHOR => crate::anchor(),
        #[cfg(target_os = "linux")]
        UNSPLIT => crate::unsplit_here(),
        crate::FILE_CHILD => crate::answer_confined(),
        _ => return None,
    };
    Some(exit_of(done))
}

fn exit_of(done: Result<(), String>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => failed(&why),
    }
}

fn failed(why: &str) -> ExitCode {
    eprintln!("halo: {why}");
    ExitCode::FAILURE
}

fn confined(asked: Confine) -> Result<(), String> {
    let Confine {
        read,
        write,
        connect,
        namespaces,
        env,
        mark,
        command,
    } = asked;
    crate::confine(read, write, connect, namespaces, env, mark, command)
}

#[cfg(target_os = "linux")]
fn led(asked: Beyond) -> ExitCode {
    let Beyond {
        here,
        names,
        connect,
        place,
        further,
        command,
    } = asked;
    let leading = crate::placed::Leading {
        here,
        names,
        ports: connect,
        place,
        further,
    };
    crate::placed::led_beyond(leading, &command).unwrap_or_else(|why| failed(&why))
}

#[cfg(target_os = "linux")]
fn entered(asked: Enter) -> Result<(), String> {
    let Enter {
        keepers,
        oom,
        cpus,
        command,
    } = asked;
    crate::enter(keepers.zip(oom), cpus, command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn enter_hands_on_every_word_after_its_first_split_a_keepers_own_split_included() {
        let line = [
            "enter",
            "--keepers",
            "/c/keepers",
            "--cpus",
            "6,7,8",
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
        assert_eq!(words, line[8..]);
        assert_eq!(asked.keepers, Some(PathBuf::from("/c/keepers")));
        assert_eq!(asked.cpus, Some(CpuList::of(vec![6, 7, 8])));
        let onto_cpus = ["enter", "--cpus", "6", "--", "/proc/self/exe", "keep"];
        let asked = Enter::parse_from(onto_cpus);
        assert_eq!((asked.keepers, asked.oom), (None, None));
        let halved = ["enter", "--keepers", "/c", "--", "/proc/self/exe", "keep"];
        assert!(Enter::try_parse_from(halved).is_err());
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

    #[cfg(target_os = "linux")]
    #[test]
    fn a_network_is_led_beyond_for_every_word_after_the_split() {
        let line = [
            "beyond",
            "--here",
            "5.9.0.1",
            "--names",
            "192.168.1.1",
            "--connect",
            "53",
            "--connect",
            "443",
            "--place",
            "100.64.0.7:22",
            "--further",
            "/k/7/further",
            "--",
            "/opt/bwrap",
            "--dev",
        ];
        let asked = Beyond::parse_from(line);
        assert_eq!(asked.here, [std::net::Ipv4Addr::new(5, 9, 0, 1)]);
        assert_eq!(asked.names, [std::net::Ipv4Addr::new(192, 168, 1, 1)]);
        assert_eq!(asked.connect, [53, 443]);
        assert_eq!(asked.place, "100.64.0.7:22".parse().ok());
        assert_eq!(asked.further, Some(PathBuf::from("/k/7/further")));
        assert_eq!(asked.command, line[14..]);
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
            "--own-pids",
            "--env",
            "/w/env",
            "--mark",
            "ducktape.kept.7",
            "--",
            "/bin/sh",
            "-c",
            "true",
        ];
        let asked = Confine::parse_from(line);
        assert_eq!(asked.read, [PathBuf::from("/w/in")]);
        assert_eq!(asked.connect, [443]);
        assert_eq!(asked.mark.as_deref(), Some("ducktape.kept.7"));
        let own_pids_alone = crate::Namespaces {
            own_pids: true,
            listen: false,
            own_net: false,
        };
        assert_eq!(asked.namespaces, own_pids_alone);
        assert_eq!(asked.command, ["/bin/sh", "-c", "true"].map(OsString::from));
    }
}
