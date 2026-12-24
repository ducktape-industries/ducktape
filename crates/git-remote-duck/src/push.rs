// A git push to forge: git's pack put on the network in parts of at most [`SLICE`] bytes, each held
// before a `Stage` names it but the last, which the `Push` that moves the refs names; a branch past
// forge's `push_walk` steps along its first parents.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read as _, Write};
use std::process::Command;

use gitcore::wire::pktline;
use gitcore::wire::receive::{PushRequest, RefStatus, parse_request, report_status};
use gitcore::wire::sideband::{self, Band};
use gitcore::{Hash, Oid};
use tokio::runtime::Runtime;

use crate::Failure;
use crate::chain::Remote;
use crate::forge::{Blob, Op, PACK_KIND, Service};
use crate::node::Node;
use crate::remote::{advertisement, hash_of, io, read_request, repository, say};
use crate::split::{Split, split};

pub const SLICE: usize = 16 << 20;

pub fn receive_pack(
    runtime: &Runtime,
    node: &Node,
    remote: &Remote,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<(), String> {
    let (repo, bounds) = repository(runtime, node, remote)?;
    let hash = hash_of(&repo);
    say(
        output,
        &advertisement(runtime, node, remote, Service::ReceivePack)?,
    )?;
    let Some(read) = read_request(input)? else {
        return Ok(());
    };
    let request = parse_request(&read, hash).map_err(|error| format!("git's push: {error}"))?;
    if request.commands.is_empty() {
        return Ok(());
    }
    let sideband = request.has_capability(b"side-band-64k");
    let pushed = Push {
        runtime,
        node,
        remote,
        hash,
        allow_force: repo.settings.allow_force,
        walk: usize::try_from(bounds.push_walk).unwrap_or(usize::MAX),
    }
    .push(&read, &request, input);
    let report = match pushed {
        Ok(report) => report,
        Err(sentence) => {
            let refused: Vec<RefStatus> = request
                .commands
                .iter()
                .map(|command| (command.name.clone(), Err(sentence.clone().into_bytes())))
                .collect();
            report_status(None, &refused, sideband)
        }
    };
    say(output, &report)
}

struct Push<'a> {
    runtime: &'a Runtime,
    node: &'a Node,
    remote: &'a Remote,
    hash: Hash,
    allow_force: bool,
    walk: usize,
}

enum Objects {
    None,
    One(Vec<u8>),
    Parts(Split),
}

impl Objects {
    fn count(&self) -> usize {
        match self {
            Objects::None => 0,
            Objects::One(_) => 1,
            Objects::Parts(split) => split.parts.len(),
        }
    }

    fn part(&mut self, n: usize) -> Result<Vec<u8>, String> {
        match self {
            Objects::None => Ok(Vec::new()),
            Objects::One(pack) => Ok(pack.clone()),
            Objects::Parts(split) => split.pack(n),
        }
    }
}

impl Push<'_> {
    fn push(
        &self,
        commands: &[u8],
        request: &PushRequest,
        input: &mut impl BufRead,
    ) -> Result<Vec<u8>, String> {
        let brings_objects = request
            .commands
            .iter()
            .any(|command| !command.new.is_zero());
        let taken = match brings_objects {
            true => take(input)?,
            false => Taken::Nothing,
        };
        let key = self.node.key();
        let account = self
            .runtime
            .block_on(crate::link::account_of(self.node, key.clone()))?;
        if account.is_none() {
            return Err(format!(
                "this machine's git key ({}) is on no account of {}: `git duck login {}` puts it on yours",
                device_code::fingerprint(&key),
                self.remote.chain,
                self.node.base()
            ));
        }
        let mut objects = self.objects(taken)?;
        let steps = match self.allow_force {
            true => Vec::new(),
            false => self.steps(request)?,
        };
        let count = objects.count();
        let staged = match steps.is_empty() {
            true => count.saturating_sub(1),
            false => count,
        };
        for n in 0..staged {
            let pack = objects.part(n)?;
            let bytes = pack.len();
            let started = std::time::Instant::now();
            let height = self
                .stage(&pack)
                .map_err(|failure| format!("part {} of {count}: {failure}", n + 1))?;
            eprintln!(
                "duck: staged part {} of {count} ({} KiB) at block {height} in {:.1} s",
                n + 1,
                bytes >> 10,
                started.elapsed().as_secs_f64()
            );
        }
        let mut olds: Vec<Oid> = request.commands.iter().map(|command| command.old).collect();
        let mut said = Vec::new();
        for (index, stops) in &steps {
            let command = &request.commands[*index];
            let mut taken = 0;
            for stop in stops {
                let step = [(olds[*index], *stop, command.name.as_slice())];
                let request_step = commands_of(&request.shallow, &step, b"report-status");
                let report = self.land_push(&request_step, None)?;
                if !report_lines(&report)
                    .iter()
                    .any(|line| line.starts_with("ok "))
                {
                    break;
                }
                olds[*index] = *stop;
                taken += 1;
            }
            if taken == 0 {
                continue;
            }
            said.push(format!(
                "{} moved in {} fast-forward steps along its first parents: forge checks a move's ancestry {} commits deep",
                String::from_utf8_lossy(&command.name),
                taken + 1,
                self.walk
            ));
        }
        let last = match steps.is_empty() {
            true => commands.to_vec(),
            false => {
                let moves: Vec<(Oid, Oid, &[u8])> = request
                    .commands
                    .iter()
                    .zip(&olds)
                    .map(|(command, old)| (*old, command.new, command.name.as_slice()))
                    .collect();
                commands_of(&request.shallow, &moves, &request.capabilities.join(&b' '))
            }
        };
        let carries_the_last_part = staged < count;
        let pack = carries_the_last_part
            .then(|| objects.part(count - 1))
            .transpose()?;
        let report = self.land_push(&last, pack.as_deref())?;
        let sideband = request.has_capability(b"side-band-64k");
        let mut out = Vec::new();
        for sentence in said {
            match sideband {
                true => {
                    sideband::push(&mut out, Band::Progress, format!("{sentence}\n").as_bytes())
                }
                false => eprintln!("duck: {sentence}"),
            }
        }
        out.extend_from_slice(&report);
        Ok(out)
    }

    fn objects(&self, taken: Taken) -> Result<Objects, String> {
        let (dir, len) = match taken {
            Taken::Nothing => return Ok(Objects::None),
            Taken::Whole(pack) => return Ok(Objects::One(pack)),
            Taken::Spooled(dir, len) => (dir, len),
        };
        eprintln!(
            "duck: git's pack is {} KiB, more than a part: splitting it",
            len >> 10
        );
        Ok(Objects::Parts(split(dir, len, self.hash, SLICE)?))
    }

    fn steps(&self, request: &PushRequest) -> Result<Vec<(usize, Vec<Oid>)>, String> {
        let mut steps = Vec::new();
        for (index, command) in request.commands.iter().enumerate() {
            let moves = command.name.starts_with(b"refs/heads/")
                && !command.old.is_zero()
                && !command.new.is_zero();
            if !moves {
                continue;
            }
            let (old, new) = (command.old.to_hex(), command.new.to_hex());
            let graph = Graph::read(&new)?;
            if graph.walks(&old, &new, self.walk) {
                continue;
            }
            let line = graph.first_parents_from(&old, &new, &descendants(&old, &new));
            let mut stops = Vec::new();
            let mut at = old.clone();
            let mut from = 0;
            while !graph.walks(&at, &new, self.walk) {
                if from == line.len() || !graph.walks(&at, &line[from], self.walk) {
                    break;
                }

                let (mut reach, mut over) = (from, line.len());
                while over - reach > 1 {
                    let mid = reach + (over - reach) / 2;
                    match graph.walks(&at, &line[mid], self.walk) {
                        true => reach = mid,
                        false => over = mid,
                    }
                }
                at = line[reach].clone();
                stops.push(Oid::from_hex(self.hash, &at).map_err(|error| error.to_string())?);
                from = reach + 1;
            }
            if !stops.is_empty() {
                steps.push((index, stops));
            }
        }
        Ok(steps)
    }

    fn land(&self, op: &Op) -> Result<(u64, Vec<u8>), Failure> {
        let landed = self.node.land(&self.remote.program, op);
        self.runtime.block_on(landed)
    }

    fn land_pack(
        &self,
        pack: &[u8],
        op: impl FnOnce(Blob) -> Op,
    ) -> Result<(u64, Vec<u8>), Failure> {
        let kind = PACK_KIND;
        let put = self.runtime.block_on(self.node.put(kind, pack))?;
        let landed = self.land(&op(put.id.into()));
        if matches!(landed, Ok(_) | Err(Failure::Refused(_))) {
            let released = self.node.release(kind, put.bundle);
            if let Err(failure) = self.runtime.block_on(released) {
                eprintln!("duck: the network still keeps this push's upload: {failure}");
            }
        }
        landed
    }

    fn stage(&self, pack: &[u8]) -> Result<u64, Failure> {
        let repo = self.remote.repo.clone();
        let (height, _) = self.land_pack(pack, |pack| Op::Stage { repo, pack })?;
        Ok(height)
    }

    fn land_push(&self, request: &[u8], pack: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let push = |pack| Op::Push {
            repo: self.remote.repo.clone(),
            request: request.to_vec(),
            pack,
        };
        let landed = match pack {
            Some(pack) => self.land_pack(pack, |pack| push(Some(pack))),
            None => self.land(&push(None)),
        };
        let (_, report) = landed.map_err(|failure| failure.to_string())?;
        Ok(report)
    }
}

enum Taken {
    Nothing,

    Whole(Vec<u8>),

    Spooled(tempfile::TempDir, u64),
}

fn take(input: &mut impl BufRead) -> Result<Taken, String> {
    let mut head = Vec::new();
    input
        .by_ref()
        .take(SLICE as u64 + 1)
        .read_to_end(&mut head)
        .map_err(io)?;
    let count = head
        .get(8..12)
        .map(|count| u32::from_be_bytes(count.try_into().expect("4 bytes")));
    if count == Some(0) {
        return Ok(Taken::Nothing);
    }
    if head.len() <= SLICE {
        return Ok(Taken::Whole(head));
    }
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let mut file =
        std::fs::File::create(dir.path().join("git.pack")).map_err(|error| error.to_string())?;
    file.write_all(&head).map_err(io)?;
    let rest = std::io::copy(input, &mut file).map_err(io)?;
    Ok(Taken::Spooled(dir, head.len() as u64 + rest))
}

fn commands_of(shallow: &[Oid], moves: &[(Oid, Oid, &[u8])], capabilities: &[u8]) -> Vec<u8> {
    let mut request = Vec::new();
    for id in shallow {
        pktline::push(&mut request, format!("shallow {id}").as_bytes());
    }
    for (at, (old, new, name)) in moves.iter().enumerate() {
        let mut line = format!("{old} {new} ").into_bytes();
        line.extend_from_slice(name);
        if at == 0 {
            line.push(0);
            line.extend_from_slice(capabilities);
        }
        pktline::push(&mut request, &line);
    }
    request.extend_from_slice(pktline::flush());
    request
}

fn report_lines(report: &[u8]) -> Vec<String> {
    gitcore::wire::pktline::Reader::new(report)
        .filter_map(|pkt| match pkt {
            Ok(gitcore::wire::pktline::Pkt::Data(line)) => {
                Some(String::from_utf8_lossy(pktline::strip_newline(line)).into_owned())
            }
            _ => None,
        })
        .collect()
}

fn descendants(old: &str, new: &str) -> HashSet<String> {
    git(&["rev-list", "--ancestry-path", &format!("^{old}"), new])
        .map(|listed| listed.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

fn git(args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .output()
        .map_err(|error| format!("git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub struct Graph {
    parents: HashMap<String, Vec<String>>,
}

impl Graph {
    fn read(tip: &str) -> Result<Graph, String> {
        Ok(Graph::from_lines(&git(&["rev-list", "--parents", tip])?))
    }

    pub fn from_lines(listed: &str) -> Graph {
        let parents = listed
            .lines()
            .filter_map(|line| {
                let mut ids = line.split(' ').map(str::to_owned);
                Some((ids.next()?, ids.collect()))
            })
            .collect();
        Graph { parents }
    }

    fn parents(&self, commit: &str) -> &[String] {
        self.parents.get(commit).map_or(&[], Vec::as_slice)
    }

    pub fn walks(&self, old: &str, new: &str, cap: usize) -> bool {
        let mut queue = VecDeque::from([new]);
        let mut visited = HashSet::from([new]);
        while let Some(commit) = queue.pop_front() {
            if commit == old {
                return true;
            }
            if visited.len() > cap {
                return false;
            }
            for parent in self.parents(commit) {
                if visited.insert(parent) {
                    queue.push_back(parent);
                }
            }
        }
        false
    }

    pub fn first_parents_from(
        &self,
        old: &str,
        new: &str,
        descend: &HashSet<String>,
    ) -> Vec<String> {
        let mut line = Vec::new();
        let mut at = self.parents(new).first();
        while let Some(commit) = at
            && commit != old
            && descend.contains(commit)
        {
            line.push(commit.clone());
            at = self.parents(commit).first();
        }
        line.reverse();
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Graph {
        Graph::from_lines("e m\nm c d\nd x\nx b\nc b\nb a\na\n")
    }

    #[test]
    fn the_walk_gives_up_where_forges_does() {
        let graph = graph();
        assert!(graph.walks("c", "e", 3));
        assert!(graph.walks("a", "e", 10));

        assert!(!graph.walks("a", "e", 5));
        assert!(!graph.walks("e", "c", 10), "e is not c's ancestor");
    }

    #[test]
    fn a_first_parent_line_runs_between_old_and_new() {
        let graph = graph();
        let all: HashSet<String> = ["b", "c", "m", "x", "d", "e"].map(String::from).into();
        assert_eq!(graph.first_parents_from("a", "e", &all), ["b", "c", "m"]);

        let from_x: HashSet<String> = ["d", "m", "e"].map(String::from).into();
        assert_eq!(graph.first_parents_from("x", "e", &from_x), ["m"]);
    }

    #[test]
    fn a_step_names_its_move_and_the_report_reads_back() {
        let zero = Hash::Sha1.zero();
        let one = Oid::from_hex(Hash::Sha1, "1".repeat(40)).unwrap();
        let request = commands_of(&[], &[(zero, one, b"refs/heads/main")], b"report-status");
        let parsed = parse_request(&request, Hash::Sha1).unwrap();
        assert_eq!(parsed.commands[0].new, one);
        assert!(parsed.has_capability(b"report-status"));
        let report = report_status(None, &[(b"refs/heads/main".to_vec(), Ok(()))], false);
        assert_eq!(report_lines(&report), ["unpack ok", "ok refs/heads/main"]);
    }

    #[test]
    fn a_shallow_clones_boundary_lines_go_to_forge_with_every_move() {
        let zero = Hash::Sha1.zero();
        let one = Oid::from_hex(Hash::Sha1, "1".repeat(40)).unwrap();
        let two = Oid::from_hex(Hash::Sha1, "2".repeat(40)).unwrap();
        let moves = [(zero, one, b"refs/heads/main".as_slice())];
        let request = commands_of(&[two], &moves, b"report-status");
        let parsed = parse_request(&request, Hash::Sha1).unwrap();
        assert_eq!(parsed.shallow, [two]);
        assert_eq!(parsed.commands[0].new, one);
        let step = commands_of(&parsed.shallow, &moves, b"report-status");
        assert_eq!(step, request);
    }
}
