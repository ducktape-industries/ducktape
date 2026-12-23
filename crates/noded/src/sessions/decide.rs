//! What the sessions worker does for one open session after a block, decided from what the role says
//! of it and what this node knows of it: claim it when this member's turn has come, lead it, pass its
//! leader the new row, listen for a player where nobody plays, or stop.
use std::collections::BTreeMap;

use abi::session::{Row, Session};
use abi::{BlobId, ProgramId};
use sha2::{Digest as _, Sha256};

use crate::live::Leaders;

pub(crate) struct Now {
    pub height: u64,
    pub me: Vec<u8>,
    pub members: Vec<Vec<u8>>,
    pub programs: BTreeMap<ProgramId, BlobId>,
}

#[derive(Clone, Debug)]
pub(crate) struct Known {
    pub row: Row,
    pub stuck: Option<BlobId>,
    pub refused: bool,
    pub claimed: Option<u64>,
    pub called: Option<u64>,
}

pub(crate) fn leaders<'a>(rows: impl Iterator<Item = (&'a Session, &'a Row)>) -> Leaders {
    rows.filter_map(|(session, row)| Some((session.clone(), row.leader.clone()?)))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Doing {
    Nothing,
    Leading,
    Leaving,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Stay,
    Listen,
    Claim,
    Lead(BlobId),
    Follow(BlobId),
    Leave,
    Stop,
}

impl Known {
    pub(crate) fn new(row: Row) -> Known {
        Known {
            row,
            stuck: None,
            refused: false,
            claimed: None,
            called: None,
        }
    }

    pub(crate) fn takes(&mut self, row: Row) {
        let unled_still = self.row.leader.is_none() && row.leader.is_none();
        let opened_again = unled_still && row.since != self.row.since;
        let mended = opened_again || row.commits > self.row.commits;
        if mended {
            self.stuck = None;
        }
        if row.since != self.row.since {
            self.claimed = None;
            self.called = None;
        }
        self.row = row;
        self.refused = false;
    }

    pub(crate) fn step(&self, now: &Now, session: &Session, doing: Doing) -> Step {
        let named = self.row.leader.as_deref() == Some(now.me.as_slice());
        let runs = now.programs.get(&session.program).copied();
        match (named, doing, runs) {
            (true, Doing::Nothing, Some(code)) => Step::Lead(code),
            (true, Doing::Leading, Some(code)) => Step::Follow(code),
            (true, Doing::Leaving, _) => Step::Leave,
            (true, Doing::Leading, None) | (false, Doing::Leading | Doing::Leaving, _) => {
                Step::Stop
            }
            (false, Doing::Nothing, Some(code)) => self.unled(now, session, code),
            (_, Doing::Nothing, None) => Step::Stay,
        }
    }

    fn unled(&self, now: &Now, session: &Session, code: BlobId) -> Step {
        let gave_up = self.stuck == Some(code) || self.refused;
        let Some(rank) = rank(&now.members, session, &now.me) else {
            return Step::Stay;
        };
        if gave_up {
            return Step::Stay;
        }
        let period = self.row.declared.commit_every;
        let asked_lately = self
            .claimed
            .is_some_and(|at| now.height < at.saturating_add(period));
        let turn = rank.saturating_mul(period);
        let open = match &self.row.leader {
            None => self.row.since.saturating_add(turn),
            Some(leader) => {
                let lapses = self.row.since.saturating_add(period.saturating_mul(2));
                let silent_when_idle =
                    self.row.tip.present.is_empty() && now.members.contains(leader);
                let from = match (silent_when_idle, self.called) {
                    (false, _) => lapses,
                    (true, Some(called)) => lapses.max(called.saturating_add(period)),
                    (true, None) if now.height > lapses => return Step::Listen,
                    (true, None) => return Step::Stay,
                };
                from.saturating_add(turn).saturating_add(1)
            }
        };
        match now.height >= open && !asked_lately {
            true => Step::Claim,
            false => Step::Stay,
        }
    }
}

fn rank(members: &[Vec<u8>], session: &Session, me: &[u8]) -> Option<u64> {
    if !members.iter().any(|key| key == me) {
        return None;
    }
    let mine = place(session, me);
    let before = members
        .iter()
        .filter(|key| place(session, key) < mine)
        .count();
    Some(before as u64)
}

pub(crate) fn place(session: &Session, key: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(session.program.as_bytes());
    hasher.update([0]);
    hasher.update(session.room.as_bytes());
    hasher.update([0]);
    hasher.update(key);
    hasher.finalize().into()
}
