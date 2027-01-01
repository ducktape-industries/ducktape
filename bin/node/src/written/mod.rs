//! What this repository's Markdown tells a reader to type or keep, held to the code that reads it:
//! each `ducktape` command, the JSON it is given, and each `node.toml`, founding file and
//! `coordinators.toml`.
mod commands;

use std::collections::{BTreeMap, BTreeSet};

use clap::error::ErrorKind;
use clap::{CommandFactory as _, Parser as _};
use commands::{Place, Written, stands_in};
use noded::{Founding, Settings};
use serde_json::Value;

use super::{Cli, ForkVerb, Verb};

fn founding_sample() -> Founding {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("founding.toml");
    let sample = toml_sample("docs/reference.md", "network =");
    std::fs::write(&path, &sample.text).unwrap();
    match Founding::read(&path) {
        Ok((founding, _)) => founding,
        Err(error) => panic!("{}: {error}", sample.at),
    }
}

fn toml_sample(document: &str, begins: &str) -> commands::Block {
    let samples = commands::blocks().into_iter();
    samples
        .filter(|block| block.at.starts_with(document) && block.language == "toml")
        .find(|block| block.text.starts_with(begins))
        .unwrap()
}

fn refused(written: &Written) -> Option<String> {
    if written.words.first().is_some_and(|verb| stands_in(verb)) {
        return None;
    }
    let line = std::iter::once("ducktape").chain(written.words.iter().map(String::as_str));
    let error = match Cli::try_parse_from(line) {
        Ok(cli) => return misspoken(cli.verb),
        Err(error) => error,
    };
    let sample = written.place == Place::Sample;
    let left_to_the_reader = written.words.iter().any(|word| stands_in(word));
    let stands = match error.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => true,
        ErrorKind::ValueValidation => left_to_the_reader,
        ErrorKind::InvalidValue
        | ErrorKind::MissingRequiredArgument
        | ErrorKind::MissingSubcommand
        | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => !sample,
        _ => false,
    };
    (!stands).then(|| error.to_string())
}

fn misspoken(verb: Verb) -> Option<String> {
    let (program, spoken) = match verb {
        Verb::Op { program, op, .. }
        | Verb::Encode { program, op, .. }
        | Verb::Fork(ForkVerb::As { program, op, .. }) => (program, Some(op)),
        Verb::Query { program, query, .. } => (program, query),
        Verb::Schema { program, .. } => (program?, None),
        Verb::Decode { program, .. } | Verb::Changes { program } | Verb::Seal { program, .. } => {
            (program, None)
        }
        _ => return None,
    };
    let owned_name = program.contains('/');
    let founded_bare = || {
        let founding = founding_sample();
        founding.programs.iter().any(|named| named.id == program)
    };
    let runs_on_a_new_network = stands_in(&program) || owned_name || founded_bare();
    if !runs_on_a_new_network {
        return Some(format!("a new network runs no program named {program}"));
    }
    let spoken = spoken?;
    let read_from_stdin = spoken == "-";
    let left_to_the_reader = stands_in(&spoken) && !spoken.contains('{');
    if read_from_stdin | left_to_the_reader {
        return None;
    }
    let ran = spoken.split_once("$(").and_then(|(before, rest)| {
        let (_, after) = rest.split_once(')')?;
        Some(format!("{before}null{after}"))
    });
    let filled = variables_filled(ran.as_ref().unwrap_or(&spoken));
    let read = serde_json::from_str::<Value>(&filled);
    read.err()
        .map(|fault| format!("{spoken} is no JSON: {fault}"))
}

/// What the shell makes of `spoken` once its reader set each `$NAME` in it, to a whole JSON value or a part of a string.
fn variables_filled(spoken: &str) -> String {
    let mut pieces = spoken.split('$');
    let first = pieces.next().unwrap_or_default().to_owned();
    pieces.fold(first, |filled, piece| {
        let named = |letter: char| letter.is_ascii_alphanumeric() || letter == '_';
        filled + "null" + piece.trim_start_matches(named)
    })
}

#[test]
fn every_ducktape_command_in_the_documents_is_one_this_binary_takes() {
    let written = commands::of("ducktape");
    let samples = written.iter().filter(|one| one.place == Place::Sample);
    assert!(samples.count() > 0);
    let refused: Vec<String> = written
        .iter()
        .filter_map(|one| {
            let why = refused(one)?;
            Some(format!(
                "{} ducktape {}: {why}",
                one.at,
                one.words.join(" ")
            ))
        })
        .collect();
    assert!(refused.is_empty(), "{}", refused.join("\n"));
}

fn whole(read: &Result<Settings, String>) -> bool {
    match read {
        Ok(read) => read.unread.is_empty(),
        Err(_) => false,
    }
}

#[test]
fn the_documents_founding_file_coordinators_and_node_toml_are_read_whole() {
    assert_eq!(founding_sample().network, "mynet");
    let listing = toml_sample("docs/start-a-network.md", "sequence =");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("coordinators.toml"), &listing.text).unwrap();
    let listed = node_home::coordinators_in(dir.path());
    assert!(listed.is_ok(), "{}: {listed:?}", listing.at);
    let others = commands::blocks().into_iter().filter(|block| {
        let known = ["network =", "sequence ="];
        let read_above = known.iter().any(|begins| block.text.starts_with(begins));
        block.language == "toml" && !read_above
    });
    let unread: Vec<String> = others
        .filter(|block| !whole(&Settings::parse(&block.text)))
        .map(|block| block.at)
        .collect();
    assert!(unread.is_empty(), "no node reads {}", unread.join(", "));
}

fn flags_beside_keys(sample: &str) -> BTreeSet<(String, String)> {
    let mut table = String::new();
    let mut shown = BTreeSet::new();
    for line in sample.lines() {
        if let Some(name) = line.strip_prefix('[') {
            table = format!("{}.", name.trim_end_matches(']'));
            continue;
        }
        let Some((key, rest)) = line.split_once(" = ") else {
            continue;
        };
        let flag = rest
            .split_once("# --")
            .map(|(_, flag)| flag.split([';', ' ']).next().unwrap());
        if let Some(flag) = flag {
            shown.insert((format!("{table}{}", key.trim()), flag.to_owned()));
        }
    }
    shown
}

#[test]
fn the_documents_node_toml_and_the_stables_show_the_run_flag_beside_each_key_it_sets() {
    let command = Cli::command();
    let run = command.find_subcommand("run").unwrap();
    let taken: BTreeMap<(String, String), bool> = run
        .get_arguments()
        .filter_map(|flag| {
            let help = flag.get_help()?.to_string();
            let (_, told) = help.split_once("[node.toml: ")?;
            let (key, _) = told.split_once(']')?;
            let sets = (key.to_owned(), flag.get_long()?.to_owned());
            Some((sets, flag.is_hide_set()))
        })
        .collect();
    let shown = taken.iter().filter(|(_, retired)| !**retired);
    let shown: BTreeSet<(String, String)> = shown.map(|(sets, _)| sets.clone()).collect();
    let every_key = toml_sample("docs/reference.md", "listen =");
    assert_eq!(flags_beside_keys(&every_key.text), shown);
    let stables = include_str!("../../../../crates/node-home/src/config/taken.toml");
    assert_eq!(flags_beside_keys(stables), taken.into_keys().collect());
}

#[test]
fn what_a_document_downloads_it_downloads_with_curl() {
    let refused: Vec<String> = commands::blocks()
        .into_iter()
        .filter(|block| block.text.contains("urllib"))
        .map(|block| block.at)
        .collect();
    assert!(
        refused.is_empty(),
        "the download server refuses Python's urllib: {}",
        refused.join(", ")
    );
}
