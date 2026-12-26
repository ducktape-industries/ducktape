//! What a node prepares ahead of the chain: the changes that wait to bring code, told once each in
//! the order they were asked for, and who signed that they prepared one. Whether a change needs
//! signatures is settled in the block it lands in, so one is told whatever runs now. A node asks
//! about the codes it has in hand and those it keeps modules of that no program runs, so what others
//! schedule costs it by the codes it compiled and no more.
use std::collections::BTreeSet;

use abi::kernel::{self, programs, validators};
use abi::version::Version;
use abi::{AccountNumber, BlobId, ProgramId, Refusal, Roles, Root, role};
use blob::Stage;
use commonware_runtime::Spawner;
use commonware_storage::Context;

use crate::trial::{another_reply, fills_a_role};
use crate::{Error, Layer, NETWORK, Result, Source, corrupt, namespace, unit};

/// A code a change waits to bring, and whose change it is: `first` for the validators' vote and
/// for a program that fills a role, whose code waits for no account's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub code: BlobId,
    pub by: Option<AccountNumber>,
    pub first: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preparing {
    pub height: u64,
    /// What a code is prepared on is not what it was: everything told before is told again.
    pub anew: bool,
    /// The programs role holds something else than at the last call, or another program fills a role.
    pub moved: bool,
    pub asked: Vec<Wanted>,
    pub engines: Vec<runtime::Recipe>,
    pub memory_bytes: u64,
    /// Whether the network takes code in by its validators' signatures.
    pub counts: bool,
    pub validators: Vec<Vec<u8>>,
}

/// The program that fills a role, and the code and state it answers from.
type Answering = (ProgramId, Option<BlobId>, Option<Root>);

/// How far a node was told, and what it was told from.
#[derive(Clone, Default)]
pub struct Listed {
    on: Option<(Vec<runtime::Recipe>, u64)>,
    programs: Option<Answering>,
    roles: Roles,
    validators: Option<Answering>,
    after: Option<programs::Place>,
    /// The codes a programs build that keeps no signature is to run, `None` for one that does.
    uncounted: Option<BTreeSet<BlobId>>,
    seated: Vec<Vec<u8>>,
}

impl<E> Source<'_, E>
where
    E: Context + Spawner,
{
    async fn asked_of_programs(
        &self,
        read: programs::Read,
        time: u64,
    ) -> Result<std::result::Result<programs::Reply, Refusal>> {
        let world = self.world(self.height()?, time);
        let (stage, read) = (Stage::default(), kernel::Read::Programs(read));
        let told =
            unit::kernel_read(world, Vec::new(), &stage, read, &mut self.allowance()).await?;
        Ok(told.and_then(|bytes| abi::decode(&bytes)))
    }

    /// Every change that waits to bring code and was asked for after `after`, or `None` from a
    /// programs build that keeps no signature and so tells of none.
    pub(crate) async fn waiting(
        &self,
        mut after: Option<programs::Place>,
        time: u64,
    ) -> Result<Option<Vec<programs::Waiting>>> {
        let known = programs::Read::Prepared(Vec::new());
        if self.asked_of_programs(known, time).await?.is_err() {
            return Ok(None);
        }
        let mut waiting = Vec::new();
        loop {
            let read = programs::Read::Waiting(after.clone());
            let told = self.asked_of_programs(read, time).await?;
            let page = match told.map_err(Error::Waiting)? {
                programs::Reply::Waiting(page) => page,
                _ => return Err(Error::Waiting(another_reply(role::PROGRAMS, "Waiting"))),
            };
            let Some(last) = page.last().map(|it| it.place.clone()) else {
                return Ok(Some(waiting));
            };
            let goes_on = after.is_none_or(|after| last > after);
            if !goes_on {
                return Err(Error::Waiting(another_reply(role::PROGRAMS, "Waiting")));
            }
            after = Some(last);
            waiting.extend(page);
        }
    }

    /// What the roster names once every change has landed, which a programs build of any age
    /// answers.
    pub(crate) async fn once_all_landed(&self, time: u64) -> Result<Vec<programs::Entry>> {
        let read = programs::Read::At(u64::MAX - 1);
        Ok(match self.asked_of_programs(read, time).await? {
            Ok(programs::Reply::Programs(entries)) => entries,
            _ => Vec::new(),
        })
    }

    async fn asked_since(&self, time: u64, told: &mut Listed) -> Result<Vec<Wanted>> {
        let Some(waiting) = self.waiting(told.after.clone(), time).await? else {
            let entries = self.once_all_landed(time).await?.into_iter();
            let brought = entries.filter(|it| !self.loaded.took_in(&it.program, &it.code));
            let mut wanted: Vec<Wanted> = brought
                .map(|it| Wanted {
                    code: it.code,
                    by: None,
                    first: fills_a_role(self.roles, &it.program),
                })
                .collect();
            let codes = wanted.iter().map(|it| it.code).collect();
            let before = told.uncounted.replace(codes).unwrap_or_default();
            wanted.retain(|it| !before.contains(&it.code));
            return Ok(wanted);
        };
        told.uncounted = None;
        if let Some(newest) = waiting.last() {
            told.after = Some(newest.place.clone());
        }
        Ok(waiting
            .into_iter()
            .map(|it| Wanted {
                code: it.code,
                by: it.by,
                first: it.by.is_none() || fills_a_role(self.roles, &it.place.2),
            })
            .collect())
    }

    fn answering(&self, role: &str) -> Result<Answering> {
        let program = self.role(role)?;
        let root = self.committed.root(self.loaded.place(program))?;
        Ok((program.clone(), self.loaded.code(program), root))
    }

    fn preparation_memory(&self) -> Result<u64> {
        let voted = self
            .view(Layer::Confirmed)
            .get(NETWORK, namespace::PREPARATION_MEMORY)?;
        voted.map_or(Ok(validators::PREPARATION_BYTES), |bytes| {
            abi::decode(&bytes).map_err(corrupt)
        })
    }

    /// The code to prepare that the last call did not tell of, and what it is prepared on.
    pub async fn preparing(&self, time: u64, last: &mut Listed) -> Result<Preparing> {
        let (height, next) = (self.height()?, self.next_height()?);
        let (engines, memory_bytes) = (self.loaded.recipes(next), self.preparation_memory()?);
        let on = Some((engines.clone(), memory_bytes));
        let anew = last.on != on;
        let mut told = match anew {
            true => Listed {
                on,
                ..Listed::default()
            },
            false => last.clone(),
        };
        let programs = Some(self.answering(role::PROGRAMS)?);
        let validators = Some(self.answering(role::VALIDATORS)?);
        let build = |answering: &Option<Answering>| {
            let known = answering.as_ref();
            known.map(|(program, code, _)| (program.clone(), *code))
        };
        let moved = told.programs != programs || told.roles != *self.roles;
        if build(&told.programs) != build(&programs) || told.roles != *self.roles {
            told.after = None;
            told.roles = self.roles.clone();
        }
        if told.validators != validators {
            told.seated = self.asked_validators(time).await?;
            told.validators = validators;
        }
        let mut asked = Vec::new();
        if moved {
            asked = self.asked_since(time, &mut told).await?;
            told.programs = programs;
        }
        *last = told;
        Ok(Preparing {
            height,
            anew,
            moved,
            asked,
            engines,
            memory_bytes,
            counts: last.uncounted.is_none() && self.schedule.runs(next, Version::Prepared),
            validators: last.seated.clone(),
        })
    }

    /// The validators that signed that they prepared `code`, or `None` once no change waits to
    /// bring it.
    pub async fn signers(
        &self,
        code: &BlobId,
        time: u64,
        last: &Listed,
    ) -> Result<Option<Vec<Vec<u8>>>> {
        if let Some(uncounted) = &last.uncounted {
            return Ok(uncounted.contains(code).then(Vec::new));
        }
        let read = programs::Read::Prepared(vec![*code]);
        let told = self.asked_of_programs(read, time).await?;
        match told.map_err(Error::Waiting)? {
            programs::Reply::Prepared(told) => Ok(told.into_iter().next().flatten()),
            _ => Err(Error::Waiting(another_reply(role::PROGRAMS, "Prepared"))),
        }
    }

    async fn asked_validators(&self, time: u64) -> Result<Vec<Vec<u8>>> {
        let world = self.world(self.height()?, time);
        let read = kernel::Read::Validators(validators::Read::Validators);
        let stage = Stage::default();
        let told =
            unit::kernel_read(world, Vec::new(), &stage, read, &mut self.allowance()).await?;
        Ok(match told.map(|bytes| abi::decode(&bytes)) {
            Ok(Ok(validators::Reply::Validators(seated))) => seated,
            _ => Vec::new(),
        })
    }
}
