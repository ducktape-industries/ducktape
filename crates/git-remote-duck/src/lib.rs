// git-remote-duck: git's remote helper for a forge repository's duck:// link (a push put on the network as held
// parts, a fetch listed by forge and read from the node's blobs), which puts this machine's git key on an account the
// first time something needs one; and git duck, which does by hand what git's own commands do by themselves.

#[macro_use]
extern crate node_home;

pub mod chain;
pub mod duck;
mod entries;
pub mod fetch;
pub mod keys;
pub mod link;
mod listing;
pub mod node;
pub mod push;
pub mod remote;
pub mod split;
mod workspace;

use std::process::ExitCode;

use abi::{HashKind, Refusal};
use blob::contract::Entry as Put;
use program_client::forge;

pub fn helped() -> Option<ExitCode> {
    let called = std::env::args_os().next()?;
    let name = std::path::Path::new(&called).file_name()?.to_str()?;
    match name {
        "git-remote-duck" => Some(remote_main()),
        "git-duck" => Some(duck::main()),
        _ => None,
    }
}

fn remote_main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let (Some(_remote), Some(url)) = (args.next(), args.next()) else {
        eprintln!(
            "git-remote-duck: git runs this for a duck:// remote: git clone {}",
            chain::forge_link("<label>-<salt>", None, "<repo>")
        );
        return ExitCode::FAILURE;
    };
    match remote::run(&url) {
        Ok(()) => ExitCode::SUCCESS,
        Err(sentence) => {
            eprintln!("git-remote-duck: {sentence}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Refused(Refusal),
    Host(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(refusal) => write!(f, "{refusal}"),
            Failure::Host(sentence) => f.write_str(sentence),
        }
    }
}

impl std::error::Error for Failure {}

pub fn framed(kind: &str, body: &[u8]) -> Result<(Put, Vec<u8>), Failure> {
    let framed = blob::frame(kind, body).map_err(Failure::Refused)?;
    let entry = Put {
        id: blob::id_of(HashKind::Sha256, &framed)
            .map_err(|collision| Failure::Refused(collision.into()))?,
        len: framed.len() as u64,
        kind: kind.to_owned(),
    };
    Ok((entry, framed))
}

pub fn with_causes(error: &dyn std::error::Error) -> String {
    let mut sentence = error.to_string();
    let mut above = sentence.clone();
    for cause in std::iter::successors(error.source(), |cause| cause.source()) {
        let text = cause.to_string();
        let said_above = above.contains(&text);
        if !said_above {
            sentence.push_str(": ");
            sentence.push_str(&text);
        }
        above = text;
    }
    sentence
}

#[cfg(test)]
#[path = "../../../bin/node/src/written/commands.rs"]
#[allow(dead_code)]
mod commands;

#[cfg(test)]
mod tests;
