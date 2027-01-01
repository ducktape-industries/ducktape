//! Source lint: what carries the reply to an ask goes through `inbox`, never through tokio's own
//! channel, which can lose it as the asked task ends (`ending.rs`), so that the asker waits for ever.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

const ASKER_AND_ASKED_ARE_ONE_FUTURE: &str = "crates/kernel/runtime/src/lib.rs";

const REPLY: &str = "oneshot::Sender<";

const ENDS: [&str; 4] = [
    "mpsc::Sender<",
    "mpsc::UnboundedSender<",
    "mpsc::Receiver<",
    "mpsc::UnboundedReceiver<",
];

fn sources(folder: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        match name {
            "fixtures" | "target" | "tests" | "tests.rs" => {}
            _ if path.is_dir() => sources(&path, found),
            _ if name.ends_with(".rs") => found.push(path),
            _ => {}
        }
    }
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
}

fn declared(text: &str) -> Vec<(&str, String)> {
    let mut lines = text.lines();
    let mut types = Vec::new();
    while let Some(line) = lines.next() {
        let mut head = words(line).skip_while(|word| !["struct", "enum", "type"].contains(word));
        let (Some(_), Some(name)) = (head.next(), head.next()) else {
            continue;
        };
        let indent = line.len() - line.trim_start().len();
        let is_whole = line.ends_with(';') || line.ends_with('}');
        let rest = lines.clone();
        let rest =
            rest.take_while(|line| line.as_bytes().get(indent).is_none_or(|byte| *byte == b' '));
        let body: Vec<&str> = if is_whole { Vec::new() } else { rest.collect() };
        types.push((name, [line, &body.join("\n")].join("\n")));
    }
    types
}

fn types_with_a_reply(text: &str) -> BTreeSet<&str> {
    let types = declared(text);
    let mut replying = BTreeSet::new();
    loop {
        let known = replying.len();
        for (name, body) in &types {
            let in_another = words(body).any(|word| word != *name && replying.contains(word));
            let has_reply = in_another || body.contains(REPLY);
            if has_reply {
                replying.insert(*name);
            }
        }
        if replying.len() == known {
            return replying;
        }
    }
}

fn held(text: &str) -> &str {
    let mut depth = 1;
    let end = text.find(|c: char| {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            _ => {}
        }
        depth == 0
    });
    &text[..end.unwrap_or(text.len())]
}

fn is_tokios(text: &str, before: &str) -> bool {
    if before.ends_with("::") {
        return before.ends_with("tokio::sync::");
    }
    let mut uses = text.split("use tokio::sync::").skip(1);
    uses.any(|used| {
        let used = used.split(';').next().unwrap().trim_matches(['{', '}']);
        let mut names = used.split(',').map(str::trim);
        names.any(|name| ["mpsc", "mpsc::{self"].contains(&name))
    })
}

fn lost(text: &str) -> Vec<String> {
    let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap();
    let replying = types_with_a_reply(code);
    let ends = ENDS.iter().flat_map(|end| code.match_indices(end));
    ends.filter(|(at, _)| is_tokios(code, &code[..*at]))
        .map(|(at, end)| (end, held(&code[at + end.len()..])))
        .filter(|(_, word)| word.contains(REPLY) || words(word).any(|name| replying.contains(name)))
        .map(|(end, word)| format!("{end}{word}>"))
        .collect()
}

#[test]
fn no_reply_goes_through_a_channel_that_can_lose_it() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut found = Vec::new();
    for folder in ["crates", "bin"] {
        sources(&root.join(folder), &mut found);
    }
    let asked: Vec<String> = found
        .iter()
        .map(|path| (path.strip_prefix(&root).unwrap(), path))
        .filter(|(name, _)| *name != Path::new(ASKER_AND_ASKED_ARE_ONE_FUTURE))
        .flat_map(|(name, path)| {
            let lost = lost(&std::fs::read_to_string(path).unwrap());
            lost.into_iter()
                .map(move |end| format!("{}: {end}", name.display()))
        })
        .collect();
    assert!(
        asked.is_empty(),
        "an ask goes through `inbox::open`: {asked:#?}"
    );
}

#[test]
fn the_lint_finds_a_reply_however_deep_it_lies() {
    let text = "use tokio::sync::{mpsc, oneshot};\n\
                struct Take {\n    reply: oneshot::Sender<u64>,\n}\n\
                enum Event {\n    Take(Take),\n    Other,\n}\n\
                struct Plain(u64);\n\
                struct Changes {\n    inbox: mpsc::UnboundedSender<Event>,\n    \
                plain: mpsc::Sender<Plain>,\n}\n";
    assert_eq!(lost(text), ["mpsc::UnboundedSender<Event>"]);
    let theirs = text.replace(
        "use tokio::sync::{mpsc, oneshot}",
        "use futures::channel::mpsc",
    );
    assert!(lost(&theirs).is_empty());
}
