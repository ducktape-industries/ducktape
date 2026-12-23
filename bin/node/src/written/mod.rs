//! What this repository's Markdown tells a reader to type or keep, held to the code that reads it:
//! each `ducktape` command, the JSON it is given, and each `node.toml`, founding file and
//! `coordinators.toml`.
mod commands;

use std::collections::BTreeSet;

use borsh_json::Interface;
use clap::error::ErrorKind;
use clap::{CommandFactory as _, Parser as _};
use commands::{Place, Written, stands_in};
use noded::{Founding, Settings};
use serde_json::Value;

use super::{Cli, ForkVerb, Verb};

fn founding_sample() -> Founding {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("founding.toml");
    let sample = toml_sample("network =");
    std::fs::write(&path, &sample.text).unwrap();
    match Founding::read(&path) {
        Ok((founding, _)) => founding,
        Err(error) => panic!("{}: {error}", sample.at),
    }
}

fn toml_sample(begins: &str) -> commands::Block {
    commands::blocks()
        .into_iter()
        .find(|block| block.language == "toml" && block.text.starts_with(begins))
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
    let (program, op, query) = match verb {
        Verb::Op { program, op, .. }
        | Verb::Encode { program, op, .. }
        | Verb::Fork(ForkVerb::As { program, op, .. }) => (program, Some(op), None),
        Verb::Query { program, query, .. } => (program, None, query),
        Verb::Schema { program, .. } => (program?, None, None),
        Verb::Decode { program, .. } | Verb::Changes { program } => (program, None, None),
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
    let interface = interface(&program);
    let encoded = |text: String, encode: fn(&Interface, &Value) -> Result<(), String>| {
        if stands_in(&text) && !text.contains('{') {
            return None;
        }
        let ran = text.split_once("$(").and_then(|(before, rest)| {
            let (_, after) = rest.split_once(')')?;
            Some(format!("{before}null{after}"))
        });
        let value = match serde_json::from_str(ran.as_ref().unwrap_or(&text)) {
            Ok(value) => value,
            Err(fault) => return Some(format!("{text} is no JSON: {fault}")),
        };
        if ran.is_some() {
            return None;
        }
        encode(interface.as_ref()?, &value).err()
    };
    let op = op.and_then(|op| {
        encoded(op, |interface, op| {
            let encoded = interface.encode_op(op).map_err(|fault| fault.to_string());
            encoded.map(drop)
        })
    });
    let query = query.and_then(|query| {
        encoded(query, |interface, query| {
            let encoded = interface.encode_query(query);
            encoded.map(drop).map_err(|fault| fault.to_string())
        })
    });
    op.or(query)
}

fn interface(program: &str) -> Option<Interface> {
    #[derive(borsh::BorshSchema)]
    #[allow(dead_code)]
    struct Roots<Op, Query, Reply> {
        op: Op,
        query: Query,
        reply: Reply,
    }
    let schema = match program {
        identity_contract::PROGRAM => borsh::schema::BorshSchemaContainer::for_type::<
            Roots<identity_contract::Op, identity_contract::Query, identity_contract::Reply>,
        >(),
        files_contract::PROGRAM => borsh::schema::BorshSchemaContainer::for_type::<
            Roots<files_contract::Op, files_contract::Query, files_contract::Reply>,
        >(),
        _ => return None,
    };
    Some(Interface::read(&abi::encode(&schema)).unwrap())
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

#[test]
fn the_documents_founding_file_coordinators_and_node_toml_are_read_whole() {
    assert_eq!(founding_sample().network, "mynet");
    let sample = toml_sample("listen =");
    let read = Settings::parse(&sample.text);
    assert!(read.is_ok(), "{}: {read:?}", sample.at);
    let listing = toml_sample("sequence =");
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("coordinators.toml"), &listing.text).unwrap();
    let listed = node_home::coordinators_in(dir.path());
    assert!(listed.is_ok(), "{}: {listed:?}", listing.at);
    let others = commands::blocks().into_iter().filter(|block| {
        let known = ["network =", "listen =", "sequence ="];
        let read_above = known.iter().any(|begins| block.text.starts_with(begins));
        block.language == "toml" && !read_above
    });
    let unread: Vec<String> = others
        .filter(|block| Settings::parse(&block.text).is_err())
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
    let set: BTreeSet<(String, String)> = run
        .get_arguments()
        .filter_map(|flag| {
            let help = flag.get_help()?.to_string();
            let (_, told) = help.split_once("[node.toml: ")?;
            let (key, _) = told.split_once(']')?;
            Some((key.to_owned(), flag.get_long()?.to_owned()))
        })
        .collect();
    assert_eq!(flags_beside_keys(&toml_sample("listen =").text), set);
    let taken = include_str!("../../../../crates/node-home/src/config/taken.toml");
    let refused = &flags_beside_keys(taken) - &set;
    assert!(refused.is_empty(), "a stable took {refused:?}");
}
