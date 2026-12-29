// What a host's reads see (`Source`), over its live store or over a `Snapshot`: committed state
// pinned at one height with the programs and speculative layer of that moment, holding the bytes
// of every blob a later block releases until it drops, so its readers find each blob it names.

use std::collections::{BTreeMap, BTreeSet};
use std::marker::PhantomData;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use abi::kernel::validators;
use abi::stowed::Stowed;
use abi::{BlobId, Origin, ProgramCall, ProgramId, Refusal, Roles, Root, Scan, reason};
use blob::{Blobs, LackedPage, Listing, Retaining, Stage};
use commonware_runtime::Spawner;
use commonware_storage::Context;
use state::{Committed, Overlay, Pinned, Reads, Totals, View};

use crate::answers::Answers;
use crate::clock::{Came, Clock, Entered, Owner, Work};
use crate::limits::{Limits, Meter};
use crate::outlasting::Outlasting;
use crate::reads::{ReadSet, Recorder};
use crate::stowed;
use crate::unit::{self, Brings, Loaded, Runs, World};
use crate::{
    Accounts, BLOBS, BLOCK_BYTES, Error, Flush, Layer, NETWORK, Preconfirmed, Predicted, RECENT,
    Result, Submission, SubmissionId, Tip, block_time_ms_of, bound, corrupt, fresh, namespace,
    programs_of, runnable, sync_code,
};

/// The blobs of a page of rosters, each with what was asked of it, and the last blob looked at, or
/// none past the end.
pub type Looked<T> = (Vec<(BlobId, T)>, Option<BlobId>);

pub struct Source<'a, E>
where
    E: Context + Spawner,
{
    pub(crate) committed: Committed<'a, E>,
    pub(crate) clock: Option<&'a Clock>,
    pub(crate) outlasting: Option<&'a Outlasting>,
    pub(crate) meter: Option<&'a Meter>,
    pub(crate) blobs: &'a Blobs,
    pub(crate) listing: Listing,
    pub(crate) loaded: &'a Loaded,
    pub(crate) network: &'a [u8],
    pub(crate) roles: &'a Roles,
    pub(crate) preconfirmed: Option<&'a Preconfirmed>,
    pub(crate) layout_from: u64,
    pub(crate) reads_from: u64,
    pub(crate) preparation_responder: Option<crate::Responder>,
    pub(crate) read_responder: Option<crate::Responder>,
    pub(crate) measured_depth_from: u64,
    pub(crate) carrier_from: u64,
    pub(crate) kernel_from: u64,
    pub(crate) schedule: crate::protocol::Schedule,
    pub(crate) recorder: Option<&'a Recorder>,
    pub(crate) answers: Option<&'a Answers>,
    pub(crate) brings: Option<&'a dyn Brings>,
    pub(crate) hears: Option<&'a dyn Hears>,
}

/// What a query over a source cost the node, told once as it ends, under the name its program runs by now
/// even where an older one was asked for: one the node could not run is not, nor one that is run again over
/// the bodies it lacked, and what one that stands cost goes back to its caller, who alone knows whether it
/// answered as before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cost {
    pub work: Work,
    pub fuel: u64,
    pub ran_out: bool,
    pub spent: Duration,
}

pub trait Hears: Send + Sync {
    fn cost(&self, cost: Cost);
}

impl Cost {
    fn of(
        work: Work,
        began: Instant,
        budget: u64,
        left: Option<u64>,
        answer: &std::result::Result<Vec<u8>, Refusal>,
    ) -> Cost {
        Cost {
            work,
            fuel: left.map_or(0, |left| budget.saturating_sub(left)),
            ran_out: answer.as_ref().is_err_and(out_of_fuel),
            spent: began.elapsed(),
        }
    }
}

pub fn out_of_fuel(refusal: &Refusal) -> bool {
    refusal.reason == reason::TRAP && refusal.sentence == runtime::OUT_OF_FUEL
}

impl<'a, E> Source<'a, E>
where
    E: Context + Spawner,
{
    pub fn heard_by(self, hears: &'a dyn Hears) -> Source<'a, E> {
        Source {
            hears: Some(hears),
            ..self
        }
    }

    /// A query over it waits at each blob it reads and this node lacks, and goes on once `brings`
    /// has it.
    pub fn bringing(self, brings: &'a dyn Brings) -> Source<'a, E> {
        Source {
            brings: Some(brings),
            ..self
        }
    }

    pub fn height(&self) -> Result<u64> {
        self.committed.reads().height()?.ok_or(Error::Unfounded)
    }

    pub fn next_height(&self) -> Result<u64> {
        Ok(self
            .committed
            .reads()
            .height()?
            .map_or(0, |height| height + 1))
    }

    pub fn next_version(&self) -> Result<u64> {
        Ok(self.schedule.version(self.next_height()?))
    }

    pub fn runs(&self, height: u64, version: abi::version::Version) -> bool {
        self.schedule.runs(height, version)
    }

    pub(crate) fn asked<T: abi::began::Asked>(
        &self,
        payload: &[u8],
        height: u64,
    ) -> std::result::Result<T, Refusal> {
        abi::began::decode_at(payload, self.schedule.version(height))
    }

    pub fn tip(&self) -> Result<Tip> {
        let height = self.height()?;
        let bytes = self
            .committed
            .view(Vec::new())
            .get(RECENT, &namespace::height(height))?
            .ok_or_else(|| Error::Corrupt("the network records no tip".into()))?;
        let id = abi::decode(&bytes).map_err(corrupt)?;
        Ok(Tip { height, id })
    }

    pub fn epoch_length(&self) -> Result<u64> {
        let bytes = self
            .committed
            .view(Vec::new())
            .get(NETWORK, namespace::EPOCH_LENGTH)?
            .ok_or_else(|| Error::Corrupt("the network records no epoch length".into()))?;
        abi::decode(&bytes).map_err(corrupt)
    }

    pub fn block_time_ms(&self) -> Result<Option<NonZeroU64>> {
        block_time_ms_of(&self.committed.view(Vec::new()))
    }

    pub fn paced_since(&self) -> Result<u64> {
        let row = self
            .committed
            .view(Vec::new())
            .get(NETWORK, namespace::PACED_SINCE)?;
        row.map_or(Ok(0), |bytes| abi::decode(&bytes).map_err(corrupt))
    }

    pub fn epoch_members(&self, epoch: u64) -> Result<Option<Vec<validators::Member>>> {
        self.committed
            .view(Vec::new())
            .get(NETWORK, &namespace::epoch(epoch))?
            .map(|bytes| abi::decode(&bytes).map_err(corrupt))
            .transpose()
    }

    pub fn epoch_validators(&self, epoch: u64) -> Result<Option<Vec<Vec<u8>>>> {
        self.committed
            .view(Vec::new())
            .get(NETWORK, &namespace::epoch_validators(epoch))?
            .map(|bytes| abi::decode(&bytes).map_err(corrupt))
            .transpose()
    }

    pub fn roles(&self) -> &'a Roles {
        self.roles
    }

    pub fn network(&self) -> &'a [u8] {
        self.network
    }

    pub fn limits(&self) -> Option<Limits> {
        self.loaded.limits()
    }

    pub fn founded_limits(&self) -> runtime::Limits {
        self.loaded.founded_limits()
    }

    pub fn role(&self, role: &str) -> Result<&'a ProgramId> {
        bound(self.roles, role)
    }

    pub fn reached(&self, program: &str, request: &[u8]) -> std::result::Result<Reached, Refusal> {
        if program != abi::carrier::PROGRAM {
            return Ok(Reached::Program(program.to_owned()));
        }
        let read = abi::decode::<abi::carrier::Read>(request)?;
        let role = read.role();
        match self.roles.get(role) {
            Some(program) => Ok(Reached::Carried {
                program: program.clone(),
                read,
            }),
            None => Err(Refusal::new(
                reason::UNSUPPORTED,
                format!("no program fills the {role} role"),
            )),
        }
    }

    pub fn root(&self) -> Result<Root> {
        Ok(light::roots::root(&self.committed.roots()?))
    }

    pub fn root_of(&self, program: &str) -> Result<Option<Root>> {
        Ok(self.committed.root(self.loaded.place(program))?)
    }

    pub fn view(&self, layer: Layer) -> View<'a> {
        self.committed.view(self.layers(layer))
    }

    pub fn get(&self, layer: Layer, program: &str, key: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(place) = self.loaded.kept_at(program) else {
            return Ok(None);
        };
        self.view(layer).get(place, key).map_err(Error::from)
    }

    pub fn scan(&self, layer: Layer, program: &str, scan: &abi::Scan) -> Result<Vec<abi::Entry>> {
        let Some(place) = self.loaded.places().of(program) else {
            return Ok(Vec::new());
        };
        self.view(layer).scan(place, scan).map_err(Error::from)
    }

    /// Whether the next block may carry the submission known by `id`, anchored at `anchor`.
    pub fn fresh(
        &self,
        anchor: Tip,
        id: &SubmissionId,
    ) -> Result<std::result::Result<(), Refusal>> {
        fresh(
            &self.view(Layer::Confirmed),
            anchor,
            id,
            self.next_height()?,
        )
    }

    fn layers(&self, layer: Layer) -> Vec<&'a Overlay> {
        match layer {
            Layer::Confirmed => Vec::new(),
            Layer::Preconfirmed => self
                .preconfirmed
                .map(|preconfirmed| &preconfirmed.overlay)
                .into_iter()
                .collect(),
            Layer::Flushed => self
                .preconfirmed
                .map(|preconfirmed| &preconfirmed.flushed)
                .into_iter()
                .collect(),
        }
    }

    fn height_of(&self, layer: Layer) -> Result<u64> {
        match layer {
            Layer::Confirmed => self.height(),
            Layer::Preconfirmed | Layer::Flushed => self.next_height(),
        }
    }

    fn staged(&self, layer: Layer) -> Option<&'a Stage> {
        match layer {
            Layer::Confirmed => None,
            Layer::Preconfirmed | Layer::Flushed => {
                self.preconfirmed.map(|preconfirmed| &preconfirmed.stage)
            }
        }
    }

    pub fn code(&self, program: &str) -> Option<BlobId> {
        self.loaded.code(program)
    }

    /// The id a program runs under now, by any id it had.
    pub fn id_now<'p>(&'p self, program: &'p str) -> &'p str {
        self.loaded.places().runs_as(program)
    }

    /// The most memory one run of each program held since this node started, whatever it ran for.
    pub fn most_held(&self) -> BTreeMap<ProgramId, u64> {
        self.loaded.most_held()
    }

    pub fn code_module(&self, code: &BlobId) -> Result<Option<Vec<u8>>> {
        let Some(framed) = self.blobs.framed(code)? else {
            return Ok(None);
        };
        Ok(blob::parse(&framed).map(|(_, module)| module.to_vec()))
    }

    pub fn totals(&self, place: &str) -> Result<Totals> {
        Ok(self.committed.reads().totals(place)?)
    }

    pub fn programs(&self) -> Result<BTreeMap<ProgramId, BlobId>> {
        programs_of(&self.committed.view(Vec::new()))
    }

    pub fn missing_blobs(&self) -> Result<Vec<BlobId>> {
        Ok(self.missing_among(None, u64::MAX)?.0)
    }

    pub fn missing_among(
        &self,
        after: Option<BlobId>,
        most: u64,
    ) -> Result<(Vec<BlobId>, Option<BlobId>)> {
        let view = self.committed.view(Vec::new());
        let LackedPage { ids, next } = self.lacked_among(after, most)?;
        let mut missing = BTreeSet::new();
        for id in ids {
            if stowed::is_expected(&view, &id)? {
                missing.insert(id);
            }
        }
        for code in self.loaded.codes() {
            let unread = after.is_none_or(|after| code > after);
            let here = next.is_none_or(|next| code <= next);
            let paged = unread && here;
            let lacked = paged && !self.blobs.has(&code)?;
            if lacked {
                missing.insert(code);
            }
        }
        Ok((missing.into_iter().collect(), next))
    }

    pub fn lacked_on_lines_beside(
        &self,
        id: &BlobId,
        most_to_either_side: u64,
    ) -> Result<Vec<BlobId>> {
        let view = self.committed.view(Vec::new());
        let on = view.scan(BLOBS, &Scan::prefix(namespace::on_every_line(id)).limit(1))?;
        let Some(on) = on.first() else {
            return Ok(Vec::new());
        };
        let (holder, line) = namespace::holder_and_line_on(&on.key)?;
        let its_lines = namespace::lines(&holder);
        let here = namespace::line(&holder, &line);
        let after = Scan::prefix(&its_lines).after(&here);
        let before = Scan::range(its_lines, Some(here)).reverse();
        let mut nearest_first = Vec::new();
        for side in [after, before] {
            let lines = view.scan(BLOBS, &side.limit(most_to_either_side))?;
            nearest_first.extend(lines.into_iter().enumerate());
        }
        nearest_first.sort_by_key(|(lines_away, _)| *lines_away);
        let mut lacked = Vec::new();
        for (_, line) in nearest_first {
            let id = namespace::on_line(&line.value)?;
            let lacks = !self.blobs.has(&id)?;
            let is_to_have = lacks && stowed::is_expected(&view, &id)?;
            if is_to_have {
                lacked.push(id);
            }
        }
        Ok(lacked)
    }

    fn lacked_among(&self, after: Option<BlobId>, most: u64) -> Result<LackedPage> {
        loop {
            let page = self.blobs.lacked_among(self.listing, after, most)?;
            if let Some(page) = page {
                return Ok(page);
            }
            let reads = self.committed.reads();
            let listed = list_lacked(reads, self.blobs, self.listing, BLOCK_BYTES)?;
            tracing::info!(
                target: "ducktape::host",
                event = "lacked_blobs_listed",
                blobs = listed.blobs,
                largest_batch = listed.largest,
                "the node looked through every blob its state names and listed those it lacks"
            );
        }
    }

    pub async fn readable(&self, id: &BlobId, time: u64) -> Result<bool> {
        if self.loaded.names(id) {
            return Ok(true);
        }
        let height = self.height()?;
        self.readable_in(id, height, time, &Overlay::default(), &Stage::default())
            .await
    }

    /// Whether a program runs `code` or ran it just before.
    pub fn names(&self, code: &BlobId) -> bool {
        self.loaded.names(code)
    }

    pub fn images(&self) -> &'a Path {
        self.loaded.images()
    }

    pub async fn unnamed(&self, ids: &BTreeSet<BlobId>, time: u64) -> Result<Vec<BlobId>> {
        let mut unnamed = Vec::new();
        for id in ids {
            let named = self.blobs.retention().will_take(id)? || self.readable(id, time).await?;
            if !named {
                unnamed.push(*id);
            }
        }
        Ok(unnamed)
    }

    /// What the network keeps of a stowed blob, or none for one that is not.
    pub fn stowed(&self, id: &BlobId) -> Result<Option<Stowed>> {
        stowed::of(&self.committed.view(Vec::new()), id)
    }

    /// What the network keeps of the stowed blobs among the `limit` rosters past `after`, and the
    /// last blob looked at, or none past the end.
    pub fn stowed_past(&self, after: Option<&BlobId>, limit: u32) -> Result<Looked<Stowed>> {
        let view = self.committed.view(Vec::new());
        let rows = view.scan(BLOBS, &stowed::rosters(after, limit))?;
        let whole = rows.len() as u64 == u64::from(limit);
        let mut page = Vec::new();
        let mut last = None;
        for row in rows {
            let id = abi::decode::<BlobId>(&row.key).map_err(corrupt)?;
            page.extend(stowed::told(Some(&row.value))?.map(|stowed| (id, stowed)));
            last = Some(id).filter(|_| whole);
        }
        Ok((page, last))
    }

    pub fn kinds_unread(&self) -> Result<u64> {
        stowed::said(&self.committed.view(Vec::new()))
    }

    /// The blobs among them that are not stowed for each holder that said a kind, with the kinds
    /// those holders said, and the last blob looked at, or none past the end.
    pub fn unstowed_past(&self, after: Option<&BlobId>, limit: u32) -> Result<Looked<Vec<String>>> {
        let view = self.committed.view(Vec::new());
        let rows = view.scan(BLOBS, &stowed::rosters(after, limit))?;
        let whole = rows.len() as u64 == u64::from(limit);
        let mut said: BTreeMap<ProgramId, Vec<String>> = BTreeMap::new();
        let mut unstowed = Vec::new();
        let mut last = None;
        for row in rows {
            let id = abi::decode::<BlobId>(&row.key).map_err(corrupt)?;
            last = Some(id).filter(|_| whole);
            let holders = namespace::holders(&row.value)?.unwrap_or_default();
            let mut kinds = Vec::new();
            for (holder, _) in holders.iter().filter(|(_, held)| held.unread().is_none()) {
                if !said.contains_key(holder) {
                    said.insert(holder.clone(), stowed::kinds_of(&view, holder)?);
                }
                kinds.extend(said.get(holder).into_iter().flatten().cloned());
            }
            if !kinds.is_empty() {
                unstowed.push((id, kinds));
            }
        }
        Ok((unstowed, last))
    }

    pub(crate) async fn readable_in(
        &self,
        id: &BlobId,
        height: u64,
        time: u64,
        overlay: &Overlay,
        stage: &Stage,
    ) -> Result<bool> {
        let key = namespace::blob(id);
        if let Some(recorder) = self.recorder {
            recorder.note(|reads| reads.point(BLOBS, &key));
        }
        let rostered = self
            .committed
            .view(vec![overlay])
            .get(BLOBS, &key)?
            .is_some();
        if rostered {
            return Ok(true);
        }
        unit::held(
            self.world(height, time),
            vec![overlay],
            stage,
            &[],
            id,
            &mut self.allowance(),
        )
        .await
    }

    pub async fn blob(&self, id: &BlobId, time: u64) -> Result<Option<Vec<u8>>> {
        if !self.readable(id, time).await? {
            return Ok(None);
        }
        self.blobs
            .framed(id)?
            .map(Some)
            .ok_or(Error::BlobUnavailable(*id))
    }

    pub(crate) fn keeping(self, answers: &'a Answers) -> Source<'a, E> {
        Source {
            answers: Some(answers),
            ..self
        }
    }

    pub(crate) fn entered(&self, owner: Owner) -> Option<Entered<'a>> {
        self.clock.map(|clock| clock.enter(owner))
    }

    pub(crate) fn framed(&self, came: Came, work: Work, spent: Duration) {
        if let Some(clock) = self.clock {
            clock.framed(came, work, spent);
        }
    }

    pub(crate) fn world(&self, height: u64, time: u64) -> World<'a, E> {
        World {
            store: self.committed,
            blobs: self.blobs,
            lent: None,
            seen: None,
            loaded: self.loaded,
            network: self.network,
            roles: self.roles,
            height,
            time,
            recorder: self.recorder,
            answers: self.answers,
            brings: self.brings,
            runs: Runs::Chain,
            clock: self.clock,
            kernel_from: self.kernel_from,
            version: self.schedule.version(height),
        }
    }

    pub async fn watch(
        &self,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<(std::result::Result<Vec<u8>, Refusal>, Cost, ReadSet)> {
        if let Some(code) = self.loaded.awaiting(program) {
            return Err(Error::BlobUnavailable(code));
        }
        let began = Instant::now();
        let height = self.height_of(layer)?;
        let work = Work::query(self.loaded.current(program, height), &request);
        let recorder = Recorder::default();
        let world = World {
            recorder: Some(&recorder),
            runs: Runs::Query,
            ..self.world(height, time)
        };
        let unstaged = Stage::default();
        let budget = self.loaded.standing_budget();
        let mut fuel = Some(budget);
        let answer = unit::query(
            world,
            self.layers(layer),
            self.staged(layer).unwrap_or(&unstaged),
            &[],
            origin,
            program.to_owned(),
            request,
            &mut fuel,
        )
        .await?;
        let cost = Cost::of(work, began, budget, fuel, &answer);
        Ok((answer, cost, recorder.into_reads()))
    }

    pub async fn carried(
        &self,
        time: u64,
        read: abi::carrier::Read,
    ) -> Result<(std::result::Result<Vec<u8>, Refusal>, ReadSet)> {
        let program = self.role(read.role())?.clone();
        if let Some(code) = self.loaded.awaiting(&program) {
            return Err(Error::BlobUnavailable(code));
        }
        let began = Instant::now();
        let work = Work::of(&program, &ProgramCall::Read(read.clone()));
        let recorder = Recorder::default();
        let world = World {
            recorder: Some(&recorder),
            runs: Runs::Query,
            ..self.world(self.height()?, time)
        };
        let unstaged = Stage::default();
        let budget = self.loaded.query_budget().unwrap_or(u64::MAX);
        let mut fuel = Some(budget);
        let answer = unit::carried(
            world,
            Vec::new(),
            &unstaged,
            Origin::System,
            program,
            read,
            &mut fuel,
        )
        .await?;
        self.tells(Cost::of(work, began, budget, fuel, &answer));
        Ok((answer, recorder.into_reads()))
    }

    pub async fn query(
        &self,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<std::result::Result<Vec<u8>, Refusal>> {
        Ok(self
            .queried(layer, time, origin, program, request)
            .await?
            .answer)
    }

    pub async fn queried(
        &self,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<Queried> {
        self.queried_with(&Stage::default(), layer, time, origin, program, request)
            .await
    }

    /// A query that reads bodies this node keeps none of from the ones `lent` to it.
    pub async fn queried_with(
        &self,
        lent: &Stage,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<Queried> {
        let asked = (origin, program, request);
        let budget = self.loaded.query_budget();
        self.queried_into(lent, layer, time, asked, budget, self.recorder)
            .await
    }

    /// A query a program asked through `$reads`, over the bodies `lent` to it. Its answer goes on the
    /// chain, so it runs on what the network lets a frame spend and never on what this node lets a
    /// client's query burn.
    pub async fn read_for_program(
        &self,
        lent: &Stage,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<Queried> {
        let asked = (origin, program, request);
        let budget = self.loaded.frame_fuel();
        self.queried_into(lent, layer, time, asked, budget, self.recorder)
            .await
    }

    pub async fn recorded(
        &self,
        layer: Layer,
        time: u64,
        origin: Origin,
        program: &str,
        request: Vec<u8>,
    ) -> Result<(Queried, ReadSet)> {
        let recorder = Recorder::default();
        let asked = (origin, program, request);
        let budget = self.loaded.query_budget();
        let queried = self
            .queried_into(
                &Stage::default(),
                layer,
                time,
                asked,
                budget,
                Some(&recorder),
            )
            .await?;
        Ok((queried, recorder.into_reads()))
    }

    async fn queried_into(
        &self,
        lent: &Stage,
        layer: Layer,
        time: u64,
        (origin, program, request): (Origin, &str, Vec<u8>),
        budget: Option<u64>,
        recorder: Option<&Recorder>,
    ) -> Result<Queried> {
        if let Some(code) = self.loaded.awaiting(program) {
            return Err(Error::BlobUnavailable(code));
        }
        let began = Instant::now();
        let height = self.height_of(layer)?;
        let unstaged = Stage::default();
        let stage = self.staged(layer).unwrap_or(&unstaged);
        let budget = budget.unwrap_or(u64::MAX);
        let mut fuel = Some(budget);
        let world = World {
            recorder,
            runs: Runs::Query,
            lent: Some(lent),
            ..self.world(height, time)
        };
        let version = self.schedule.version(height.saturating_add(1));
        let reached = self.reached(program, &request);
        let (work, answer) = match reached.and_then(|reached| reached.begun(version)) {
            Ok(Reached::Carried { program, read }) => {
                let work = Work::of(&program, &ProgramCall::Read(read.clone()));
                let layers = self.layers(layer);
                let answering =
                    unit::carried(world, layers, stage, origin, program, read, &mut fuel);
                (work, answering.await?)
            }
            Ok(Reached::Program(program)) => {
                let work = Work::query(self.loaded.current(&program, height), &request);
                let layers = self.layers(layer);
                let answering = unit::query(
                    world,
                    layers,
                    stage,
                    &[],
                    origin,
                    program,
                    request,
                    &mut fuel,
                );
                (work, answering.await?)
            }
            Err(refusal) => {
                return Ok(Queried {
                    answer: Err(refusal),
                    fuel: 0,
                    ran_out: false,
                });
            }
        };
        let cost = Cost::of(work, began, budget, fuel, &answer);
        let queried = Queried {
            answer,
            fuel: cost.fuel,
            ran_out: cost.ran_out,
        };
        self.tells(cost);
        Ok(queried)
    }

    fn tells(&self, cost: Cost) {
        if let Some(hears) = self.hears {
            hears.cost(cost);
        }
    }
}

pub enum Reached {
    Program(ProgramId),
    Carried {
        program: ProgramId,
        read: abi::carrier::Read,
    },
}

impl Reached {
    pub fn program(&self) -> &str {
        match self {
            Reached::Program(program) | Reached::Carried { program, .. } => program,
        }
    }

    /// A read is answered from the version its act began at, so nobody sends the act before it.
    fn begun(self, version: u64) -> std::result::Result<Reached, Refusal> {
        let began = match &self {
            Reached::Program(_) => abi::began::FIRST,
            Reached::Carried { read, .. } => read.began(),
        };
        match began <= version {
            true => Ok(self),
            false => Err(Refusal::new(
                reason::UNSUPPORTED,
                format!(
                    "a network takes this from protocol version {began}, and this one runs {version}"
                ),
            )),
        }
    }
}

pub struct Queried {
    pub answer: std::result::Result<Vec<u8>, Refusal>,
    pub fuel: u64,
    pub ran_out: bool,
}

pub struct Snapshot<E> {
    pub(crate) schedule: crate::protocol::Schedule,
    pub(crate) pinned: Pinned,
    pub(crate) blobs: Blobs,
    pub(crate) listing: Listing,
    pub(crate) retaining: Arc<Retaining>,
    pub(crate) loaded: Loaded,
    pub(crate) network: Vec<u8>,
    pub(crate) roles: Roles,
    pub(crate) preconfirmed: Arc<Preconfirmed>,
    pub(crate) left_unbegun: bool,
    pub(crate) layout_from: u64,
    pub(crate) reads_from: u64,
    pub(crate) preparation_responder: Option<crate::Responder>,
    pub(crate) read_responder: Option<crate::Responder>,
    pub(crate) measured_depth_from: u64,
    pub(crate) carrier_from: u64,
    pub(crate) kernel_from: u64,
    pub(crate) context: PhantomData<fn() -> E>,
}

impl<E> Clone for Snapshot<E> {
    fn clone(&self) -> Snapshot<E> {
        Snapshot {
            pinned: self.pinned.clone(),
            blobs: self.blobs.clone(),
            listing: self.listing,
            retaining: self.retaining.clone(),
            loaded: self.loaded.clone(),
            network: self.network.clone(),
            roles: self.roles.clone(),
            preconfirmed: self.preconfirmed.clone(),
            left_unbegun: self.left_unbegun,
            schedule: self.schedule,
            layout_from: self.layout_from,
            reads_from: self.reads_from,
            preparation_responder: self.preparation_responder.clone(),
            read_responder: self.read_responder.clone(),
            measured_depth_from: self.measured_depth_from,
            carrier_from: self.carrier_from,
            kernel_from: self.kernel_from,
            context: PhantomData,
        }
    }
}

impl<E> Snapshot<E>
where
    E: Context + Spawner,
{
    /// Whether the block it stands at had no fuel left to begin some submission it carried.
    pub fn left_unbegun(&self) -> bool {
        self.left_unbegun
    }

    pub fn source(&self) -> Source<'_, E> {
        Source {
            committed: Committed::Pinned(&self.pinned),
            clock: None,
            outlasting: None,
            meter: None,
            blobs: &self.blobs,
            listing: self.listing,
            loaded: &self.loaded,
            network: &self.network,
            roles: &self.roles,
            preconfirmed: Some(&self.preconfirmed),
            schedule: self.schedule,
            recorder: None,
            answers: None,
            brings: None,
            hears: None,
            layout_from: self.layout_from,
            reads_from: self.reads_from,
            preparation_responder: self.preparation_responder.clone(),
            read_responder: self.read_responder.clone(),
            measured_depth_from: self.measured_depth_from,
            carrier_from: self.carrier_from,
            kernel_from: self.kernel_from,
        }
    }

    pub async fn preconfirm(
        &mut self,
        time: u64,
        submissions: Vec<(Submission, Flush)>,
    ) -> Result<Vec<Predicted>> {
        self.ready()?;
        let height = self.source().next_height()?;
        self.schedule.execution(height)?;
        let before = self.preconfirmed.clone();
        let mut preconfirmed = std::mem::take(&mut self.preconfirmed);
        let working = Arc::make_mut(&mut preconfirmed);
        let answers = Answers::default();
        let predicted = self
            .source()
            .keeping(&answers)
            .predict(submissions, height, time, working)
            .await;
        self.preconfirmed = match predicted {
            Ok(_) => preconfirmed,
            Err(_) => before,
        };
        predicted
    }

    pub fn flushed(&self) -> Overlay {
        self.preconfirmed.flushed.clone()
    }

    fn ready(&mut self) -> Result<()> {
        let next = self.source().next_height()?;
        let view = Committed::<E>::Pinned(&self.pinned).view(Vec::new());
        sync_code(&mut self.loaded, &view, next, &self.blobs)?;
        runnable(&self.loaded)
    }
}

impl<'a, E> Source<'a, E>
where
    E: Context + Spawner,
{
    async fn predict(
        &self,
        submissions: Vec<(Submission, Flush)>,
        height: u64,
        time: u64,
        preconfirmed: &mut Preconfirmed,
    ) -> Result<Vec<Predicted>> {
        let mut predicted = Vec::new();
        let mut accounts = Accounts::default();
        for (submission, flush) in submissions {
            let checkpoint = preconfirmed.overlay.checkpoint();
            let submitted = self
                .submit(
                    submission,
                    height,
                    time,
                    &mut preconfirmed.overlay,
                    &mut preconfirmed.stage,
                    &mut accounts,
                )
                .await?;
            let flushed = preconfirmed.flush(flush, checkpoint);
            predicted.push(Predicted {
                receipt: submitted.receipt(),
                flushed,
            });
        }
        Ok(predicted)
    }
}

struct Listed {
    blobs: usize,
    largest: usize,
}

fn list_lacked(
    reads: &Reads,
    blobs: &Blobs,
    listing: Listing,
    most_bytes: usize,
) -> Result<Listed> {
    let mut listed = Listed {
        blobs: 0,
        largest: 0,
    };
    let mut batch: Vec<BlobId> = Vec::new();
    for row in reads.iter(BLOBS, b"", Some(namespace::LINES), false)? {
        let (key, roster) = row?;
        if !stowed::expects(&roster)? {
            continue;
        }
        let id = abi::decode::<BlobId>(&key).map_err(corrupt)?;
        if blobs.has(&id)? {
            continue;
        }
        let past = (batch.len() + 1) * size_of::<BlobId>() > most_bytes;
        if past {
            blobs.lacks(listing, &batch)?;
            batch.clear();
        }
        batch.push(id);
        listed.blobs += 1;
        listed.largest = listed.largest.max(batch.len());
    }
    blobs.list_lacked(listing, &batch)?;
    Ok(listed)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use abi::carrier::{Read, halo, valset};
    use abi::version::Version;
    use abi::{BlobId, HashKind};
    use blob::Blobs;
    use state::{Storage, Writes};

    use super::{BLOBS, Reached, list_lacked, namespace, stowed};

    #[test]
    fn the_roster_is_looked_through_in_batches_and_the_list_counts_only_once_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("state")).unwrap();
        let blobs = Blobs::open(&dir.path().join("blobs")).unwrap();
        let framed = |n: u32| blob::frame("file", &n.to_be_bytes()).unwrap();
        let named = |n: u32| blob::id_of(HashKind::Sha256, &framed(n)).unwrap();
        let no_block_reads = namespace::Body {
            kind: "file".into(),
            len: 4,
            since: 7,
        };
        let let_go = stowed::uploaded("blobs", no_block_reads);
        let rows = (0..1000).map(|n| (namespace::blob(&named(n)), Some(Vec::new())));
        let rows = rows.chain([(namespace::blob(&named(1000)), Some(let_go))]);
        let writes = Writes {
            programs: BTreeMap::from([(BLOBS.to_owned(), rows.collect())]),
            local: BTreeMap::new(),
        };
        storage.commit(7, writes).unwrap();
        blobs.write(&named(3), &framed(3)).unwrap();
        let mut wanted: Vec<BlobId> = (0..1000).filter(|n| *n != 3).map(named).collect();
        wanted.sort();

        let listing = blobs.listing();
        blobs.lacks(listing, &wanted[..10]).unwrap();
        let cut = blobs.lacked_among(listing, None, u64::MAX).unwrap();
        assert!(cut.is_none(), "a listing cut short is no list");
        let most = 100 * size_of::<BlobId>();
        let listed = list_lacked(&storage, &blobs, listing, most).unwrap();
        assert_eq!((listed.blobs, listed.largest), (999, 100));
        let page = blobs.lacked_among(listing, None, u64::MAX).unwrap();
        assert_eq!(page.unwrap().ids, wanted);
    }

    #[test]
    fn what_a_process_runs_is_read_only_where_the_network_takes_it() {
        let began = Version::Running as u64;
        let key = vec![1; 32];
        let runs = [
            Read::Halo(halo::Read::Runs { key: key.clone() }),
            Read::Valset(valset::Read::Runs { key: key.clone() }),
        ];
        let reached = |read| Reached::Carried {
            program: "role".into(),
            read,
        };
        for read in runs {
            let early = reached(read.clone()).begun(began - 1).err();
            assert_eq!(early.unwrap().reason, abi::reason::UNSUPPORTED);
            assert!(reached(read).begun(began).is_ok());
        }
        let older = Read::Halo(halo::Read::Node { key });
        assert!(reached(older).begun(abi::began::FIRST).is_ok());
        assert!(
            Reached::Program("chat".into())
                .begun(abi::began::FIRST)
                .is_ok()
        );
    }
}
