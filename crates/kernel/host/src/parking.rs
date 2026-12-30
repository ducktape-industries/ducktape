//! Frames that await: the host follows a run that parked on calls, keeps the frame in `$parked`
//! when no answer is ready, and once the awaits role hands an answer back owes the frame a run of
//! its own, which `settle` gives it after the submission that answered.
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::Instant;

use abi::kernel::awaits::{self, Answer, Call, FrameId, Ticket};
use abi::version::Version;
use abi::{
    Cause, Env, Origin, Outcome, Principal, ProgramCall, ProgramId, Purpose, Receipt, Refusal,
    reason, role,
};
use blob::{Layered, Stage};
use commonware_runtime::Spawner;
use commonware_storage::Context;
use runtime::{Image, OUT_OF_FUEL, PAGE_BYTES, Suspended, price};
use state::{Checkpoint, Overlay, View};

use crate::Source;
use crate::clock::{Came, Owner, Wait, Work};
use crate::outlasting::Outlasting;
use crate::parked::{self, Owed, Parked, Waiter};
use crate::unit::{self, Called, Frame, Resumed, refusal_of};
use crate::{Error, NETWORK, Result, corrupt, deepest_nesting, namespace, rejected, turns};

pub const PAGE_FUEL: u64 = 4_096;

pub enum Status {
    Finished,
    Deferred,
    Parked,
}

pub struct Run {
    pub receipt: Receipt,
    pub status: Status,
}

impl Run {
    pub fn finished(receipt: Receipt) -> Run {
        Run {
            receipt,
            status: Status::Finished,
        }
    }
}

pub struct Segment {
    pub receipt: Receipt,
    pub calls: Vec<Called>,
    pub deferred: bool,
    pub parked: Option<Suspended>,
}

impl Segment {
    pub fn finished(receipt: Receipt) -> Segment {
        Segment {
            receipt,
            calls: Vec::new(),
            deferred: false,
            parked: None,
        }
    }
}

pub struct Start {
    pub frame: Option<FrameId>,
    pub waiter: Waiter,
    pub checkpoint: Checkpoint,
}

#[derive(Default)]
struct Placed {
    ready: VecDeque<(Ticket, Answer)>,
    open: Vec<Call>,
}

/// One pass over what is owed. A frame moves once in it, and one that parked since it began not at
/// all, or two frames that answer each other would hold the block open for good.
struct Pass {
    parked_from_now: FrameId,
    moved: BTreeSet<FrameId>,
}

impl Pass {
    fn over(view: &View<'_>) -> Result<Pass> {
        Ok(Pass {
            parked_from_now: parked::next_frame(view)?,
            moved: BTreeSet::new(),
        })
    }

    fn leaves_to_the_next(&mut self, view: &View<'_>, owed: &Owed) -> Result<bool> {
        let Owed::Answer { frame } = owed else {
            return Ok(false);
        };
        let moved_in_this_one = *frame >= self.parked_from_now || !self.moved.insert(*frame);
        Ok(moved_in_this_one && parked::has_answer(view, *frame)?)
    }
}

fn answer_of(outcome: Outcome) -> Answer {
    match outcome {
        Outcome::Applied { output } => Ok(output),
        Outcome::Rejected(refusal) => Err(refusal),
    }
}

fn charge(frame: &mut Frame<'_>, cost: u64) -> std::result::Result<(), Refusal> {
    let Some(left) = *frame.fuel else {
        return Ok(());
    };
    let affordable = left > cost;
    *frame.fuel = Some(left.saturating_sub(cost));
    match affordable {
        true => Ok(()),
        false => Err(Refusal::new(reason::TRAP, OUT_OF_FUEL)),
    }
}

impl<'a, E> Source<'a, E>
where
    E: Context + Spawner,
{
    fn price_of(&self, image: &Image) -> u64 {
        let pages = image.pages.len() as u64;
        match self.loaded.limits() {
            Some(_) => price::kept(pages * PAGE_BYTES as u64) + price::moved(image.length),
            None => pages * PAGE_FUEL,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn follow(
        &self,
        program: &str,
        env: Env,
        start: Start,
        segment: Segment,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Run> {
        let Segment {
            mut receipt,
            mut calls,
            mut deferred,
            parked: mut suspended,
        } = segment;
        let mut placed = Placed::default();
        loop {
            let Some(instance) = suspended.take() else {
                return Box::pin(self.finish(
                    program, &env, start, receipt, deferred, overlay, stage, frame, depth,
                ))
                .await;
            };
            Box::pin(self.place(
                program,
                &env,
                calls,
                &mut receipt,
                &mut placed,
                overlay,
                stage,
                frame,
                depth,
            ))
            .await?;
            let answered = match placed.ready.pop_front() {
                Some(ready) => Some(ready),
                None => self.answer_kept_for(start.frame, overlay)?,
            };
            let Some((ticket, answer)) = answered else {
                return Box::pin(self.park(
                    program,
                    &env,
                    start,
                    receipt,
                    instance,
                    placed.open,
                    overlay,
                    stage,
                    frame,
                    depth,
                ))
                .await;
            };
            let resume = ProgramCall::Resume { ticket, answer };
            let next = Box::pin(self.segment(
                program,
                &env,
                Some(instance),
                resume,
                overlay,
                stage,
                frame,
                depth,
            ))
            .await?;
            receipt.outcome = next.receipt.outcome.clone();
            receipt.nested.push(next.receipt);
            calls = next.calls;
            deferred = next.deferred;
            suspended = next.parked;
            let refused = matches!(receipt.outcome, Outcome::Rejected(_));
            if refused {
                overlay.restore(start.checkpoint);
            }
        }
    }

    fn answer_kept_for(
        &self,
        frame: Option<FrameId>,
        overlay: &mut Overlay,
    ) -> Result<Option<(Ticket, Answer)>> {
        match frame {
            Some(id) => parked::take_answer(self.committed.reads(), overlay, id),
            None => Ok(None),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn place(
        &self,
        program: &str,
        env: &Env,
        calls: Vec<Called>,
        receipt: &mut Receipt,
        placed: &mut Placed,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<()> {
        if calls.is_empty() {
            return Ok(());
        }
        let as_itself = calls.iter().any(|call| call.acting.is_none());
        let caller = Box::pin(self.own_sender(
            program, as_itself, env.height, env.time, overlay, stage, frame,
        ))
        .await?;
        for Called {
            ticket,
            target,
            payload,
            acting,
            carried,
        } in calls
        {
            let ran = if self.reads_at(&target, env.height) {
                self.read_call(program, ticket, &payload, env.height, overlay)?
            } else {
                let sent_as =
                    Box::pin(self.sender(program, env, acting, &caller, overlay, stage, frame))
                        .await?;
                match sent_as {
                    Err(refusal) => Run::finished(rejected(&target, refusal)),
                    Ok(sender) => {
                        let cause = Cause::Call { ticket };
                        let mut env =
                            self.env(&target, program, sender, cause, env.height, env.time);
                        if carried {
                            env.origin = Origin::unsigned();
                        }
                        let call = ProgramCall::Execute(payload);
                        let waiter = Waiter::Call { ticket };
                        Box::pin(self.run_frame(
                            &target,
                            call,
                            env,
                            waiter,
                            overlay,
                            stage,
                            frame,
                            depth + 1,
                        ))
                        .await?
                    }
                }
            };
            let outcome = ran.receipt.outcome.clone();
            receipt.nested.push(ran.receipt);
            match ran.status {
                Status::Finished => placed.ready.push_back((ticket, answer_of(outcome))),
                Status::Deferred | Status::Parked => placed.open.push(Call { ticket, target }),
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn park(
        &self,
        program: &str,
        env: &Env,
        start: Start,
        mut receipt: Receipt,
        suspended: Suspended,
        calls: Vec<Call>,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Run> {
        let parking = self.entered(Owner::Wait(Wait::Parking));
        let frozen = self.loaded.runtime(env.height).freeze(&suspended).await;
        drop(parking);
        let image = match frozen {
            Ok(image) => image,
            Err(fault) => {
                return self
                    .fail(
                        program,
                        env,
                        start,
                        receipt,
                        refusal_of(fault),
                        overlay,
                        stage,
                        frame,
                        depth,
                    )
                    .await;
            }
        };
        if let Err(refusal) = charge(frame, self.price_of(&image)) {
            return self
                .fail(
                    program, env, start, receipt, refusal, overlay, stage, frame, depth,
                )
                .await;
        }
        let id = match start.frame {
            Some(id) => id,
            None => parked::take_frame(self.committed.reads(), overlay)?,
        };
        let park = abi::kernel::awaits::Ask::Park {
            frame: id,
            program: program.to_owned(),
            calls,
        };
        let told =
            Box::pin(self.tell_awaits(Origin::System, park, env, overlay, stage, frame, depth + 1))
                .await?;
        let outcome = told.outcome.clone();
        receipt.nested.push(told);
        if let Outcome::Rejected(refusal) = outcome {
            return self
                .fail(
                    program, env, start, receipt, refusal, overlay, stage, frame, depth,
                )
                .await;
        }
        let Some(code) = self.loaded.code(program) else {
            let gone = unit::unknown(&self.committed.view(vec![&*overlay]), program)?;
            return self
                .fail(
                    program, env, start, receipt, gone, overlay, stage, frame, depth,
                )
                .await;
        };
        let record = Parked {
            program: self.parks_as(program, env.height).to_owned(),
            code,
            origin: env.origin.clone(),
            sender: env.sender.clone(),
            cause: env.cause.clone(),
            waiter: start.waiter,
        };
        let signed_and_sent = matches!(
            (&env.origin, &env.cause),
            (Origin::External(_), Cause::Direct)
        );
        let parks_first = start.frame.is_none() && signed_and_sent;
        if let Some(outlasting) = self.outlasting.filter(|_| parks_first) {
            outlasting.parked(id);
        }
        let as_blob = env.height >= self.layout_from;
        parked::save(
            self.committed.reads(),
            overlay,
            stage,
            id,
            record,
            image,
            as_blob,
        )?;
        parked::keep_client(self.committed.reads(), overlay, id, frame.client.as_deref())?;
        Ok(Run {
            receipt,
            status: Status::Parked,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail(
        &self,
        program: &str,
        env: &Env,
        start: Start,
        mut receipt: Receipt,
        refusal: Refusal,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Run> {
        overlay.restore(start.checkpoint);
        receipt.outcome = Outcome::Rejected(refusal);
        Box::pin(self.finish(
            program, env, start, receipt, false, overlay, stage, frame, depth,
        ))
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish(
        &self,
        program: &str,
        env: &Env,
        start: Start,
        mut receipt: Receipt,
        deferred: bool,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Run> {
        let Some(id) = start.frame else {
            let status = match deferred {
                true => Status::Deferred,
                false => Status::Finished,
            };
            return Ok(Run { receipt, status });
        };
        parked::remove(self.committed.reads(), overlay, id)?;
        let nobody_waits = matches!(start.waiter, Waiter::Nobody);
        if let Some(outlasting) = self.outlasting.filter(|_| nobody_waits) {
            outlasting.ended(id, receipt.outcome.clone());
        }
        let close = abi::kernel::awaits::Ask::Close { frame: id };
        let closed = Box::pin(self.tell_awaits(
            Origin::System,
            close,
            env,
            overlay,
            stage,
            frame,
            depth + 1,
        ))
        .await?;
        receipt.nested.push(closed);
        if !deferred {
            let outcome = receipt.outcome.clone();
            self.answer(
                program,
                env,
                start.waiter,
                outcome,
                &mut receipt,
                overlay,
                stage,
                frame,
                depth,
            )
            .await?;
        }
        Ok(Run::finished(receipt))
    }

    #[allow(clippy::too_many_arguments)]
    async fn answer(
        &self,
        program: &str,
        env: &Env,
        waiter: Waiter,
        outcome: Outcome,
        receipt: &mut Receipt,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<()> {
        let owes = self.owes_at(env.height);
        let answered = match (waiter, owes) {
            (Waiter::Nobody, _) => return Ok(()),
            (Waiter::Reply { emitter, item }, true) => {
                let owed = Owed::Reply {
                    emitter,
                    by: program.to_owned(),
                    item,
                    outcome,
                    client: frame.client.clone(),
                };
                return self.owe(env.height, env.sender.clone(), owed, overlay);
            }
            (Waiter::Reply { emitter, item }, false) => {
                Box::pin(self.complete(
                    &emitter,
                    program,
                    item,
                    outcome,
                    env.height,
                    env.time,
                    overlay,
                    stage,
                    frame,
                    depth + 1,
                ))
                .await?
            }
            (Waiter::Call { ticket }, _) => {
                let answer = answer_of(outcome);
                let resolve = abi::kernel::awaits::Ask::Resolve { ticket, answer };
                let origin = Origin::Program(program.to_owned());
                Box::pin(self.tell_awaits(origin, resolve, env, overlay, stage, frame, depth + 1))
                    .await?
            }
        };
        receipt.nested.push(answered);
        Ok(())
    }

    pub(crate) fn parks_as<'p>(&'p self, program: &'p str, height: u64) -> &'p str {
        match self.owes_at(height) {
            true => self.loaded.place(program),
            false => program,
        }
    }

    pub fn runs_as<'p>(&'p self, parked: &'p str, height: u64) -> &'p str {
        match self.owes_at(height) {
            true => self.loaded.runs_at(parked),
            false => self.loaded.current(parked, height),
        }
    }

    /// How the frames nobody waits on ended in this block. One whose end was undone waits still.
    pub(crate) fn ended(&self, overlay: &Overlay) -> Result<BTreeMap<FrameId, Outcome>> {
        let view = self.committed.view(vec![overlay]);
        let mut ended = BTreeMap::new();
        for (frame, outcome) in self
            .outlasting
            .map(Outlasting::take_ended)
            .unwrap_or_default()
        {
            let undone = parked::record(&view, frame)?.is_some();
            if !undone {
                ended.insert(frame, outcome);
            }
        }
        Ok(ended)
    }

    pub(crate) fn name_by_place(&self, overlay: &mut Overlay) -> Result<()> {
        parked::name_by_place(self.committed.reads(), overlay, self.loaded)?;
        self.name_requesters_by_place(overlay)
    }

    pub(crate) fn owes_at(&self, height: u64) -> bool {
        self.schedule.runs(height, Version::Settled)
    }

    pub(crate) fn next_owed(&self, overlay: &Overlay) -> Result<u64> {
        parked::next_owed(&self.committed.view(vec![overlay]))
    }

    pub(crate) fn takes_turns_at(&self, height: u64) -> bool {
        self.schedule.runs(height, Version::Turns)
    }

    fn owe(
        &self,
        height: u64,
        whose: Option<Principal>,
        owed: Owed,
        overlay: &mut Overlay,
    ) -> Result<()> {
        let in_turns = self.takes_turns_at(height);
        parked::owe(self.committed.reads(), overlay, in_turns, whose, owed)
    }

    pub(crate) fn keep_answer(
        &self,
        resumed: &Resumed,
        height: u64,
        overlay: &mut Overlay,
    ) -> Result<()> {
        let Resumed {
            frame,
            ticket,
            answer,
        } = resumed;
        parked::keep_answer(overlay, *frame, *ticket, answer);
        let waits = parked::record(&self.committed.view(vec![&*overlay]), *frame)?;
        let whose = waits.and_then(|waits| waits.sender);
        self.owe(height, whose, Owed::Answer { frame: *frame }, overlay)
    }

    /// Runs what was owed since `first`, the oldest first.
    pub(crate) async fn settle(
        &self,
        first: u64,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Vec<Receipt>> {
        let in_turns = self.takes_turns_at(height);
        let mut pass = Pass::over(&self.committed.view(vec![&*overlay]))?;
        let mut receipts = Vec::new();
        let mut from = first;
        loop {
            let view = self.committed.view(vec![&*overlay]);
            let Some(due) = parked::oldest_owed(&view, in_turns, from)? else {
                return Ok(receipts);
            };
            from = due.id + 1;
            if pass.leaves_to_the_next(&view, &due.owed)? {
                continue;
            }
            if !self.room() {
                return Ok(receipts);
            }
            parked::no_longer_owed(overlay, in_turns, due.id);
            let ran = self
                .run_owed(due.owed, height, time, overlay, stage)
                .await?;
            receipts.extend(ran);
        }
    }

    /// The block's last step: what is owed still. It stands in line by the account it is for, and the
    /// lines take turns until the block has no room for another run.
    pub(crate) async fn settle_what_is_left(
        &self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        if !self.takes_turns_at(height) {
            self.settle(0, height, time, overlay, stage).await?;
            return Ok(());
        }
        let reads = self.committed.reads();
        let mut pass = Pass::over(&self.committed.view(vec![&*overlay]))?;
        let mut from = 0;
        let mut left_to_the_next = Vec::new();
        loop {
            from = self.stand_in_line(true, from, overlay)?;
            let view = self.committed.view(vec![&*overlay]);
            let Some(due) = turns::next(&view)? else {
                break;
            };
            if pass.leaves_to_the_next(&view, &due.owed)? {
                turns::had(reads, overlay, &due)?;
                left_to_the_next.push(due);
                continue;
            }
            if !self.room() {
                break;
            }
            turns::had(reads, overlay, &due)?;
            self.run_owed(due.owed, height, time, overlay, stage)
                .await?;
        }
        for due in left_to_the_next {
            turns::stand(reads, overlay, &due)?;
        }
        Ok(())
    }

    /// Stands in line what blocks before [`Version::Turns`] owe still. They kept no account of it, so
    /// it is one line, nobody's.
    pub(crate) fn stand_what_was_owed_in_line(&self, overlay: &mut Overlay) -> Result<()> {
        self.stand_in_line(false, 0, overlay)?;
        Ok(())
    }

    /// Moves what was owed since `from` into its lines, and answers the number the next run owed gets.
    fn stand_in_line(&self, in_turns: bool, from: u64, overlay: &mut Overlay) -> Result<u64> {
        let mut from = from;
        loop {
            let view = self.committed.view(vec![&*overlay]);
            let Some(due) = parked::oldest_owed(&view, in_turns, from)? else {
                return parked::next_owed(&view);
            };
            from = due.id + 1;
            parked::no_longer_owed(overlay, in_turns, due.id);
            turns::stand(self.committed.reads(), overlay, &due)?;
        }
    }

    async fn run_owed(
        &self,
        owed: Owed,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Option<Receipt>> {
        let began = Instant::now();
        let mut run = self.open_frame(None, overlay)?;
        let (purpose, ran) = match owed {
            Owed::Answer { frame } => {
                let kept = parked::take_answer(self.committed.reads(), overlay, frame)?;
                let Some((ticket, answer)) = kept else {
                    return Ok(None);
                };
                let answered = Resumed {
                    frame,
                    ticket,
                    answer,
                };
                let ran = Box::pin(
                    self.resume_parked(answered, height, time, overlay, stage, &mut run, 0),
                )
                .await?;
                (Purpose::Kernel("resume"), ran)
            }
            Owed::Reply {
                emitter,
                by,
                item,
                outcome,
                client,
            } => {
                run.client = client;
                let emitter = self.loaded.current(&emitter, height).to_owned();
                let by = self.loaded.current(&by, height).to_owned();
                let ran = Box::pin(self.complete(
                    &emitter, &by, item, outcome, height, time, overlay, stage, &mut run, 0,
                ))
                .await?;
                (Purpose::op(&[]), ran)
            }
        };
        self.close_frame(overlay, &run);
        let work = Work {
            program: ran.program.clone(),
            purpose,
        };
        self.framed(Came::Owed, work, began.elapsed());
        Ok(Some(ran))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn tell_awaits(
        &self,
        origin: Origin,
        op: abi::kernel::awaits::Ask,
        env: &Env,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Receipt> {
        if !self.owes_at(env.height) {
            return self
                .ask_awaits(origin, op, env, overlay, stage, frame, depth)
                .await;
        }
        let callers = std::mem::replace(&mut frame.fuel, self.allowance());
        let told = self
            .ask_awaits(origin, op, env, overlay, stage, frame, 0)
            .await;
        frame.fuel = callers;
        told
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask_awaits(
        &self,
        origin: Origin,
        op: abi::kernel::awaits::Ask,
        env: &Env,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Receipt> {
        let role = self.role(role::AWAITS)?.clone();
        let sender = match &origin {
            Origin::Program(program) => {
                Box::pin(self.account_of(program, env.height, env.time, overlay, stage, frame))
                    .await?
            }
            Origin::System | Origin::External(_) => Ok(Some(Principal::System)),
        };
        let sender = match sender {
            Ok(sender) => sender,
            Err(refusal) => return Ok(rejected(&role, refusal)),
        };
        let env = Env {
            network: self.network.to_vec(),
            height: env.height,
            time: env.time,
            me: role.clone(),
            origin,
            sender,
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let kernel = self.world(env.height, env.time).kernel();
        let call = unit::kernel_ask(abi::kernel::Ask::Awaits(op), kernel);
        let ran = Box::pin(self.run_frame(
            &role,
            call,
            env,
            Waiter::Nobody,
            overlay,
            stage,
            frame,
            depth,
        ))
        .await?;
        Ok(ran.receipt)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn resume_parked(
        &self,
        resumed: Resumed,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Receipt> {
        let client = parked::client(&self.committed.view(vec![&*overlay]), resumed.frame)?;
        let resumer = std::mem::replace(&mut frame.client, client);
        let ran = self
            .resume_segment(resumed, height, time, overlay, stage, frame, depth)
            .await;
        frame.client = resumer;
        ran
    }

    #[allow(clippy::too_many_arguments)]
    async fn resume_segment(
        &self,
        resumed: Resumed,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
        depth: u32,
    ) -> Result<Receipt> {
        let Resumed {
            frame: id,
            ticket,
            answer,
        } = resumed;
        let view = self.committed.view(vec![&*overlay]);
        let layered = Layered {
            stage: &*stage,
            blobs: self.blobs,
        };
        let mut kept = parked::load(&view, &layered, id);
        if let Err(Error::BlobUnavailable(lacked)) = kept {
            unit::brought(self.brings, lacked).await?;
            kept = parked::load(&view, &layered, id);
        }
        let Some((record, image)) = kept? else {
            let gone = Refusal::new(reason::NOT_FOUND, format!("frame {id} is not parked"));
            return Ok(rejected(self.role(role::AWAITS)?, gone));
        };
        let cut_off = self.cut_off(&record.program, id, height, overlay)?;
        let waits_on = cut_off.is_none();
        let program = cut_off.unwrap_or_else(|| self.runs_as(&record.program, height).to_owned());
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: program.clone(),
            origin: record.origin,
            sender: record.sender,
            roles: self.roles.clone(),
            cause: record.cause,
        };
        let start = Start {
            frame: Some(id),
            waiter: record.waiter,
            checkpoint: overlay.checkpoint(),
        };
        let receipt = Receipt {
            program: program.clone(),
            outcome: Outcome::Applied { output: Vec::new() },
            events: Vec::new(),
            nested: Vec::new(),
        };
        let deepest = deepest_nesting(self.measured_depth_from, height);
        let too_deep = depth > deepest;
        if too_deep {
            let refusal = Refusal::new(
                reason::CAPACITY,
                format!("messages nest deeper than {deepest}"),
            );
            let ran = self
                .fail(
                    &program, &env, start, receipt, refusal, overlay, stage, frame, depth,
                )
                .await?;
            return Ok(ran.receipt);
        }
        let running = self.loaded.code(&program);
        let same_code = waits_on && running == Some(record.code);
        let loading = self.entered(Owner::Wait(Wait::Loading));
        let module = self
            .loaded
            .module_at(&program, height, self.blobs, &*stage)?
            .and_then(std::result::Result::ok);
        drop(loading);
        let (true, Some(module)) = (same_code, module) else {
            let cancelled = awaits::cancelled(&program);
            let ran = self
                .fail(
                    &program, &env, start, receipt, cancelled, overlay, stage, frame, depth,
                )
                .await?;
            return Ok(ran.receipt);
        };
        if let Err(refusal) = charge(frame, self.price_of(&image)) {
            let ran = self
                .fail(
                    &program, &env, start, receipt, refusal, overlay, stage, frame, depth,
                )
                .await?;
            return Ok(ran.receipt);
        }
        let parking = self.entered(Owner::Wait(Wait::Parking));
        let thawed = self
            .loaded
            .runtime(height)
            .thaw(&module, &image, &mut frame.fuel)
            .await;
        drop(parking);
        let suspended = match thawed {
            Ok(suspended) => suspended,
            Err(fault) => {
                let refusal = refusal_of(fault);
                let ran = self
                    .fail(
                        &program, &env, start, receipt, refusal, overlay, stage, frame, depth,
                    )
                    .await?;
                return Ok(ran.receipt);
            }
        };
        let resume = ProgramCall::Resume { ticket, answer };
        let segment = Box::pin(self.segment(
            &program,
            &env,
            Some(suspended),
            resume,
            overlay,
            stage,
            frame,
            depth,
        ))
        .await?;
        let ran =
            Box::pin(self.follow(&program, env, start, segment, overlay, stage, frame, depth))
                .await?;
        Ok(ran.receipt)
    }

    pub(crate) fn parked_frames(&self, program: &str, overlay: &Overlay) -> Result<Vec<FrameId>> {
        parked::of(&self.committed.view(vec![overlay]), program)
    }

    fn cut_off(
        &self,
        parked_as: &str,
        id: FrameId,
        height: u64,
        overlay: &Overlay,
    ) -> Result<Option<ProgramId>> {
        if !self.loaded.metered_at(height) {
            return Ok(None);
        }
        let view = self.committed.view(vec![overlay]);
        let Some(row) = view.get(NETWORK, &namespace::cancelling(parked_as))? else {
            return Ok(None);
        };
        let ends: namespace::Cancelling = abi::decode(&row).map_err(corrupt)?;
        let program = self.loaded.current(&ends.program, height);
        Ok((id < ends.below).then(|| program.to_owned()))
    }

    pub(crate) fn oldest_parked(
        &self,
        program: &str,
        from: FrameId,
        overlay: &Overlay,
    ) -> Result<Option<FrameId>> {
        parked::oldest(&self.committed.view(vec![overlay]), program, from)
    }

    pub(crate) async fn cancel_parked(
        &self,
        program: &str,
        id: FrameId,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Option<Receipt>> {
        let Some(record) = parked::record(&self.committed.view(vec![&*overlay]), id)? else {
            return Ok(None);
        };
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: program.to_owned(),
            origin: record.origin,
            sender: record.sender,
            roles: self.roles.clone(),
            cause: record.cause,
        };
        let start = Start {
            frame: Some(id),
            waiter: record.waiter,
            checkpoint: overlay.checkpoint(),
        };
        let receipt = rejected(program, awaits::cancelled(program));
        let mut frame = self.open_frame(None, overlay)?;
        let ran = Box::pin(self.finish(
            program, &env, start, receipt, false, overlay, stage, &mut frame, 0,
        ))
        .await?;
        self.close_frame(overlay, &frame);
        Ok(Some(ran.receipt))
    }
}
