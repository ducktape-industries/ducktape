//! What a machine decides apart from doing it: how a run's end reads as a resources outcome, the
//! phases a wait on a run hears, when an offer beats, and the tag and run names egress routes by.
use abi::role::egress::DEFAULT_WAIT;
use commonware_cryptography::{Hasher as _, Sha256};

use serde_json::{Value, json};

const CROCKFORD: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Running,
    Stopped,
    Dropped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Exited(i32),
    Signalled,
    Unwaited(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed,
    Errored,
    Cancelled,
}

impl Outcome {
    pub fn word(self) -> &'static str {
        match self {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
            Outcome::Errored => "errored",
            Outcome::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub outcome: Outcome,
    pub line: String,
    pub exit_code: Option<i32>,
    pub kept: Option<Value>,
    pub outputs: Option<Vec<Value>>,
    pub tail: String,
}

pub const TAIL_LINES: usize = 80;
pub const TAIL_BYTES: u64 = 2048;

pub fn tail(end: &[u8]) -> String {
    let text = String::from_utf8_lossy(end);
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let kept = lines[lines.len().saturating_sub(TAIL_LINES)..].join("\n");
    let cut = kept.len().saturating_sub(TAIL_BYTES as usize);
    let start = (cut..kept.len())
        .find(|at| kept.is_char_boundary(*at))
        .unwrap_or(kept.len());
    kept[start..].to_owned()
}

pub fn last_line(end: &[u8]) -> String {
    let text = String::from_utf8_lossy(end);
    text.trim_end()
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Placing,
    Running,
    Keeping,
    Ended(Ended),
}

pub fn ended(end: &End, ending: Ending) -> (Outcome, Option<i32>, String) {
    match (ending, end) {
        (Ending::Stopped, _) => (Outcome::Cancelled, None, "stopped".to_owned()),
        (_, End::Exited(0)) => (Outcome::Passed, Some(0), "exit code 0".to_owned()),
        (_, End::Exited(code)) => (Outcome::Failed, Some(*code), format!("exit code {code}")),
        (_, End::Signalled) => (Outcome::Failed, None, "ended by a signal".to_owned()),
        (_, End::Unwaited(why)) => (Outcome::Errored, None, why.clone()),
    }
}

pub fn unkept(outcome: Outcome) -> Outcome {
    match outcome {
        Outcome::Passed => Outcome::Errored,
        other => other,
    }
}

pub fn custody(bundle: u64, held: bool, height: u64, put_at: u64) -> Option<Result<(), String>> {
    if held {
        return Some(Ok(()));
    }
    let last = put_at + host::ANCHOR_WINDOW;
    (height >= last).then(|| {
        Err(format!(
            "bundle {bundle} of the run's chunks was not held by block {last}"
        ))
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsaid {
    Refused(String),
    Unreached(String),
}

impl Unsaid {
    pub fn of(error: noded::Error) -> Unsaid {
        let why = error.to_string();
        match unreached(&error) {
            true => Unsaid::Unreached(why),
            false => Unsaid::Refused(why),
        }
    }

    pub fn why(self) -> String {
        match self {
            Unsaid::Refused(why) | Unsaid::Unreached(why) => why,
        }
    }
}

pub fn unreached(error: &noded::Error) -> bool {
    match error {
        noded::Error::Failed { status, .. } => *status >= 500 || *status == 429,
        noded::Error::Http(_)
        | noded::Error::Ws(_)
        | noded::Error::Short
        | noded::Error::Closed
        | noded::Error::Unlanded
        | noded::Error::Unheld { .. } => true,
        _ => false,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Retried<T> {
    Done(Result<T, String>),
    Again(String),
}

pub fn retried<T>(said: Result<T, Unsaid>, waited: u64) -> Retried<T> {
    match said {
        Ok(value) => Retried::Done(Ok(value)),
        Err(Unsaid::Refused(why)) => Retried::Done(Err(why)),
        Err(Unsaid::Unreached(why)) if waited < host::ANCHOR_WINDOW => Retried::Again(why),
        Err(Unsaid::Unreached(why)) => Retried::Done(Err(format!(
            "{why}; the node answered none of {} tries",
            host::ANCHOR_WINDOW
        ))),
    }
}

pub fn note(name: &str, phase: &Phase) -> Option<(&'static str, Value)> {
    let said = |line: String| json!({ "line": line });
    match phase {
        Phase::Placing => Some(("note", said(format!("run {name} places its inputs")))),
        Phase::Running => Some(("note", said(format!("run {name} is running")))),
        Phase::Keeping => Some(("note", said(format!("run {name} keeps its log and out")))),
        Phase::Ended(ended) => Some((
            "ended",
            json!({
                "line": format!("run {name} ended: {}", ended.line),
                "outcome": ended.outcome.word(),
                "exit_code": ended.exit_code,
                "kept": ended.kept,
                "outputs": ended.outputs,
                "tail": ended.tail,
                "run": name,
            }),
        )),
    }
}

pub fn attempt_live(reply: &Value, attempt: u32) -> bool {
    let view = &reply["request"];
    let placed = view["state"] == "placed";
    let same = view["attempt"].as_u64() == Some(u64::from(attempt));
    placed && same
}

pub fn claims(reply: &Value, started: u64) -> (Vec<(u64, u32)>, Option<String>) {
    let page = &reply["assignments"];
    let running = |held: &&Value| {
        let claimed = held["state"] == "claimed" || held["state"] == "stopping";
        claimed
            && held["height"]
                .as_u64()
                .is_some_and(|height| height < started)
    };
    let placement = |held: &Value| {
        let attempt = u32::try_from(held["attempt"].as_u64()?).ok()?;
        Some((held["request"].as_u64()?, attempt))
    };
    let items = page["items"].as_array().into_iter().flatten();
    let claims = items.filter(running).filter_map(placement).collect();
    (claims, page["next"].as_str().map(str::to_owned))
}

pub fn offer_gone(reply: &Value) -> bool {
    let view = &reply["offer"];
    view.is_null() || view["offer"]["state"] == "gone"
}

pub fn declared(kind: &Value, readings: Vec<(String, u64)>) -> Vec<(String, u64)> {
    let meters = kind["kind"]["spec"]["meters"].as_array();
    let reported = |name: &str| {
        let mut meters = meters.into_iter().flatten();
        meters.any(|meter| meter["name"] == name && meter["reported_by"] == "provider")
    };
    readings
        .into_iter()
        .filter(|(name, _)| reported(name))
        .collect()
}

pub fn beat_due(height: u64, last: u64) -> bool {
    height.saturating_sub(last) >= DEFAULT_WAIT / 2
}

pub fn tag_of(provider: u64, name: &str) -> String {
    let digest = Sha256::hash(&[&provider.to_be_bytes()[..], name.as_bytes()]);
    let digest: &[u8] = digest.as_ref();
    let bits =
        (u32::from(digest[0]) << 12) | (u32::from(digest[1]) << 4) | (u32::from(digest[2]) >> 4);
    (0..4)
        .rev()
        .map(|at| char::from(CROCKFORD[((bits >> (at * 5)) & 31) as usize]))
        .collect()
}

pub fn run_name(offer: &str, tag: &str, request: u64) -> String {
    format!("{offer}-{tag}-{request}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_carries_only_the_readings_its_kind_says_a_provider_reports() {
        let kind = serde_json::json!({ "kind": { "spec": { "meters": [
            { "name": "cpu_ms", "reported_by": "provider" },
            { "name": "calls", "reported_by": "chain" },
        ] } } });
        let readings = vec![
            ("cpu_ms".to_owned(), 7),
            ("calls".to_owned(), 1),
            ("x".to_owned(), 2),
        ];
        assert_eq!(
            declared(&kind, readings.clone()),
            [("cpu_ms".to_owned(), 7)]
        );
        assert!(declared(&serde_json::json!({ "kind": null }), readings).is_empty());
    }

    #[test]
    fn an_attempt_is_live_only_while_resources_holds_it_placed() {
        let view = |state: &str, attempt: u32| json!({ "request": { "attempt": attempt, "request": {}, "state": state } });
        assert!(attempt_live(&view("placed", 2), 2));
        assert!(
            !attempt_live(&view("placed", 3), 2),
            "requeued as a later attempt"
        );
        assert!(!attempt_live(&view("lost", 2), 2));
        assert!(!attempt_live(&view("cancelled", 2), 2));
        assert!(!attempt_live(&json!({ "request": null }), 2));
    }

    #[test]
    fn the_claims_an_offer_holds_are_its_claimed_and_stopping_assignments_and_the_next_page() {
        let held = |request: u64, state: &str, height: u64| json!({ "attempt": 1, "request": request, "state": state, "height": height });
        let page = json!({ "assignments": { "height": 9, "items": [
            held(1, "claimed", 4), held(2, "assigned", 4), held(3, "stopping", 4),
            held(4, "claimed", 7), held(5, "claimed", 8),
        ], "next": "ab" } });
        assert_eq!(
            claims(&page, 7),
            (vec![(1, 1), (3, 1)], Some("ab".to_owned())),
            "a claim picked at or after the start may be a run on its way"
        );
        let last = json!({ "assignments": { "height": 9, "items": [], "next": null } });
        assert_eq!(claims(&last, 7), (Vec::new(), None));
    }

    #[test]
    fn a_drained_offer_reads_gone_or_absent_and_a_draining_one_not() {
        let view = |state: &str| json!({ "offer": { "admitted": true, "beat": null, "offer": { "busy": 0, "state": state } } });
        assert!(offer_gone(&view("gone")));
        assert!(offer_gone(&json!({ "offer": null })));
        assert!(!offer_gone(&view("draining")), "it still holds work");
        assert!(!offer_gone(&view("ready")));
        assert!(!offer_gone(&view("lapsed")));
    }

    #[test]
    fn an_end_reads_as_passed_failed_errored_or_cancelled() {
        let running = Ending::Running;
        assert_eq!(ended(&End::Exited(0), running).0, Outcome::Passed);
        assert_eq!(
            ended(&End::Exited(3), running),
            (Outcome::Failed, Some(3), "exit code 3".to_owned())
        );
        assert_eq!(ended(&End::Signalled, running).0, Outcome::Failed);
        assert_eq!(
            ended(&End::Unwaited("gone".into()), running).0,
            Outcome::Errored
        );
        assert_eq!(
            ended(&End::Exited(0), Ending::Stopped).0,
            Outcome::Cancelled
        );
    }

    #[test]
    fn a_run_whose_log_or_out_was_not_kept_never_reads_as_passed() {
        assert_eq!(unkept(Outcome::Passed), Outcome::Errored);
        assert_eq!(unkept(Outcome::Failed), Outcome::Failed);
        assert_eq!(unkept(Outcome::Errored), Outcome::Errored);
        assert_eq!(unkept(Outcome::Cancelled), Outcome::Cancelled);
    }

    #[test]
    fn chunks_are_committed_once_their_bundle_is_held_and_fail_when_the_window_passes_unheld() {
        let put_at = 10;
        let last = put_at + host::ANCHOR_WINDOW;
        assert_eq!(custody(7, true, put_at, put_at), Some(Ok(())));
        assert_eq!(custody(7, true, last + 5, put_at), Some(Ok(())));
        assert_eq!(custody(7, false, put_at, put_at), None);
        assert_eq!(custody(7, false, last - 1, put_at), None);
        assert_eq!(
            custody(7, false, last, put_at),
            Some(Err(format!(
                "bundle 7 of the run's chunks was not held by block {last}"
            )))
        );
    }

    #[test]
    fn a_node_that_answers_5xx_or_drops_is_unreached_and_a_refusal_is_not() {
        let failed = |status| noded::Error::Failed {
            status,
            sentence: "error code: 502".into(),
        };
        assert!(unreached(&failed(502)));
        assert!(unreached(&failed(503)));
        assert!(unreached(&failed(429)));
        assert!(!unreached(&failed(404)));
        assert!(unreached(&noded::Error::Closed));
        assert!(unreached(&noded::Error::Unlanded));
        let refusal = abi::Refusal::new(abi::reason::WRONG_STATE, "already reported");
        assert!(!unreached(&noded::Error::Refused(refusal)));
        assert!(matches!(Unsaid::of(failed(502)), Unsaid::Unreached(_)));
    }

    #[test]
    fn an_unreached_step_is_tried_again_until_the_window_passes_and_a_refused_one_ends_at_once() {
        let cut = || Err::<u8, _>(Unsaid::Unreached("502".into()));
        let last = host::ANCHOR_WINDOW - 1;
        assert_eq!(retried(Ok(3), 0), Retried::Done(Ok(3)));
        assert_eq!(retried(cut(), 0), Retried::Again("502".into()));
        assert_eq!(retried(cut(), last), Retried::Again("502".into()));
        assert!(matches!(
            retried(cut(), host::ANCHOR_WINDOW),
            Retried::Done(Err(_))
        ));
        let refused = Err::<u8, _>(Unsaid::Refused("no".into()));
        assert_eq!(retried(refused, 0), Retried::Done(Err("no".into())));
    }

    #[test]
    fn a_wait_hears_a_note_for_each_phase_and_one_end_naming_what_was_kept() {
        let kept = json!({ "path": "/shared/x", "snapshot": "ab" });
        let end = Phase::Ended(Ended {
            outcome: Outcome::Failed,
            line: "exit code 2".into(),
            exit_code: Some(2),
            kept: Some(kept.clone()),
            outputs: None,
            tail: "last".into(),
        });
        let (event, said) = note("lat-x0a1-7", &end).unwrap();
        assert_eq!(event, "ended");
        assert_eq!(said["exit_code"], 2);
        assert_eq!(said["outcome"], "failed");
        assert_eq!(said["kept"], kept);
        assert_eq!(said["tail"], "last");
        assert_eq!(said["line"], "run lat-x0a1-7 ended: exit code 2");
        for phase in [Phase::Placing, Phase::Running, Phase::Keeping] {
            assert_eq!(note("r", &phase).unwrap().0, "note");
        }
    }

    #[test]
    fn a_tail_keeps_the_last_eighty_lines_within_2048_bytes_and_a_last_line_its_last() {
        let lines: Vec<String> = (0..100).map(|at| format!("line {at}")).collect();
        let log = format!("{}\n", lines.join("\n"));
        let kept = tail(log.as_bytes());
        assert_eq!(kept.lines().count(), TAIL_LINES);
        assert!(
            kept.starts_with("line 20\n") && kept.ends_with("line 99"),
            "{kept}"
        );
        let long = "é".repeat(2000);
        let cut = tail(long.as_bytes());
        assert!(cut.len() <= TAIL_BYTES as usize && cut.len() >= TAIL_BYTES as usize - 1);
        assert_eq!(last_line(log.as_bytes()), "line 99");
        assert_eq!(last_line(b""), "");
    }

    #[test]
    fn an_offer_beats_every_half_wait() {
        let half = DEFAULT_WAIT / 2;
        assert!(!beat_due(10 + half - 1, 10));
        assert!(beat_due(10 + half, 10));
    }

    #[test]
    fn a_tag_is_four_crockford_characters_from_the_provider_and_the_name() {
        let tag = tag_of(23, "lat1");
        assert_eq!(tag, "cce2");
        assert_ne!(tag_of(24, "lat1"), tag);
        assert_eq!(run_name("lat1", &tag, 949911), "lat1-cce2-949911");
    }
}
