//! What a confined run decides apart from doing it: how its end reads as an outcome, the tail
//! of its log, whether its chunks are held, whether a node error means try again, and that what it
//! waits on is let go once it is asked to end.
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Running,
    Stopped,
    Dropped,
}

impl Ending {
    pub fn asked(self, ending: Ending) -> Ending {
        match (self, ending) {
            (Ending::Running, asked) => asked,
            (Ending::Stopped, Ending::Dropped) => Ending::Dropped,
            (held, _) => held,
        }
    }
}

pub async fn moved(stop: &mut watch::Receiver<Ending>) -> Ending {
    let asked = stop.wait_for(|now| *now != Ending::Running).await;
    let ending = asked.map(|now| *now);
    match ending {
        Ok(ending) => ending,
        Err(_) => std::future::pending().await,
    }
}

pub async fn unless_ended<T>(
    stop: &mut watch::Receiver<Ending>,
    work: impl Future<Output = T>,
) -> Result<T, Ending> {
    tokio::select! {
        biased;
        ending = moved(stop) => Err(ending),
        done = work => Ok(done),
    }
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

pub const STOPPED: &str = "stopped";
pub const NO_MEMORY: &str = "memory ran out on this computer and a part of the run was ended, which \
                             says nothing of what it ran";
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

pub fn ended(end: &End, ending: Ending, ran_out_of_memory: bool) -> (Outcome, Option<i32>, String) {
    match (ending, end) {
        (Ending::Stopped, _) => (Outcome::Cancelled, None, STOPPED.to_owned()),
        (_, End::Exited(0)) => (Outcome::Passed, Some(0), "exit code 0".to_owned()),
        (_, End::Exited(code)) if ran_out_of_memory => {
            let line = format!("{NO_MEMORY}: exit code {code}");
            (Outcome::Errored, Some(*code), line)
        }
        (_, End::Signalled) if ran_out_of_memory => (Outcome::Errored, None, NO_MEMORY.to_owned()),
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

pub fn custody(bundle: u64, held: Option<bool>) -> Option<Result<(), String>> {
    match held {
        Some(true) => Some(Ok(())),
        Some(false) => None,
        None => Some(Err(format!(
            "bundle {bundle} of the run's chunks no longer stands on the chain"
        ))),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsaid {
    Refused(String),
    Unreached(String),
}

impl Unsaid {
    pub fn of(error: node_client::Error) -> Unsaid {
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

pub fn unreached(error: &node_client::Error) -> bool {
    match error {
        node_client::Error::Unlanded | node_client::Error::Unheld { .. } => true,
        error => super::super::state::away(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_end_reads_as_passed_failed_errored_or_cancelled() {
        let running = Ending::Running;
        assert_eq!(ended(&End::Exited(0), running, false).0, Outcome::Passed);
        assert_eq!(
            ended(&End::Exited(3), running, false),
            (Outcome::Failed, Some(3), "exit code 3".to_owned())
        );
        assert_eq!(ended(&End::Signalled, running, false).0, Outcome::Failed);
        assert_eq!(
            ended(&End::Unwaited("gone".into()), running, false).0,
            Outcome::Errored
        );
        assert_eq!(
            ended(&End::Exited(0), Ending::Stopped, false).0,
            Outcome::Cancelled
        );
    }

    #[test]
    fn a_run_that_memory_ran_out_on_says_so_and_is_no_failure_of_what_it_ran() {
        let running = Ending::Running;
        let (outcome, code, line) = ended(&End::Exited(101), running, true);
        assert_eq!((outcome, code), (Outcome::Errored, Some(101)));
        assert!(line.starts_with(NO_MEMORY) && line.ends_with("exit code 101"));
        let killed = (Outcome::Errored, None, NO_MEMORY.to_owned());
        assert_eq!(ended(&End::Signalled, running, true), killed);
        assert_eq!(
            ended(&End::Exited(0), running, true).0,
            Outcome::Passed,
            "it passed without the part that was ended"
        );
        assert_eq!(
            ended(&End::Signalled, Ending::Stopped, true).0,
            Outcome::Cancelled
        );
    }

    #[test]
    fn a_run_asked_to_end_twice_is_dropped_if_either_ask_dropped_it() {
        assert_eq!(Ending::Running.asked(Ending::Stopped), Ending::Stopped);
        assert_eq!(Ending::Stopped.asked(Ending::Dropped), Ending::Dropped);
        assert_eq!(Ending::Dropped.asked(Ending::Stopped), Ending::Dropped);
    }

    #[tokio::test]
    async fn what_a_run_waits_on_is_let_go_once_it_is_asked_to_end_and_kept_while_it_runs() {
        let (asked, mut stop) = watch::channel(Ending::Running);
        let kept = unless_ended(&mut stop, async { 7 });
        assert_eq!(kept.await, Ok(7));
        let never = std::future::pending::<()>();
        let mut waiting = Box::pin(unless_ended(&mut stop, never));
        assert!(futures::poll!(&mut waiting).is_pending());
        asked.send_replace(Ending::Dropped);
        assert_eq!(waiting.await, Err(Ending::Dropped));
        let never = std::future::pending::<()>();
        let early = unless_ended(&mut stop, never);
        assert_eq!(
            early.await,
            Err(Ending::Dropped),
            "an ask before the wait is heard too"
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
    fn chunks_are_committed_once_their_bundle_is_held_and_fail_only_when_it_no_longer_stands() {
        assert_eq!(custody(7, Some(true)), Some(Ok(())));
        assert_eq!(custody(7, Some(false)), None);
        let gone = "bundle 7 of the run's chunks no longer stands on the chain";
        assert_eq!(custody(7, None), Some(Err(gone.into())));
    }

    #[test]
    fn a_node_that_fails_is_busy_or_drops_is_unreached_and_a_refusal_is_not() {
        let failed = |status| node_client::Error::Failed {
            status,
            sentence: "error code: 502".into(),
        };
        assert!(unreached(&failed(502)));
        assert!(unreached(&failed(503)));
        assert!(unreached(&failed(429)));
        assert!(!unreached(&failed(404)));
        assert!(unreached(&failed(500)));
        assert!(unreached(&node_client::Error::Closed));
        assert!(unreached(&node_client::Error::Unlanded));
        let refusal = abi::Refusal::new(abi::reason::WRONG_STATE, "already reported");
        assert!(!unreached(&node_client::Error::Refused(refusal)));
        let elsewhere = abi::Refusal::new(abi::reason::ANCHOR, "no such block here");
        assert!(unreached(&node_client::Error::Refused(elsewhere)));
        assert!(matches!(Unsaid::of(failed(502)), Unsaid::Unreached(_)));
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
}
