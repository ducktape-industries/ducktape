//! Which core a workspace runs, in one record for its node and one for its halo: the last one that did its work
//! here, and the one it tries. One that ends before its work is done, but by a stop, is not started again for the
//! same vote; the last one that worked runs instead.
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use abi::BlobId;
use borsh::{BorshDeserialize, BorshSerialize};
use stored::Stored;

use super::{FOLDER, READS, Role, placed, running};
use crate::{Error, On as _, Result, signal};

const UNSAID: &str = "it stopped before its work had begun, and gave no reason";

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Moves {
    pub worked: Option<BlobId>,
    pub tries: Option<Try>,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct Try {
    pub core: BlobId,
    pub decision: Option<u64>,
    pub executes_before: u64,
    pub step: Step,
}

#[derive(Clone, Debug, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Step {
    /// The next start runs it: no process has begun as it, or the one that had was stopped.
    Next,
    /// It began, and its work here is not done yet.
    Started,
    /// It ended before its work was done.
    Failed { why: String },
}

impl Stored for Moves {
    const RECORD: &'static str = "the cores this workspace ran";
}

fn path(workspace: &Path, role: Role) -> PathBuf {
    let file = match role {
        Role::Node => "node.moves",
        Role::Halo => "halo.moves",
    };
    workspace.join(FOLDER).join(file)
}

pub fn read(workspace: &Path, role: Role) -> Result<Option<Moves>> {
    let path = path(workspace, role);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::io(path.display(), error)),
    };
    let moves = stored::decode(&bytes);
    moves
        .map(Some)
        .map_err(|unread| Error::Corrupt(format!("{}: {unread}", path.display())))
}

fn write(workspace: &Path, role: Role, moves: &Moves) -> Result<()> {
    let cores = workspace.join(FOLDER);
    std::fs::create_dir_all(&cores).on(cores.display())?;
    placed(&path(workspace, role), &stored::encode(moves), READS)
}

fn alone() -> MutexGuard<'static, ()> {
    static CHANGES: Mutex<()> = Mutex::new(());
    CHANGES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn began(workspace: &Path, role: Role) -> Result<()> {
    let _alone = alone();
    if read(workspace, role)?.is_some() {
        return Ok(());
    }
    let worked = running();
    let tries = None;
    write(workspace, role, &Moves { worked, tries })
}

pub(super) fn worked(workspace: &Path, role: Role) -> Result<Option<BlobId>> {
    Ok(match read(workspace, role)? {
        Some(moves) => moves.worked,
        None => running(),
    })
}

pub fn choose(
    workspace: &Path,
    role: Role,
    core: BlobId,
    decision: Option<u64>,
    executes: u64,
) -> Result<()> {
    let _alone = alone();
    let unproven = read(workspace, role)?.and_then(|moves| {
        let tried = moves.tries.filter(Try::is_here)?;
        Some((moves.worked, tried.executes_before))
    });
    let (worked, executes_before) = unproven.unwrap_or((running(), executes));
    let tries = Some(Try {
        core,
        decision,
        executes_before,
        step: Step::Next,
    });
    write(workspace, role, &Moves { worked, tries })
}

impl Try {
    fn is_this_process(&self) -> bool {
        self.step == Step::Started && running() == Some(self.core)
    }

    fn is_to_begin_here(&self) -> bool {
        self.step == Step::Next && running() == Some(self.core)
    }

    fn is_here(&self) -> bool {
        self.is_this_process() || self.is_to_begin_here()
    }
}

pub(super) fn begins(workspace: &Path, role: Role) -> Result<()> {
    let _alone = alone();
    let moves = read(workspace, role)?;
    let begun = moves.and_then(|moves| {
        let tried = moves.tries.filter(Try::is_to_begin_here)?;
        let step = Step::Started;
        let tries = Some(Try { step, ..tried });
        Some(Moves { tries, ..moves })
    });
    match begun.filter(|_| !signal::is_asked()) {
        Some(begun) => write(workspace, role, &begun),
        None => Ok(()),
    }
}

pub(super) fn at_start(moves: Moves) -> (Option<BlobId>, Moves) {
    let Moves { worked, tries } = moves;
    let Some(tried) = tries else {
        return (
            worked,
            Moves {
                worked,
                tries: None,
            },
        );
    };
    let (runs, step) = match tried.step {
        Step::Next => (Some(tried.core), Step::Started),
        Step::Started => {
            let why = UNSAID.to_owned();
            (worked, Step::Failed { why })
        }
        Step::Failed { why } => (worked, Step::Failed { why }),
    };
    let tries = Some(Try { step, ..tried });
    (runs, Moves { worked, tries })
}

/// Whether the next start here runs another core than the run that just ended did. That run was started on the record
/// `began` and leaves `left`: where the two say the same, a new start only meets what this one met.
pub(crate) fn next_is_another(began: Option<Moves>, left: Option<&Moves>) -> bool {
    let Some(tried) = left.and_then(|left| left.tries.as_ref()) else {
        return false;
    };
    match tried.step {
        Step::Next | Step::Started => began.as_ref() != left,
        Step::Failed { .. } => began.map(|began| at_start(began).1).as_ref() != left,
    }
}

pub(super) fn started(workspace: &Path, role: Role, moves: &Moves) -> Result<()> {
    let _alone = alone();
    write(workspace, role, moves)
}

fn change(workspace: &Path, role: Role, into: impl FnOnce(Moves, Try) -> Moves) -> Result<()> {
    let _alone = alone();
    let Some(moves) = read(workspace, role)? else {
        return Ok(());
    };
    let Some(tried) = moves.tries.clone().filter(Try::is_this_process) else {
        return Ok(());
    };
    write(workspace, role, &into(moves, tried))
}

pub fn works(workspace: &Path, role: Role) -> Result<()> {
    change(workspace, role, |_, tried| Moves {
        worked: Some(tried.core),
        tries: None,
    })
}

pub fn passes(workspace: &Path, role: Role, version: u64) -> Result<()> {
    change(workspace, role, |moves, tried| {
        match version > tried.executes_before {
            true => Moves {
                worked: Some(tried.core),
                tries: None,
            },
            false => moves,
        }
    })
}

pub fn stops(workspace: &Path, role: Role) -> Result<()> {
    steps(workspace, role, Step::Next)
}

pub fn fails(workspace: &Path, role: Role, why: &str) -> Result<()> {
    let why = why.to_owned();
    steps(workspace, role, Step::Failed { why })
}

fn steps(workspace: &Path, role: Role, step: Step) -> Result<()> {
    change(workspace, role, |moves, tried| Moves {
        tries: Some(Try { step, ..tried }),
        ..moves
    })
}

pub fn runs_the_file_it_is_started_with(workspace: &Path, role: Role) -> Result<()> {
    let _alone = alone();
    accepts_none(workspace)?;
    let tries = went_back(workspace, role)?;
    let worked = None;
    write(workspace, role, &Moves { worked, tries })
}

pub fn went_back(workspace: &Path, role: Role) -> Result<Option<Try>> {
    let tries = read(workspace, role)?.and_then(|moves| moves.tries);
    Ok(tries.filter(|tried| matches!(tried.step, Step::Failed { .. })))
}

pub fn has_worked(workspace: &Path, role: Role) -> Result<bool> {
    comes_back_to(workspace, role, running())
}

pub(super) fn comes_back_to(workspace: &Path, role: Role, core: Option<BlobId>) -> Result<bool> {
    Ok(worked(workspace, role)? == core)
}

pub(super) fn is_tried_here(workspace: &Path, role: Role) -> Result<bool> {
    let tries = read(workspace, role)?.and_then(|moves| moves.tries);
    Ok(tries.is_some_and(|tried| tried.is_here()))
}

pub fn accepted(workspace: &Path) -> Result<Vec<BlobId>> {
    let path = workspace.join(FOLDER).join("accepted");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(Error::io(path.display(), error)),
    };
    let accepted: Accepted = stored::decode(&bytes)
        .map_err(|unread| Error::Corrupt(format!("{}: {unread}", path.display())))?;
    Ok(accepted.0)
}

pub fn accept(workspace: &Path, cores: &[BlobId]) -> Result<()> {
    let mut accepted = accepted(workspace)?;
    accepted.retain(|core| !cores.contains(core));
    accepted.extend(cores);
    let folder = workspace.join(FOLDER);
    std::fs::create_dir_all(&folder).on(folder.display())?;
    let bytes = stored::encode(&Accepted(accepted));
    placed(&folder.join("accepted"), &bytes, READS)
}

fn accepts_none(workspace: &Path) -> Result<()> {
    let path = workspace.join(FOLDER).join("accepted");
    match std::fs::remove_file(&path) {
        Err(error) if error.kind() != ErrorKind::NotFound => Err(Error::io(path.display(), error)),
        _ => Ok(()),
    }
}

#[derive(BorshSerialize, BorshDeserialize)]
struct Accepted(Vec<BlobId>);

impl Stored for Accepted {
    const RECORD: &'static str = "the cores this workspace's operator accepted";
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: BlobId = BlobId::Sha256([1; 32]);
    const B: BlobId = BlobId::Sha256([2; 32]);

    fn trying(step: Step) -> Moves {
        let tries = Some(Try {
            core: B,
            decision: Some(4),
            executes_before: 9,
            step,
        });
        Moves {
            worked: Some(A),
            tries,
        }
    }

    #[test]
    fn every_later_release_reads_the_record_as_the_first_one_wrote_it() {
        let written = [
            &[1, 0][..],
            &[1; 32],
            &[1, 0],
            &[2; 32],
            &[1, 4, 0, 0, 0, 0, 0, 0, 0],
            &[9, 0, 0, 0, 0, 0, 0, 0],
            &[1],
        ];
        assert_eq!(stored::decode(&written.concat()), Ok(trying(Step::Started)));
        let accepted = [&[1, 0, 0, 0, 0][..], &[2; 32]].concat();
        let accepted: Accepted = stored::decode(&accepted).unwrap();
        assert_eq!(accepted.0, vec![B]);
    }

    #[test]
    fn a_core_that_was_started_and_left_no_word_is_not_started_again() {
        let (runs, left) = at_start(trying(Step::Next));
        assert_eq!((runs, &left), (Some(B), &trying(Step::Started)));
        let (runs, left) = at_start(left);
        let failed = trying(Step::Failed { why: UNSAID.into() });
        assert_eq!((runs, &left), (Some(A), &failed));
        let (runs, left) = at_start(left);
        assert_eq!((runs, left), (Some(A), failed));
        let done = Moves {
            worked: Some(B),
            tries: None,
        };
        assert_eq!(at_start(done.clone()), (Some(B), done));
    }

    #[test]
    fn a_start_runs_another_core_only_after_a_run_that_moved_the_record_on() {
        let next = |began: &Option<Moves>, left: &Moves| next_is_another(began.clone(), Some(left));
        let failed = |why: &str| trying(Step::Failed { why: why.into() });
        let worked = |core: BlobId| Moves {
            worked: Some(core),
            tries: None,
        };
        let on_a = Some(worked(A));
        for moved_in_place in [trying(Step::Next), trying(Step::Started), failed("no")] {
            assert!(next(&on_a, &moved_in_place), "{moved_in_place:?}");
            assert!(next(&None, &moved_in_place), "{moved_in_place:?}");
        }
        let on_b = Some(trying(Step::Next));
        assert!(next(&on_b, &trying(Step::Started)), "B left no word");
        assert!(next(&on_b, &failed("no")), "B said why");
        assert!(!next(&on_b, &trying(Step::Next)), "B is not here to run");
        assert!(!next(&on_b, &worked(B)), "B worked before it failed");
        let back_from_b = Some(trying(Step::Started));
        assert!(!next(&back_from_b, &failed(UNSAID)), "A failed after B");
        assert!(!next(&back_from_b, &trying(Step::Started)), "A never ran");
        let on_a_again = Some(failed("no"));
        assert!(!next(&on_a_again, &failed("no")), "A failed after B");
        assert!(!next(&on_a, &worked(A)));
        assert!(!next_is_another(None, None));
    }

    #[test]
    fn only_the_process_that_is_the_tried_core_says_how_it_went() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        assert_eq!(read(dir, Role::Node).unwrap(), None);
        choose(dir, Role::Node, B, Some(4), 9).unwrap();
        let mut chosen = trying(Step::Next);
        chosen.worked = None;
        assert_eq!(read(dir, Role::Node).unwrap(), Some(chosen.clone()));
        began(dir, Role::Node).unwrap();
        works(dir, Role::Node).unwrap();
        fails(dir, Role::Node, "no").unwrap();
        assert_eq!(read(dir, Role::Node).unwrap(), Some(chosen));
        assert_eq!(read(dir, Role::Halo).unwrap(), None);
        began(dir, Role::Halo).unwrap();
        let file_it_started_as = Moves {
            worked: None,
            tries: None,
        };
        assert_eq!(read(dir, Role::Halo).unwrap(), Some(file_it_started_as));
    }

    #[test]
    fn an_accepted_core_stays_accepted_beside_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(accepted(dir.path()).unwrap(), []);
        accept(dir.path(), &[A]).unwrap();
        accept(dir.path(), &[A, B]).unwrap();
        assert_eq!(accepted(dir.path()).unwrap(), [A, B]);
    }
}
