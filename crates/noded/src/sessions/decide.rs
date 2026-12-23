//! What the sessions worker does after a block, decided from what the role says alone: claim an
//! open session when this member's turn has come, lead one the role names it for, pass a led
//! session its new row, and stop leading one the role no longer names it for.
use std::collections::{BTreeMap, BTreeSet};

use abi::session::{Row, Session};
use sha2::{Digest as _, Sha256};

pub(crate) struct Reading {
    pub height: u64,
    pub members: Vec<Vec<u8>>,
    pub sessions: Vec<(Session, Row)>,
}

impl Reading {
    /// The key of the node the role names to lead each session that has a leader.
    pub fn leaders(&self) -> BTreeMap<Session, Vec<u8>> {
        self.sessions
            .iter()
            .filter_map(|(session, row)| Some((session.clone(), row.leader.clone()?)))
            .collect()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Claim(Session),
    Lead(Session, Row),
    Follow(Session, Row),
    Stop(Session),
}

pub(crate) fn steps(reading: &Reading, me: &[u8], leading: &BTreeSet<Session>) -> Vec<Step> {
    let mut steps = Vec::new();
    for (session, row) in &reading.sessions {
        let led_by_me = row.leader.as_deref() == Some(me);
        let led_here = leading.contains(session);
        let step = match (led_by_me, led_here) {
            (true, false) => Some(Step::Lead(session.clone(), row.clone())),
            (true, true) => Some(Step::Follow(session.clone(), row.clone())),
            (false, true) => Some(Step::Stop(session.clone())),
            (false, false) => (!row.ended && my_turn(reading, session, row, me))
                .then(|| Step::Claim(session.clone())),
        };
        steps.extend(step);
    }
    let listed: BTreeSet<&Session> = reading
        .sessions
        .iter()
        .map(|(session, _)| session)
        .collect();
    for session in leading {
        if !listed.contains(session) {
            steps.push(Step::Stop(session.clone()));
        }
    }
    steps
}

/// Open since: the declaration or the last release with no leader, else two missed commit
/// periods after the leader last claimed or committed.
fn open_since(row: &Row) -> u64 {
    let lapse = row.declared.commit_every.saturating_mul(2);
    match row.leader {
        None => row.since,
        Some(_) => row.since.saturating_add(lapse),
    }
}

/// Each member waits its rank in the session's order of members, one commit period a place, so
/// one claims first and the others claim only if it does not.
fn my_turn(reading: &Reading, session: &Session, row: &Row, me: &[u8]) -> bool {
    let open = open_since(row);
    let Some(rank) = rank(&reading.members, session, me) else {
        return false;
    };
    let waited = reading.height.saturating_sub(open);
    let opened = reading.height > open || row.leader.is_none();
    let reached = waited >= (rank as u64).saturating_mul(row.declared.commit_every);
    opened && reached
}

fn rank(members: &[Vec<u8>], session: &Session, me: &[u8]) -> Option<usize> {
    let mut order: Vec<([u8; 32], &[u8])> = members
        .iter()
        .map(|key| (place(session, key), key.as_slice()))
        .collect();
    order.sort();
    order.iter().position(|(_, key)| *key == me)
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
