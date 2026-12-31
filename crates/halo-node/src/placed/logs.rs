//! The log of each program placed here whose log the computer's owner has kept (`node_home::program_logs`): what the
//! program says with `LOG`, among what this halo says of its runs. Of any other program nothing is written.
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::role::halo::{LogAsk, LogLines};
use node_home::program_logs::{self, By, ProgramLog};
use sha2::{Digest as _, Sha256};

pub(crate) struct ProgramLogs {
    root: PathBuf,
    kept: Mutex<BTreeMap<String, ProgramLog>>,
}

impl ProgramLogs {
    pub(super) fn in_home(home: &Path) -> ProgramLogs {
        ProgramLogs {
            root: program_logs::root(home),
            kept: Mutex::default(),
        }
    }

    /// Keeps a log of each of `programs`, and where those are `all` whose log is kept here, lets go of any other's.
    pub(super) fn keeps(&self, programs: BTreeSet<String>, all: bool) -> io::Result<()> {
        let mut kept = self.kept();
        if all {
            kept.retain(|program, _| programs.contains(program));
            for past in program_logs::programs(&self.root)?.difference(&programs) {
                program_logs::removed(&self.root, past)?;
            }
        }
        for program in programs {
            if let Entry::Vacant(unkept) = kept.entry(program) {
                let log = ProgramLog::open(&self.root, unkept.key())?;
                unkept.insert(log);
            }
        }
        Ok(())
    }

    pub(super) fn is_kept(&self, program: &str) -> bool {
        self.kept().contains_key(program)
    }

    pub(super) fn says(&self, program: &str, run: Option<u64>, by: By, text: &str) {
        if let Some(log) = self.kept().get_mut(program) {
            log.write(run, by, text);
        }
    }

    /// The newest `lines` of `program`'s log, or of those before the line numbered `before`.
    pub(super) async fn read(
        &self,
        program: String,
        before: Option<u64>,
        lines: u32,
    ) -> Result<LogLines, String> {
        if !self.is_kept(&program) {
            return Err(format!("this computer keeps no log of {program}"));
        }
        let root = self.root.clone();
        let reading = move || {
            let lines = usize::try_from(lines).unwrap_or(usize::MAX);
            program_logs::read(&root, &program, before, lines, LogLines::BYTES)
        };
        let read = tokio::task::spawn_blocking(reading).await;
        let read = read.map_err(io::Error::other).and_then(|read| read);
        read.map_err(|error| format!("this computer could not read the log it keeps: {error}"))
    }

    /// What `ask` is answered: where the owner was shown the lines first, those very ones or none.
    pub(super) async fn asked(&self, ask: LogAsk) -> Result<LogLines, String> {
        let read = self.read(ask.program, ask.before, ask.lines).await?;
        let is_as_shown = |shown: [u8; 32]| <[u8; 32]>::from(Sha256::digest(&read.text)) == shown;
        if ask.exactly.is_none_or(is_as_shown) {
            return Ok(read);
        }
        Err("this computer no longer keeps the lines its owner was shown as they were then, so it hands on none".to_owned())
    }

    fn kept(&self) -> MutexGuard<'_, BTreeMap<String, ProgramLog>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "ducktape-industries/model";
    const EGRESS: &str = "ducktape-industries/egress";

    fn programs(named: &[&str]) -> BTreeSet<String> {
        named.iter().map(|program| (*program).to_owned()).collect()
    }

    async fn said(logs: &ProgramLogs, program: &str) -> Result<Vec<String>, String> {
        let text = logs.read(program.to_owned(), None, 10).await?.text;
        let after_the_time = |line: &str| line.splitn(3, ' ').nth(2).unwrap().to_owned();
        Ok(text.lines().map(after_the_time).collect())
    }

    #[tokio::test]
    async fn a_log_is_kept_from_when_the_owner_has_it_kept_until_the_program_leaves() {
        let home = tempfile::tempdir().unwrap();
        let logs = ProgramLogs::in_home(home.path());
        logs.says(MODEL, Some(1), By::Program, "before the owner had it kept");
        logs.keeps(programs(&[MODEL]), true).unwrap();
        logs.says(MODEL, Some(2), By::Program, "asked the provider");
        logs.says(
            EGRESS,
            Some(1),
            By::Program,
            "of a program that is not kept",
        );
        logs.says(MODEL, None, By::Halo, "the code does not load");
        let kept = [
            "2 program asked the provider",
            "- halo the code does not load",
        ];
        assert_eq!(said(&logs, MODEL).await.unwrap(), kept);
        let none = said(&logs, EGRESS).await.unwrap_err();
        assert_eq!(
            none,
            "this computer keeps no log of ducktape-industries/egress"
        );
        logs.keeps(programs(&[EGRESS]), false).unwrap();
        assert_eq!(
            said(&logs, MODEL).await.unwrap(),
            kept,
            "nothing said it left"
        );
        logs.keeps(programs(&[EGRESS]), true).unwrap();
        assert!(said(&logs, MODEL).await.is_err());
        let root = program_logs::root(home.path());
        assert_eq!(program_logs::programs(&root).unwrap(), programs(&[EGRESS]));
    }

    #[tokio::test]
    async fn a_program_that_left_while_the_halo_was_down_leaves_no_log_behind() {
        let home = tempfile::tempdir().unwrap();
        let before = ProgramLogs::in_home(home.path());
        before.keeps(programs(&[MODEL, EGRESS]), true).unwrap();
        before.says(MODEL, Some(1), By::Program, "still here");
        let after = ProgramLogs::in_home(home.path());
        let root = program_logs::root(home.path());
        std::fs::write(root.join(".DS_Store"), "left by whoever looked").unwrap();
        after.keeps(programs(&[MODEL]), true).unwrap();
        assert_eq!(said(&after, MODEL).await.unwrap(), ["1 program still here"]);
        assert_eq!(program_logs::programs(&root).unwrap(), programs(&[MODEL]));
    }

    #[tokio::test]
    async fn what_its_owner_was_shown_is_handed_on_and_nothing_logged_since() {
        let home = tempfile::tempdir().unwrap();
        let logs = ProgramLogs::in_home(home.path());
        logs.keeps(programs(&[MODEL]), true).unwrap();
        for said in ["one", "two", "three"] {
            logs.says(MODEL, Some(1), By::Program, said);
        }
        let shown = logs.read(MODEL.to_owned(), None, 2).await.unwrap();
        logs.says(MODEL, Some(1), By::Program, "four, which nobody was shown");
        let let_go = |text: &str| LogAsk {
            by: 21,
            program: MODEL.to_owned(),
            before: Some(3),
            lines: 2,
            exactly: Some(Sha256::digest(text).into()),
        };
        assert_eq!(logs.asked(let_go(&shown.text)).await, Ok(shown));
        let other = logs.asked(let_go("something a node between showed instead"));
        assert!(other.await.unwrap_err().contains("hands on none"));
    }
}
