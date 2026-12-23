//! What the kernel asks code before a role rests on it. An upgrade lands, and a role moves, only
//! once the program answers what the kernel will ask it there, and an epoch closes on the seats
//! before it when the validators program names none a network can run on.
use std::collections::{BTreeMap, BTreeSet};

use abi::carrier::{self, halo, valset};
use abi::kernel::{self, awaits, identity, programs, validators};
use abi::version::Version;
use abi::{BlobId, Origin, Outcome, ProgramId, Receipt, Refusal, Roles, reason, role};
use blob::Stage;
use borsh::BorshDeserialize;
use commonware_codec::{Copying, DecodeExt as _};
use commonware_cryptography::ed25519::PublicKey;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use sha2::{Digest as _, Sha256};
use state::Overlay;

use crate::protocol::Schedule;
use crate::unit::{self, World, refusal_of};
use crate::{Error, Host, PROGRAMS, Result, member_cap_of, rejected, roster_of};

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

fn another_reply(asked: &str) -> Refusal {
    let sentence = format!("the validators program answered {asked} with another reply");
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
        let fuel = &mut self.loaded.limits().fuel;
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
        Ok(named
            .and_then(|bytes| roles_among(&entries, &bytes))
            .map(|roles| Roster { entries, roles }))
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
            Ok(_) => return Ok(Err(another_reply("Members"))),
            Err(refusal) => return Ok(Err(refusal)),
        };
        let cap = member_cap_of(&self.store.view(vec![overlay]))?;
        if members.len() > cap as usize {
            let sentence = format!(
                "the validators program seats {} members, past the network's cap of {cap}",
                members.len()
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
            _ => Err(another_reply("Validators")),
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
            let fuel = &mut self.loaded.limits().fuel;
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
            let fuel = &mut self.loaded.limits().fuel;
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
                Ok(roster.map(|_| ()))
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
                let fuel = &mut self.loaded.limits().fuel;
                let held = unit::custody(world, vec![overlay], stage, &[], &code, fuel).await?;
                Ok(held.map(|_| ()))
            }
            _ => Ok(Ok(())),
        }
    }

    async fn stands(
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

    pub(crate) async fn upgrade(
        &mut self,
        entry: &programs::Entry,
        named: &Roles,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &Stage,
    ) -> Result<Landing> {
        let module = match self.load(entry, stage)? {
            Ok(module) => module,
            Err(refusal) => return Ok(refused(entry, refusal)),
        };
        let replaced = self.loaded.admit(entry.program.clone(), entry.code, module);
        let stands = self
            .stands(entry, named, height, time, overlay, stage)
            .await?;
        if let Err(refusal) = stands {
            self.loaded.put_back(&entry.program, replaced);
            return Ok(refused(entry, refusal));
        }
        Ok((vec![landed(entry, overlay)], None))
    }

    pub(crate) async fn roles_that_answer(
        &self,
        named: Roles,
        codes: &BTreeMap<ProgramId, BlobId>,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<(Roles, Option<Refusal>)> {
        let mut refused = BTreeSet::new();
        let mut first = None;
        let moves: Vec<_> = named
            .iter()
            .filter(|(role, program)| self.roles.get(role) != Some(*program))
            .collect();
        for &(role, program) in &moves {
            if refused.contains(program) {
                continue;
            }
            let runs_other_code = self
                .loaded
                .code(program)
                .is_some_and(|code| codes.get(program) != Some(&code));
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
                let sentence = format!(
                    "the {role} role does not move to {program}: {}",
                    refusal.sentence
                );
                first.get_or_insert(Refusal::new(refusal.reason, sentence));
                refused.insert(program);
            }
        }
        let stays: BTreeSet<&str> = moves
            .iter()
            .filter(|(_, program)| refused.contains(program))
            .map(|(role, _)| *role)
            .collect();
        let moved = named.iter().filter(|(role, _)| !stays.contains(role));
        let kept = self.roles.iter().filter(|(role, _)| stays.contains(role));
        let filled = moved
            .chain(kept)
            .map(|(role, program)| (role, program.as_str()))
            .collect();
        Ok((filled, first))
    }
}

fn refused(entry: &programs::Entry, refusal: Refusal) -> Landing {
    let receipt = rejected(&entry.program, refusal.clone());
    (vec![receipt], Some(refusal))
}

pub(crate) fn unreadable(entry: &programs::Entry) -> Landing {
    let sentence = format!(
        "code {} is no blob this network holds",
        abi::hex(entry.code.digest())
    );
    refused(entry, Refusal::new(reason::NOT_FOUND, sentence))
}

pub(crate) fn landed(entry: &programs::Entry, overlay: &mut Overlay) -> Receipt {
    overlay.set(
        PROGRAMS,
        entry.program.clone().into_bytes(),
        abi::encode(&entry.code),
    );
    Receipt {
        program: entry.program.clone(),
        outcome: Outcome::Applied { output: Vec::new() },
        events: Vec::new(),
        nested: Vec::new(),
    }
}

pub(crate) fn fills_a_role(roles: &Roles, program: &str) -> bool {
    roles.iter().any(|(_, filling)| filling == program)
}

pub(crate) fn opens(schedule: Schedule, height: u64) -> bool {
    let ran_before = schedule.runs(height.saturating_sub(1), Version::Trial);
    schedule.runs(height, Version::Trial) && !ran_before
}

pub(crate) fn decided_by(roster: [u8; 32], named: &Roles, filled: &Roles, held: bool) -> [u8; 32] {
    Sha256::digest(abi::encode(&(roster, named, filled, held))).into()
}

fn moved(program: &ProgramId, moves: &[(ProgramId, ProgramId)]) -> ProgramId {
    let moved = moves.iter().find(|(from, _)| from == program);
    moved.map_or(program, |(_, to)| to).clone()
}

pub(crate) fn renamed(roles: &Roles, moves: &[(ProgramId, ProgramId)]) -> Roles {
    roles
        .iter()
        .map(|(role, program)| (role, moved(program, moves)))
        .collect()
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
