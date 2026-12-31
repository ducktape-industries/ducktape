//! What a coordinator that updates itself leaves for its operator, for a script of theirs to read: `updates.json` in its
//! workspace, written whole as it starts and each time it looked for a release. And the operator's word for the release
//! that waits there, on which alone a coordinator moves that `follow_core = false` holds.
use node_home::Workspace;
use node_home::adopted::moves::{self, Step};
use node_home::adopted::{self, Role};
use serde::{Deserialize, Serialize};

use super::{Daily, Next, TARGET, said};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Updates {
    runs: Build,
    /// The time of day (UTC) it moves at.
    moves_at: String,
    #[serde(flatten)]
    looked: Looked,
    /// The release that did not work here, until a later one does.
    went_back: Option<WentBack>,
}

/// Nulls in a build that names no commit.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Build {
    number: Option<u64>,
    commit: Option<String>,
}

/// What the last look for a release came to: both null where none is later.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Looked {
    /// The release that passed its trial here and is next.
    waits: Option<Waits>,
    /// Why it took none.
    untaken: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Waits {
    number: u64,
    commit: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct WentBack {
    number: Option<u64>,
    why: String,
}

impl Looked {
    pub(super) fn waits(Next { number, commit, .. }: &Next) -> Looked {
        let (number, commit) = (*number, commit.clone());
        Looked {
            waits: Some(Waits { number, commit }),
            untaken: None,
        }
    }

    pub(super) fn untaken(why: &str) -> Looked {
        Looked {
            waits: None,
            untaken: Some(why.to_owned()),
        }
    }
}

/// Leaves for the operator what a look came to. A coordinator goes on where it cannot: its log says the same.
pub(super) fn looked(workspace: &Workspace, at: Daily, looked: Looked) {
    unkept(left(workspace, at, |_, _| looked));
}

/// Leaves what a start knows, and what the last look came to as it stands: no look was had since.
pub(super) fn starts(workspace: &Workspace, at: Daily) {
    let still = |runs: &Build, went_back: Option<&WentBack>| {
        let last = last(workspace).unwrap_or_else(|error| {
            tracing::warn!(target: TARGET, event = "updates_unread", error, "updates.json does not read, so it says nothing of a release until the next look");
            None
        });
        let mut looked = last.map(|last| last.looked).unwrap_or_default();
        looked.waits = looked.waits.filter(|waits| {
            let number = Some(waits.number);
            let failed_here = went_back.is_some_and(|went_back| went_back.number == number);
            number > runs.number && !failed_here
        });
        looked
    };
    unkept(left(workspace, at, still));
}

fn unkept(left: Result<(), String>) {
    if let Err(error) = left {
        tracing::error!(target: TARGET, event = "updates_unkept", error, "updates.json could not be written, so it says what an earlier look came to");
    }
}

fn last(workspace: &Workspace) -> Result<Option<Updates>, String> {
    let updates = workspace.updates().map_err(said)?;
    let read = updates.map(|updates| serde_json::from_slice(&updates));
    read.transpose().map_err(said)
}

fn left(
    workspace: &Workspace,
    at: Daily,
    looked: impl FnOnce(&Build, Option<&WentBack>) -> Looked,
) -> Result<(), String> {
    let went_back = moves::went_back(workspace.dir(), Role::Halo).map_err(said)?;
    let went_back = went_back.and_then(|tried| match tried.step {
        Step::Failed { why } => {
            let number = tried.decision;
            Some(WentBack { number, why })
        }
        Step::Next | Step::Started => None,
    });
    let runs = Build {
        number: node_home::build_time(),
        commit: node_home::build_commit().map(str::to_owned),
    };
    let updates = Updates {
        looked: looked(&runs, went_back.as_ref()),
        runs,
        moves_at: at.to_string(),
        went_back,
    };
    let updates = serde_json::to_vec_pretty(&updates).map_err(said)?;
    workspace.write_updates(&updates).map_err(said)
}

/// The operator's word that this workspace's coordinator may move to the release that waits there, by its commit.
/// Answers the time of day (UTC) it moves at.
pub fn accept(workspace: &Workspace, commit: &str) -> Result<String, String> {
    let last = last(workspace)?.ok_or("this workspace's coordinator updates nothing by itself")?;
    let waits = last.looked.waits.ok_or("no release waits here")?;
    if waits.commit != commit {
        let waiting = waits.commit;
        return Err(format!(
            "the release that waits here is of commit {waiting}"
        ));
    }
    let core = adopted::taken(workspace.dir(), Role::Halo, waits.number).map_err(said)?;
    let core = core.ok_or("the release that waited here left this workspace")?;
    moves::accept(workspace.dir(), &[core]).map_err(said)?;
    Ok(last.moves_at)
}

/// Takes back every word given, up to the moment the coordinator moves.
pub fn accept_none(workspace: &Workspace) -> Result<(), String> {
    moves::accepts_none(workspace.dir()).map_err(said)
}
