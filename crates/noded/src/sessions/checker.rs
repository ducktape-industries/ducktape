//! A session another node commits, checked by this member: each standing commit it did not make has
//! its players' signatures verified and is run again from its log in a confined process, and the first
//! input no key signed, or tick whose root its node forged, is told to the role until it is settled. A
//! validator tells the role how far it disputes none.
use std::path::{Path, PathBuf};
use std::sync::Arc;

use abi::carrier::sessions;
use abi::session::{Committed, Event, Log, Row, Sent, Session, Standing, input_statement};
use abi::version::Version;
use abi::{CryptoOp, CryptoReply, HostReply};
use session::Replayed;
use tokio::sync::watch;

use super::TARGET;
use super::chain::{
    Handed, Telling, a_block_carries, commit_overhead, first_kept, held, kept_commit, setting,
    speaks, submit, validators,
};
use super::process::Process;
use crate::{Context, Daemon, Error, Result, offload};

pub(super) fn proven(session: &Session, sent: &Sent, version: u64) -> bool {
    let begun = sent.scheme.began() <= version;
    if !begun {
        return false;
    }
    let as_the_role_asks = CryptoOp::Verify {
        scheme: sent.scheme,
        key: sent.key.clone(),
        namespace: abi::view_sign::VIEW_SIGN.as_bytes().to_vec(),
        message: input_statement(session, sent.seq, &sent.body),
        signature: sent.proof.clone(),
    };
    matches!(
        host::serve_crypto(as_the_role_asks),
        HostReply::Crypto(CryptoReply::Verified(true))
    )
}

pub(super) fn first_unsigned(log: &Log, version: u64) -> Option<(u64, u64)> {
    log.ticks.iter().enumerate().find_map(|(position, tick)| {
        let input = tick.inputs.iter().position(|input| match &input.event {
            Event::Sent(sent) => !proven(&log.session, sent, version),
            Event::Joined | Event::Left => false,
        })?;
        Some((position as u64, input as u64))
    })
}

pub(super) async fn unsigned_in(
    session: &Session,
    commit: u64,
    version: u64,
    log: Log,
) -> Result<(Log, Option<sessions::Act>)> {
    let (log, unsigned) = offload(move || {
        let unsigned = first_unsigned(&log, version);
        (log, unsigned)
    })
    .await?;
    let act = unsigned.map(|(position, input)| {
        tracing::warn!(target: TARGET, event = "session_unsigned", program = %session.program, room = %session.room, commit, position, input, "a session's node committed an input its player's key did not sign; settling it");
        sessions::Act::Unsigned {
            session: session.clone(),
            commit,
            position,
            input,
        }
    });
    Ok((log, act))
}

/// What a room's checker is told of the room.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Due {
    pub commits: u64,
    pub period: u64,
    pub ended: bool,
}

impl Due {
    pub(super) fn of(row: &Row) -> Due {
        Due {
            commits: row.commits,
            period: row.declared.commit_every,
            ended: row.ended,
        }
    }
}

pub(super) struct Kept(PathBuf);

impl Kept {
    pub(super) fn at(checks: &Path, session: &str) -> Kept {
        Kept(checks.join(format!("{session}.next")))
    }

    fn next(&self) -> u64 {
        std::fs::read(&self.0)
            .ok()
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
            .map_or(0, u64::from_le_bytes)
    }

    fn keep(&self, next: u64) -> std::io::Result<()> {
        if let Some(checks) = self.0.parent() {
            std::fs::create_dir_all(checks)?;
        }
        std::fs::write(&self.0, next.to_le_bytes())
    }
}

/// What a checker does after a look at a commit: goes on to the next, or stays until a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum After {
    Next,
    Block,
}

/// The commit a checker is at, kept across restarts. An error is this node's own fault, never the
/// commit's, so it passes nothing.
pub(super) struct Cursor {
    kept: Kept,
    pub at: u64,
}

impl Cursor {
    pub(super) fn new(kept: Kept) -> Cursor {
        let at = kept.next();
        Cursor { kept, at }
    }

    pub(super) fn after(&mut self, looked: &Result<After>) -> After {
        let passed = matches!(looked, Ok(After::Next));
        if !passed {
            return After::Block;
        }
        self.at += 1;
        if let Err(error) = self.kept.keep(self.at) {
            tracing::warn!(target: TARGET, event = "session_check_unkept", path = %self.kept.0.display(), next = self.at, %error, "this node will check a session's commits again when it restarts");
        }
        After::Next
    }
}

pub(super) async fn woken(
    after: After,
    now: &Due,
    due: &mut watch::Receiver<Due>,
    tips: &mut watch::Receiver<u64>,
) -> bool {
    let waits = after == After::Block;
    let through = now.ended && !waits;
    if through {
        return false;
    }
    tokio::select! {
        changed = due.changed() => changed.is_ok(),
        tip = tips.changed(), if waits => tip.is_ok(),
    }
}

pub(super) fn tells(checked: u64, told: u64, validators: usize) -> bool {
    checked.saturating_sub(told) >= validators as u64
}

/// What of a commit is looked at next: its players' proofs, then what its ticks run to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Proofs,
    Replay,
    Over,
}

/// What the role made of a fault it was told of; one whose program knows no such word refuses it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Told {
    Waits,
    Settled,
    Refused,
}

impl Stage {
    pub(super) fn after(self, told: Told) -> Option<After> {
        match (told, self) {
            (Told::Waits, _) => Some(After::Block),
            (Told::Refused, Stage::Replay) => None,
            (Told::Refused, Stage::Proofs | Stage::Over) | (Told::Settled, _) => Some(After::Next),
        }
    }
}

/// What one commit is found to be: nothing wrong with it, a fault to settle, or beyond checking.
enum Found {
    Passed,
    Fault(sessions::Act),
    Never(String),
}

struct Checker<E: Context> {
    daemon: Arc<Daemon<E>>,
    session: Session,
    dir: PathBuf,
    cursor: Cursor,
    stage: Stage,
    fault: Option<Telling>,
    process: Option<Process>,
    said: Option<String>,
    told: u64,
}

pub(super) async fn check<E: Context>(
    daemon: Arc<Daemon<E>>,
    session: Session,
    mut due: watch::Receiver<Due>,
) -> Due {
    let mut tips = daemon.tips.subscribe();
    let checks = daemon.dir.join("checks");
    let place = abi::hex(&super::decide::place(&session, &[]));
    let mut checker = Checker {
        dir: checks.join(&place),
        cursor: Cursor::new(Kept::at(&checks, &place)),
        daemon,
        session,
        stage: Stage::Proofs,
        fault: None,
        process: None,
        said: None,
        told: 0,
    };
    loop {
        let now = due.borrow_and_update().clone();
        let looked = checker.goes_on(&now).await;
        checker.process = None;
        let after = checker.says_checked(looked).await;
        if !woken(after, &now, &mut due, &mut tips).await {
            return now;
        }
    }
}

impl<E: Context> Checker<E> {
    async fn goes_on(&mut self, due: &Due) -> After {
        while self.cursor.at < due.commits {
            let stepped = self.step(due.period).await;
            if let Err(error) = &stepped {
                self.process = None;
                self.could_not(error);
            }
            if self.cursor.after(&stepped) == After::Block {
                return After::Block;
            }
            self.stage = Stage::Proofs;
            self.said = None;
        }
        After::Next
    }

    async fn says_checked(&mut self, after: After) -> After {
        let checked = self.cursor.at;
        let validators = validators(&self.daemon).unwrap_or_default();
        let validates = validators.contains(&self.daemon.identity);
        let is_due = validates && tells(checked, self.told, validators.len());
        let act = sessions::Act::Checked {
            session: self.session.clone(),
            commits: checked,
        };
        let says = is_due && speaks(&self.daemon, &act);
        if !says {
            return after;
        }
        match submit(&self.daemon, act).await {
            Handed::Taken | Handed::Refused(_) => {
                self.told = checked;
                after
            }
            Handed::Unsent => After::Block,
        }
    }

    fn could_not(&mut self, error: &Error) {
        let why = error.to_string();
        let said_already = self.said.as_ref() == Some(&why);
        if said_already {
            return;
        }
        tracing::warn!(target: TARGET, event = "session_unchecked", program = %self.session.program, room = %self.session.room, commit = self.cursor.at, reason = "node_fault", %error, "this node could not check a session's commit; it looks again at the next block");
        self.said = Some(why);
    }

    async fn step(&mut self, period: u64) -> Result<After> {
        loop {
            if self.fault.is_none() {
                match self.look().await? {
                    Found::Passed => return Ok(After::Next),
                    Found::Never(why) => {
                        tracing::warn!(target: TARGET, event = "session_unchecked", program = %self.session.program, room = %self.session.room, commit = self.cursor.at, reason = "beyond_checking", why, "no member can settle this commit of a session; passing over it");
                        return Ok(After::Next);
                    }
                    Found::Fault(act) => self.fault = Some(Telling::of(act)),
                }
            }
            let told = self.tell(period).await?;
            if told != Told::Waits {
                self.fault = None;
            }
            if let Some(after) = self.stage.after(told) {
                return Ok(after);
            }
        }
    }

    async fn tell(&mut self, period: u64) -> Result<Told> {
        let height = self.daemon.view()?.tip().height;
        let stands = kept_commit(&self.daemon, &self.session, self.cursor.at)
            .await?
            .is_some_and(|committed| committed.standing == Standing::Standing);
        let Some(fault) = self.fault.as_mut().filter(|_| stands) else {
            return Ok(Told::Settled);
        };
        let refused = match fault.due(height, period) {
            true => fault.tell(&self.daemon, height).await,
            false => None,
        };
        Ok(match refused {
            Some(_) => Told::Refused,
            None => Told::Waits,
        })
    }

    async fn look(&mut self) -> Result<Found> {
        let kept = first_kept(&self.daemon, &self.session, self.cursor.at).await?;
        let Some((index, committed)) = kept else {
            return Ok(Found::Never("the sessions role does not keep it".into()));
        };
        let passed_over = index != self.cursor.at;
        if passed_over {
            self.cursor.at = index;
            self.stage = Stage::Proofs;
        }
        let Committed {
            commit,
            by,
            height,
            standing,
        } = committed;
        let nothing_to_check = standing != Standing::Standing || by == self.daemon.identity;
        if nothing_to_check {
            return Ok(Found::Passed);
        }
        let Some(log) = held(&self.daemon, &commit.log).await? else {
            return Ok(Found::Never("the network names no such log".into()));
        };
        let log: Log = match abi::decode(&log) {
            Ok(log) => log,
            Err(fault) => return Ok(Found::Never(format!("its log does not decode: {fault}"))),
        };
        let (limits, setting) = setting(&self.daemon, &self.session.program)?;
        let reported = self
            .daemon
            .view()?
            .source()
            .runs(height, Version::RoomFaults);
        let judged = reported && self.stage == Stage::Proofs;
        let (log, unsigned) = match judged {
            true => unsigned_in(&self.session, index, setting.version, log).await?,
            false => (log, None),
        };
        self.stage = Stage::Replay;
        if let Some(unsigned) = unsigned {
            return Ok(Found::Fault(unsigned));
        }
        let Some(code) = held(&self.daemon, &commit.code).await? else {
            return Ok(Found::Never("the network names no such code".into()));
        };
        let process = match self.process.take() {
            Some(running) => running,
            None => Process::spawn(&self.dir)?,
        };
        let replayed = self
            .process
            .insert(process)
            .replay(code, setting, limits, commit.prev_root, log)
            .await?;
        match replayed {
            Err(why) => Ok(Found::Never(why)),
            Ok(Replayed::Matched { .. } | Replayed::Snapshot { .. }) => Ok(Found::Passed),
            Ok(Replayed::Diverged {
                position, state, ..
            }) => {
                self.stage = Stage::Over;
                self.forged(index, position, state.into_iter().collect())
            }
        }
    }

    fn forged(
        &self,
        commit: u64,
        position: u64,
        state: Vec<(Vec<u8>, Vec<u8>)>,
    ) -> Result<Found> {
        tracing::warn!(target: TARGET, event = "session_forged", program = %self.session.program, room = %self.session.room, commit, position, "a session's node committed a tick to a root its code does not run to; settling it");
        let settle = sessions::Act::Settle {
            session: self.session.clone(),
            commit,
            position,
            state,
        };
        let overhead = commit_overhead(&self.daemon)?;
        let carried = a_block_carries(overhead, abi::encode(&settle).len());
        Ok(match carried {
            true => Found::Fault(settle),
            false => Found::Never(
                "it is forged, and the state its settlement shows is longer than a block".into(),
            ),
        })
    }
}
