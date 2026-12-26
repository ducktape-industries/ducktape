// Acting on a network from a command a workspace runs: the halo puts a `ducktape` of its own first
// on the command's PATH, which sends an op or puts a file as the account the command works for, so
// a push signs through it and the command holds no key.

use std::path::Path;
use std::process::Command;

use abi::{Refusal, reason};
use serde_json::Value;

use crate::Failure;

const ENV: &str = "DUCKTAPE_WORKSPACE";
const DUCKTAPE: &str = "ducktape";

pub(crate) fn runs_here() -> bool {
    std::env::var_os(ENV).is_some()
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
