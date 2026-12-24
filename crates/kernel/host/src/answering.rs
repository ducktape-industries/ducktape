//! Reads a program asks the kernel for (`$reads`): the call parks its frame and a validator runs the
//! query off the block path. Its answer brings the reply, which resumes the caller at once, or names
//! the reply's blob, which resumes it once the blobs role holds that blob.
mod preparation;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::ops::Bound;

use abi::kernel::awaits::{self, Ticket};
use abi::kernel::validators;
use abi::role::reads::{self, Entry, Op, PreparationRow, Read, Row, State};
use abi::version::Version;
use abi::{
    BlobId, Cause, Env, HashKind, Origin, Outcome, ProgramCall, ProgramId, Receipt, Refusal, Scan,
    reason, role,
};
use blob::Stage;
use borsh::BorshDeserialize;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use runtime::price;
use state::{Overlay, View, Writes};

use crate::parked::Waiter;
use crate::parking::{Run, Status};
use crate::protocol::Schedule;
use crate::unit::{self, Frame};
use crate::{BLOBS, Error, NETWORK, PARKED, Result, Source, corrupt, namespace, rejected, stowed};

fn row_key(id: Ticket) -> Vec<u8> {
    [namespace::READ_ROWS, &id.to_be_bytes()].concat()
}

fn due_key(made: u64, id: Ticket) -> Vec<u8> {
    let due = made.saturating_add(reads::WAIT);
    [namespace::READS_DUE, &due.to_be_bytes(), &id.to_be_bytes()].concat()
}

fn row(view: &View<'_>, id: Ticket) -> Result<Option<Row>> {
    view.get(PARKED, &row_key(id))?
        .map(|bytes| abi::decode(&bytes).map_err(corrupt))
        .transpose()
}

fn open<T: BorshDeserialize>(view: &View<'_>, prefix: &[u8]) -> Result<Vec<(Ticket, T)>> {
    let mut open = Vec::new();
    for entry in view.scan(PARKED, &Scan::prefix(prefix))? {
        let id = ticket(&entry.key, prefix)
            .ok_or_else(|| Error::Corrupt("a read's row is keyed by no read id".into()))?;
        open.push((id, abi::decode(&entry.value).map_err(corrupt)?));
    }
    Ok(open)
}

type Slots = BTreeMap<Vec<u8>, Option<Vec<u8>>>;

/// The members an epoch seats and the validators among them, and by which version's rules they
/// answer the reads open while it lasts.
struct Seated {
    epoch: u64,
    epoch_length: u64,
    members: Vec<Vec<u8>>,
    validators: Vec<Vec<u8>>,
    validators_answer: bool,
    until_answered: bool,
}

/// Who answers the reads and preparations of one epoch: its validators, the one a pin names first.
pub struct Responders {
    schedule: Schedule,
    seated: Seated,
    read_pin: Option<namespace::Responder>,
    preparation_pin: Option<namespace::Responder>,
}

/// The reads and preparations one block opened, moved or closed, and whether it wrote who answers.
pub struct ReadsMoved {
    pub reads: Vec<(Ticket, Option<Row>)>,
    pub preparations: Vec<(Ticket, Option<PreparationRow>)>,
    pub reseated: bool,
}

fn seated(view: &View<'_>, schedule: Schedule, height: u64) -> Result<Option<Seated>> {
    let Some(length) = view.get(NETWORK, namespace::EPOCH_LENGTH)? else {
        return Ok(None);
    };
    let epoch_length: u64 = abi::decode(&length).map_err(corrupt)?;
    let epoch = height.checked_div(epoch_length).unwrap_or_default();
    let Some(members) = view.get(NETWORK, &namespace::epoch(epoch))? else {
        return Ok(None);
    };
    let members: Vec<validators::Member> = abi::decode(&members).map_err(corrupt)?;
    let validators = match view.get(NETWORK, &namespace::epoch_validators(epoch))? {
        Some(validators) => abi::decode(&validators).map_err(corrupt)?,
        None => Vec::new(),
    };
    Ok(Some(Seated {
        epoch,
        epoch_length,
        members: members.into_iter().map(|member| member.key).collect(),
        validators,
        validators_answer: schedule.runs(height, Version::ValidatorsAnswer),
        until_answered: schedule.runs(height, Version::UntilAnswered),
    }))
}

fn turns(id: Ticket, keys: &[Vec<u8>]) -> Vec<&[u8]> {
    let first = reads::assigned(id, keys);
    let start = keys.iter().position(|key| Some(key.as_slice()) == first);
    let (after, from) = keys.split_at(start.unwrap_or_default());
    from.iter().chain(after).map(Vec::as_slice).collect()
}

fn ticket(key: &[u8], prefix: &[u8]) -> Option<Ticket> {
    let id = key.get(prefix.len()..)?;
    <[u8; 8]>::try_from(id).ok().map(u64::from_be_bytes)
}

fn under<'s>(
    slots: &'s Slots,
    prefix: &'s [u8],
) -> impl Iterator<Item = (&'s Vec<u8>, &'s Option<Vec<u8>>)> {
    slots
        .range::<[u8], _>((Bound::Included(prefix), Bound::Unbounded))
        .take_while(move |(key, _)| key.starts_with(prefix))
}

fn moved<T: BorshDeserialize>(
    slots: Option<&Slots>,
    prefix: &[u8],
) -> Result<Vec<(Ticket, Option<T>)>> {
    let mut rows = Vec::new();
    for (key, slot) in slots.into_iter().flat_map(|slots| under(slots, prefix)) {
        let id = ticket(key, prefix).ok_or_else(|| {
            Error::Corrupt("a block wrote a read's row keyed by no read id".into())
        })?;
        let row = slot
            .as_deref()
            .map(|bytes| abi::decode(bytes).map_err(corrupt))
            .transpose()?;
        rows.push((id, row));
    }
    Ok(rows)
}

fn reseats(slots: &Slots) -> bool {
    let length_written = slots.contains_key(namespace::EPOCH_LENGTH);
    let members_written = under(slots, namespace::EPOCHS).next().is_some();
    length_written || members_written
}

impl Seated {
    fn answerers(&self, pin: Option<&namespace::Responder>, id: Ticket, made: u64) -> Vec<&[u8]> {
        let pin = pin.filter(|pin| pin.applies(made));
        if self.until_answered {
            let mut turns = turns(id, &self.validators);
            if let Some(pin) = pin {
                turns.sort_by_key(|key| *key != pin.key);
            }
            return turns;
        }
        if let Some(pin) = pin {
            let members = self.members.iter().map(Vec::as_slice);
            return members.filter(|key| *key == pin.key).collect();
        }
        match self.validators_answer {
            true => turns(id, &self.validators),
            false => reads::assigned(id, &self.members).into_iter().collect(),
        }
    }
}

impl Responders {
    pub fn answer_at(&self, height: u64) -> bool {
        let epoch = height.checked_div(self.seated.epoch_length);
        let same_epoch = epoch.unwrap_or_default() == self.seated.epoch;
        let runs = |version| self.schedule.runs(height, version);
        let same_rules = runs(Version::ValidatorsAnswer) == self.seated.validators_answer
            && runs(Version::UntilAnswered) == self.seated.until_answered;
        same_epoch && same_rules
    }

    pub fn readers(&self, id: Ticket, made: u64) -> Vec<&[u8]> {
        self.seated.answerers(self.read_pin.as_ref(), id, made)
    }

    pub fn preparers(&self, id: Ticket, made: u64) -> Vec<&[u8]> {
        self.seated
            .answerers(self.preparation_pin.as_ref(), id, made)
    }
}

impl ReadsMoved {
    pub fn of(writes: &Writes) -> Result<ReadsMoved> {
        let parked = writes.programs.get(PARKED);
        let reseated = writes.programs.get(NETWORK).is_some_and(reseats);
        Ok(ReadsMoved {
            reads: moved(parked, namespace::READ_ROWS)?,
            preparations: moved(parked, namespace::PREPARATION_ROWS)?,
            reseated,
        })
    }
}

fn kernel(outcome: Outcome) -> Receipt {
    Receipt {
        program: reads::PROGRAM.to_owned(),
        outcome,
        events: Vec::new(),
        nested: Vec::new(),
    }
}

fn refused(refusal: Refusal) -> Receipt {
    rejected(reads::PROGRAM, refusal)
}

struct Answer {
    id: Ticket,
    at: u64,
    outcome: std::result::Result<Entry, Refusal>,
}

struct Reply {
    id: Ticket,
    at: u64,
    body: Vec<u8>,
}

fn due_id(key: &[u8]) -> Result<Ticket> {
    key.get(namespace::READS_DUE.len() + 8..)
        .and_then(|rest| <[u8; 8]>::try_from(rest).ok())
        .map(u64::from_be_bytes)
        .ok_or_else(|| Error::Corrupt("a read's due row is keyed by no read id".into()))
}

fn not_open(id: Ticket) -> Refusal {
    Refusal::new(reason::NOT_FOUND, format!("no read {id} is open"))
}

fn bundle_of(put: &Outcome) -> std::result::Result<u64, Refusal> {
    match put {
        Outcome::Applied { output } => abi::decode(output).map_err(|refusal| {
            Refusal::new(
                reason::UNEXPECTED_REPLY,
                format!("the blobs role answered a put with {}", refusal.sentence),
            )
        }),
        Outcome::Rejected(refusal) => Err(refusal.clone()),
    }
}

fn release(bundle: u64, kind: &str) -> blob::contract::Op {
    blob::contract::Op::Release {
        from: bundle,
        to: bundle.saturating_add(1),
        kind: kind.to_owned(),
    }
}

fn given(view: &View<'_>, id: Ticket) -> Result<Option<(ProgramId, Vec<blob::contract::Op>)>> {
    let Some(open) = row(view, id)? else {
        return preparation::given(view, id);
    };
    Ok(match open.state {
        State::Asked => None,
        State::Putting { bundle, read } => {
            Some((open.requester, vec![release(bundle, &read.entry.kind)]))
        }
    })
}

impl<'a, E> Source<'a, E>
where
    E: Context + Spawner,
{
    pub fn reads(&self) -> Result<Vec<(Ticket, Row)>> {
        open(&self.committed.view(Vec::new()), namespace::READ_ROWS)
    }

    pub(crate) fn name_requesters_by_place(&self, overlay: &mut Overlay) -> Result<()> {
        let view = self.committed.view(vec![&*overlay]);
        let reads = open::<Row>(&view, namespace::READ_ROWS)?;
        let preparations = open::<PreparationRow>(&view, namespace::PREPARATION_ROWS)?;
        for (id, mut row) in reads {
            if self.loaded.placed(&row.requester) {
                row.requester = self.loaded.place(&row.requester).to_owned();
                overlay.set(PARKED, row_key(id), abi::encode(&row));
            }
        }
        for (id, mut row) in preparations {
            if self.loaded.placed(&row.requester) {
                row.requester = self.loaded.place(&row.requester).to_owned();
                overlay.set(PARKED, preparation::key(id), abi::encode(&row));
            }
        }
        Ok(())
    }

    pub fn responders(&self, height: u64) -> Result<Option<Responders>> {
        self.seated_over(&self.committed.view(Vec::new()), height)
    }

    fn seated_over(&self, view: &View<'_>, height: u64) -> Result<Option<Responders>> {
        let seated = seated(view, self.schedule, height)?;
        Ok(seated.map(|seated| Responders {
            schedule: self.schedule,
            seated,
            read_pin: self.read_responder.clone(),
            preparation_pin: self.preparation_responder.clone(),
        }))
    }

    pub async fn holds(&self, blob: &BlobId, time: u64) -> Result<bool> {
        let height = self.height()?;
        let mut fuel = self.allowance();
        unit::held(
            self.world(height, time),
            Vec::new(),
            &Stage::default(),
            &[],
            blob,
            &mut fuel,
        )
        .await
    }

    fn opened(&self, id: Ticket, made: u64, overlay: &mut Overlay) {
        let waits_until_answered = self.schedule.runs(made, Version::UntilAnswered);
        if !waits_until_answered {
            overlay.set(PARKED, due_key(made, id), Vec::new());
        }
    }

    fn closed(&self, id: Ticket, made: u64, overlay: &mut Overlay) -> Result<()> {
        let due = due_key(made, id);
        let expires = self
            .committed
            .view(vec![&*overlay])
            .get(PARKED, &due)?
            .is_some();
        if expires {
            overlay.delete(PARKED, due);
        }
        overlay.delete(PARKED, row_key(id));
        overlay.delete(PARKED, preparation::key(id));
        Ok(())
    }

    pub(crate) fn reads_at(&self, target: &str, height: u64) -> bool {
        target == reads::PROGRAM && height >= self.reads_from
    }

    pub(crate) fn read_call(
        &self,
        program: &str,
        ticket: Ticket,
        payload: &[u8],
        height: u64,
        overlay: &mut Overlay,
    ) -> Result<Run> {
        let (target, query) = match self.asked::<Op>(payload, height) {
            Ok(Op::Read { target, query }) => (target, query),
            Ok(Op::Prepare {
                body,
                hash,
                kind,
                chunk_bytes,
            }) => {
                let preparation = reads::Preparation {
                    body,
                    hash,
                    kind,
                    chunk_bytes,
                };
                return self.prepare_call(program, ticket, preparation, height, overlay);
            }
            Ok(
                Op::Answer { .. } | Op::Ready { .. } | Op::PreparedAnswer { .. } | Op::Reply { .. },
            ) => {
                let refusal = Refusal::new(
                    reason::UNSUPPORTED,
                    "a program asks $reads to read; only a node answers a read",
                );
                return Ok(Run::finished(refused(refusal)));
            }
            Err(refusal) => return Ok(Run::finished(refused(refusal))),
        };
        let responders = self.seated_over(&self.committed.view(vec![&*overlay]), height)?;
        let unserved = responders.is_none_or(|seated| seated.readers(ticket, height).is_empty());
        if unserved {
            return Ok(Run::finished(refused(reads::unserved())));
        }
        let row = Row {
            requester: self.parks_as(program, height).to_owned(),
            target,
            query,
            made: height,
            state: State::Asked,
        };
        overlay.set(PARKED, row_key(ticket), abi::encode(&row));
        self.opened(ticket, height, overlay);
        Ok(Run {
            receipt: kernel(Outcome::Applied { output: Vec::new() }),
            status: Status::Deferred,
        })
    }

    pub(crate) async fn answer_read(
        &self,
        signer: &[u8],
        payload: &[u8],
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        match self.asked::<Op>(payload, height) {
            Err(refusal) => Ok(refused(refusal)),
            Ok(Op::Read { .. } | Op::Prepare { .. }) => Ok(refused(Refusal::new(
                reason::UNSUPPORTED,
                "a read is a program's call to $reads, never a frame of its own",
            ))),
            Ok(Op::Answer { id, at, outcome }) => {
                let answer = Answer { id, at, outcome };
                self.answered(signer, answer, height, time, overlay, stage)
                    .await
            }
            Ok(Op::Reply { id, at, body }) => {
                let reply = Reply { id, at, body };
                self.replied(signer, reply, height, time, overlay, stage)
                    .await
            }
            Ok(Op::Ready { id }) => self.ready(id, height, time, overlay, stage).await,
            Ok(Op::PreparedAnswer { id, at, outcome }) => {
                self.prepared_answer(signer, id, at, outcome, height, time, overlay, stage)
                    .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn answerable(
        &self,
        signer: &[u8],
        id: Ticket,
        at: u64,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<std::result::Result<Row, Refusal>> {
        let (open, responders) = {
            let view = self.committed.view(vec![overlay]);
            (row(&view, id)?, self.seated_over(&view, height)?)
        };
        let Some(open) = open else {
            return Ok(Err(not_open(id)));
        };
        let answered = match &open.state {
            State::Asked => false,
            State::Putting { .. } if !self.schedule.runs(height, Version::UntilAnswered) => true,
            State::Putting { read, .. } => {
                let mut fuel = self.allowance();
                unit::held(
                    self.world(height, time),
                    vec![overlay],
                    stage,
                    &[],
                    &read.entry.id,
                    &mut fuel,
                )
                .await?
            }
        };
        if answered {
            let answered = format!("read {id} is answered already");
            return Ok(Err(Refusal::new(reason::WRONG_STATE, answered)));
        }
        let theirs_to_answer =
            responders.is_some_and(|seated| seated.readers(id, open.made).contains(&signer));
        if !theirs_to_answer {
            let theirs = format!("read {id} is not this key's to answer");
            return Ok(Err(Refusal::new(reason::UNAUTHORIZED, theirs)));
        }
        let read_since_asked = open.made <= at;
        let read_by_now = at <= height;
        let in_bounds = read_since_asked && read_by_now;
        if !in_bounds {
            let made = open.made;
            let stale = format!(
                "read {id} was asked at {made}; an answer read at {at} is outside {made}..={height}"
            );
            return Ok(Err(Refusal::new(reason::INVALID_INPUT, stale)));
        }
        Ok(Ok(open))
    }

    async fn replied(
        &self,
        signer: &[u8],
        reply: Reply,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let Reply { id, at, body } = reply;
        let open = match self
            .answerable(signer, id, at, height, time, overlay, stage)
            .await?
        {
            Ok(open) => open,
            Err(refusal) => return Ok(refused(refusal)),
        };
        let mut receipt = kernel(Outcome::Applied { output: Vec::new() });
        self.end_given(id, height, time, &mut receipt, overlay, stage)
            .await?;
        let mut frame = self.open_frame(None, overlay)?;
        self.closed(id, open.made, overlay)?;
        let awaited = self
            .awaited(id, height, time, overlay, stage, &mut frame)
            .await?;
        if awaited {
            let answer = match self.keep_reply(&body, stage)? {
                Ok(entry) => {
                    self.hold(&open.requester, &entry.id, &row_key(id), height, overlay)?;
                    Ok(abi::encode(&Read { entry, at }))
                }
                Err(refusal) => Err(refusal),
            };
            self.resume_read(
                id,
                answer,
                height,
                time,
                &mut receipt,
                overlay,
                stage,
                &mut frame,
            )
            .await?;
        }
        self.close_frame(overlay, &frame);
        Ok(receipt)
    }

    fn keep_reply(
        &self,
        body: &[u8],
        stage: &mut Stage,
    ) -> Result<std::result::Result<Entry, Refusal>> {
        if let Some(meter) = self.meter {
            meter.spend(price::kept(body.len() as u64));
        }
        let id = match stage.put(HashKind::Sha256, reads::KIND, body) {
            Ok(id) => id,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let framed = stage
            .get(&id)
            .ok_or_else(|| Error::Corrupt("a staged reply is not in the stage".into()))?;
        Ok(Ok(Entry {
            id,
            len: framed.len() as u64,
            kind: reads::KIND.to_owned(),
        }))
    }

    async fn answered(
        &self,
        signer: &[u8],
        answer: Answer,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let Answer { id, at, outcome } = answer;
        let mut open = match self
            .answerable(signer, id, at, height, time, overlay, stage)
            .await?
        {
            Ok(open) => open,
            Err(refusal) => return Ok(refused(refusal)),
        };
        let mut receipt = kernel(Outcome::Applied { output: Vec::new() });
        self.end_given(id, height, time, &mut receipt, overlay, stage)
            .await?;
        let mut frame = self.open_frame(None, overlay)?;
        let awaited = self
            .awaited(id, height, time, overlay, stage, &mut frame)
            .await?;
        let entry = match (awaited, outcome) {
            (false, _) => None,
            (true, Err(refusal)) => {
                self.resume_read(
                    id,
                    Err(refusal),
                    height,
                    time,
                    &mut receipt,
                    overlay,
                    stage,
                    &mut frame,
                )
                .await?;
                None
            }
            (true, Ok(entry)) => Some(entry),
        };
        let Some(entry) = entry else {
            self.closed(id, open.made, overlay)?;
            self.close_frame(overlay, &frame);
            return Ok(receipt);
        };
        let put = self
            .put_read(
                &open.requester,
                &entry,
                height,
                time,
                overlay,
                stage,
                &mut frame,
            )
            .await?;
        let bundle = bundle_of(&put.outcome);
        receipt.nested.push(put);
        match bundle {
            Ok(bundle) => {
                let read = Read { entry, at };
                open.state = State::Putting { bundle, read };
                overlay.set(PARKED, row_key(id), abi::encode(&open));
            }
            Err(refusal) => {
                self.closed(id, open.made, overlay)?;
                self.resume_read(
                    id,
                    Err(refusal),
                    height,
                    time,
                    &mut receipt,
                    overlay,
                    stage,
                    &mut frame,
                )
                .await?;
            }
        }
        self.close_frame(overlay, &frame);
        Ok(receipt)
    }

    async fn ready(
        &self,
        id: Ticket,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Receipt> {
        let open = {
            let view = self.committed.view(vec![&*overlay]);
            row(&view, id)?
        };
        let Some(open) = open else {
            return self
                .ready_preparation(id, height, time, overlay, stage)
                .await;
        };
        let State::Putting { bundle, read } = open.state else {
            let early = format!("read {id} is not answered yet");
            return Ok(refused(Refusal::new(reason::WRONG_STATE, early)));
        };
        let mut frame = self.open_frame(None, overlay)?;
        let held = unit::held(
            self.world(height, time),
            vec![&*overlay],
            &*stage,
            &[],
            &read.entry.id,
            &mut frame.fuel,
        )
        .await?;
        if !held {
            let early = format!("the blobs role does not hold read {id}'s blob yet");
            return Ok(refused(Refusal::new(reason::WRONG_STATE, early)));
        }
        let mut receipt = kernel(Outcome::Applied { output: Vec::new() });
        self.closed(id, open.made, overlay)?;
        let awaited = self
            .awaited(id, height, time, overlay, stage, &mut frame)
            .await?;
        if awaited {
            self.hold(
                &open.requester,
                &read.entry.id,
                &row_key(id),
                height,
                overlay,
            )?;
        }
        self.end_custody(
            &open.requester,
            vec![release(bundle, &read.entry.kind)],
            height,
            time,
            &mut receipt,
            overlay,
            stage,
            &mut frame,
        )
        .await?;
        if awaited {
            let answer = Ok(abi::encode(&read));
            self.resume_read(
                id,
                answer,
                height,
                time,
                &mut receipt,
                overlay,
                stage,
                &mut frame,
            )
            .await?;
        }
        self.close_frame(overlay, &frame);
        Ok(receipt)
    }

    pub(crate) async fn expire_reads(
        &self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        if height < self.reads_from {
            return Ok(());
        }
        let past = height.saturating_add(1).to_be_bytes();
        let hi = [namespace::READS_DUE, &past].concat();
        let oldest_due = Scan::range(namespace::READS_DUE.to_vec(), Some(hi)).limit(1);
        loop {
            let due = self
                .committed
                .view(vec![&*overlay])
                .scan(PARKED, &oldest_due)?;
            let Some(entry) = due.into_iter().next().filter(|_| self.room()) else {
                return Ok(());
            };
            let id = due_id(&entry.key)?;
            let mut receipt = kernel(Outcome::Applied { output: Vec::new() });
            self.end_given(id, height, time, &mut receipt, overlay, stage)
                .await?;
            let mut frame = self.open_frame(None, overlay)?;
            overlay.delete(PARKED, entry.key);
            overlay.delete(PARKED, row_key(id));
            overlay.delete(PARKED, preparation::key(id));
            let awaited = self
                .awaited(id, height, time, overlay, stage, &mut frame)
                .await?;
            if awaited {
                let expired = Err(reads::expired(id));
                self.resume_read(
                    id,
                    expired,
                    height,
                    time,
                    &mut receipt,
                    overlay,
                    stage,
                    &mut frame,
                )
                .await?;
            }
            self.close_frame(overlay, &frame);
        }
    }

    async fn awaited(
        &self,
        id: Ticket,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
        frame: &mut Frame<'a>,
    ) -> Result<bool> {
        let asked = abi::kernel::Read::Awaits(abi::kernel::awaits::Read::Ticket { ticket: id });
        let mut kernels = self.allowance();
        let fuel = match self.owes_at(height) {
            true => &mut *kernels,
            false => &mut *frame.fuel,
        };
        let reply =
            unit::kernel_read(self.world(height, time), vec![overlay], stage, asked, fuel).await?;
        let row = reply.and_then(|bytes| abi::decode::<abi::kernel::awaits::Reply>(&bytes));
        Ok(matches!(
            row,
            Ok(abi::kernel::awaits::Reply::Ticket(Some(_)))
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_read(
        &self,
        requester: &str,
        entry: &Entry,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Receipt> {
        self.put_read_entries(
            requester,
            std::slice::from_ref(entry),
            height,
            time,
            overlay,
            stage,
            frame,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn put_read_entries(
        &self,
        requester: &str,
        entries: &[Entry],
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Receipt> {
        let put = blob::contract::Op::Put {
            blobs: entries
                .iter()
                .map(|entry| blob::contract::Entry {
                    id: entry.id,
                    len: entry.len,
                    kind: entry.kind.clone(),
                })
                .collect(),
        };
        self.tell_blobs(requester, &put, height, time, overlay, stage, frame)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn end_given(
        &self,
        id: Ticket,
        height: u64,
        time: u64,
        receipt: &mut Receipt,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        let given = given(&self.committed.view(vec![&*overlay]), id)?;
        let Some((requester, ended)) = given else {
            return Ok(());
        };
        let mut frame = self.open_frame(None, overlay)?;
        self.end_custody(
            &requester, ended, height, time, receipt, overlay, stage, &mut frame,
        )
        .await?;
        self.close_frame(overlay, &frame);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn end_custody(
        &self,
        requester: &str,
        ended: Vec<blob::contract::Op>,
        height: u64,
        time: u64,
        receipt: &mut Receipt,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<()> {
        if !self.schedule.runs(height, Version::Growth) {
            return Ok(());
        }
        for op in ended {
            let told = self
                .tell_blobs(requester, &op, height, time, overlay, stage, frame)
                .await?;
            receipt.nested.push(told);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn tell_blobs(
        &self,
        requester: &str,
        op: &blob::contract::Op,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<Receipt> {
        let blobs = self.role(role::BLOBS)?.clone();
        let requester = self.runs_as(requester, height);
        let sender = match self
            .account_of(requester, height, time, overlay, stage, frame)
            .await?
        {
            Ok(sender) => sender,
            Err(refusal) => return Ok(rejected(&blobs, refusal)),
        };
        let env = self.env(&blobs, requester, sender, Cause::Direct, height, time);
        let call = ProgramCall::Execute(abi::encode(op));
        let ran =
            Box::pin(self.run_frame(&blobs, call, env, Waiter::Nobody, overlay, stage, frame, 1))
                .await?;
        Ok(ran.receipt)
    }

    fn hold(
        &self,
        requester: &str,
        blob: &BlobId,
        line: &[u8],
        height: u64,
        overlay: &mut Overlay,
    ) -> Result<()> {
        let requester = self.runs_as(requester, height);
        let place = self.loaded.place(requester).to_owned();
        let key = namespace::blob(blob);
        let roster = self.committed.view(vec![&*overlay]).get(BLOBS, &key)?;
        overlay.set(BLOBS, namespace::line(&place, line), namespace::blob(blob));
        overlay.set(BLOBS, namespace::on(blob, &place, line), Vec::new());
        let listed = namespace::Change::List(stowed::refused(roster.as_deref())?);
        match namespace::changed(roster.as_deref(), &place, listed)? {
            namespace::Roster::Unchanged => {}
            namespace::Roster::Written(value) => overlay.set(BLOBS, key, value),
            namespace::Roster::Dropped => overlay.delete(BLOBS, key),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn resume_read(
        &self,
        id: Ticket,
        answer: awaits::Answer,
        height: u64,
        time: u64,
        receipt: &mut Receipt,
        overlay: &mut Overlay,
        stage: &mut Stage,
        frame: &mut Frame<'a>,
    ) -> Result<()> {
        let env = Env {
            network: self.network.to_vec(),
            height,
            time,
            me: reads::PROGRAM.to_owned(),
            origin: Origin::System,
            sender: None,
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let resolve = abi::kernel::awaits::Ask::Resolve { ticket: id, answer };
        let told = self
            .tell_awaits(Origin::System, resolve, &env, overlay, stage, frame, 1)
            .await?;
        receipt.nested.push(told);
        Ok(())
    }
}
