// git-remote-duck: git's remote helper for duck:// links (gitremote-helpers(7)). git runs
// `git-remote-duck <remote> <url>` for a duck:// remote naming a forge and one of its repositories.

use std::io::{BufRead, Write};

use abi::reason;
use gitcore::Hash;
use tokio::runtime::Runtime;

use crate::Failure;
use crate::chain::Remote;
use crate::forge::{Bounds, Query, Reply, Repo, Service};
use crate::node::{Node, git_key, reader_key};

pub fn run(url: &str) -> Result<(), String> {
    let remote = Remote::parse(url)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let mut input = std::io::BufReader::new(std::io::stdin().lock());
    let mut output = std::io::BufWriter::new(std::io::stdout().lock());
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).map_err(io)? == 0 {
            return Ok(());
        }
        match line.trim_end() {
            "capabilities" => say(&mut output, b"connect\n\n")?,
            "connect git-receive-pack" => {
                let node = match crate::workspace::runs_here() {
                    true => runtime.block_on(Node::through_workspace(&remote.chain))?,
                    false => runtime.block_on(Node::of(&remote.chain, git_key(&remote.chain)?))?,
                };
                say(&mut output, b"\n")?;
                return crate::push::receive_pack(
                    &runtime,
                    &node,
                    &remote,
                    &mut input,
                    &mut output,
                );
            }
            "connect git-upload-pack" => {
                let node = runtime.block_on(Node::of(&remote.chain, reader_key()))?;
                say(&mut output, b"\n")?;
                return crate::fetch::upload_pack(
                    &runtime,
                    &node,
                    &remote,
                    &mut input,
                    &mut output,
                );
            }
            "" => return Ok(()),
            other => {
                return Err(format!(
                    "git asked `{other}`, which git-remote-duck does not answer"
                ));
            }
        }
    }
}

pub(crate) fn say(output: &mut impl Write, bytes: &[u8]) -> Result<(), String> {
    output
        .write_all(bytes)
        .and_then(|()| output.flush())
        .map_err(io)
}

pub(crate) fn io(error: std::io::Error) -> String {
    format!("git's stream: {error}")
}

pub(crate) fn read_request(input: &mut impl BufRead) -> Result<Option<Vec<u8>>, String> {
    let mut request = Vec::new();
    loop {
        let mut length = [0u8; 4];
        match input.read_exact(&mut length) {
            Err(error)
                if error.kind() == std::io::ErrorKind::UnexpectedEof && request.is_empty() =>
            {
                return Ok(None);
            }
            other => other.map_err(io)?,
        }
        request.extend_from_slice(&length);
        let size = std::str::from_utf8(&length)
            .ok()
            .and_then(|hex| usize::from_str_radix(hex, 16).ok())
            .ok_or("git sent something that is no pkt-line")?;
        match size {
            0 => return Ok(Some(request)),
            1 | 2 => continue,
            3 => return Err("git sent something that is no pkt-line".into()),
            size => {
                let start = request.len();
                request.resize(start + size - 4, 0);
                input.read_exact(&mut request[start..]).map_err(io)?;
            }
        }
    }
}

pub(crate) fn without_service_header(advertised: &[u8]) -> &[u8] {
    use gitcore::wire::pktline::{Pkt, Reader};
    let mut reader = Reader::new(advertised);
    match (reader.next(), reader.next()) {
        (Some(Ok(Pkt::Data(line))), Some(Ok(Pkt::Flush))) if line.starts_with(b"# service=") => {
            reader.rest()
        }
        _ => advertised,
    }
}

pub(crate) fn ask(
    runtime: &Runtime,
    node: &Node,
    remote: &Remote,
    query: &Query,
) -> Result<Vec<u8>, Failure> {
    runtime.block_on(node.ask(&remote.program, query))
}

pub(crate) fn reply(
    runtime: &Runtime,
    node: &Node,
    remote: &Remote,
    query: &Query,
) -> Result<Reply, Failure> {
    runtime.block_on(node.told(&remote.program, query))
}

pub(crate) fn repository(
    runtime: &Runtime,
    node: &Node,
    remote: &Remote,
) -> Result<(Repo, Bounds), String> {
    let query = Query::Repo {
        repo: remote.repo.clone(),
    };
    match reply(runtime, node, remote, &query) {
        Ok(Reply::Repo { repo, bounds }) => Ok((repo.repo, bounds)),
        Ok(other) => Err(format!("forge answered {other:?}")),
        Err(Failure::Refused(refusal)) if refusal.reason == reason::NOT_FOUND => Err(format!(
            "forge on {} holds no repository {}: create it with `git duck create {}`",
            remote.chain,
            remote.repo,
            remote.link()
        )),
        Err(failure) => Err(failure.to_string()),
    }
}

pub(crate) fn hash_of(repo: &Repo) -> Hash {
    crate::forge::git_hash(repo.hash.into())
}

pub(crate) fn advertisement(
    runtime: &Runtime,
    node: &Node,
    remote: &Remote,
    service: Service,
) -> Result<Vec<u8>, String> {
    let query = Query::Advertise {
        repo: remote.repo.clone(),
        service,
    };
    let advertised = ask(runtime, node, remote, &query).map_err(|failure| failure.to_string())?;
    Ok(without_service_header(&advertised).to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reads_to_its_flush_and_the_header_comes_off() {
        let sent = b"0014command=ls-refs\n00010009peel\n0000rest";
        let mut input = &sent[..];
        let request = read_request(&mut input).unwrap().unwrap();
        assert_eq!(request, &sent[..sent.len() - 4]);
        assert_eq!(input, b"rest");
        assert_eq!(read_request(&mut &b""[..]).unwrap(), None);
        let advertised = gitcore::wire::smart_http_service_header(b"git-upload-pack");
        let mut whole = advertised.clone();
        whole.extend_from_slice(b"000eversion 2\n0000");
        assert_eq!(without_service_header(&whole), b"000eversion 2\n0000");
        let receive = gitcore::wire::smart_http_service_header(b"git-receive-pack");
        let mut whole = receive;
        whole.extend_from_slice(b"0000");
        assert_eq!(without_service_header(&whole), b"0000");
    }
}
