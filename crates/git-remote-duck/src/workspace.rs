// Acting on a network from a command a workspace runs: the halo puts a `ducktape` of its own first
// on the command's PATH, which sends an op or puts a file as the account the command works for, so
// a push signs through it and the command holds no key. That `ducktape` acts on the one network the
// halo names to the command, so git acts through it for a link of that network alone.

use std::path::Path;
use std::process::Command;

use abi::{Refusal, reason};
use ducklink::ChainId;
use serde_json::Value;

use crate::Failure;

const ENV: &str = "DUCKTAPE_WORKSPACE";
const NETWORK: &str = "DUCKTAPE_NETWORK";
const DUCKTAPE: &str = "ducktape";

/// Whether git acts on `chain` through the workspace command it runs in; refused where that command
/// acts on another network.
pub(crate) fn acts_on(chain: &ChainId) -> Result<bool, String> {
    if std::env::var_os(ENV).is_none() {
        return Ok(false);
    }
    let network = std::env::var(NETWORK).ok();
    works_on(network.as_deref(), chain).map(|()| true)
}

fn works_on(network: Option<&str>, chain: &ChainId) -> Result<(), String> {
    let asked = chain.authority();
    let own = network.and_then(|network| network.parse::<ChainId>().ok());
    match own {
        Some(own) if own.label == chain.label && chain.salt.starts_with(&own.salt) => Ok(()),
        Some(own) => Err(format!(
            "this command works for an agent of {} and acts on that network alone: on {asked} it reads what anyone may read, and it pushes and creates nothing there",
            own.authority()
        )),
        None => Err(format!(
            "this computer's halo could not name its network as this command started, so git does not know whether that is {asked}: start the command again"
        )),
    }
}

pub(crate) fn called(program: &str, op: &Value) -> Result<Value, Failure> {
    let mut answer = asked(&["call", program, &op.to_string()])?;
    Ok(answer["returned"].take())
}

pub(crate) fn put(kind: &str, path: &Path) -> Result<u64, Failure> {
    let path = path
        .to_str()
        .ok_or_else(|| Failure::Host(format!("{} is no path in UTF-8", path.display())))?;
    bundle_of(&asked(&["blob", "put", kind, path])?)
}

fn asked(words: &[&str]) -> Result<Value, Failure> {
    let ran = Command::new(DUCKTAPE).args(words).output();
    let ran = ran.map_err(|error| Failure::Host(format!("{DUCKTAPE}: {error}")))?;
    heard(ran.status.success(), &ran.stdout, &ran.stderr)
}

fn heard(answered: bool, stdout: &[u8], stderr: &[u8]) -> Result<Value, Failure> {
    if !answered {
        return Err(Failure::Refused(refusal_of(&String::from_utf8_lossy(
            stderr,
        ))));
    }
    serde_json::from_slice(stdout)
        .map_err(|error| Failure::Host(format!("{DUCKTAPE}'s answer does not read: {error}")))
}

fn refusal_of(said: &str) -> Refusal {
    let said = said.trim();
    let said = said
        .strip_prefix(DUCKTAPE)
        .and_then(|said| said.strip_prefix(": "))
        .unwrap_or(said);
    let coded = said
        .split_once(": ")
        .filter(|(code, _)| !code.contains(' '));
    match coded {
        Some((code, sentence)) => Refusal::new(code, sentence),
        None => Refusal::new(reason::WRONG_STATE, said),
    }
}

fn bundle_of(put: &Value) -> Result<u64, Failure> {
    put["bundle"]["returned"]
        .as_u64()
        .ok_or_else(|| Failure::Host(format!("{DUCKTAPE} named no bundle: {put}")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_command_acts_on_the_network_its_halo_names_and_on_no_other() {
        let chain = |link: &str| link.parse::<ChainId>().unwrap();
        let pond = Some("pond-0a1b2c3d");
        for same in ["pond-0a1b2c3d", "pond-0a1b2c3d4e5f"] {
            works_on(pond, &chain(same)).unwrap();
        }
        for another in ["pond-0a1b2c3e", "lake-0a1b2c3d"] {
            let refused = works_on(pond, &chain(another)).unwrap_err();
            assert!(refused.contains("an agent of pond-0a1b2c3d"), "{refused}");
            assert!(refused.contains(&format!("on {another} ")), "{refused}");
        }
        works_on(None, &chain("pond-0a1b2c3d")).unwrap_err();
    }

    #[test]
    fn a_put_answers_the_bundle_that_holds_it() {
        let put = json!({ "blob": "ab", "bundle": { "ok": true, "returned": 1_200_132 } });
        let answer = heard(true, put.to_string().as_bytes(), b"").unwrap();
        assert_eq!(bundle_of(&answer).unwrap(), 1_200_132);
        assert!(matches!(
            bundle_of(&json!({ "blob": "ab" })),
            Err(Failure::Host(_))
        ));
    }

    #[test]
    fn what_ducktape_refuses_is_the_programs_own_refusal() {
        let of = |said: &str| match heard(false, b"", said.as_bytes()) {
            Err(Failure::Refused(refusal)) => refusal,
            other => panic!("{other:?}"),
        };
        let refused =
            of("ducktape: unauthorized: app takes no push from account 21: ask its owner\n");
        assert_eq!(refused.reason, reason::UNAUTHORIZED);
        assert_eq!(
            refused.sentence,
            "app takes no push from account 21: ask its owner"
        );
        let ended = of("ducktape: the command that asked has ended\n");
        assert_eq!(ended.reason, reason::WRONG_STATE);
        assert_eq!(ended.sentence, "the command that asked has ended");
    }
}
