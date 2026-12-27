//! A programs vote's Set held, before the node signs it, to the source live under its name: the
//! candidate's commit descends from live Sources (an ancestor only in a rollback vote), whatever
//! repository each names; a live commit this network's forge doesn't hold leaves it to the vote.
use abi::section::source::{SECTION, Source};
use abi::{ProgramId, Roles, role};
use host::Layer;
use noded::{Client, Workspace};
use program_client::Section;
use serde_json::{Value, json};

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
    let key = workspace.identity().sentence()?;
    let programs_role = status
        .roles
        .bound(role::PROGRAMS)
        .map_err(|refusal| refusal.sentence)?
        .clone();
    let programs = spoken::of_role(workspace, client, &status, role::PROGRAMS).await?;
    let decoded = programs
        .decode_op(op)
        .map_err(|fault| format!("the vote's op does not read as a programs op: {fault}"))?;
    let Some(candidate) = set(&decoded)? else {
        return Ok(());
    };
    let sources = programs.encode_query(&json!("sources")).sentence()?;
    let asked = spoken::ask(
        client,
        &key,
        &status,
        &programs_role,
        sources,
        Layer::Preconfirmed,
    )
    .await?;
    let answered = spoken::reply(&programs, &programs_role, &asked)?;
    let Some(running) = answered["sources"]["programs"].as_array() else {
        return Err(format!("programs answered Sources as {answered}"));
    };
    let Some(live) = running
        .iter()
        .find(|live| live["program"].as_str() == Some(candidate.program.as_str()))
    else {
        return Ok(());
    };
    if live["code"] == candidate.code {
        return Ok(());
    }
    let refused = |why: &str| format!("Set {} refused: {why}", candidate.program);
    let live_source = live_source(&candidate.program, &live["source"])?;
    let code = crate::blob_of(&candidate.code)
        .ok_or_else(|| refused(&format!("its code {} is no blob id", candidate.code)))?;
    let stamp = match program_client::section(client, &code, SECTION)
        .await
        .sentence()?
    {
        Section::Held(stamp) => stamp,
        Section::NoBlob => {
            return Err(refused(
                "the node holds no candidate code; put it with `ducktape blob put <file> --kind program --wait`, then vote",
            ));
        }
        Section::NoSection => {
            return Err(refused(
                "candidate has no source commit; pack it from a committed checkout, which stamps one",
            ));
        }
        Section::Failed(refusal) => {
            return Err(refused(&format!(
                "the candidate code does not read: {refusal}"
            )));
        }
    };
    let stamped: Source = abi::decode(&stamp).map_err(|refusal| refused(&refusal.sentence))?;
    let Some(live_source) = live_source else {
        return Ok(());
    };
    let ask = async |forge: &ProgramId, query: Value| {
        let interface = spoken::of_role(workspace, client, &status, role::FORGE)
            .await
            .map_err(Unanswered::Unread)?;
        let request = interface
            .encode_query(&query)
            .map_err(|fault| Unanswered::Unread(fault.to_string()))?;
        let answer = spoken::asked(client, &key, &status, forge, request, Layer::Preconfirmed)
            .await
            .map_err(Unanswered::Asked)?;
        spoken::reply(&interface, forge, &answer).map_err(Unanswered::Unread)
    };
    let set = Set {
        program: &candidate.program,
        live: &live_source,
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
    json!({"compare": {"repo": repo, "from": {"oid": from}, "into": {"oid": into}}})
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

#[derive(Debug, PartialEq)]
struct Candidate {
    program: String,
    code: Value,
}

fn programs_op(voted: Option<&(String, Vec<u8>)>) -> Option<&[u8]> {
    match voted {
        Some((voted, op)) if voted == role::PROGRAMS => Some(op),
        _ => None,
    }
}

fn live_source(program: &str, provenance: &Value) -> Result<Option<Source>, String> {
    if provenance == "unstamped" {
        return Ok(None);
    }
    if let Some(why) = provenance.get("unread") {
        return Err(format!(
            "Set {program} refused: live Sources does not read its code: {why}"
        ));
    }
    let source = &provenance["commit"];
    match (source["repo"].as_str(), source["commit"].as_str()) {
        (Some(repo), Some(commit)) => Ok(Some(Source {
            repo: repo.to_owned(),
            commit: commit.to_owned(),
        })),
        _ => Err(format!(
            "Set {program} refused: live Sources reads its code as {provenance}"
        )),
    }
}

fn set(op: &Value) -> Result<Option<Candidate>, String> {
    let change = match (op.get("schedule_over"), op.get("schedule_over_in")) {
        (Some(over), _) => &over["scheduled"]["change"],
        (_, Some(over_in)) => &over_in["change"],
        _ => return Ok(None),
    };
    let entry = match (change.get("set"), change.get("publish")) {
        (Some(entry), _) => entry,
        (_, Some(publish)) => &publish["entry"],
        _ => return Ok(None),
    };
    let Some(program) = entry["program"].as_str() else {
        return Err(format!("the programs op names no program: {op}"));
    };
    Ok(Some(Candidate {
        program: program.to_owned(),
        code: entry["code"].clone(),
    }))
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
            "Set {program} refused: rollback candidate {into} is no ancestor of live Sources {from}; a rollback goes to a commit {from} was built on"
        )),
        (false, true) => Err(format!(
            "Set {program} refused: candidate {into} does not descend from live Sources {from}, which was built on it; to go back to it, vote with --rollback"
        )),
        (false, false) => Err(format!(
            "Set {program} refused: candidate {into} does not descend from live Sources {from}; merge {from} into its branch, build that and vote it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use abi::section::source::Source;
    use abi::{ProgramId, Refusal, Roles, reason, role};
    use clap::Parser as _;
    use serde_json::{Value, json};

    use super::{
        Candidate, Lineage, Set, Unanswered, lineage, live_source, programs_op, set, verdict,
    };
    use crate::{Cli, Verb};

    fn entry() -> serde_json::Value {
        json!({"program": "chat", "code": {"sha256": "07".repeat(32)}, "params": ""})
    }

    fn candidate() -> Candidate {
        Candidate {
            program: "chat".into(),
            code: json!({"sha256": "07".repeat(32)}),
        }
    }

    #[test]
    fn only_a_programs_set_or_publish_voted_through_the_programs_role_is_held_to_live_sources() {
        let over = json!({"schedule_over": {
            "scheduled": {"height": 9, "change": {"set": entry()}},
            "expected": null,
        }});
        let over_in = json!({"schedule_over_in": {
            "blocks": 60, "change": {"set": entry()}, "expected": null,
        }});
        let publish = json!({"schedule_over_in": {
            "blocks": 60, "change": {"publish": {"entry": entry(), "roles": []}}, "expected": null,
        }});
        assert_eq!(set(&over).unwrap(), Some(candidate()));
        assert_eq!(set(&over_in).unwrap(), Some(candidate()));
        assert_eq!(set(&publish).unwrap(), Some(candidate()));
        assert_eq!(set(&json!({"cancel": {"program": "chat"}})).unwrap(), None);
        let remove = json!({"schedule_over_in": {"blocks": 60, "change": {"remove": "chat"}, "expected": null}});
        assert_eq!(set(&remove).unwrap(), None);
        assert!(set(&json!({"schedule_over_in": {"change": {"set": {}}}})).is_err());
        let programs = ("programs".to_owned(), vec![1]);
        assert_eq!(programs_op(Some(&programs)), Some(&[1][..]));
        assert_eq!(programs_op(Some(&("halo".to_owned(), vec![1]))), None);
        assert_eq!(programs_op(None), None);
    }

    #[test]
    fn unstamped_live_code_has_no_source_to_hold_a_candidate_to_and_unread_code_refuses() {
        let stamped = Source {
            repo: "programs".into(),
            commit: "a1".into(),
        };
        let commit = json!({"commit": {"repo": "programs", "commit": "a1"}});
        assert_eq!(live_source("chat", &commit), Ok(Some(stamped)));
        assert_eq!(live_source("arcade", &json!("unstamped")), Ok(None));
        let unread = json!({"unread": "its blob is not held here"});
        let refused = live_source("chat", &unread).unwrap_err();
        assert!(refused.contains("its blob is not held here"), "{refused}");
        assert!(live_source("chat", &json!({"commit": {}})).is_err());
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
