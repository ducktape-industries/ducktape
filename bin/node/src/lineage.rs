//! A programs vote's Set held, before the node signs it, to the source live under its name: the
//! candidate's stamp descends from live Sources (an ancestor only in a rollback vote); unstamped
//! live code takes any stamp, and a repository this network's forge doesn't hold is the vote's.
use abi::role;
use host::Layer;
use noded::{Client, Workspace};
use programs_sdk::source::{SECTION, Source};
use serde_json::{Value, json};

use crate::{Sentence as _, json as spoken};

const FORGE: &str = forge_contract::PROGRAM;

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
    let framed = client
        .blob(code)
        .await
        .sentence()?
        .ok_or_else(|| refused("the node holds no candidate code"))?;
    let (_, module) = blob::parse(&framed)
        .ok_or_else(|| refused("the candidate code does not read as a blob"))?;
    let stamp = spoken::section(module, SECTION)
        .sentence()?
        .ok_or_else(|| refused("candidate has no source commit"))?;
    let stamped: Source = abi::decode(stamp).map_err(|refusal| refused(&refusal.sentence))?;
    let Some(live_source) = live_source else {
        return Ok(());
    };
    if stamped.repo != live_source.repo {
        return Err(refused(&format!(
            "candidate repository {} differs from live Sources {}",
            stamped.repo, live_source.repo
        )));
    }
    let forge = spoken::followed(workspace, client, || Ok(key.clone()), FORGE).await?;
    let repository = forge
        .encode_query(&json!({"repo": {"repo": live_source.repo}}))
        .sentence()?;
    let asked_repository = spoken::asked(
        client,
        &key,
        &status,
        FORGE,
        repository,
        Layer::Preconfirmed,
    )
    .await;
    if !forge_holds(&candidate.program, asked_repository)? {
        eprintln!(
            "Set {}: this network's forge holds no repository {}, so its source lineage is left to the vote",
            candidate.program, live_source.repo
        );
        return Ok(());
    }
    let request = forge
        .encode_query(&json!({"compare": {
            "repo": live_source.repo,
            "from": {"oid": live_source.commit},
            "into": {"oid": stamped.commit},
        }}))
        .sentence()?;
    let answer = spoken::ask(client, &key, &status, FORGE, request, Layer::Preconfirmed).await?;
    let compared = spoken::reply(&forge, FORGE, &answer)?;
    let comparison = &compared["compare"]["comparison"];
    let text = |field: &str| comparison[field].as_str().map(str::to_owned);
    let (Some(from), Some(into)) = (text("from"), text("into")) else {
        return Err(refused(&format!("forge answered Compare as {compared}")));
    };
    verdict(
        &candidate.program,
        &from,
        &into,
        text("base").as_deref(),
        rollback,
    )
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

fn forge_holds(program: &str, asked: node_client::Result<Vec<u8>>) -> Result<bool, String> {
    match asked {
        Ok(_) => Ok(true),
        Err(node_client::Error::Refused(refusal)) if refusal.reason == abi::reason::NOT_FOUND => {
            Ok(false)
        }
        Err(failed) => Err(format!(
            "Set {program} refused: forge does not say whether it holds the source: {failed}"
        )),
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
            "Set {program} refused: rollback candidate {into} is no ancestor of live Sources {from}"
        )),
        (false, _) => Err(format!(
            "Set {program} refused: candidate {into} does not descend from live Sources {from}; a rollback to an ancestor is voted with --rollback"
        )),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;
    use programs_sdk::source::Source;
    use serde_json::json;

    use super::{Candidate, forge_holds, live_source, programs_op, set, verdict};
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

    #[test]
    fn source_in_a_repository_this_forge_does_not_hold_is_left_to_the_vote() {
        assert_eq!(forge_holds("chat", Ok(Vec::new())), Ok(true));
        let unheld = abi::Refusal::new(abi::reason::NOT_FOUND, "no repository named programs");
        assert_eq!(
            forge_holds("chat", Err(node_client::Error::Refused(unheld))),
            Ok(false)
        );
        let other = abi::Refusal::new(abi::reason::STALE, "behind");
        let refused = forge_holds("chat", Err(node_client::Error::Refused(other))).unwrap_err();
        assert!(refused.contains("behind"), "{refused}");
    }

    #[test]
    fn a_set_passes_a_descendant_and_an_ancestor_only_as_an_explicit_rollback() {
        let (live, older, newer, other) = ("a1", "o1", "n1", "x1");
        assert!(verdict("chat", live, newer, Some(live), false).is_ok());
        assert!(verdict("chat", live, live, Some(live), false).is_ok());
        let regression = verdict("chat", live, older, Some(older), false).unwrap_err();
        assert!(regression.contains("does not descend"), "{regression}");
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
