// git-remote-duck's git fetch, clone and ls-remote: upload-pack v2 over forge. `ls-refs` goes to
// forge's `Upload`; `fetch` lists commits (`History`, `Closure`, `Shallow` for `--depth`), expands
// their trees from the node's blobs, and writes the pack from the node's streamed answer.

use std::io::{BufRead, Write};

use crate::Failure;
use crate::listing::{listed, packed, stored};
use abi::BlobId;
use forge_contract::{Query, Service};
use gitcore::wire::upload::{Command, Fetch, parse_command};
use gitcore::wire::{pktline, sideband};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::chain::Remote;
use crate::node::Node;
use crate::remote::{advertisement, ask, hash_of, io, read_request, repository, say};

pub fn upload_pack(
    runtime: &Runtime,
    node: &Node,
    remote: &Remote,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<(), String> {
    let (repo, _) = repository(runtime, node, remote)?;
    let hash = hash_of(&repo);
    let advertised = advertisement(runtime, node, remote, Service::UploadPack)?;
    say(output, &with_shallow(&advertised)?)?;
    while let Some(request) = read_request(input)? {
        let command =
            parse_command(&request, hash).map_err(|error| format!("git's request: {error}"))?;
        match command {
            None => return Ok(()),
            Some(Command::LsRefs(_)) => {
                let query = Query::Upload {
                    repo: remote.repo.clone(),
                    request,
                };
                let answer = ask(runtime, node, remote, &query).map_err(|failure| failure.to_string())?;
                say(output, &answer)?;
            }
            Some(Command::Fetch(command)) => {
                let mut written = Ok(());
                let mut answering = false;
                let mut sink = |chunk: &[u8]| {
                    answering = true;
                    if written.is_ok() {
                        written = output.write_all(chunk);
                    }
                };
                let mut progress = Progress::of(&command, std::io::stderr());
                let asked = |request: Vec<u8>| {
                    progress.listed();
                    runtime.block_on(node.ask(&remote.program, request))
                };
                let trees = |ids: &[BlobId]| runtime.block_on(node.read_all(ids));
                let served =
                    listed(&remote.repo, repo.hash, &command, asked, trees).and_then(|fetched| {
                        let ask = |request: Vec<u8>| {
                            runtime.block_on(node.ask(&remote.program, request))
                        };
                        let planned = stored(&remote.repo, repo.hash, &fetched, ask)?;
                        let loose = planned.blob_ids();
                        progress.counted(loose.len());
                        let mut answer = runtime.block_on(node.read(&loose))?;
                        let (send, mut arrived) = mpsc::channel(1);
                        runtime.spawn(async move {
                            while let Some(read) = answer.next().await {
                                if send.send(read).await.is_err() {
                                    return;
                                }
                            }
                        });
                        let framed = std::iter::from_fn(|| arrived.blocking_recv())
                            .inspect(|read| progress.read(read));
                        packed(repo.hash, &command, &fetched, planned, framed, &mut sink)
                    });
                progress.done();
                written.map_err(io)?;
                if let Err(failure) = served {
                    let why = failure.to_string();
                    say(output, &refusal(answering, &why))?;
                    return Err(why);
                }
                output.flush().map_err(io)?;
            }
        }
    }
    Ok(())
}

fn with_shallow(advertised: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for pkt in pktline::Reader::new(advertised) {
        match pkt.map_err(|error| format!("forge's advertisement: {error}"))? {
            pktline::Pkt::Data(data) => {
                pktline::push_line(&mut out, &shallow_fetch(pktline::strip_newline(data)));
            }
            pktline::Pkt::Flush => out.extend_from_slice(pktline::flush()),
            pktline::Pkt::Delim => out.extend_from_slice(pktline::delim()),
            pktline::Pkt::ResponseEnd => out.extend_from_slice(pktline::response_end()),
        }
    }
    Ok(out)
}

fn shallow_fetch(line: &[u8]) -> Vec<u8> {
    let features: Vec<&[u8]> = match line.strip_prefix(b"fetch=") {
        Some(features) => features.split(|byte| *byte == b' ').collect(),
        None if line == b"fetch" => Vec::new(),
        None => return line.to_vec(),
    };
    if features.contains(&&b"shallow"[..]) {
        return line.to_vec();
    }
    let mut offered = b"fetch=".to_vec();
    for feature in features {
        offered.extend_from_slice(feature);
        offered.push(b' ');
    }
    offered.extend_from_slice(b"shallow");
    offered
}

fn refusal(answering: bool, why: &str) -> Vec<u8> {
    let message = format!("duck: {why}\n");
    if answering {
        let mut out = sideband::encode(sideband::Band::Error, message.as_bytes());
        out.extend_from_slice(pktline::flush());
        return out;
    }
    let mut line = Vec::new();
    pktline::push_line(&mut line, format!("ERR {why}").as_bytes());
    line
}

struct Progress<W> {
    shown: Option<W>,
    pages: u64,
    objects: usize,
    read: u64,
    bytes: u64,
}

impl<W: Write> Progress<W> {
    fn of(command: &Fetch, terminal: W) -> Self {
        Self {
            shown: (!command.no_progress).then_some(terminal),
            pages: 0,
            objects: 0,
            read: 0,
            bytes: 0,
        }
    }

    fn show(shown: &mut Option<W>, line: std::fmt::Arguments<'_>) {
        if let Some(shown) = shown {
            let _ = shown.write_fmt(line);
        }
    }

    fn listed(&mut self) {
        self.pages += 1;
        Self::show(
            &mut self.shown,
            format_args!("\rduck: listing objects, page {}", self.pages),
        );
    }

    fn counted(&mut self, objects: usize) {
        self.objects = objects;
        Self::show(
            &mut self.shown,
            format_args!(
                "\rduck: listed {objects} objects in {} pages, done.\n",
                self.pages
            ),
        );
    }

    fn read(&mut self, read: &Result<Option<Vec<u8>>, Failure>) {
        self.read += 1;
        if let Ok(Some(framed)) = read {
            self.bytes += framed.len() as u64;
        }
        Self::show(
            &mut self.shown,
            format_args!(
                "\rduck: read {}/{} objects ({} KiB)",
                self.read,
                self.objects,
                self.bytes >> 10
            ),
        );
    }

    fn done(&mut self) {
        if self.read > 0 {
            Self::show(&mut self.shown, format_args!(", done.\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitcore::wire::pktline::{Pkt, Reader};

    #[test]
    fn a_failure_inside_the_pack_goes_on_the_error_band_and_before_it_as_err() {
        let inside = refusal(true, "the node answered 524");
        let pkts: Vec<_> = Reader::new(&inside).map(Result::unwrap).collect();
        let [Pkt::Data(line), Pkt::Flush] = pkts.as_slice() else {
            panic!("{pkts:?}");
        };
        assert_eq!(line[0], sideband::Band::Error as u8);
        assert_eq!(&line[1..], b"duck: the node answered 524\n");
        let before = refusal(false, "no such repository");
        let pkts: Vec<_> = Reader::new(&before).map(Result::unwrap).collect();
        let [Pkt::Data(line)] = pkts.as_slice() else {
            panic!("{pkts:?}");
        };
        assert_eq!(pktline::strip_newline(line), b"ERR no such repository");
    }

    fn shown_for(command: &Fetch) -> String {
        let mut terminal = Vec::new();
        let mut progress = Progress::of(command, &mut terminal);
        progress.listed();
        progress.counted(1);
        progress.read(&Ok(Some(vec![0; 2048])));
        progress.done();
        String::from_utf8(terminal).unwrap()
    }

    #[test]
    fn a_fetch_git_asks_to_run_without_progress_writes_none() {
        let quiet = Fetch {
            no_progress: true,
            ..Fetch::default()
        };
        assert_eq!(shown_for(&quiet), "");
        assert_eq!(
            shown_for(&Fetch::default()),
            "\rduck: listing objects, page 1\rduck: listed 1 objects in 1 pages, done.\n\rduck: read 1/1 objects (2 KiB), done.\n"
        );
    }

    #[test]
    fn the_advertisement_offers_shallow_fetches_once() {
        let advertised =
            gitcore::wire::upload::capability_advertisement(gitcore::Hash::Sha1, b"forge");
        let offered = with_shallow(&advertised).unwrap();
        let lines: Vec<Vec<u8>> = Reader::new(&offered)
            .filter_map(|pkt| match pkt.unwrap() {
                Pkt::Data(line) => Some(pktline::strip_newline(line).to_vec()),
                _ => None,
            })
            .collect();
        assert!(lines.contains(&b"fetch=wait-for-done shallow".to_vec()));
        assert!(lines.contains(&b"version 2".to_vec()));
        assert!(offered.ends_with(pktline::flush()));
        assert_eq!(with_shallow(&offered).unwrap(), offered);
        assert_eq!(shallow_fetch(b"fetch"), b"fetch=shallow");
    }
}
