//! Each Set of a programs vote held, before the node signs it, to the code it expects to replace, over
//! which alone programs takes it: the candidate's commit descends from that code's (an ancestor only in
//! a rollback vote), whatever repository each names; one this network's forge doesn't hold leaves it to the vote.
use abi::section::source::{SECTION, Source};
use abi::{BlobId, ProgramId, Roles, role};
use host::Layer;
use noded::wire::Status;
use noded::{Client, Workspace};
use program_client::{Section, asks};
use serde_json::Value;

use crate::{Sentence as _, json as spoken};

pub async fn checked(
    workspace: &Workspace,
    client: &Client,
    voted: Option<&(String, Vec<u8>)>,
    rollback: bool,
) -> Result<(), String> {
    let Some(op) = programs_op(voted) else {
        return Ok(());
    };
    let status = client.status().await.sentence()?;
    let programs = spoken::of_role(workspace, client, &status, role::PROGRAMS).await?;
    let decoded = programs
        .decode_op(op)
        .map_err(|fault| format!("the vote's op does not read as a programs op: {fault}"))?;
    for candidate in sets(&decoded)? {
        held(workspace, client, &status, &candidate, rollback).await?;
    }
    Ok(())
}

async fn held(
    workspace: &Workspace,
    client: &Client,
    status: &Status,
    candidate: &Candidate,
    rollback: bool,
) -> Result<(), String> {
    let refused = |why: &str| format!("Set {} refused: {why}", candidate.program);
    let asked = [candidate.replaces, candidate.code].map(|code| (code, SECTION));
    let read = program_client::sections(client, &asked).await.sentence()?;
    let [live, stamped] = read.as_slice() else {
        return Err(refused(
            "the node does not say what the two codes were built from",
        ));
    };
    let live =
        built_from(live, "the code it expects under its name").map_err(|why| refused(&why))?;
    let stamped = built_from(stamped, "the candidate").map_err(|why| refused(&why))?;
    let stamped = stamped.ok_or_else(|| {
        refused(
            "candidate has no source commit; pack it from a committed checkout, which stamps one",
        )
    })?;
    let Some(live) = live else {
        return Ok(());
    };
    let key = workspace.identity().sentence()?;
    let ask = async |forge: &ProgramId, query: Value| {
        let interface = spoken::of_role(workspace, client, status, role::FORGE)
            .await
            .map_err(Unanswered::Unread)?;
        let request = interface
            .encode_query(&query)
            .map_err(|fault| Unanswered::Unread(fault.to_string()))?;
        let answer = spoken::asked(client, &key, status, forge, request, Layer::Preconfirmed)
            .await
            .map_err(Unanswered::Asked)?;
        spoken::reply(&interface, forge, &answer).map_err(Unanswered::Unread)
    };
    let set = Set {
        program: &candidate.program,
        live: &live,
        stamped: &stamped,
        rollback,
    };
    if let Lineage::LeftToTheVote(why) = lineage(&status.roles, &set, ask).await? {
        eprintln!(
            "Set {}: {why}, so its source lineage is left to the vote",
            candidate.program
        );
    }
    Ok(())
}

/// The commit a code says it was built from; none for one that says nothing.
fn built_from(read: &Section, which: &str) -> Result<Option<Source>, String> {
    match read {
        Section::Held(stamp) => match abi::decode(stamp) {
            Ok(source) => Ok(Some(source)),
            Err(refusal) => Err(refusal.sentence),
        },
        Section::NoSection => Ok(None),
        Section::NoBlob => Err(format!(
            "the node does not hold {which}; put it with `ducktape blob put <file> --kind program --wait`, then vote"
        )),
        Section::Failed(refusal) => Err(format!("{which} does not read: {refusal}")),
    }
}

struct Set<'a> {
    program: &'a str,
    live: &'a Source,
    stamped: &'a Source,
    rollback: bool,
}

#[derive(Debug, PartialEq)]
enum Lineage {
    Held,
    LeftToTheVote(String),
}

#[derive(Debug)]
enum Unanswered {
    Asked(node_client::Error),
    Unread(String),
}

impl Unanswered {
    fn reason(&self) -> Option<&str> {
        match self {
            Unanswered::Asked(node_client::Error::Refused(refusal)) => Some(&refusal.reason),
            _ => None,
        }
    }
}

impl std::fmt::Display for Unanswered {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unanswered::Asked(failed) => failed.fmt(out),
            Unanswered::Unread(why) => out.write_str(why),
        }
    }
}

fn compare(repo: &str, from: &str, into: &str) -> Value {
    asks::forge::compare(repo, from, into)
}

async fn repository_holding<'a>(
    commit: &str,
    set: &Set<'a>,
    ask: impl AsyncFn(Value) -> Result<Value, Unanswered>,
) -> Result<Option<&'a str>, Unanswered> {
    let mut named = vec![set.live.repo.as_str(), set.stamped.repo.as_str()];
    named.dedup();
    for repo in named {
        match ask(compare(repo, commit, commit)).await {
            Ok(_) => return Ok(Some(repo)),
            Err(failed) => match failed.reason() {
                Some(abi::reason::NOT_FOUND | abi::reason::INVALID_INPUT) => {}
                _ => return Err(failed),
            },
        }
    }
    Ok(None)
}

async fn lineage(
    roles: &Roles,
    set: &Set<'_>,
    ask: impl AsyncFn(&ProgramId, Value) -> Result<Value, Unanswered>,
) -> Result<Lineage, String> {
    let Some(forge) = roles.get(role::FORGE) else {
        return Ok(Lineage::LeftToTheVote(format!(
            "this network binds no program to the {} role",
            role::FORGE
        )));
    };
    let refused = |why: String| format!("Set {} refused: {why}", set.program);
    let (live, stamped) = (&set.live.commit, &set.stamped.commit);
    let holding = repository_holding(live, set, async |query| ask(forge, query).await)
        .await
        .map_err(|failed| {
            refused(format!(
                "forge does not say whether it holds the live commit {live}: {failed}"
            ))
        })?;
    let Some(repo) = holding else {
        return Ok(Lineage::LeftToTheVote(format!(
            "this network's forge does not hold {live} of {}, which the live code was built from",
            set.live.repo
        )));
    };
    let compared = match ask(forge, compare(repo, live, stamped)).await {
        Ok(compared) => compared,
        Err(failed) if failed.reason() == Some(abi::reason::NOT_FOUND) => {
            return Err(refused(format!(
                "this network's forge holds the live commit {live} but not the candidate's {stamped}, so it cannot tell whether one descends from the other; push {stamped} to a repository here, then vote again"
            )));
        }
        Err(failed) => {
            return Err(refused(format!("forge does not compare the two: {failed}")));
        }
    };
    let comparison = &compared["compare"]["comparison"];
    let text = |field: &str| comparison[field].as_str().map(str::to_owned);
    let (Some(from), Some(into)) = (text("from"), text("into")) else {
        return Err(refused(format!("forge answered Compare as {compared}")));
    };
    let base = text("base");
    verdict(set.program, &from, &into, base.as_deref(), set.rollback)?;
    Ok(Lineage::Held)
}

/// New code for a name that runs other code when it lands.
#[derive(Clone, Debug, PartialEq)]
struct Candidate {
    program: String,
    code: BlobId,
    replaces: BlobId,
}

fn programs_op(voted: Option<&(String, Vec<u8>)>) -> Option<&[u8]> {
    match voted {
        Some((voted, op)) if voted == role::PROGRAMS => Some(op),
        _ => None,
    }
}

/// Every `change` an op holds beside the code it expects under its name, whichever op of the role it is
/// and however many it makes.
fn changes<'a>(op: &'a Value, expected: Option<&'a Value>) -> Vec<(&'a Value, Option<&'a Value>)> {
    match op {
        Value::Object(fields) => {
            let expected = fields.get("expected").or(expected);
            let each = fields.iter().map(|(name, value)| match name.as_str() {
                "change" => vec![(value, expected)],
                _ => changes(value, expected),
            });
            each.flatten().collect()
        }
        Value::Array(items) => {
            let each = items.iter().map(|item| changes(item, expected));
            each.flatten().collect()
        }
        _ => Vec::new(),
    }
}

fn sets(op: &Value) -> Result<Vec<Candidate>, String> {
    let sets = changes(op, None).into_iter().map(set);
    sets.filter_map(Result::transpose).collect()
}

fn set((change, expected): (&Value, Option<&Value>)) -> Result<Option<Candidate>, String> {
    let entry = match (change.get("set"), change.get("publish")) {
        (Some(entry), _) => entry,
        (_, Some(publish)) => &publish["entry"],
        _ => return Ok(None),
    };
    let Some(program) = entry["program"].as_str() else {
        return Err(format!("the programs op names no program: {change}"));
    };
    let id = |code: &Value| {
        crate::blob_of(code).ok_or_else(|| format!("Set {program} refused: {code} is no blob id"))
    };
    let replaces = match expected {
        None => {
            return Err(format!(
                "Set {program} refused: the op does not say which code it expects under that name"
            ));
        }
        Some(Value::Null) => return Ok(None),
        Some(expected) => id(expected)?,
    };
    let code = id(&entry["code"])?;
    let replaced = Candidate {
        program: program.to_owned(),
        code,
        replaces,
    };
    Ok((code != replaces).then_some(replaced))
}

fn verdict(
    program: &str,
    from: &str,
    into: &str,
    base: Option<&str>,
    rollback: bool,
) -> Result<(), String> {
    let descends = base == Some(from);
    if descends {
        return Ok(());
    }
    let ancestor = base == Some(into);
    match (rollback, ancestor) {
        (true, true) => Ok(()),
        (true, false) => Err(format!(
            "Set {program} refused: rollback candidate {into} is no ancestor of the live {from}; a rollback goes to a commit {from} was built on"
        )),
        (false, true) => Err(format!(
            "Set {program} refused: candidate {into} does not descend from the live {from}, which was built on it; to go back to it, vote with --rollback"
        )),
        (false, false) => Err(format!(
            "Set {program} refused: candidate {into} does not descend from the live {from}; merge {from} into its branch, build that and vote it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use abi::section::source::Source;
    use abi::{BlobId, ProgramId, Refusal, Roles, reason, role};
    use clap::Parser as _;
    use program_client::Section;
    use serde_json::{Value, json};

    use super::{
        Candidate, Lineage, Set, Unanswered, built_from, lineage, programs_op, sets, verdict,
    };
    use crate::{Cli, Verb};

    fn code(byte: u8) -> Value {
        json!({"sha256": hex::encode([byte; 32])})
    }

    fn entry(program: &str, byte: u8) -> Value {
        json!({"program": program, "code": code(byte), "params": ""})
    }

    fn candidate(program: &str, byte: u8, replaces: u8) -> Candidate {
        Candidate {
            program: program.into(),
            code: BlobId::Sha256([byte; 32]),
            replaces: BlobId::Sha256([replaces; 32]),
        }
    }

    #[test]
    fn every_programs_set_or_publish_voted_is_held_to_the_code_it_expects_to_replace() {
        let set = json!({"set": entry("chat", 7)});
        let publish = json!({"publish": {"entry": entry("chat", 7), "roles": []}});
        for change in [&set, &publish] {
            let scheduled = json!({"height": 9, "change": change});
            for op in [
                json!({"schedule_over": {"scheduled": scheduled, "expected": code(1)}}),
                json!({"schedule_after": {"scheduled": scheduled, "expected": code(1), "after": ["pages"]}}),
                json!({"schedule_over_in": {"blocks": 60, "change": change, "expected": code(1)}}),
            ] {
                assert_eq!(sets(&op).unwrap(), [candidate("chat", 7, 1)], "{op}");
            }
        }
        let programs = ("programs".to_owned(), vec![1]);
        assert_eq!(programs_op(Some(&programs)), Some(&[1][..]));
        assert_eq!(programs_op(Some(&("halo".to_owned(), vec![1]))), None);
        assert_eq!(programs_op(None), None);
    }

    fn several(op: &str, steps: &[(Value, Value)]) -> Value {
        let each = steps.iter();
        let changes: Vec<_> = each
            .map(|(change, expected)| json!({"change": change, "expected": expected, "after": ["chat"]}))
            .collect();
        json!({op: {"blocks": 60, "changes": changes}})
    }

    #[test]
    fn each_of_several_changes_is_held_to_the_code_of_its_own() {
        for op in ["schedule", "schedule_together"] {
            let op = several(
                op,
                &[
                    (json!({"set": entry("chat", 7)}), code(1)),
                    (json!({"remove": "arcade"}), code(2)),
                    (
                        json!({"publish": {"entry": entry("pages", 8), "roles": []}}),
                        code(3),
                    ),
                    (json!({"set": entry("tally", 9)}), Value::Null),
                ],
            );
            let held = [candidate("chat", 7, 1), candidate("pages", 8, 3)];
            assert_eq!(sets(&op).unwrap(), held, "{op}");
        }
    }

    #[test]
    fn a_set_over_a_program_that_a_rename_brings_there_is_held_to_that_programs_code() {
        let op = several(
            "schedule",
            &[
                (json!({"rename": {"from": "chat", "to": "talk"}}), code(1)),
                (json!({"set": entry("talk", 7)}), code(1)),
            ],
        );
        assert_eq!(sets(&op).unwrap(), [candidate("talk", 7, 1)]);
    }

    #[test]
    fn a_change_that_brings_no_other_code_to_a_program_is_held_to_nothing() {
        let set = |change: Value, expected: Value| json!({"schedule_over_in": {"blocks": 60, "change": change, "expected": expected}});
        for op in [
            json!({"cancel": {"program": "chat"}}),
            set(json!({"remove": "chat"}), code(1)),
            set(json!({"set": entry("chat", 1)}), code(1)),
            set(json!({"set": entry("chat", 7)}), Value::Null),
        ] {
            assert!(sets(&op).unwrap().is_empty(), "{op}");
        }
    }

    #[test]
    fn a_set_that_does_not_say_what_it_replaces_is_refused() {
        let change = json!({"set": entry("chat", 7)});
        let silent = json!({"schedule": {"height": 9, "change": change}});
        let refused = sets(&silent).unwrap_err();
        assert!(refused.contains("which code it expects"), "{refused}");
        for (change, expected) in [
            (json!({"set": {}}), code(1)),
            (json!({"set": {"program": "chat"}}), code(1)),
            (change, json!("chat")),
        ] {
            let op = json!({"schedule_over_in": {"change": change, "expected": expected}});
            assert!(sets(&op).is_err(), "{op}");
        }
    }

    #[test]
    fn a_code_that_says_no_commit_has_none_and_one_that_is_not_there_or_does_not_read_refuses() {
        let source = Source {
            repo: "programs".into(),
            commit: "a1".into(),
        };
        let stamp = Section::Held(abi::encode(&source));
        assert_eq!(built_from(&stamp, "it"), Ok(Some(source)));
        assert_eq!(built_from(&Section::NoSection, "it"), Ok(None));
        let absent = built_from(&Section::NoBlob, "the candidate").unwrap_err();
        assert!(absent.contains("does not hold the candidate"), "{absent}");
        let broken = Refusal::new(reason::INVALID_INPUT, "it is no module");
        let unread = built_from(&Section::Failed(broken), "the candidate").unwrap_err();
        assert!(unread.contains("it is no module"), "{unread}");
        assert!(built_from(&Section::Held(vec![0xff]), "it").is_err());
    }

    fn held_to(
        roles: &Roles,
        candidate_repo: &str,
        forge: impl Fn(&Value) -> Result<Value, Unanswered>,
    ) -> (Result<Lineage, String>, Vec<ProgramId>) {
        let source = |repo: &str, commit: &str| Source {
            repo: repo.into(),
            commit: commit.into(),
        };
        let (live, stamped) = (source("programs", "a1"), source(candidate_repo, "b2"));
        let set = Set {
            program: "chat",
            live: &live,
            stamped: &stamped,
            rollback: false,
        };
        let asked = RefCell::new(Vec::new());
        let ask = async |program: &ProgramId, query: Value| {
            asked.borrow_mut().push(program.clone());
            forge(&query)
        };
        let found = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(lineage(roles, &set, ask));
        (found, asked.into_inner())
    }

    fn holding(
        repos: &[&str],
        commits: &[&str],
        base: &str,
    ) -> impl Fn(&Value) -> Result<Value, Unanswered> {
        move |query| {
            let compare = &query["compare"];
            let (from, into) = (&compare["from"]["oid"], &compare["into"]["oid"]);
            if !repos.iter().any(|held| compare["repo"] == *held) {
                return Err(refuses(reason::NOT_FOUND, "no such repository"));
            }
            for asked in [from, into] {
                if !commits.iter().any(|held| asked == held) {
                    let sentence = format!("object {asked} is not held");
                    return Err(refuses(reason::NOT_FOUND, &sentence));
                }
            }
            let base = match from == into {
                true => from.clone(),
                false => json!(base),
            };
            Ok(json!({"compare": {"comparison": {"from": from, "into": into, "base": base}}}))
        }
    }

    fn refuses(reason: &str, sentence: &str) -> Unanswered {
        Unanswered::Asked(node_client::Error::Refused(Refusal::new(reason, sentence)))
    }

    #[test]
    fn the_program_in_the_forge_role_tells_the_lineage_whatever_its_name() {
        for name in ["forge", "ducktape-industries/forge", "someone/git"] {
            let roles = Roles::from_iter([(role::FORGE, name)]);
            let continues = holding(&["programs"], &["a1", "b2"], "a1");
            let (held, asked) = held_to(&roles, "programs", continues);
            assert_eq!(held, Ok(Lineage::Held));
            assert_eq!(asked, [name, name]);
            let diverges = holding(&["programs"], &["a1", "b2"], "c3");
            let (divergent, _) = held_to(&roles, "programs", diverges);
            assert!(divergent.unwrap_err().contains("does not descend"));
        }
    }

    #[test]
    fn a_network_that_binds_no_forge_leaves_the_lineage_to_the_vote_and_asks_no_program() {
        let named = Roles::from_iter([("chat", "ducktape-industries/forge")]);
        for roles in [Roles::default(), named] {
            let (left, asked) = held_to(&roles, "programs", |_| {
                panic!("no program fills the forge role")
            });
            let Ok(Lineage::LeftToTheVote(why)) = left else {
                panic!("{left:?}");
            };
            assert!(why.contains("forge role"), "{why}");
            assert!(asked.is_empty());
        }
    }

    #[test]
    fn code_from_a_repository_of_another_name_is_judged_by_its_commits_alone() {
        let roles = Roles::from_iter([(role::FORGE, "forge")]);
        for repos in [vec!["programs"], vec!["studio"], vec!["programs", "studio"]] {
            let continues = holding(&repos, &["a1", "b2"], "a1");
            let (held, _) = held_to(&roles, "studio", continues);
            assert_eq!(held, Ok(Lineage::Held), "{repos:?}");
            let diverges = holding(&repos, &["a1", "b2"], "c3");
            let (divergent, _) = held_to(&roles, "studio", diverges);
            let refused = divergent.unwrap_err();
            assert!(refused.contains("merge a1 into its branch"), "{refused}");
        }
    }

    #[test]
    fn a_live_commit_this_forge_does_not_hold_is_left_to_the_vote_whatever_is_named_like_it() {
        let roles = Roles::from_iter([(role::FORGE, "forge")]);
        for repos in [
            vec![],
            vec!["programs"],
            vec!["studio"],
            vec!["programs", "studio"],
        ] {
            for candidate in ["programs", "studio"] {
                let (left, _) = held_to(&roles, candidate, holding(&repos, &["b2"], "b2"));
                let Ok(Lineage::LeftToTheVote(why)) = left else {
                    panic!("{candidate} on {repos:?}: {left:?}");
                };
                assert!(why.contains("a1 of programs"), "{why}");
            }
        }
        let (left, _) = held_to(&roles, "studio", |_| {
            Err(refuses(reason::INVALID_INPUT, "an id of another hash"))
        });
        assert!(matches!(left, Ok(Lineage::LeftToTheVote(_))), "{left:?}");
    }

    #[test]
    fn a_candidate_this_forge_does_not_hold_is_refused_beside_a_live_commit_it_holds() {
        let roles = Roles::from_iter([(role::FORGE, "forge")]);
        for candidate in ["programs", "studio"] {
            let (unpushed, _) = held_to(&roles, candidate, holding(&["programs"], &["a1"], "a1"));
            let refused = unpushed.unwrap_err();
            assert!(
                refused.contains("push b2 to a repository here"),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_forge_that_does_not_answer_leaves_nothing_to_the_vote() {
        let roles = Roles::from_iter([(role::FORGE, "forge")]);
        let (behind, _) = held_to(&roles, "studio", |_| Err(refuses(reason::STALE, "behind")));
        assert!(behind.unwrap_err().contains("behind"));
    }

    #[test]
    fn a_set_passes_a_descendant_and_an_ancestor_only_as_an_explicit_rollback() {
        let (live, older, newer, other) = ("a1", "o1", "n1", "x1");
        assert!(verdict("chat", live, newer, Some(live), false).is_ok());
        assert!(verdict("chat", live, live, Some(live), false).is_ok());
        let regression = verdict("chat", live, older, Some(older), false).unwrap_err();
        assert!(regression.contains("vote with --rollback"), "{regression}");
        assert!(verdict("chat", live, older, Some(older), true).is_ok());
        for rollback in [false, true] {
            assert!(verdict("chat", live, other, Some("b1"), rollback).is_err());
            assert!(verdict("chat", live, other, None, rollback).is_err());
        }
    }

    #[test]
    fn rollback_is_a_flag_of_a_programs_vote() {
        let rollback = |args: &[&str]| {
            let Verb::Vote(verb) = Cli::try_parse_from(args).unwrap().verb else {
                panic!("not a vote");
            };
            verb.rollback()
        };
        let code = format!("sha256:{}", "11".repeat(32));
        let schedule_over = |flag: Option<&str>| {
            let mut args = vec![
                "ducktape",
                "vote",
                "programs",
                "schedule-over",
                "--program",
                "chat",
                "--code",
                &code,
                "--expected",
                "none",
                "--at",
                "9",
                "--params",
                "",
            ];
            args.extend(flag);
            rollback(&args)
        };
        assert!(rollback(&[
            "ducktape",
            "vote",
            "role",
            "programs",
            "op.bin",
            "--rollback"
        ]));
        assert!(!rollback(&[
            "ducktape", "vote", "role", "programs", "op.bin"
        ]));
        assert!(schedule_over(Some("--rollback")));
        assert!(!schedule_over(None));
        assert!(!rollback(&["ducktape", "vote", "open"]));
    }
}
