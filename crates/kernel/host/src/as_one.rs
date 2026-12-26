//! Programs whose changes need each other. The programs role says which do, and each of them has
//! its new code and the roles given to it before the first of them runs, so one that calls another
//! as it moves its data meets it as it will be. What refuses one takes all of them back to where
//! they stood, with the data they moved and the calls they left waiting.
use std::collections::{BTreeMap, BTreeSet};

use abi::kernel::awaits::FrameId;
use abi::kernel::programs::Entry;
use abi::{BlobId, ProgramId, Receipt, Refusal, Roles, reason};
use blob::Stage;
use commonware_runtime::Spawner;
use commonware_storage::Context;
use state::{Overlay, View};

use crate::limits::Allowance;
use crate::namespace::{self, Unadmitted};
use crate::parked;
use crate::unit::Slot;
use crate::{Host, NETWORK, Result, log_unadmitted, refused_with, rejected, trial};

/// A program whose code changed: the name its calls are parked under, and the first parked frame
/// that is its new code's.
pub(crate) type Changed = (ProgramId, String, Option<FrameId>);

/// What a set of programs asks to become, and what the block has found out about it.
pub(crate) struct Asked<'a> {
    pub(crate) set: &'a [Entry],
    pub(crate) roster: [u8; 32],
    pub(crate) named: &'a Roles,
    pub(crate) running: &'a BTreeMap<ProgramId, BlobId>,
    pub(crate) refused: &'a BTreeMap<ProgramId, Unadmitted>,
    pub(crate) unprepared: &'a BTreeSet<BlobId>,
    /// The names that are not a program's to change in this block, since a rename to one waits or
    /// was refused, or it is no name at all.
    pub(crate) held: &'a BTreeSet<ProgramId>,
    /// Which of them was refused, and why.
    pub(crate) unnamed: Option<(ProgramId, Refusal)>,
    /// The programs of the set whose rename waits, by the names they run under.
    pub(crate) unmoved: Vec<ProgramId>,
}

/// What became of a set: every program of it landed, waits or was refused.
#[derive(Default)]
pub(crate) struct Fate {
    pub(crate) receipts: Vec<Receipt>,
    pub(crate) changed: Vec<Changed>,
    pub(crate) refused: Vec<(ProgramId, Refusal)>,
    pub(crate) waits: Vec<ProgramId>,
    pub(crate) unsigned: BTreeMap<ProgramId, BlobId>,
    pub(crate) no_room: Vec<ProgramId>,
}

struct Member<'a> {
    entry: &'a Entry,
    runs: Option<BlobId>,
    readable: bool,
    decided_by: [u8; 32],
}

impl Member<'_> {
    fn program(&self) -> ProgramId {
        self.entry.program.clone()
    }

    fn brings_code(&self) -> bool {
        self.runs != Some(self.entry.code)
    }

    fn refused_before(&self, refused: &BTreeMap<ProgramId, Unadmitted>) -> Option<Refusal> {
        let kept = refused.get(&self.entry.program)?;
        let the_same = kept.code == self.entry.code && kept.roster == self.decided_by;
        the_same.then(|| kept.refusal.clone())
    }
}

/// What the runs of one set may still burn between them, a block's fuel, where each has a frame's
/// at most. `None` where the network has no limits.
struct Purse(Option<u64>);

impl Purse {
    fn holds(&self, frame: Option<u64>) -> Option<u64> {
        match (frame, self.0) {
            (Some(frame), Some(left)) => Some(frame.min(left)),
            (frame, _) => frame,
        }
    }

    fn pay(&mut self, spent: &Allowance<'_>) {
        self.0 = self.0.map(|left| left.saturating_sub(spent.burned()));
    }

    fn explains(&self, refusal: Refusal) -> Refusal {
        match self.0 {
            Some(0) => Refusal::new(
                reason::CAPACITY,
                "the programs that change as one spend more fuel than a block may, which the validators' \
                 vote sets",
            ),
            _ => refusal,
        }
    }
}

/// `entries` as they take their turns, each alone save the programs of a set, which go as one
/// where the first of them stands.
pub(crate) fn turns(entries: Vec<Entry>, sets: &[Vec<ProgramId>]) -> Vec<Vec<Entry>> {
    let mut turns: Vec<(Option<usize>, Vec<Entry>)> = Vec::new();
    for entry in entries {
        let set = sets.iter().position(|set| set.contains(&entry.program));
        let begun = turns.iter_mut().find(|(of, _)| set.is_some() && *of == set);
        match begun {
            Some((_, turn)) => turn.push(entry),
            None => turns.push((set, vec![entry])),
        }
    }
    turns.into_iter().map(|(_, turn)| turn).collect()
}

/// What `program` is told where `culprit`, which changes as one with it, was refused.
fn refusal_for(program: &str, culprit: &str, refusal: &Refusal) -> Refusal {
    match program == culprit {
        true => refusal.clone(),
        false => Refusal::new(
            reason::WRONG_STATE,
            format!(
                "it changes as one with {culprit}, which was refused: {}",
                refusal.sentence
            ),
        ),
    }
}

fn given(roles: &Roles, named: &Roles, members: &[Member<'_>]) -> Roles {
    let joins = |program: &str| members.iter().any(|it| it.entry.program == program);
    let theirs = named.iter().filter(|(_, program)| joins(program));
    let roles = roles.iter().chain(theirs);
    roles
        .map(|(role, program)| (role, program.as_str()))
        .collect()
}

type Landed = std::result::Result<Vec<Receipt>, (ProgramId, Refusal)>;

impl<E> Host<E>
where
    E: Context + Spawner,
{
    pub(crate) async fn take_as_one(
        &mut self,
        asked: Asked<'_>,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Fate> {
        let mut members = Vec::new();
        let named = asked.set.iter();
        for entry in named.filter(|entry| !asked.held.contains(&entry.program)) {
            let readable = self
                .unmetered()
                .readable_in(&entry.code, height, time, overlay, stage)
                .await?;
            members.push(Member {
                entry,
                runs: asked.running.get(&entry.program).copied(),
                readable,
                decided_by: trial::decided_by(asked.roster, asked.named, &self.roles, readable),
            });
        }
        if let Some((culprit, refusal)) = asked.unnamed {
            let mut fate = refuse(&members, &culprit, &refusal, height, overlay);
            for program in asked.unmoved {
                let refusal = refusal_for(&program, &culprit, &refusal);
                fate.receipts.push(rejected(&program, refusal.clone()));
                fate.refused.push((program, refusal));
            }
            return Ok(fate);
        }
        let waits = || -> Vec<ProgramId> { members.iter().map(Member::program).collect() };
        let waits_for_a_rename = members.len() < asked.set.len();
        if waits_for_a_rename {
            return Ok(Fate {
                waits: waits(),
                ..Fate::default()
            });
        }
        let brings: Vec<_> = members.iter().filter(|it| it.brings_code()).collect();
        if brings.is_empty() {
            forget_refusals(&members, asked.refused, overlay);
            return Ok(Fate::default());
        }
        let kept = members
            .iter()
            .map(|it| Some((it.program(), it.refused_before(asked.refused)?)));
        if let Some(refused) = kept.collect::<Option<Vec<_>>>() {
            return Ok(Fate {
                refused,
                ..Fate::default()
            });
        }
        if let Some(missing) = brings.iter().find(|it| !it.readable) {
            let refusal = trial::not_held(&missing.entry.code);
            let culprit = missing.program();
            return Ok(refuse(&members, &culprit, &refusal, height, overlay));
        }
        let unsigned: BTreeMap<_, _> = brings
            .iter()
            .filter(|it| asked.unprepared.contains(&it.entry.code))
            .map(|it| (it.program(), it.entry.code))
            .collect();
        if !unsigned.is_empty() {
            return Ok(Fate {
                waits: waits(),
                unsigned,
                ..Fate::default()
            });
        }
        if !self.meter.room() {
            return Ok(Fate {
                waits: waits(),
                no_room: brings.iter().map(|it| it.program()).collect(),
                ..Fate::default()
            });
        }
        let parks_from = parked::next_frame(&View::new(self.store.storage(), vec![&*overlay]))?;
        let landed =
            Box::pin(self.land_as_one(&members, asked.named, height, time, overlay, stage)).await?;
        let receipts = match landed {
            Ok(receipts) => receipts,
            Err((culprit, refusal)) => {
                return Ok(refuse(&members, &culprit, &refusal, height, overlay));
            }
        };
        forget_refusals(&members, asked.refused, overlay);
        let replaced = brings.iter().filter(|it| it.runs.is_some());
        let changed = replaced.map(|it| {
            let parked_as = self.source().parks_as(&it.entry.program, height).to_owned();
            (it.program(), parked_as, Some(parks_from))
        });
        Ok(Fate {
            changed: changed.collect(),
            receipts,
            ..Fate::default()
        })
    }

    async fn land_as_one(
        &mut self,
        members: &[Member<'_>],
        named: &Roles,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Landed> {
        let mut loaded = Vec::new();
        for member in members.iter().filter(|it| it.brings_code()) {
            match self.load(member.entry, height, stage)? {
                Ok(compiled) => loaded.push((member.entry, compiled)),
                Err(refusal) => return Ok(Err((member.program(), refusal))),
            }
        }
        let mark = overlay.checkpoint();
        let stood = self.roles.clone();
        let mut replaced: Vec<(&Entry, Option<Slot>)> = Vec::new();
        for (entry, compiled) in loaded {
            replaced.push((entry, self.seat(entry, compiled, height)));
        }
        self.roles = given(&stood, named, members);
        let begun =
            Box::pin(self.begin_as_one(members, named, height, time, overlay, stage)).await?;
        if begun.is_err() {
            overlay.restore(mark);
            self.roles = stood;
            for (entry, slot) in replaced {
                match slot {
                    Some(slot) => self.loaded.put_back(&entry.program, Some(slot)),
                    None => self.loaded.unload(&entry.program),
                }
            }
            return Ok(begun);
        }
        for (entry, slot) in replaced {
            match slot {
                Some(slot) => {
                    trial::runs(entry, overlay);
                    self.keep_replaced(&entry.program, slot, height, overlay);
                }
                None => self.keep_admitted(entry, overlay).await?,
            }
        }
        Ok(begun)
    }

    /// Runs each program that has new code: one that never ran first, since it answers nobody
    /// until then, while one that ran answers over the rows its old code left. Then it asks of
    /// each what a role it fills rests on.
    async fn begin_as_one(
        &self,
        members: &[Member<'_>],
        named: &Roles,
        height: u64,
        time: u64,
        overlay: &mut Overlay,
        stage: &mut Stage,
    ) -> Result<Landed> {
        let mut purse = Purse(self.loaded.limits().map(|limits| limits.block_fuel));
        let mut receipts = Vec::new();
        let brings = members.iter().filter(|it| it.brings_code());
        let (run_already, new): (Vec<_>, Vec<_>) = brings.partition(|it| it.runs.is_some());
        for member in new {
            let program = &member.entry.program;
            let mut fuel = self.allowance_of(&purse);
            let registered = self
                .register(program, &mut fuel, height, time, overlay, stage)
                .await?;
            purse.pay(&fuel);
            if let Some(refusal) = refused_with(&registered) {
                return Ok(Err((member.program(), purse.explains(refusal))));
            }
            let mut fuel = self.allowance_of(&purse);
            let began = self
                .init(member.entry, &mut fuel, height, time, overlay, stage)
                .await?;
            purse.pay(&fuel);
            if let Some(refusal) = refused_with(&began) {
                return Ok(Err((member.program(), purse.explains(refusal))));
            }
            receipts.extend([registered, began]);
        }
        for member in run_already {
            let Some(from) = member.runs else { continue };
            let program = &member.entry.program;
            let mut fuel = self.allowance_of(&purse);
            let told = self
                .tell_upgraded(program, from, &mut fuel, height, time, overlay, stage)
                .await?;
            purse.pay(&fuel);
            if let Some(refusal) = told.iter().find_map(refused_with) {
                return Ok(Err((member.program(), purse.explains(refusal))));
            }
            receipts.push(told.unwrap_or_else(|| trial::applied(program)));
        }
        for member in members {
            let stands = self
                .stands(member.entry, named, height, time, overlay, stage)
                .await?;
            if let Err(refusal) = stands {
                return Ok(Err((member.program(), refusal)));
            }
        }
        Ok(Ok(receipts))
    }

    fn allowance_of(&self, purse: &Purse) -> Allowance<'_> {
        Allowance::of(purse.holds(self.loaded.frame_fuel()), Some(&self.meter))
    }
}

fn forget_refusals(
    members: &[Member<'_>],
    refused: &BTreeMap<ProgramId, Unadmitted>,
    overlay: &mut Overlay,
) {
    let programs = members.iter().map(|it| &it.entry.program);
    for program in programs.filter(|program| refused.contains_key(*program)) {
        overlay.delete(NETWORK, namespace::unadmitted(program));
    }
}

fn refuse(
    members: &[Member<'_>],
    culprit: &str,
    refusal: &Refusal,
    height: u64,
    overlay: &mut Overlay,
) -> Fate {
    let mut fate = Fate::default();
    for member in members {
        let program = &member.entry.program;
        let refusal = refusal_for(program, culprit, refusal);
        log_unadmitted(height, member.entry, &refusal);
        let unadmitted = Unadmitted {
            code: member.entry.code,
            roster: member.decided_by,
            refusal: refusal.clone(),
        };
        let row = namespace::unadmitted(program);
        overlay.set(NETWORK, row, abi::encode(&unadmitted));
        fate.receipts.push(rejected(program, refusal.clone()));
        fate.refused.push((program.clone(), refusal));
    }
    fate
}
