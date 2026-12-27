//! Scheduled runs: at the end of each block the host runs every entry the scheduler role holds due
//! at that height, as the program that scheduled it, and hands the scheduler each run's receipt.
use std::time::Instant;

use abi::kernel::scheduler::{Ask, Read, Reply};
use abi::kernel::scheduler::{Entry, EntryId};
use abi::role;
use abi::version::Version;
use abi::{Cause, Env, Origin, Outcome, Principal, ProgramCall, Purpose, Receipt, Refusal, reason};
use blob::Stage;
use borsh::{BorshDeserialize, BorshSerialize};
use commonware_runtime::Spawner;
use commonware_storage::Context;
use state::Overlay;

use crate::clock::{Came, Work};
use crate::limits::Meter;
use crate::snapshot::Source;
use crate::{Host, NETWORK, Result, STREAK_LOG_EVERY, corrupt, namespace, rejected, unit};

/// How far the kernel has run what was scheduled: every entry due below `height`, and at it the
/// ones up to `after`.
#[derive(Clone, Copy, BorshSerialize, BorshDeserialize)]
struct Reached {
    height: u64,
    after: Option<EntryId>,
}

#[derive(Default)]
struct Page {
    entries: Vec<Entry>,
    next: Option<EntryId>,
}

#[derive(Default)]
pub(crate) struct Ran {
    pub(crate) refusals: Vec<Refusal>,
    pub(crate) slowest: Option<crate::Scheduled>,
}

impl<E> Source<'_, E>
where
    E: Context + Spawner,
{
    pub(crate) async fn run_scheduled(
        &self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Ran> {
        let mut ran = Ran::default();
        let Some(scheduler) = self.roles.get(role::SCHEDULER).cloned() else {
            return Ok(ran);
        };
        if self.loaded.metered_at(height) {
            self.run_due(&scheduler, height, time, overlay, stage, &mut ran)
                .await?;
            return Ok(ran);
        }
        let mut after = None;
        loop {
            let page = match self
                .due(height, after, None, height, time, overlay, stage)
                .await?
            {
                Ok(page) => page,
                Err(refusal) => {
                    ran.refusals.push(refusal);
                    return Ok(ran);
                }
            };
            for listed in page.entries {
                self.run_listed(
                    &scheduler, listed.id, height, time, overlay, stage, &mut ran,
                )
                .await?;
            }
            let Some(next) = page.next else {
                return Ok(ran);
            };
            after = Some(next);
        }
    }

    async fn run_due(
        &self,
        scheduler: &str,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        ran: &mut Ran,
    ) -> Result<()> {
        let left_at = self
            .committed
            .view(Vec::new())
            .get(NETWORK, namespace::SCHEDULED)?;
        let mut at: Reached = match &left_at {
            Some(row) => abi::decode(row).map_err(corrupt)?,
            None => Reached {
                height,
                after: None,
            },
        };
        while at.height <= height {
            let due = self
                .due(at.height, at.after, Some(1), height, time, overlay, stage)
                .await?;
            let page = due.unwrap_or_else(|refusal| {
                ran.refusals.push(refusal);
                Page::default()
            });
            let Some(entry) = page.entries.into_iter().next() else {
                at = Reached {
                    height: at.height + 1,
                    after: None,
                };
                continue;
            };
            if !self.meter.is_none_or(Meter::room) {
                overlay.set(NETWORK, namespace::SCHEDULED.to_vec(), abi::encode(&at));
                return Ok(());
            }
            at.after = Some(entry.id);
            self.run_listed(scheduler, entry.id, height, time, overlay, stage, ran)
                .await?;
        }
        if left_at.is_some() {
            overlay.delete(NETWORK, namespace::SCHEDULED.to_vec());
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_listed(
        &self,
        scheduler: &str,
        id: EntryId,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        ran: &mut Ran,
    ) -> Result<()> {
        let entry = match self.entry(id, height, time, overlay, stage).await? {
            Ok(entry) => entry,
            Err(refusal) => {
                ran.refusals.push(refusal);
                return Ok(());
            }
        };
        let Some(entry) = entry else {
            return Ok(());
        };
        let ran_already = entry.receipt.is_some();
        if ran_already {
            return Ok(());
        }
        let began = Instant::now();
        let receipt = self.run_entry(&entry, height, time, overlay, stage).await?;
        tracing::debug!(
            target: "ducktape::scheduler",
            event = "scheduled_ran",
            entry = entry.id,
            scheduler = %entry.scheduler,
            target_program = %entry.target,
            height,
            applied = matches!(receipt.outcome, Outcome::Applied { .. }),
        );
        let outcome_alone = outcome_alone(&receipt);
        let op = Ask::Ran {
            entry: entry.id,
            receipt,
        };
        let refused = self
            .tell_scheduler(scheduler, op, height, time, overlay, stage)
            .await?;
        let tells_less = refused.is_some() && self.schedule.runs(height, Version::Told);
        if tells_less {
            let op = Ask::Ran {
                entry: entry.id,
                receipt: outcome_alone,
            };
            self.tell_scheduler(scheduler, op, height, time, overlay, stage)
                .await?;
        }
        ran.refusals.extend(refused);
        let spent = began.elapsed();
        let work = Work {
            program: self.loaded.current(&entry.target, height).to_owned(),
            purpose: Purpose::op(&entry.payload),
        };
        self.framed(Came::Booked, work, spent);
        if ran
            .slowest
            .as_ref()
            .is_none_or(|slowest| spent > slowest.spent)
        {
            ran.slowest = Some(crate::Scheduled {
                entry: entry.id,
                target: entry.target.clone(),
                spent,
            });
        }
        Ok(())
    }

    async fn run_entry(
        &self,
        entry: &Entry,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let asked = abi::kernel::identity::Read::OfProgram(entry.scheduler.clone());
        let sender = match self
            .account(asked, height, time, overlay, stage, &mut self.allowance())
            .await?
        {
            Ok(account) => account.map(Principal::Account),
            Err(refusal) => return Ok(rejected(&entry.target, refusal)),
        };
        let cause = Cause::Scheduled { entry: entry.id };
        let target = self.loaded.current(&entry.target, height).to_owned();
        let env = self.env(&target, &entry.scheduler, sender, cause, height, time);
        let checkpoint = overlay.checkpoint();
        let call = ProgramCall::Execute(entry.payload.clone());
        let receipt = self.run(&target, call, env, overlay, stage).await?;
        if let Outcome::Rejected(_) = receipt.outcome {
            overlay.restore(checkpoint);
        }
        Ok(receipt)
    }

    async fn tell_scheduler(
        &self,
        scheduler: &str,
        op: Ask,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Option<Refusal>> {
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: scheduler.to_owned(),
            origin: Origin::System,
            sender: Some(Principal::System),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let kernel = self.world(height, time).kernel();
        let call = unit::kernel_ask(abi::kernel::Ask::Scheduler(op), kernel);
        let told = self.run(scheduler, call, env, overlay, stage).await?;
        match told.outcome {
            Outcome::Applied { .. } => Ok(None),
            Outcome::Rejected(refusal) => Ok(Some(refusal)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn due(
        &self,
        at: u64,
        after: Option<EntryId>,
        limit: Option<u32>,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<std::result::Result<Page, Refusal>> {
        let query = Read::Due {
            height: at,
            after,
            limit,
        };
        let reply = self
            .ask_scheduler(&query, height, time, overlay, stage)
            .await?;
        Ok(reply.and_then(|reply| match reply {
            Reply::Due { entries, next } => Ok(Page { entries, next }),
            Reply::Entry(_) => Err(unexpected("Due")),
        }))
    }

    async fn entry(
        &self,
        id: EntryId,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<std::result::Result<Option<Entry>, Refusal>> {
        let query = Read::Entry { id };
        let reply = self
            .ask_scheduler(&query, height, time, overlay, stage)
            .await?;
        Ok(reply.and_then(|reply| match reply {
            Reply::Entry(entry) => Ok(entry),
            Reply::Due { .. } => Err(unexpected("Entry")),
        }))
    }

    async fn ask_scheduler(
        &self,
        query: &Read,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<std::result::Result<Reply, Refusal>> {
        let reply = unit::kernel_read(
            self.world(height, time),
            vec![overlay],
            stage,
            abi::kernel::Read::Scheduler(query.clone()),
            &mut self.allowance(),
        )
        .await?;
        Ok(reply.and_then(|bytes| {
            abi::decode(&bytes).map_err(|refusal| {
                Refusal::new(
                    reason::UNEXPECTED_REPLY,
                    format!(
                        "the scheduler program answered {query:?} with {}",
                        refusal.sentence
                    ),
                )
            })
        }))
    }
}

impl<E> Host<E>
where
    E: Context + Spawner,
{
    pub(crate) fn log_scheduler(&mut self, height: u64, refusals: Vec<Refusal>) {
        let Some(first) = refusals.first() else {
            self.scheduler_streak = 0;
            return;
        };
        self.scheduler_streak += 1;
        let blocks = self.scheduler_streak;
        let due = blocks == 1 || blocks.is_multiple_of(STREAK_LOG_EVERY);
        if due {
            tracing::warn!(
                target: "ducktape::scheduler",
                event = "scheduler_refused",
                height,
                refusals = refusals.len(),
                blocks,
                reason = %first.reason,
            );
        }
    }
}

fn outcome_alone(receipt: &Receipt) -> Receipt {
    let outcome = match &receipt.outcome {
        Outcome::Applied { .. } => Outcome::Applied { output: Vec::new() },
        Outcome::Rejected(refusal) => Outcome::Rejected(refusal.clone()),
    };
    Receipt {
        program: receipt.program.clone(),
        outcome,
        events: Vec::new(),
        nested: Vec::new(),
    }
}

fn unexpected(asked: &str) -> Refusal {
    Refusal::new(
        reason::UNEXPECTED_REPLY,
        format!("the scheduler program answered {asked} with another reply"),
    )
}
