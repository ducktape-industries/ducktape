// A git push to forge: git's pack put on the network in parts of at most [`SLICE`] bytes, the refs
// moved with the last, each taken in as many runs of forge as it answers (a forge from before
// `Receive` takes each whole); a branch past forge's `push_walk` steps along its first parents.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read as _, Write};
use std::process::Command;

use abi::{Refusal, reason};
use gitcore::wire::pktline;
use gitcore::wire::receive::{PushRequest, RefCommand, RefStatus, parse_request, report_status};
use gitcore::wire::sideband::{self, Band};
use gitcore::{Hash, Oid};
use tokio::runtime::Runtime;

use crate::Failure;
use crate::chain::Remote;
use crate::forge::{Blob, Op, PACK_KIND, PackFrom, Received, RefMove, Service};
use crate::node::Node;
use crate::remote::{advertisement, hash_of, io, read_request, repository, say};
use crate::split::split;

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
        in_runs: takes_runs(runtime, node, remote)?,
    }
    .push(&request, input);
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
    in_runs: bool,
}

fn takes_runs(runtime: &Runtime, node: &Node, remote: &Remote) -> Result<bool, String> {
    let nothing = Op::Receive {
        repo: remote.repo.clone(),
        pack: None,
        shallow: Vec::new(),
        refs: Vec::new(),
    };
    runtime
        .block_on(node.takes(&remote.program, &nothing))
        .map_err(|failure| failure.to_string())
}

struct Landed {
    height: u64,
    refs: Vec<RefStatus>,
}

impl Push<'_> {
    fn push(&self, request: &PushRequest, input: &mut impl BufRead) -> Result<Vec<u8>, String> {
        let brings_objects = request
            .commands
            .iter()
            .any(|command| !command.new.is_zero());
        let taken = match brings_objects {
            true => take(input)?,
            false => None,
        };
        self.signs_for_an_account()?;
        let mut objects = match taken {
            Some((dir, len)) => Some(split(dir, len, self.hash, SLICE)?),
            None => None,
        };
        let steps = match self.allow_force {
            true => Vec::new(),
            false => self.steps(request)?,
        };
        let count = objects.as_ref().map_or(0, |split| split.parts.len());
        let staged = match steps.is_empty() {
            true => count.saturating_sub(1),
            false => count,
        };
        let mut part = |n| match &mut objects {
            Some(split) if n < count => split.pack(n).map(Some),
            _ => Ok(None),
        };
        for n in 0..staged {
            let pack = part(n)?;
            let bytes = pack.as_ref().map_or(0, Vec::len);
            let started = std::time::Instant::now();
            let landed = self
                .land(&request.shallow, &[], pack.as_deref())
                .map_err(|failure| format!("part {} of {count}: {failure}", n + 1))?;
            eprintln!(
                "duck: staged part {} of {count} ({} KiB) at block {} in {:.1} s",
                n + 1,
                bytes >> 10,
                landed.height,
                started.elapsed().as_secs_f64()
            );
        }
        let mut moves = request.commands.clone();
        let mut said = Vec::new();
        for (index, stops) in &steps {
            let command = &mut moves[*index];
            let mut taken = 0;
            for stop in stops {
                let step = RefCommand {
                    new: *stop,
                    ..command.clone()
                };
                let landed = self
                    .land(&request.shallow, &[step], None)
                    .map_err(|failure| failure.to_string())?;
                if landed.refs.iter().any(|(_, status)| status.is_err()) {
                    break;
                }
                command.old = *stop;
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
        let landed = self
            .land(&request.shallow, &moves, part(staged)?.as_deref())
            .map_err(|failure| failure.to_string())?;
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
        out.extend_from_slice(&report_status(None, &landed.refs, sideband));
        Ok(out)
    }

    fn signs_for_an_account(&self) -> Result<(), String> {
        if !self.node.signs() {
            return Ok(());
        }
        let key = self.node.key();
        let account = crate::link::account_of(self.node, key.clone());
        match self.runtime.block_on(account)? {
            Some(_) => Ok(()),
            None => Err(format!(
                "this machine's git key ({}) is on no account of {}: `git duck login {}` puts it on yours",
                device_code::fingerprint(&key),
                self.remote.chain,
                self.node.base()
            )),
        }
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

    fn land(
        &self,
        shallow: &[Oid],
        moves: &[RefCommand],
        pack: Option<&[u8]>,
    ) -> Result<Landed, Failure> {
        let put = pack
            .map(|pack| self.runtime.block_on(self.node.put(PACK_KIND, pack)))
            .transpose()?;
        let named = put.as_ref().map(|put| put.id.into());
        let landed = match self.in_runs {
            true => {
                let len = pack.map_or(0, <[u8]>::len);
                let run = |op: &Op| {
                    let ran = self.node.returned::<Received>(&self.remote.program, op);
                    let (height, received) = self.runtime.block_on(ran)?;
                    if let Some(next) = received.next {
                        eprintln!(
                            "duck: forge took {} of a part's {} KiB at block {height}",
                            next >> 10,
                            len >> 10
                        );
                    }
                    Ok((height, received))
                };
                in_runs(run, &self.remote.repo, shallow, moves, named)
            }
            false => self.whole(shallow, moves, named),
        };
        let is_over = matches!(landed, Ok(_) | Err(Failure::Refused(_)));
        if let Some(put) = put.filter(|_| is_over) {
            let released = self.node.release(PACK_KIND, put.bundle);
            if let Err(failure) = self.runtime.block_on(released) {
                eprintln!("duck: the network still keeps this push's upload: {failure}");
            }
        }
        landed
    }

    fn whole(
        &self,
        shallow: &[Oid],
        moves: &[RefCommand],
        pack: Option<Blob>,
    ) -> Result<Landed, Failure> {
        let repo = self.remote.repo.clone();
        let op = match pack {
            Some(pack) if moves.is_empty() => Op::Stage { repo, pack },
            pack => Op::Push {
                repo,
                request: commands_of(shallow, moves),
                pack,
            },
        };
        let landed = self.node.land(&self.remote.program, &op);
        let (height, report) = self.runtime.block_on(landed)?;
        Ok(Landed {
            height,
            refs: reported(moves, &report)?,
        })
    }
}

fn in_runs(
    mut run: impl FnMut(&Op) -> Result<(u64, Received), Failure>,
    repo: &str,
    shallow: &[Oid],
    moves: &[RefCommand],
    pack: Option<Blob>,
) -> Result<Landed, Failure> {
    let named = |oid: &Oid| (!oid.is_zero()).then(|| oid.to_hex());
    let mut pack = pack.map(|pack| PackFrom { pack, from: 0 });
    let mut landed = Landed {
        height: 0,
        refs: Vec::with_capacity(moves.len()),
    };
    loop {
        let left = moves.get(landed.refs.len()..).unwrap_or_default();
        let op = Op::Receive {
            repo: repo.to_owned(),
            pack: pack.clone(),
            shallow: shallow.iter().map(Oid::to_hex).collect(),
            refs: left
                .iter()
                .map(|command| RefMove {
                    name: command.name.clone(),
                    old: named(&command.old),
                    new: named(&command.new),
                })
                .collect(),
        };
        let (height, received) = match run(&op) {
            Err(failure) if !landed.refs.is_empty() => {
                let why = failure.to_string().into_bytes();
                let left = left.iter();
                let unmoved = left.map(|command| (command.name.clone(), Err(why.clone())));
                landed.refs.extend(unmoved);
                return Ok(landed);
            }
            ran => ran?,
        };
        landed.height = height;
        landed.refs.extend(received.refs.into_iter().map(|decided| {
            let status = match decided.refused {
                Some(why) => Err(why.into_bytes()),
                None => Ok(()),
            };
            (decided.name, status)
        }));
        if let Some(from) = received.next {
            pack = pack.map(|pack| PackFrom { from, ..pack });
            continue;
        }
        if landed.refs.len() >= moves.len() {
            return Ok(landed);
        }
        pack = None;
    }
}

fn take(input: &mut impl BufRead) -> Result<Option<(tempfile::TempDir, u64)>, String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let mut file =
        std::fs::File::create(dir.path().join("git.pack")).map_err(|error| error.to_string())?;
    let mut head = Vec::new();
    input.by_ref().take(12).read_to_end(&mut head).map_err(io)?;
    file.write_all(&head).map_err(io)?;
    let rest = std::io::copy(input, &mut file).map_err(io)?;
    let is_empty = head.get(8..12) == Some(&[0; 4]);
    Ok((!is_empty).then(|| (dir, head.len() as u64 + rest)))
}

fn commands_of(shallow: &[Oid], moves: &[RefCommand]) -> Vec<u8> {
    let mut request = Vec::new();
    for id in shallow {
        pktline::push(&mut request, format!("shallow {id}").as_bytes());
    }
    for (at, command) in moves.iter().enumerate() {
        let mut line = format!("{} {} ", command.old, command.new).into_bytes();
        line.extend_from_slice(&command.name);
        if at == 0 {
            line.extend_from_slice(b"\0report-status");
        }
        pktline::push(&mut request, &line);
    }
    request.extend_from_slice(pktline::flush());
    request
}

fn reported(moves: &[RefCommand], report: &[u8]) -> Result<Vec<RefStatus>, Failure> {
    let lines: Vec<&[u8]> = pktline::Reader::new(report)
        .filter_map(|pkt| match pkt {
            Ok(pktline::Pkt::Data(line)) => Some(pktline::strip_newline(line)),
            _ => None,
        })
        .collect();
    let unpacked = lines.iter().find_map(|line| line.strip_prefix(b"unpack "));
    if let Some(why) = unpacked.filter(|said| *said != b"ok") {
        let why = String::from_utf8_lossy(why);
        return Err(Failure::Refused(Refusal::new(reason::INVALID_INPUT, why)));
    }
    let refs = moves.iter().map(|command| {
        let ok = [&b"ok "[..], &command.name].concat();
        let ng = [&b"ng "[..], &command.name, b" "].concat();
        let status = lines
            .iter()
            .find_map(|line| match line.strip_prefix(&ng[..]) {
                Some(why) => Some(Err(why.to_vec())),
                None => (*line == ok).then_some(Ok(())),
            });
        let unsaid = || Err(b"forge's report does not name it".to_vec());
        (command.name.clone(), status.unwrap_or_else(unsaid))
    });
    Ok(refs.collect())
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
    use crate::forge::RefDecided;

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

    fn oid(digit: &str) -> Oid {
        Oid::from_hex(Hash::Sha1, digit.repeat(40)).unwrap()
    }

    fn command(old: Oid, new: Oid, name: &str) -> RefCommand {
        RefCommand {
            old,
            new,
            name: name.into(),
        }
    }

    #[test]
    fn a_push_to_a_forge_that_takes_it_whole_reads_back_and_so_does_its_report() {
        let moves = [
            command(oid("0"), oid("1"), "refs/heads/main"),
            command(oid("3"), oid("0"), "refs/heads/main-old"),
        ];
        let request = commands_of(&[oid("2")], &moves);
        let parsed = parse_request(&request, Hash::Sha1).unwrap();
        assert_eq!(parsed.shallow, [oid("2")]);
        assert_eq!(parsed.commands, moves);
        assert!(parsed.has_capability(b"report-status"));
        let said = vec![
            (moves[0].name.clone(), Ok(())),
            (moves[1].name.clone(), Err(b"it is protected".to_vec())),
        ];
        let report = report_status(None, &said, false);
        assert_eq!(reported(&moves, &report).unwrap(), said);
    }

    #[test]
    fn a_pack_such_a_forge_refuses_fails_the_push_with_its_reason() {
        let moves = [command(oid("0"), oid("1"), "refs/heads/main")];
        let unsaid = b"n/a (unpacker error)".to_vec();
        let refused = vec![(moves[0].name.clone(), Err(unsaid))];
        let report = report_status(Some(b"an object is too large"), &refused, false);
        let Err(Failure::Refused(refusal)) = reported(&moves, &report) else {
            panic!("a refused pack is a refused push");
        };
        assert_eq!(refusal.sentence, "an object is too large");
    }

    fn decided(name: &str, refused: Option<&str>) -> RefDecided {
        RefDecided {
            name: name.into(),
            refused: refused.map(str::to_owned),
        }
    }

    #[test]
    fn a_part_goes_on_from_where_forge_ended_and_the_refs_a_run_left_go_again_without_it() {
        let moves = [
            command(oid("0"), oid("1"), "refs/heads/a"),
            command(oid("2"), oid("0"), "refs/heads/b"),
            command(oid("3"), oid("4"), "refs/heads/c"),
        ];
        let mut answers = vec![
            (Vec::new(), Some(700)),
            (vec![decided("refs/heads/a", None)], None),
            (
                vec![
                    decided("refs/heads/b", Some("it is protected")),
                    decided("refs/heads/c", None),
                ],
                None,
            ),
        ]
        .into_iter();
        let mut asked = Vec::new();
        let run = |op: &Op| {
            let Op::Receive {
                pack,
                shallow,
                refs,
                ..
            } = op
            else {
                panic!("{op:?}");
            };
            assert_eq!(*shallow, [oid("5").to_hex()]);
            asked.push((pack.as_ref().map(|pack| pack.from), refs.len()));
            let (refs, next) = answers.next().unwrap();
            Ok((asked.len() as u64, Received { refs, next }))
        };
        let pack = Blob::Sha256("ab".into());
        let landed = in_runs(run, "app", &[oid("5")], &moves, Some(pack)).unwrap();
        assert_eq!(landed.height, 3);
        assert_eq!(
            landed.refs,
            [
                (moves[0].name.clone(), Ok(())),
                (moves[1].name.clone(), Err(b"it is protected".to_vec())),
                (moves[2].name.clone(), Ok(())),
            ]
        );
        assert_eq!(asked, [(Some(0), 3), (Some(700), 3), (None, 2)]);
    }

    #[test]
    fn a_push_that_breaks_after_a_ref_moved_says_which_did_and_one_that_moved_none_fails() {
        let moves = [
            command(oid("0"), oid("1"), "refs/heads/a"),
            command(oid("0"), oid("1"), "refs/heads/b"),
        ];
        let gone = || Failure::Host("the node is gone".into());
        let mut answers = vec![Ok(vec![decided("refs/heads/a", None)]), Err(gone())].into_iter();
        let run = |_: &Op| {
            let refs = answers.next().unwrap()?;
            Ok((1, Received { refs, next: None }))
        };
        let landed = in_runs(run, "app", &[], &moves, None).unwrap();
        assert_eq!(landed.refs[0].1, Ok(()));
        let left = landed.refs[1].1.clone().unwrap_err();
        assert!(
            String::from_utf8(left)
                .unwrap()
                .contains("the node is gone")
        );
        let broken = in_runs(|_: &Op| Err(gone()), "app", &[], &moves, None);
        assert!(matches!(broken, Err(Failure::Host(_))));
    }
}
