//! A session another node commits, checked by this member: each standing commit it did not make
//! is run again from its log in a confined process of its own, and the first tick whose root
//! its node forged is settled on chain with the state that tick ran from.
use std::path::Path;
use std::sync::Arc;

use abi::ProgramId;
use abi::session::{Committed, Op, Row, Session, Standing};
use session::Replayed;
use tokio::sync::watch;

use super::leader::{blob_body, commit_at, log_of};
use super::process::Process;
use super::{TARGET, submit};
use crate::{Context, Daemon, Result};

pub(crate) async fn check<E: Context>(
    daemon: Arc<Daemon<E>>,
    role: ProgramId,
    session: Session,
    mut rows: watch::Receiver<(u64, Row)>,
) {
    let dir = daemon
        .dir
        .join("checks")
        .join(abi::hex(&super::decide::place(&session, &[])));
    let mut process = None;
    let mut next = 0;
    let mut unchecked: u64 = 0;
    loop {
        let commits = rows.borrow_and_update().1.commits;
        while next < commits {
            match checked(&daemon, &role, &session, &dir, &mut process, next).await {
                Ok(()) => {
                    next += 1;
                    unchecked = 0;
                }
                Err(error) => {
                    process = None;
                    unchecked += 1;
                    if unchecked.is_power_of_two() {
                        tracing::warn!(target: TARGET, event = "session_unchecked", program = %session.program, room = %session.room, commit = next, attempts = unchecked, %error, "this node could not check a session's commit");
                    }
                    break;
                }
            }
        }
        if rows.changed().await.is_err() {
            return;
        }
    }
}

async fn checked<E: Context>(
    daemon: &Daemon<E>,
    role: &ProgramId,
    session: &Session,
    dir: &Path,
    process: &mut Option<Process>,
    index: u64,
) -> Result<()> {
    let Committed {
        commit,
        by,
        standing,
        ..
    } = commit_at(daemon, role, session, index).await?;
    if standing != Standing::Standing || by == daemon.identity {
        return Ok(());
    }
    let log = log_of(daemon, &commit).await?;
    let code = blob_body(daemon, &commit.code).await?;
    let (limits, network) = {
        let view = daemon.view()?;
        let source = view.source();
        (source.limits(), source.network().to_vec())
    };
    let running = match process.take() {
        Some(running) => running,
        None => Process::spawn(dir)?,
    };
    let running = process.insert(running);
    let replayed = running
        .replay(
            code,
            network,
            session.program.clone(),
            limits,
            commit.prev_root,
            log,
        )
        .await?;
    let Replayed::Diverged {
        position, state, ..
    } = replayed
    else {
        return Ok(());
    };
    tracing::warn!(target: TARGET, event = "session_forged", program = %session.program, room = %session.room, commit = index, position, "a session's node committed a tick to a root its code does not run to; settling it");
    let settle = Op::Settle {
        session: session.clone(),
        commit: index,
        position,
        state: state.into_iter().collect(),
    };
    submit(daemon, role, &settle).await;
    Ok(())
}
