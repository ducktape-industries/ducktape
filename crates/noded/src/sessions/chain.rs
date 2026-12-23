//! What the sessions worker reads of the chain (the sessions role, identity, held blobs) and what it
//! sends the role, signed by the node's key, with what became of it.
use abi::carrier::{self, sessions};
use abi::session::{Commit, Committed, Log, Session};
use abi::{BlobId, Origin, Outcome};
use host::Layer;
use node::{Block, Frame, Preconfirm, Signing as _, Source};

use super::TARGET;
use super::listing::{Answered, PAGE};
use crate::live::Local;
use crate::{Context, Daemon, Error, Result};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Handed {
    Taken,
    Refused(String),
    Unsent,
}

fn framed<E: Context>(daemon: &Daemon<E>, payload: Vec<u8>) -> Result<Vec<u8>> {
    let tip = daemon.view()?.tip();
    let frame = Frame::sign(
        &daemon.key,
        &daemon.descriptor.id(),
        tip,
        None,
        carrier::PROGRAM,
        payload,
    );
    Ok(frame.encode())
}

pub(super) async fn submit<E: Context>(daemon: &Daemon<E>, act: sessions::Act) -> Handed {
    let frame = match framed(daemon, abi::encode(&carrier::Act::Sessions(act))) {
        Ok(frame) => frame,
        Err(error) => {
            tracing::warn!(target: TARGET, event = "sessions_unsent", reason = "node_stopped", %error, "the sessions role was not told");
            return Handed::Unsent;
        }
    };
    let submitted = daemon.submit(frame, Source::Client, Preconfirm::On).await;
    let unsent = match submitted {
        Ok(Ok(taken)) => {
            let predicted = taken.into_prediction().map(|receipt| receipt.outcome);
            let Some(Outcome::Rejected(refusal)) = predicted else {
                return Handed::Taken;
            };
            let refused = refusal.to_string();
            tracing::info!(target: TARGET, event = "sessions_refused", reason = "role_refused", refused, "the sessions role refuses this node");
            return Handed::Refused(refused);
        }
        Ok(Err(refusal)) => refusal.to_string(),
        Err(error) => error.to_string(),
    };
    tracing::warn!(target: TARGET, event = "sessions_unsent", reason = "frame_refused", unsent, "the sessions role was not told");
    Handed::Unsent
}

/// One act the role is told until the chain shows what became of it: again once a commit period
/// passed with no word, or at the next block where it was not taken, up to a second refusal in a row.
/// Then it is told `instead`, if there is one.
pub(super) struct Telling {
    pub act: sessions::Act,
    instead: Option<sessions::Act>,
    told: Option<u64>,
    refused: bool,
}

impl Telling {
    pub(super) fn of(act: sessions::Act) -> Telling {
        Telling {
            act,
            instead: None,
            told: None,
            refused: false,
        }
    }

    pub(super) fn failing_that(self, instead: sessions::Act) -> Telling {
        Telling {
            instead: Some(instead),
            ..self
        }
    }

    pub(super) fn due(&self, height: u64, period: u64) -> bool {
        self.told
            .is_none_or(|told| height >= told.saturating_add(period))
    }

    pub(super) fn heard(&mut self, handed: Handed, height: u64) -> Option<String> {
        let refused_before = std::mem::replace(&mut self.refused, false);
        self.told = None;
        match handed {
            Handed::Taken => {
                self.told = Some(height);
                None
            }
            Handed::Unsent => None,
            Handed::Refused(why) if refused_before => match self.instead.take() {
                Some(instead) => {
                    self.act = instead;
                    None
                }
                None => Some(why),
            },
            Handed::Refused(_) => {
                self.refused = true;
                None
            }
        }
    }

    pub(super) async fn tell<E: Context>(
        &mut self,
        daemon: &Daemon<E>,
        height: u64,
    ) -> Option<String> {
        let handed = submit(daemon, self.act.clone()).await;
        self.heard(handed, height)
    }
}

pub(super) fn setting<E: Context>(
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
    Ok((source.founded_limits(), setting))
}

pub(super) fn speaks<E: Context>(daemon: &Daemon<E>, act: &sessions::Act) -> bool {
    let Ok(view) = daemon.view() else {
        return false;
    };
    let payload = abi::encode(&carrier::Act::Sessions(act.clone()));
    view.source()
        .next_version()
        .is_ok_and(|version| abi::began::decode_at::<carrier::Act>(&payload, version).is_ok())
}

pub(super) fn commit_overhead<E: Context>(daemon: &Daemon<E>) -> Result<usize> {
    let role_and_act = vec![0; 2];
    Ok(framed(daemon, role_and_act)?.len())
}

pub(super) fn a_block_carries(overhead: usize, log: usize) -> bool {
    Block::carries_length(overhead + log)
}

pub(super) async fn ask<E: Context>(
    daemon: &Daemon<E>,
    read: sessions::Read,
) -> Result<sessions::Answer> {
    match carried(daemon, carrier::Read::Sessions(read)).await? {
        carrier::Answer::Sessions(answer) => Ok(answer),
        _ => Err(Error::Corrupt(
            "the sessions role answered with another role's answer".into(),
        )),
    }
}

pub(super) async fn listed<E: Context>(
    daemon: &Daemon<E>,
    after: Option<Session>,
) -> Result<Answered> {
    let view = daemon.view()?;
    let read = carrier::Read::Sessions(sessions::Read::Sessions { after, limit: PAGE });
    let (answer, reads) = view.source().carried(daemon.now(), read).await?;
    let answer = answer.map_err(Error::Refused)?;
    match abi::decode(&answer).map_err(Error::Decode)? {
        carrier::Answer::Sessions(sessions::Answer::Sessions(rows)) => Ok(Answered {
            at: view.tip().height,
            reads,
            rows,
        }),
        _ => Err(Error::Corrupt(
            "the sessions role answered its list with something else".into(),
        )),
    }
}

async fn carried<E: Context>(daemon: &Daemon<E>, read: carrier::Read) -> Result<carrier::Answer> {
    let view = daemon.view()?;
    let answer = view
        .source()
        .query(
            Layer::Confirmed,
            daemon.now(),
            Origin::System,
            carrier::PROGRAM,
            abi::encode(&read),
        )
        .await?
        .map_err(Error::Refused)?;
    abi::decode(&answer).map_err(Error::Decode)
}

pub(super) async fn key_account<E: Context>(daemon: &Daemon<E>, key: &[u8]) -> Result<Option<u64>> {
    account(daemon, carrier::identity::Read::Account(key.to_vec())).await
}

async fn account<E: Context>(
    daemon: &Daemon<E>,
    read: carrier::identity::Read,
) -> Result<Option<u64>> {
    match carried(daemon, carrier::Read::Identity(read)).await? {
        carrier::Answer::Identity(carrier::identity::Answer::Account(account)) => Ok(account),
        _ => Err(Error::Session(
            "the identity role answered with something else".into(),
        )),
    }
}

pub(super) async fn room_relay<E: Context>(
    daemon: &Daemon<E>,
    session: &Session,
) -> Result<(Local, String)> {
    let program = &session.program;
    let asked = carrier::identity::Read::OfProgram(program.clone());
    let account = account(daemon, asked)
        .await?
        .ok_or_else(|| Error::Session(format!("{program} holds no account to lead a room as")))?;
    let namespace = format!("{}/{program}/{}", daemon.live.chain_id(), session.room);
    Ok((daemon.live.open_local(account), namespace))
}

pub(super) async fn held<E: Context>(daemon: &Daemon<E>, id: &BlobId) -> Result<Option<Vec<u8>>> {
    let view = daemon.view()?;
    let Some(framed) = view.source().blob(id, daemon.now()).await? else {
        return Ok(None);
    };
    let (_, body) = blob::parse(&framed)
        .ok_or_else(|| Error::Corrupt(format!("blob {id:?} does not parse")))?;
    Ok(Some(body.to_vec()))
}

pub(super) async fn blob_body<E: Context>(daemon: &Daemon<E>, id: &BlobId) -> Result<Vec<u8>> {
    held(daemon, id)
        .await?
        .ok_or_else(|| Error::Session(format!("this network names no blob {id:?}")))
}

pub(super) async fn log_of<E: Context>(daemon: &Daemon<E>, commit: &Commit) -> Result<Log> {
    abi::decode(&blob_body(daemon, &commit.log).await?).map_err(Error::Decode)
}

pub(super) async fn first_kept<E: Context>(
    daemon: &Daemon<E>,
    session: &Session,
    from: u64,
) -> Result<Option<(u64, Committed)>> {
    let read = sessions::Read::Commits {
        session: session.clone(),
        after: from.checked_sub(1),
        limit: 1,
    };
    match ask(daemon, read).await? {
        sessions::Answer::Commits(page) => Ok(page.into_iter().next()),
        _ => Err(Error::Session(
            "the sessions role answered commits with something else".into(),
        )),
    }
}

pub(super) async fn kept_commit<E: Context>(
    daemon: &Daemon<E>,
    session: &Session,
    index: u64,
) -> Result<Option<Committed>> {
    let kept = first_kept(daemon, session, index).await?;
    Ok(kept
        .filter(|(at, _)| *at == index)
        .map(|(_, committed)| committed))
}

pub(super) async fn commit_at<E: Context>(
    daemon: &Daemon<E>,
    session: &Session,
    index: u64,
) -> Result<Committed> {
    kept_commit(daemon, session, index)
        .await?
        .ok_or_else(|| Error::Session(format!("commit {index} is not kept")))
}

pub(super) fn validators<E: Context>(daemon: &Daemon<E>) -> Result<Vec<Vec<u8>>> {
    let view = daemon.view()?;
    let epoch = daemon.network.epoch_after(view.tip().height);
    Ok(view.source().epoch_validators(epoch)?.unwrap_or_default())
}
