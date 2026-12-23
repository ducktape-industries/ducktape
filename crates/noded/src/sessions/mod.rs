//! The node's sessions worker: after each applied block it reads the sessions role, claims the
//! open sessions this member's turn reaches, leads the ones the role names it for (`leader.rs`)
//! and checks the others' commits (`checker.rs`), each in a confined process (`process.rs`).
mod checker;
mod decide;
mod leader;
mod process;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use abi::carrier::{self, sessions};
use abi::session::{Row, Session};
use abi::{Origin, role};
use commonware_runtime::Handle;
use host::Layer;
use node::{Frame, Preconfirm, Signing as _, Source};
use tokio::sync::watch;

use crate::{Context, Daemon, Error, Result};

pub(crate) use decide::{Reading, Step, steps};

const TARGET: &str = "ducktape::sessions";
const PAGE: u32 = 64;

pub fn spawn<E: Context>(daemon: Arc<Daemon<E>>) -> Handle<()> {
    daemon
        .context
        .child("sessions")
        .spawn(move |_| work(daemon))
}

fn setting<E: Context>(
    daemon: &Daemon<E>,
    program: &str,
) -> Result<(runtime::Limits, session::Setting)> {
    let view = daemon.view()?;
    let source = view.source();
    let setting = session::Setting {
        network: source.network().to_vec(),
        program: program.to_owned(),
        version: source.next_version()?,
    };
    Ok((source.limits(), setting))
}

struct Led {
    rows: watch::Sender<(u64, Row)>,
}

async fn work<E: Context>(daemon: Arc<Daemon<E>>) {
    let mut tips = daemon.tips.subscribe();
    let mut led: BTreeMap<Session, Led> = BTreeMap::new();
    let mut claimed: BTreeMap<Session, u64> = BTreeMap::new();
    let mut quit: BTreeSet<Session> = BTreeSet::new();
    let mut checks: BTreeMap<Session, watch::Sender<(u64, Row)>> = BTreeMap::new();
    let mut unread: u64 = 0;
    loop {
        if tips.changed().await.is_err() {
            return;
        }
        let reading = match read(&daemon).await {
            Ok(Some(reading)) => reading,
            Ok(None) => {
                daemon.live.led(BTreeMap::new());
                continue;
            }
            Err(error) => {
                unread += 1;
                if unread.is_power_of_two() {
                    tracing::warn!(target: TARGET, event = "sessions_unread", attempts = unread, reason = "sessions_query_failed", %error, "the sessions worker could not read the sessions role");
                }
                continue;
            }
        };
        unread = 0;
        daemon.live.led(reading.leaders());
        let leading = led.keys().chain(&quit).cloned().collect();
        for step in steps(&reading, &daemon.identity, &leading) {
            match step {
                Step::Claim(session) => claim(&daemon, &reading, &mut claimed, session).await,
                Step::Lead(session, row) => {
                    let (rows, watching) = watch::channel((reading.height, row));
                    let daemon = daemon.clone();
                    let leading = session.clone();
                    daemon
                        .context
                        .child("session")
                        .spawn(move |_| leader::lead(daemon.clone(), leading, watching));
                    led.insert(session, Led { rows });
                }
                Step::Follow(session, row) => {
                    let Some(leading) = led.get(&session) else {
                        continue;
                    };
                    if !leading.rows.is_closed() {
                        leading.rows.send_replace((reading.height, row));
                        continue;
                    }
                    led.remove(&session);
                    quit.insert(session.clone());
                    submit(&daemon, sessions::Act::Release(session)).await;
                }
                Step::Stop(session) => {
                    led.remove(&session);
                    quit.remove(&session);
                }
            }
        }
        keep_checks(&daemon, &reading, &mut checks);
    }
}

fn keep_checks<E: Context>(
    daemon: &Arc<Daemon<E>>,
    reading: &Reading,
    checks: &mut BTreeMap<Session, watch::Sender<(u64, Row)>>,
) {
    let member = reading.members.contains(&daemon.identity);
    let listed: BTreeMap<&Session, &Row> = reading
        .sessions
        .iter()
        .map(|(session, row)| (session, row))
        .collect();
    checks.retain(|session, _| member && listed.contains_key(session));
    if !member {
        return;
    }
    for (session, row) in listed {
        let told = (reading.height, row.clone());
        if let Some(rows) = checks.get(session) {
            rows.send_replace(told);
            continue;
        }
        let (rows, watching) = watch::channel(told);
        let daemon = daemon.clone();
        let checking = session.clone();
        daemon
            .context
            .child("check")
            .spawn(move |_| checker::check(daemon.clone(), checking, watching));
        checks.insert(session.clone(), rows);
    }
}

async fn claim<E: Context>(
    daemon: &Daemon<E>,
    reading: &Reading,
    claimed: &mut BTreeMap<Session, u64>,
    session: Session,
) {
    let commit_every = reading
        .sessions
        .iter()
        .find(|(each, _)| *each == session)
        .map_or(1, |(_, row)| row.declared.commit_every);
    let asked_lately = claimed
        .get(&session)
        .is_some_and(|at| reading.height < at.saturating_add(commit_every));
    if asked_lately {
        return;
    }
    claimed.insert(session.clone(), reading.height);
    submit(daemon, sessions::Act::Claim(session)).await;
}

/// Signs `act` for the sessions role with the node's key and hands it to the pool; what the role
/// made of it the next reading shows.
pub(crate) async fn submit<E: Context>(daemon: &Daemon<E>, act: sessions::Act) {
    let frame = match daemon.view() {
        Ok(view) => Frame::sign(
            &daemon.key,
            &daemon.descriptor.id(),
            view.tip(),
            None,
            carrier::PROGRAM,
            abi::encode(&carrier::Act::Sessions(act)),
        ),
        Err(error) => {
            tracing::debug!(target: TARGET, event = "sessions_unsigned", reason = "node_stopped", %error);
            return;
        }
    };
    let submitted = daemon
        .submit(frame.encode(), Source::Client, Preconfirm::Off)
        .await;
    let refused = match submitted {
        Ok(Ok(_)) => return,
        Ok(Err(refusal)) => refusal.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::debug!(target: TARGET, event = "sessions_unsent", reason = "frame_refused", refused);
}

pub(crate) async fn ask<E: Context>(
    daemon: &Daemon<E>,
    read: sessions::Read,
) -> Result<sessions::Answer> {
    let view = daemon.view()?;
    let answer = view
        .source()
        .query(
            Layer::Confirmed,
            daemon.now(),
            Origin::System,
            carrier::PROGRAM,
            abi::encode(&carrier::Read::Sessions(read)),
        )
        .await?
        .map_err(Error::Refused)?;
    match abi::decode(&answer).map_err(Error::Decode)? {
        carrier::Answer::Sessions(answer) => Ok(answer),
        _ => Err(Error::Corrupt(
            "the sessions role answered with another role's answer".into(),
        )),
    }
}

async fn read<E: Context>(daemon: &Daemon<E>) -> Result<Option<Reading>> {
    let view = daemon.view()?;
    let source = view.source();
    if source.roles().get(role::SESSIONS).is_none() {
        return Ok(None);
    }
    let height = view.tip().height;
    let epoch = daemon.network.epoch_after(height);
    let members = source
        .epoch_members(epoch)?
        .unwrap_or_default()
        .into_iter()
        .map(|member| member.key)
        .collect();
    let mut sessions = Vec::new();
    let mut after = None;
    loop {
        let read = sessions::Read::Sessions {
            after: after.clone(),
            limit: PAGE,
        };
        let sessions::Answer::Sessions(page) = ask(daemon, read).await? else {
            return Err(Error::Corrupt(
                "the sessions role answered a listing with something else".into(),
            ));
        };
        let full = page.len() as u32 == PAGE;
        after = page.last().map(|(session, _)| session.clone());
        sessions.extend(page);
        if !full {
            break;
        }
    }
    Ok(Some(Reading {
        height,
        members,
        sessions,
    }))
}
