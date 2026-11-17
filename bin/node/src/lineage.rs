//! A programs vote's Set held, before the node signs it, to the source live under its name: the
//! candidate's stamp descends from live Sources (an ancestor only in a rollback vote); unstamped
//! live code takes any stamp, and a repository this network's forge doesn't hold is the vote's.
use abi::role;
use host::Layer;
use noded::{Client, Workspace};
use programs_sdk::source::{SECTION, Source};
use serde_json::json;
use valset_contract::Motion;

use crate::{Sentence as _, json as spoken};

const FORGE: &str = "forge";

pub async fn checked(
    workspace: &Workspace,
    client: &Client,
    motion: &Motion,
    rollback: bool,
) -> Result<(), String> {
    let Some(candidate) = set(motion)? else {
        return Ok(());
    };
    let status = client.status().await.sentence()?;
    let key = workspace.identity().sentence()?;
    let programs_role = status
        .roles
        .bound(role::PROGRAMS)
        .map_err(|refusal| refusal.sentence)?
        .clone();
    let sources = abi::encode(&programs_contract::Query::Sources);
    let asked = spoken::ask(
        client,
        &key,
        &status,
        &programs_role,
        sources,
        Layer::Preconfirmed,
    )
    .await?;
    let programs_contract::Reply::Sources {
        programs: running, ..
    } = abi::decode(&asked).map_err(|refusal| refusal.sentence)?
    else {
        return Err("programs answered Sources with another reply".to_owned());
    };
    let Some(live) = running
        .into_iter()
        .find(|live| live.program == candidate.program)
    else {
        return Ok(());
    };
    if live.code == candidate.code {
        return Ok(());
    }
    let refused = |why: &str| format!("Set {} refused: {why}", candidate.program);
    let live_source = live_source(&candidate.program, live.source)?;
    let framed = client
        .blob(candidate.code)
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
    let forge = spoken::interface(workspace, client, FORGE).await?;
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

fn live_source(
    program: &str,
    provenance: programs_contract::Provenance,
) -> Result<Option<Source>, String> {
    match provenance {
        programs_contract::Provenance::Commit(source) => Ok(Some(source)),
        programs_contract::Provenance::Unstamped => Ok(None),
        programs_contract::Provenance::Unread(why) => Err(format!(
            "Set {program} refused: live Sources does not read its code: {why}"
        )),
    }
}

fn set(motion: &Motion) -> Result<Option<programs_contract::Entry>, String> {
    let Motion::Role { role: voted, op } = motion else {
        return Ok(None);
    };
    if voted != role::PROGRAMS {
        return Ok(None);
    }
    let change =
        match abi::decode::<programs_contract::Op>(op).map_err(|refusal| refusal.sentence)? {
            programs_contract::Op::ScheduleOver { scheduled, .. } => scheduled.change,
            programs_contract::Op::ScheduleOverIn { change, .. } => change,
            _ => return Ok(None),
        };
    Ok(match change {
        programs_contract::Change::Set(entry)
        | programs_contract::Change::Publish { entry, .. } => Some(entry),
        _ => None,
    })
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
    use abi::BlobId;
    use clap::Parser as _;
    use valset_contract::Motion;

    use programs_sdk::source::Source;

    use super::{forge_holds, live_source, set, verdict};
    use crate::{Cli, Verb};

    fn entry() -> programs_contract::Entry {
        programs_contract::Entry {
            program: "chat".into(),
            code: BlobId::Sha256([7; 32]),
            params: Vec::new(),
        }
    }

    fn voted(role: &str, op: &programs_contract::Op) -> Motion {
        Motion::Role {
            role: role.into(),
            op: abi::encode(op),
        }
    }

    #[test]
    fn only_a_programs_set_or_publish_voted_through_the_programs_role_is_held_to_live_sources() {
        let over = programs_contract::Op::ScheduleOver {
            scheduled: programs_contract::Scheduled {
                height: 9,
                change: programs_contract::Change::Set(entry()),
            },
            expected: None,
        };
        let over_in = programs_contract::Op::ScheduleOverIn {
            blocks: 60,
            change: programs_contract::Change::Set(entry()),
            expected: None,
        };
        assert_eq!(set(&voted("programs", &over)).unwrap(), Some(entry()));
        assert_eq!(set(&voted("programs", &over_in)).unwrap(), Some(entry()));
        let publish = programs_contract::Op::ScheduleOverIn {
            blocks: 60,
            change: programs_contract::Change::Publish {
                entry: entry(),
                roles: Vec::new(),
            },
            expected: None,
        };
        assert_eq!(set(&voted("programs", &publish)).unwrap(), Some(entry()));
        assert_eq!(set(&voted("halo", &over)).unwrap(), None);
        assert_eq!(set(&Motion::Door { open: true }).unwrap(), None);
        let unreadable = Motion::Role {
            role: "programs".into(),
            op: vec![0xff],
        };
        assert!(set(&unreadable).is_err());
    }

    #[test]
    fn unstamped_live_code_has_no_source_to_hold_a_candidate_to_and_unread_code_refuses() {
        let stamped = Source {
            repo: "programs".into(),
            commit: "a1".into(),
        };
        let commit = programs_contract::Provenance::Commit(stamped.clone());
        assert_eq!(live_source("chat", commit), Ok(Some(stamped)));
        assert_eq!(
            live_source("arcade", programs_contract::Provenance::Unstamped),
            Ok(None)
        );
        let unread = programs_contract::Provenance::Unread("its blob is not held here".into());
        let refused = live_source("chat", unread).unwrap_err();
        assert!(refused.contains("its blob is not held here"), "{refused}");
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
