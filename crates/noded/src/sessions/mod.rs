//! The node's sessions worker: it follows the sessions role's list by what each applied block wrote
//! (`listing.rs`), claims the rooms this member's turn reaches, leads the ones the role names it for
//! (`leader.rs`), checks the others' commits (`checker.rs`) and tells the role why it stopped leading.
mod arrivals;
mod chain;
mod checker;
mod decide;
mod leader;
mod listing;
mod process;
mod room;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;

use abi::carrier::sessions;
use abi::session::{Row, Session};
use abi::{BlobId, ProgramId, role};
use commonware_runtime::Handle;
use state::Writes;
use tokio::sync::{mpsc, oneshot, watch};

use chain::{Handed, Telling, listed, speaks, submit};
use checker::Due;
use decide::{Doing, Known, Now, Step, leaders};
use leader::{Ended, Turn};
use listing::Listing;

use crate::{Context, Daemon, Result};

const TARGET: &str = "ducktape::sessions";

/// All the worker hears, in one mailbox.
pub(crate) struct Heard(Event);

enum Event {
    /// A block the writer applied, with everything it wrote.
    Applied { height: u64, writes: Arc<Writes> },
    /// What this node's own work on a session came to.
    Of(Session, News),
}

enum News {
    Called,
    Left(BlobId, Ended),
    Checked(Due),
}

impl Heard {
    pub(crate) fn applied(height: u64, writes: Arc<Writes>) -> Heard {
        Heard(Event::Applied { height, writes })
    }

    fn of(session: Session, news: News) -> Heard {
        Heard(Event::Of(session, news))
    }
}

pub(crate) fn spawn<E: Context>(
    daemon: Arc<Daemon<E>>,
    heard: mpsc::UnboundedReceiver<Heard>,
) -> Handle<()> {
    daemon
        .context
        .child("sessions")
        .spawn(move |_| work(daemon, heard))
}

enum Lead {
    Serving(watch::Sender<Turn>),
    Leaving(Box<Telling>),
}

struct Open {
    known: Known,
    lead: Option<Lead>,
    hearing: Option<oneshot::Sender<()>>,
}

impl Open {
    fn doing(&self) -> Doing {
        match &self.lead {
            None => Doing::Nothing,
            Some(Lead::Serving(_)) => Doing::Leading,
            Some(Lead::Leaving(_)) => Doing::Leaving,
        }
    }
}

struct Worker<E: Context> {
    daemon: Arc<Daemon<E>>,
    role: Option<ProgramId>,
    listing: Listing,
    open: BTreeMap<Session, Open>,
    checks: BTreeMap<Session, watch::Sender<Due>>,
    unread: u64,
}

async fn work<E: Context>(daemon: Arc<Daemon<E>>, mut heard: mpsc::UnboundedReceiver<Heard>) {
    let mut worker = Worker {
        daemon,
        role: None,
        listing: Listing::new(),
        open: BTreeMap::new(),
        checks: BTreeMap::new(),
        unread: 0,
    };
    while let Some(Heard(event)) = heard.recv().await {
        match event {
            Event::Applied { height, writes } => worker.applied(height, &writes).await,
            Event::Of(session, news) => worker.hears(&session, news).await,
        }
    }
}

fn left(
    session: &Session,
    code: BlobId,
    ended: Ended,
    told: impl Fn(&sessions::Act) -> bool,
) -> sessions::Act {
    let release = sessions::Act::Release(session.clone());
    let Ended::Failed { reason, detail } = ended else {
        return release;
    };
    let fail = sessions::Act::Fail {
        session: session.clone(),
        code,
        reason: reason.into(),
        detail,
    };
    match told(&fail) {
        true => fail,
        false => release,
    }
}

impl<E: Context> Worker<E> {
    async fn hears(&mut self, session: &Session, news: News) {
        let height = match self.daemon.view() {
            Ok(view) => view.tip().height,
            Err(_) => return,
        };
        match news {
            News::Called => self.called(session, height),
            News::Left(code, ended) => self.stopped(session, code, ended, height).await,
            News::Checked(through) => self.checked(session, &through),
        }
    }

    fn called(&mut self, session: &Session, height: u64) {
        if let Some(open) = self.open.get_mut(session) {
            open.known.called = Some(height);
        }
    }

    async fn stopped(&mut self, session: &Session, code: BlobId, ended: Ended, height: u64) {
        let Some(open) = self.open.get_mut(session) else {
            return;
        };
        let of_this_lead = match &open.lead {
            Some(Lead::Serving(turns)) => turns.is_closed(),
            Some(Lead::Leaving(_)) | None => false,
        };
        if !of_this_lead {
            return;
        }
        if let Ended::Failed { .. } = ended {
            open.known.stuck = Some(code);
        }
        let act = left(session, code, ended, |act| speaks(&self.daemon, act));
        let release = sessions::Act::Release(session.clone());
        let telling = Telling::of(act).failing_that(release);
        open.lead = Some(Lead::Leaving(Box::new(telling)));
        self.leave(session, height).await;
    }

    fn checked(&mut self, session: &Session, through: &Due) {
        let due = match self.checks.get(session) {
            Some(checking) if checking.is_closed() => checking.borrow().clone(),
            Some(_) | None => return,
        };
        self.checks.remove(session);
        if due != *through {
            self.check(session, due);
        }
    }

    async fn leave(&mut self, session: &Session, height: u64) {
        let Some(open) = self.open.get_mut(session) else {
            return;
        };
        let period = open.known.row.declared.commit_every;
        let Some(Lead::Leaving(telling)) = &mut open.lead else {
            return;
        };
        if telling.due(height, period) {
            telling.tell(&self.daemon, height).await;
        }
    }

    async fn applied(&mut self, height: u64, writes: &Writes) {
        self.listing.wrote(height, &host::written(writes));
        let Err(error) = self.block(height).await else {
            self.unread = 0;
            return;
        };
        self.unread += 1;
        if self.unread.is_power_of_two() {
            tracing::warn!(target: TARGET, event = "sessions_unread", attempts = self.unread, reason = "sessions_query_failed", %error, "the sessions worker could not read the sessions role, so this node leads and checks no session");
        }
    }

    async fn block(&mut self, height: u64) -> Result<()> {
        let now = {
            let view = self.daemon.view()?;
            let newest = view.tip().height == height;
            if !newest {
                return Ok(());
            }
            let source = view.source();
            let filled = source.roles().get(role::SESSIONS);
            if self.role.as_ref() != filled {
                self.role = filled.cloned();
                self.listing.forget();
            }
            if filled.is_none() {
                self.daemon.live.led(BTreeMap::new());
                return Ok(());
            }
            let epoch = self.daemon.network.epoch_after(height);
            let members: Vec<Vec<u8>> = source
                .epoch_members(epoch)?
                .unwrap_or_default()
                .into_iter()
                .map(|member| member.key)
                .collect();
            Now {
                height,
                me: self.daemon.identity.clone(),
                members,
                programs: BTreeMap::new(),
            }
        };
        let member = now.members.contains(&now.me);
        if !member {
            self.checks.clear();
        }
        self.catch_up(member).await?;
        if self.open.is_empty() {
            return Ok(());
        }
        if !member {
            for open in self.open.values_mut() {
                open.known.refused = false;
            }
        }
        let now = Now {
            programs: self.daemon.view()?.source().programs()?,
            ..now
        };
        let sessions: Vec<Session> = self.open.keys().cloned().collect();
        for session in sessions {
            let due = self
                .open
                .get(&session)
                .filter(|_| member)
                .map(|open| Due::of(&open.known.row));
            if let Some(due) = due {
                self.keep_checked(&session, due);
            }
            self.act(&session, &now).await;
        }
        Ok(())
    }

    async fn catch_up(&mut self, member: bool) -> Result<()> {
        if self.listing.unread().is_none() {
            return Ok(());
        }
        while let Some(after) = self.listing.unread() {
            let answered = listed(&self.daemon, after.clone()).await?;
            for (session, row) in self.listing.takes(after, answered) {
                self.takes(session, row, member);
            }
        }
        let rows = self
            .open
            .iter()
            .map(|(session, open)| (session, &open.known.row));
        self.daemon.live.led(leaders(rows));
        Ok(())
    }

    fn takes(&mut self, session: Session, row: Row, member: bool) {
        if member {
            self.keep_checked(&session, Due::of(&row));
        }
        if row.ended {
            self.open.remove(&session);
            return;
        }
        match self.open.get_mut(&session) {
            Some(open) => open.known.takes(row),
            None => {
                let open = Open {
                    known: Known::new(row),
                    lead: None,
                    hearing: None,
                };
                self.open.insert(session, open);
            }
        }
    }

    fn check(&mut self, session: &Session, due: Due) {
        let (checking, checked) = watch::channel(due);
        self.checks.insert(session.clone(), checking);
        let daemon = self.daemon.clone();
        let session = session.clone();
        self.daemon
            .context
            .child("check")
            .spawn(move |_| async move {
                let through = checker::check(daemon.clone(), session.clone(), checked).await;
                let _ = daemon
                    .sessions
                    .send(Heard::of(session, News::Checked(through)));
            });
    }

    fn keep_checked(&mut self, session: &Session, due: Due) {
        if due.commits == 0 {
            return;
        }
        let Some(checking) = self.checks.get(session) else {
            self.check(session, due);
            return;
        };
        checking.send_if_modified(|told| {
            let moved = *told != due;
            *told = due;
            moved
        });
    }

    async fn act(&mut self, session: &Session, now: &Now) {
        let Some(open) = self.open.get_mut(session) else {
            return;
        };
        let step = open.known.step(now, session, open.doing());
        if step != Step::Listen {
            open.hearing = None;
        }
        let turn = |code, row: &Row| Turn {
            height: now.height,
            code,
            row: row.clone(),
        };
        match step {
            Step::Stay => {}
            Step::Stop => open.lead = None,
            Step::Leave => self.leave(session, now.height).await,
            Step::Follow(code) => {
                if let Some(Lead::Serving(turns)) = &open.lead {
                    turns.send_replace(turn(code, &open.known.row));
                }
            }
            Step::Lead(code) => {
                let (turns, told) = watch::channel(turn(code, &open.known.row));
                open.lead = Some(Lead::Serving(turns));
                let daemon = self.daemon.clone();
                let session = session.clone();
                self.daemon
                    .context
                    .child("session")
                    .spawn(move |_| async move {
                        let ended = leader::lead(daemon.clone(), session.clone(), told).await;
                        let _ = daemon
                            .sessions
                            .send(Heard::of(session, News::Left(code, ended)));
                    });
            }
            Step::Listen => {
                let hears = open
                    .hearing
                    .as_ref()
                    .is_some_and(|hearing| !hearing.is_closed());
                if hears {
                    return;
                }
                let (hearing, unneeded) = oneshot::channel();
                open.hearing = Some(hearing);
                let daemon = self.daemon.clone();
                let session = session.clone();
                self.daemon
                    .context
                    .child("arrivals")
                    .spawn(move |_| arrivals::hear(daemon, session, unneeded));
            }
            Step::Claim => {
                open.known.claimed = Some(now.height);
                let claim = sessions::Act::Claim(session.clone());
                match submit(&self.daemon, claim).await {
                    Handed::Taken => {}
                    Handed::Refused(_) => open.known.refused = true,
                    Handed::Unsent => open.known.claimed = None,
                }
            }
        }
    }
}
