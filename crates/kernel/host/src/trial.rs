//! What the kernel asks code before a role rests on it. An upgrade lands, and a role moves, only
//! once the new code has moved its own data and answers what the kernel will ask it there, and an
//! epoch closes on the seats before it when the validators program names none a network can run on.
use std::collections::{BTreeMap, BTreeSet};

use abi::carrier::{self, halo, valset};
use abi::kernel::{self, awaits, identity, programs, validators};
use abi::version::Version;
use abi::{
    BlobId, Cause, Env, Origin, Outcome, Principal, ProgramCall, ProgramId, Receipt, Refusal,
    Roles, Scan, reason, role, upgrade,
};
use blob::{Stage, contract::quorum};
use borsh::BorshDeserialize;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use sha2::{Digest as _, Sha256};
use state::{Overlay, valid_program_id};

use crate::limits::Allowance;
use crate::unit::{self, Places, Slot, World, refusal_of};
use crate::{
    Error, Host, NETWORK, PROGRAMS, Result, namespace, program_id, programs_of, refused_with,
    rejected, roster_of,
};

const READ_AS_A_NODE_STARTS: [carrier::Read; 3] = [
    carrier::Read::Valset(valset::Read::Members),
    carrier::Read::Valset(valset::Read::HaloCleared),
    carrier::Read::Halo(halo::Read::Lanes),
];

pub(crate) type Landing = (Vec<Receipt>, Option<Refusal>);

type Answered<T> = Result<std::result::Result<T, Refusal>>;

pub(crate) struct Roster {
    pub(crate) entries: Vec<programs::Entry>,
    pub(crate) roles: Roles,
    /// The programs of `entries` that land as one, a set of them each.
    pub(crate) as_one: Vec<Vec<ProgramId>>,
}

pub(crate) type Rename = (ProgramId, ProgramId);

pub(crate) struct Taken<'a> {
    pub(crate) codes: BTreeMap<ProgramId, BlobId>,
    pub(crate) refused: &'a [(ProgramId, Refusal)],
    pub(crate) waits: &'a [ProgramId],
}

pub(crate) struct Seats {
    pub(crate) members: Vec<validators::Member>,
    pub(crate) validators: Vec<Vec<u8>>,
}

impl Seats {
    fn usable(self) -> std::result::Result<Seats, Refusal> {
        let unusable = |why: &str| {
            let sentence = format!("the validators program seats {why}");
            Err(Refusal::new(reason::UNEXPECTED_REPLY, sentence))
        };
        let members: BTreeSet<&[u8]> = self.members.iter().map(|m| m.key.as_slice()).collect();
        let voters: BTreeSet<&[u8]> = self.validators.iter().map(Vec::as_slice).collect();
        if voters.is_empty() {
            return unusable("no validator");
        }
        if voters.len() < self.validators.len() {
            return unusable("a validator twice");
        }
        if voters
            .iter()
            .any(|key| PublicKey::decode(Copying(key)).is_err())
        {
            return unusable("a validator by no ed25519 key");
        }
        if !voters.is_subset(&members) {
            return unusable("a validator that is no member");
        }
        Ok(self)
    }
}

fn answer<T: BorshDeserialize>(role: &str, bytes: &[u8]) -> std::result::Result<T, Refusal> {
    abi::decode(bytes).map_err(|refusal| {
        let sentence = format!("the {role} role answered with {}", refusal.sentence);
        Refusal::new(reason::UNEXPECTED_REPLY, sentence)
    })
}

fn answers_the_read(read: &carrier::Read, answer: &carrier::Answer) -> bool {
    use carrier::{Answer, Read};
    match (read, answer) {
        (Read::Valset(valset::Read::Members), Answer::Valset(answer)) => {
            matches!(answer, valset::Answer::Members(_))
        }
        (Read::Valset(valset::Read::HaloCleared), Answer::Valset(answer)) => {
            matches!(answer, valset::Answer::HaloCleared(_))
        }
        (Read::Halo(halo::Read::Lanes), Answer::Halo(answer)) => {
            matches!(answer, halo::Answer::Lanes(_))
        }
        _ => false,
    }
}

pub(crate) fn another_reply(role: &str, asked: &str) -> Refusal {
    let sentence = format!("the {role} role answered {asked} with another reply");
    Refusal::new(reason::UNEXPECTED_REPLY, sentence)
}

fn filled_with(roles: &Roles, role: &str, program: &str) -> Roles {
    let rows = roles.iter().map(|(role, program)| (role, program.as_str()));
    rows.chain([(role, program)]).collect()
}

fn filled_by(roles: &Roles, program: &str) -> Vec<String> {
    let rows = roles.iter().filter(|(_, filling)| *filling == program);
    rows.map(|(role, _)| role.to_owned()).collect()
}

impl<E> Host<E>
where
    E: Context + Spawner,
{
    fn world_under<'w>(&'w self, roles: &'w Roles, height: u64, time: u64) -> World<'w, E> {
        World {
            roles,
            answers: None,
            ..self.world(height, time)
        }
    }

    async fn asked(
        &self,
        roles: &Roles,
        read: kernel::Read,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Vec<u8>> {
        let world = self.world_under(roles, height, time);
        let fuel = &mut self.unmetered().allowance();
        unit::kernel_read(world, vec![overlay], stage, read, fuel).await
    }

    pub(crate) async fn roster(
        &self,
        roles: &Roles,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Roster> {
        let at = kernel::Read::Programs(programs::Read::At(height));
        let listed = self.asked(roles, at, height, time, overlay, stage).await?;
        let entries = match listed.and_then(|bytes| roster_of(&bytes)) {
            Ok(entries) => entries,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let table = kernel::Read::Programs(programs::Read::Roles);
        let named = self
            .asked(roles, table, height, time, overlay, stage)
            .await?;
        let filled = match named.and_then(|bytes| roles_among(&entries, &bytes)) {
            Ok(filled) => filled,
            Err(refusal) => return Ok(Err(refusal)),
        };
        let as_one = self
            .as_one(roles, &entries, height, time, overlay, stage)
            .await?;
        Ok(as_one.map(|as_one| Roster {
            entries,
            roles: filled,
            as_one,
        }))
    }

    /// Which of `entries` land as one. None do where the programs role knows no such question.
    /// Where it knows it and cannot answer, the roster is not read, since one by one they would
    /// break each other.
    async fn as_one(
        &self,
        roles: &Roles,
        entries: &[programs::Entry],
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Vec<Vec<ProgramId>>> {
        let brings_code =
            |entry: &programs::Entry| self.loaded.code(&entry.program) != Some(entry.code);
        let knows_sets = self.protocol.schedule.runs(height, Version::AsOne);
        if !knows_sets || !entries.iter().any(brings_code) {
            return Ok(Ok(Vec::new()));
        }
        let sets = self.sets(roles, height, time, overlay, stage).await?;
        Ok(sets.and_then(|sets| sets_among(entries, sets)))
    }

    async fn sets(
        &self,
        roles: &Roles,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Vec<Vec<ProgramId>>> {
        let told = self
            .sets_at(roles, height, height, time, overlay, stage)
            .await?;
        let Err(refusal) = told else {
            return Ok(told);
        };
        let known = self.sets_at(roles, 0, height, time, overlay, stage).await?;
        Ok(match known {
            Ok(_) => Err(refusal),
            Err(_) => Ok(Vec::new()),
        })
    }

    async fn sets_at(
        &self,
        roles: &Roles,
        lands: u64,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Vec<Vec<ProgramId>>> {
        let asking = kernel::Read::Programs(programs::Read::AsOne(lands));
        let told = self
            .asked(roles, asking, height, time, overlay, stage)
            .await?;
        let told = told.and_then(|bytes| answer(role::PROGRAMS, &bytes));
        Ok(told.and_then(|reply| match reply {
            programs::Reply::AsOne(sets) => Ok(sets),
            _ => Err(another_reply(role::PROGRAMS, "AsOne")),
        }))
    }

    /// Who signed that they prepared each of `codes`, of those a waiting change brings.
    async fn signed(
        &self,
        roles: &Roles,
        codes: Vec<BlobId>,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Vec<Option<Vec<Vec<u8>>>>> {
        let asked = codes.len();
        let asking = kernel::Read::Programs(programs::Read::Prepared(codes));
        let told = self
            .asked(roles, asking, height, time, overlay, stage)
            .await?;
        let told = told.and_then(|bytes| answer(role::PROGRAMS, &bytes));
        Ok(told.and_then(|reply| match reply {
            programs::Reply::Prepared(signed) if signed.len() == asked => Ok(signed),
            _ => Err(another_reply(role::PROGRAMS, "Prepared")),
        }))
    }

    /// The codes `entries` bring that a quorum of the epoch's validators has not signed that they
    /// prepared. None are, where the programs role knows no such question. Where it does, no
    /// failure takes code in: what it cannot answer in one question it is asked in two, and a code
    /// it cannot answer for alone is unprepared.
    pub(crate) async fn unprepared(
        &self,
        entries: &[programs::Entry],
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<BTreeSet<BlobId>> {
        let mut unprepared = BTreeSet::new();
        let brought = entries
            .iter()
            .filter(|entry| !self.loaded.took_in(&entry.program, &entry.code));
        let brought: BTreeSet<BlobId> = brought.map(|entry| entry.code).collect();
        if brought.is_empty() || !self.prepares(height) {
            return Ok(unprepared);
        }
        let known = self
            .signed(&self.roles, Vec::new(), height, time, overlay, stage)
            .await?;
        if known.is_err() {
            return Ok(unprepared);
        }
        let seated = self.seated(height)?;
        let mut questions = vec![Vec::from_iter(brought)];
        while let Some(mut codes) = questions.pop() {
            let told = self
                .signed(&self.roles, codes.clone(), height, time, overlay, stage)
                .await?;
            match told {
                Ok(signed) => {
                    let answers = codes.into_iter().zip(signed);
                    let short = answers.filter(|(_, signed)| !is_quorum(&seated, signed));
                    unprepared.extend(short.map(|(code, _)| code));
                }
                Err(refusal) => match codes.len() {
                    1 => {
                        log_unread(height, &codes[0], &refusal);
                        unprepared.extend(codes);
                    }
                    several => {
                        questions.push(codes.split_off(several / 2));
                        questions.push(codes);
                    }
                },
            }
        }
        Ok(unprepared)
    }

    fn seated(&self, height: u64) -> Result<BTreeSet<Vec<u8>>> {
        let epoch = height / self.epoch_length()?;
        let recorded = self.epoch_validators(epoch)?.unwrap_or_default();
        match recorded.is_empty() {
            true => Err(Error::Corrupt(format!("epoch {epoch} seats no validator"))),
            false => Ok(recorded.into_iter().collect()),
        }
    }

    pub(crate) fn prepares(&self, height: u64) -> bool {
        self.protocol.schedule.runs(height, Version::Prepared)
    }

    pub(crate) async fn renames(
        &self,
        roles: &Roles,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Vec<Rename>> {
        let asking = kernel::Read::Programs(programs::Read::Renames(height));
        let told = self
            .asked(roles, asking, height, time, overlay, stage)
            .await?;
        let named = told.and_then(|bytes| answer(role::PROGRAMS, &bytes));
        Ok(named.and_then(|reply| match reply {
            programs::Reply::Renames(renames) => Ok(renames),
            _ => Err(Refusal::new(
                reason::UNEXPECTED_REPLY,
                "the programs role answered Renames with another reply",
            )),
        }))
    }

    pub(crate) async fn seats(
        &self,
        roles: &Roles,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<Seats> {
        let asking = kernel::Read::Validators(validators::Read::Members);
        let told = self
            .asked(roles, asking, height, time, overlay, stage)
            .await?;
        let members = match told.and_then(|bytes| answer(role::VALIDATORS, &bytes)) {
            Ok(validators::Reply::Members(members)) => members,
            Ok(_) => return Ok(Err(another_reply(role::VALIDATORS, "Members"))),
            Err(refusal) => return Ok(Err(refusal)),
        };
        if members.len() > validators::MAX_MEMBERS as usize {
            let sentence = format!(
                "the validators program seats {} members, and a block carries the signatures of {}",
                members.len(),
                validators::MAX_MEMBERS
            );
            return Ok(Err(Refusal::new(reason::CAPACITY, sentence)));
        }
        let asking = kernel::Read::Validators(validators::Read::Validators);
        let told = self
            .asked(roles, asking, height, time, overlay, stage)
            .await?;
        let seated = told.and_then(|bytes| answer(role::VALIDATORS, &bytes));
        Ok(seated.and_then(|reply| match reply {
            validators::Reply::Validators(validators) => Ok(Seats {
                members,
                validators,
            }),
            _ => Err(another_reply(role::VALIDATORS, "Validators")),
        }))
    }

    fn seats_before(&self, epoch: u64, height: u64) -> Result<Option<Seats>> {
        let tried = self.protocol.schedule.runs(height, Version::Trial);
        let Some(before) = epoch.checked_sub(1).filter(|_| tried) else {
            return Ok(None);
        };
        let recorded = self
            .epoch_members(before)?
            .zip(self.epoch_validators(before)?);
        Ok(recorded.map(|(members, validators)| Seats {
            members,
            validators,
        }))
    }

    pub(crate) async fn seats_for(
        &self,
        epoch: u64,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<Seats> {
        let asked = self
            .seats(&self.roles, height, time, overlay, stage)
            .await?;
        let Some(before) = self.seats_before(epoch, height)? else {
            return asked.map_err(|refusal| {
                Error::Corrupt(format!("epoch {epoch} is not seated: {refusal}"))
            });
        };
        Ok(asked.and_then(Seats::usable).unwrap_or_else(|refusal| {
            tracing::warn!(
                target: "ducktape::programs",
                event = "epoch_seats_kept",
                epoch,
                height,
                reason = %refusal.reason,
                sentence = %refusal.sentence,
            );
            before
        }))
    }

    async fn accounts_answer(
        &self,
        roles: &Roles,
        program: &str,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<()> {
        let epoch = height / self.epoch_length()?;
        let seated = self.epoch_validators(epoch)?.unwrap_or_default();
        let a_key = seated.into_iter().next().unwrap_or_default();
        for asked in [
            identity::Read::Account(a_key),
            identity::Read::OfProgram(program.to_owned()),
        ] {
            let its_own = matches!(asked, identity::Read::OfProgram(_));
            let world = self.world_under(roles, height, time);
            let fuel = &mut self.unmetered().allowance();
            let account = self
                .source()
                .account_in(asked, world, overlay, stage, fuel)
                .await?;
            match account {
                Err(refusal) => return Ok(Err(refusal)),
                Ok(None) if its_own => {
                    let sentence = format!("{program} knows no account of its own");
                    return Ok(Err(Refusal::new(reason::UNEXPECTED_REPLY, sentence)));
                }
                Ok(_) => {}
            }
        }
        Ok(Ok(()))
    }

    async fn starts_a_node(
        &self,
        role: &str,
        program: &str,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<()> {
        let roles = &filled_with(&self.roles, role, program);
        let reads = READ_AS_A_NODE_STARTS.into_iter();
        for read in reads.filter(|read| read.role() == role) {
            let world = self.world_under(roles, height, time);
            let fuel = &mut self.unmetered().allowance();
            let layers = vec![overlay];
            let (system, program) = (Origin::System, program.to_owned());
            let told =
                unit::carried(world, layers, stage, system, program, read.clone(), fuel).await?;
            let answered = told.and_then(|bytes| answer::<carrier::Answer>(role, &bytes));
            match answered {
                Ok(answer) if answers_the_read(&read, &answer) => {}
                Ok(_) => {
                    let sentence = format!("the {role} role answered {read:?} with another answer");
                    return Ok(Err(Refusal::new(reason::UNEXPECTED_REPLY, sentence)));
                }
                Err(refusal) => return Ok(Err(refusal)),
            }
        }
        Ok(Ok(()))
    }

    async fn answers_for(
        &self,
        role: &str,
        program: &str,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<()> {
        let asked = self
            .answers_the_kernel(role, program, height, time, overlay, stage)
            .await?;
        if asked.is_err() {
            return Ok(asked);
        }
        self.starts_a_node(role, program, height, time, overlay, stage)
            .await
    }

    async fn answers_the_kernel(
        &self,
        role: &str,
        program: &str,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<()> {
        let Some(code) = self.loaded.code(program) else {
            let refusal = unit::unknown(&self.store.view(vec![overlay]), program)?;
            return Ok(Err(refusal));
        };
        let roles = &filled_with(&self.roles, role, program);
        match role {
            role::PROGRAMS => {
                let roster = self.roster(roles, height, time, overlay, stage).await?;
                let refuses_whole = self.protocol.schedule.runs(height, Version::Told);
                if roster.is_err() || !refuses_whole {
                    return Ok(roster.map(|_| ()));
                }
                let renames = self.renames(roles, height, time, overlay, stage).await?;
                if renames.is_err() || !self.prepares(height) {
                    return Ok(renames.map(|_| ()));
                }
                let known = self
                    .signed(roles, Vec::new(), height, time, overlay, stage)
                    .await?;
                let knows_sets = self.protocol.schedule.runs(height, Version::AsOne);
                if known.is_err() || !knows_sets {
                    return Ok(known.map(|_| ()));
                }
                let sets = self.sets(roles, height, time, overlay, stage).await?;
                Ok(sets.map(|_| ()))
            }
            role::VALIDATORS => {
                let seats = self.seats(roles, height, time, overlay, stage).await?;
                Ok(seats.and_then(Seats::usable).map(|_| ()))
            }
            role::IDENTITY => {
                self.accounts_answer(roles, program, height, time, overlay, stage)
                    .await
            }
            role::AWAITS => {
                let asking = kernel::Read::Awaits(awaits::Read::Ticket { ticket: 0 });
                let told = self
                    .asked(roles, asking, height, time, overlay, stage)
                    .await?;
                let ticket = told.and_then(|bytes| answer::<awaits::Reply>(role, &bytes));
                Ok(ticket.map(|_| ()))
            }
            role::BLOBS => {
                let world = self.world_under(roles, height, time);
                let fuel = &mut self.unmetered().allowance();
                let held = unit::custody(world, vec![overlay], stage, &[], &code, fuel).await?;
                Ok(held.map(|_| ()))
            }
            _ => Ok(Ok(())),
        }
    }

    pub(crate) async fn stands(
        &self,
        entry: &programs::Entry,
        named: &Roles,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Answered<()> {
        let program = &entry.program;
        let compiled = self.loaded.module_at(program, height, &self.blobs, stage)?;
        if let Some(Err(fault)) = compiled {
            return Ok(Err(refusal_of(fault)));
        }
        let filled: BTreeSet<String> = [&self.roles, named]
            .into_iter()
            .flat_map(|roles| filled_by(roles, program))
            .collect();
        for role in &filled {
            let answered = self
                .answers_for(role, program, height, time, overlay, stage)
                .await?;
            if answered.is_err() {
                return Ok(answered);
            }
        }
        Ok(Ok(()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn upgrade(
        &mut self,
        entry: &programs::Entry,
        from: BlobId,
        named: &Roles,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Landing> {
        let module = match self.load(entry, height, stage)? {
            Ok(module) => module,
            Err(refusal) => return Ok(refused(entry, refusal)),
        };
        let mark = overlay.checkpoint();
        let replaced = self.loaded.admit(entry.program.clone(), entry.code, module);
        let mut fuel = self.allowance();
        let told = Box::pin(self.tell_upgraded(
            &entry.program,
            from,
            &mut fuel,
            height,
            time,
            overlay,
            stage,
        ))
        .await?;
        drop(fuel);
        let stands = match told.iter().find_map(refused_with) {
            Some(refusal) => Err(refusal),
            None => {
                self.stands(entry, named, height, time, overlay, stage)
                    .await?
            }
        };
        if let Err(refusal) = stands {
            overlay.restore(mark);
            self.loaded.put_back(&entry.program, replaced);
            return Ok(refused(entry, refusal));
        }
        if let Some(replaced) = replaced {
            self.keep_replaced(&entry.program, replaced, height, overlay);
        }
        let landed = landed(entry, overlay);
        Ok((vec![told.unwrap_or(landed)], None))
    }

    pub(crate) fn keep_replaced(
        &mut self,
        program: &str,
        replaced: Slot,
        height: u64,
        overlay: &mut Overlay,
    ) {
        if self.prepares(height) {
            let row = namespace::before(program);
            overlay.set(NETWORK, row, abi::encode(&replaced.code()));
            self.loaded.keep_before(program, replaced);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn tell_upgraded<'h>(
        &'h self,
        program: &str,
        from: BlobId,
        fuel: &mut Allowance<'h>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Option<Receipt>> {
        if !self.hears_of_upgrades(program, height, stage)? {
            return Ok(None);
        }
        let env = Env {
            network: self.network.clone(),
            height,
            time,
            me: program.to_owned(),
            origin: Origin::System,
            sender: Some(Principal::System),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let call = ProgramCall::Upgraded { from };
        self.source()
            .run_on(fuel, None, program, call, env, overlay, stage)
            .await
            .map(Some)
    }

    fn hears_of_upgrades(&self, program: &str, height: u64, stage: &Stage) -> Result<bool> {
        if !self.protocol.schedule.runs(height, Version::Upgraded) {
            return Ok(false);
        }
        let compiled = self.loaded.module_at(program, height, &self.blobs, stage)?;
        Ok(matches!(compiled, Some(Ok(code)) if code.exports(upgrade::EXPORT)))
    }

    pub(crate) async fn tell_running(
        &self,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Vec<Receipt>> {
        let mut receipts = Vec::new();
        if !self.protocol.schedule.runs(height, Version::Upgraded) {
            return Ok(receipts);
        }
        let begins = self.protocol.schedule.opens(height, Version::Upgraded);
        let view = self.store.view(vec![&*overlay]);
        let untold: Vec<ProgramId> = match begins {
            true => programs_of(&view)?
                .keys()
                .map(|program| self.loaded.place(program).to_owned())
                .collect(),
            false => view
                .scan(NETWORK, &Scan::prefix(namespace::UNTOLD))?
                .into_iter()
                .map(|row| program_id(row.key[namespace::UNTOLD.len()..].to_vec()))
                .collect::<Result<_>>()?,
        };
        for place in untold {
            let program = self.loaded.runs_at(&place).to_owned();
            let hears = self.hears_of_upgrades(&program, height, stage)?;
            let waits = hears && !self.meter.room();
            match (begins, waits) {
                (true, true) => overlay.set(NETWORK, namespace::untold(&place), Vec::new()),
                (false, false) => overlay.delete(NETWORK, namespace::untold(&place)),
                (true, false) | (false, true) => {}
            }
            let code = self.loaded.code(&program).filter(|_| hears && !waits);
            let Some(code) = code else {
                continue;
            };
            let mark = overlay.checkpoint();
            let mut fuel = self.allowance();
            let told = Box::pin(
                self.tell_upgraded(&program, code, &mut fuel, height, time, overlay, stage),
            )
            .await?;
            drop(fuel);
            if let Some(refusal) = told.iter().find_map(refused_with) {
                overlay.restore(mark);
                tracing::warn!(
                    target: "ducktape::programs",
                    event = "upgraded_refused",
                    program = %program,
                    height,
                    reason = %refusal.reason,
                    sentence = %refusal.sentence,
                );
            }
            receipts.extend(told);
        }
        Ok(receipts)
    }

    pub(crate) async fn roles_that_answer(
        &self,
        named: Roles,
        taken: &Taken<'_>,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<(Roles, Vec<(String, Refusal)>)> {
        let mut refused: BTreeMap<&ProgramId, Refusal> = taken
            .refused
            .iter()
            .map(|(program, refusal)| (program, refusal.clone()))
            .collect();
        let moves: Vec<_> = named
            .iter()
            .filter(|(role, program)| self.roles.get(role) != Some(*program))
            .collect();
        for &(role, program) in &moves {
            let decided = refused.contains_key(program) || taken.waits.contains(program);
            if decided {
                continue;
            }
            let runs_other_code = self
                .loaded
                .code(program)
                .is_some_and(|code| taken.codes.get(program) != Some(&code));
            let answered = match runs_other_code {
                true => Err(Refusal::new(
                    reason::WRONG_STATE,
                    "it does not run the code the roster names for it",
                )),
                false => {
                    self.answers_for(role, program, height, time, overlay, stage)
                        .await?
                }
            };
            if let Err(refusal) = answered {
                refused.insert(program, refusal);
            }
        }
        let stayed: Vec<(String, Refusal)> = moves
            .iter()
            .filter_map(|&(role, program)| {
                let Refusal { reason, sentence } = refused.get(program)?;
                let sentence = format!("the {role} role does not move to {program}: {sentence}");
                Some((role.to_owned(), Refusal::new(reason.clone(), sentence)))
            })
            .collect();
        let waits = moves
            .iter()
            .filter(|(_, program)| taken.waits.contains(program))
            .map(|&(role, _)| role);
        let stays: BTreeSet<&str> = stayed
            .iter()
            .map(|(role, _)| role.as_str())
            .chain(waits)
            .collect();
        let moved = named.iter().filter(|(role, _)| !stays.contains(role));
        let kept = self.roles.iter().filter(|(role, _)| stays.contains(role));
        let filled = moved
            .chain(kept)
            .map(|(role, program)| (role, program.as_str()))
            .collect();
        Ok((filled, stayed))
    }

    pub(crate) async fn tell_programs(
        &self,
        told: programs::Ask,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<()> {
        let program = self.role(role::PROGRAMS)?;
        let env = Env {
            network: self.network.clone(),
            height,
            time,
            me: program.clone(),
            origin: Origin::System,
            sender: Some(Principal::System),
            roles: self.roles.clone(),
            cause: Cause::Direct,
        };
        let call = ProgramCall::Kernel(kernel::Ask::Programs(told));
        let checkpoint = overlay.checkpoint();
        let heard = self
            .source()
            .run(program, call, env, overlay, stage)
            .await?;
        if let Outcome::Rejected(refusal) = heard.outcome {
            overlay.restore(checkpoint);
            tracing::warn!(
                target: "ducktape::programs",
                event = "landing_unheard",
                height,
                program = %program,
                reason = %refusal.reason,
                sentence = %refusal.sentence,
            );
        }
        Ok(())
    }
}

fn refused(entry: &programs::Entry, refusal: Refusal) -> Landing {
    let receipt = rejected(&entry.program, refusal.clone());
    (vec![receipt], Some(refusal))
}

pub(crate) fn unreadable(entry: &programs::Entry) -> Landing {
    refused(entry, not_held(&entry.code))
}

pub(crate) fn not_held(code: &BlobId) -> Refusal {
    let sentence = format!(
        "code {} is no blob this network holds",
        abi::hex(code.digest())
    );
    Refusal::new(reason::NOT_FOUND, sentence)
}

fn is_quorum(seated: &BTreeSet<Vec<u8>>, signed: &Option<Vec<Vec<u8>>>) -> bool {
    let signed: BTreeSet<&Vec<u8>> = signed.iter().flatten().collect();
    let count = seated.iter().filter(|key| signed.contains(key)).count();
    count >= quorum(seated.len())
}

fn log_unread(height: u64, code: &BlobId, refusal: &Refusal) {
    tracing::warn!(
        target: "ducktape::programs",
        event = "signatures_unread",
        height,
        code = %abi::hex(code.digest()),
        reason = %refusal.reason,
        sentence = %refusal.sentence,
    );
}

pub(crate) fn landed(entry: &programs::Entry, overlay: &mut Overlay) -> Receipt {
    runs(entry, overlay);
    applied(&entry.program)
}

pub(crate) fn runs(entry: &programs::Entry, overlay: &mut Overlay) {
    overlay.set(
        PROGRAMS,
        entry.program.clone().into_bytes(),
        abi::encode(&entry.code),
    );
}

pub(crate) fn applied(program: &str) -> Receipt {
    Receipt {
        program: program.to_owned(),
        outcome: Outcome::Applied { output: Vec::new() },
        events: Vec::new(),
        nested: Vec::new(),
    }
}

pub(crate) fn fills_a_role(roles: &Roles, program: &str) -> bool {
    roles.iter().any(|(_, filling)| filling == program)
}

pub(crate) fn decided_by(roster: [u8; 32], named: &Roles, filled: &Roles, held: bool) -> [u8; 32] {
    Sha256::digest(abi::encode(&(roster, named, filled, held))).into()
}

pub(crate) fn moved(program: &ProgramId, moves: &[(ProgramId, ProgramId)]) -> ProgramId {
    let moved = moves.iter().find(|(from, _)| from == program);
    moved.map_or(program, |(_, to)| to).clone()
}

pub(crate) fn renamed(roles: &Roles, moves: &[(ProgramId, ProgramId)]) -> Roles {
    roles
        .iter()
        .map(|(role, program)| (role, moved(program, moves)))
        .collect()
}

pub(crate) fn renames_due(
    asked: Vec<Rename>,
    running: &BTreeMap<ProgramId, BlobId>,
    entries: &[programs::Entry],
    places: &Places,
) -> (Vec<Rename>, Vec<(Rename, Refusal)>) {
    let listed = |program: &str| entries.iter().any(|entry| entry.program == program);
    let made_before = |to: &str| running.contains_key(to) && places.came_by_a_rename(to);
    let due: BTreeSet<Rename> = asked
        .into_iter()
        .filter(|(from, to)| running.contains_key(from) && !listed(from) && listed(to))
        .filter(|(_, to)| !made_before(to))
        .collect();
    let why_not = |(from, to): &Rename| {
        if !valid_program_id(to) {
            return Some(no_id(to));
        }
        if running.contains_key(to) {
            let sentence = format!("{to} runs already, so {from} keeps its id");
            return Some(Refusal::new(reason::ALREADY_EXISTS, sentence));
        }
        let clash = due
            .iter()
            .find(|(other, new)| (other == from) != (new == to));
        clash.map(|(other, new)| {
            let sentence = format!("{from} is to become {to} and {other} is to become {new}");
            Refusal::new(reason::INVALID_INPUT, sentence)
        })
    };
    let mut made = Vec::new();
    let mut unmade = Vec::new();
    for rename in &due {
        match why_not(rename) {
            None => made.push(rename.clone()),
            Some(refusal) => unmade.push((rename.clone(), refusal)),
        }
    }
    (made, unmade)
}

pub(crate) fn unusable(entries: &[programs::Entry]) -> Vec<(programs::Entry, Refusal)> {
    let mut named = BTreeSet::new();
    let mut unusable = Vec::new();
    for entry in entries {
        let program = &entry.program;
        if !valid_program_id(program) {
            unusable.push((entry.clone(), no_id(program)));
        } else if !named.insert(program) {
            let sentence = format!("the roster names {program} more than once");
            let refusal = Refusal::new(reason::INVALID_INPUT, sentence);
            unusable.push((entry.clone(), refusal));
        }
    }
    unusable
}

fn no_id(program: &str) -> Refusal {
    let sentence = format!("{program:?} is no program id");
    Refusal::new(reason::INVALID_INPUT, sentence)
}

pub(crate) fn codes_named(
    entries: &[programs::Entry],
    waiting: &[(ProgramId, ProgramId)],
) -> BTreeMap<ProgramId, BlobId> {
    let mut codes = BTreeMap::new();
    for entry in entries {
        let runs_as = moved(&entry.program, waiting);
        codes.entry(runs_as).or_insert(entry.code);
    }
    codes
}

fn sets_among(
    entries: &[programs::Entry],
    sets: Vec<Vec<ProgramId>>,
) -> std::result::Result<Vec<Vec<ProgramId>>, Refusal> {
    let mut named = BTreeSet::new();
    for program in sets.iter().flatten() {
        let listed = entries.iter().any(|entry| entry.program == *program);
        let once = named.insert(program);
        let why = match (listed, once) {
            (true, true) => continue,
            (false, _) => "the roster does not run",
            (true, false) => "it names twice",
        };
        let sentence = format!("the programs that land as one name {program}, which {why}");
        return Err(Refusal::new(reason::INVALID_INPUT, sentence));
    }
    Ok(sets)
}

fn roles_among(entries: &[programs::Entry], bytes: &[u8]) -> std::result::Result<Roles, Refusal> {
    let Ok(programs::Reply::Roles(roles)) = abi::decode::<programs::Reply>(bytes) else {
        return Err(Refusal::new(
            reason::UNEXPECTED_REPLY,
            "the programs role answered Roles with another reply",
        ));
    };
    roles.filled()?;
    let unlisted = roles
        .iter()
        .find(|(_, program)| !entries.iter().any(|entry| entry.program == **program));
    match unlisted {
        Some((role, program)) => Err(Refusal::new(
            reason::INVALID_INPUT,
            format!("the {role} role names {program}, which the roster does not run"),
        )),
        None => Ok(roles),
    }
}

#[cfg(test)]
mod tests;
