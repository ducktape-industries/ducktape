//! Background structure maintenance: lazy leveling (DESIGN.md §4), value-log GC, retired-victim
//! reclamation. A rewrite installs step by step, a few tables of its runs at a time: the free space
//! it needs is its step's, whatever the store holds, and a stop loses only the step it cuts off.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::{debug, error, info};

use crate::batch::BatchOp;
use crate::config::Options;
use crate::db::{DbInner, Placed, Readable, RetiredVlog};
use crate::error::Result;
use crate::iter::{InternalIterator, MergeIterator};
use crate::table::TableBuilder;
use crate::types::{
    decode_repr, ikey_kind, ikey_seqno, ikey_ukey, ReprRef, SeqNo, ValueKind, ValuePtr, MAX_SEQNO,
};
use crate::version::{first_not_before, ReadView, Run, RunIter, TableHandle, Version};
use crate::vlog::{self, VlogFileHandle};

/// One rewrite: the runs `sources` of `level` move, in key order, into the run `into` of `target`.
pub(crate) struct Job {
    level: usize,
    target: usize,
    sources: Vec<u64>,
    into: u64,
}

impl Job {
    fn kind(&self) -> &'static str {
        if self.target == self.level {
            "bottom-splice"
        } else {
            "tier"
        }
    }

    fn behind_the_sources(&self, target_runs: &[Run]) -> usize {
        if self.target == self.level {
            target_runs.len()
        } else {
            0
        }
    }
}

/// The whole tables a step takes out of one run, from the run's table `at` on.
struct Taken {
    level: usize,
    run: u64,
    at: usize,
    tables: Vec<Arc<TableHandle>>,
}

/// What one install moves: every entry the job's sources hold up to the key `cut`.
struct Step {
    taken_from_sources_then_into: Vec<Taken>,
    older: Vec<Run>,
    cut: Option<Vec<u8>>,
}

impl Step {
    fn next(db: &DbInner, job: &Job) -> Result<Option<Step>> {
        let version = db.state.read().version.clone();
        let sources: Vec<&Run> = version.levels[job.level]
            .iter()
            .filter(|run| job.sources.contains(&run.id))
            .collect();
        let Some(span) = span_of(&sources)? else {
            return Ok(None);
        };

        let target_runs = &version.levels[job.target];
        let into = target_runs.iter().position(|run| run.id == job.into);
        let into_tables = into.map_or(&[][..], |at| &target_runs[at].tables);
        let overlap = overlapping(into_tables, span)?;
        let behind_into = into.map_or(job.behind_the_sources(target_runs), |at| at + 1);
        let older = target_runs[behind_into..]
            .iter()
            .chain(version.levels[job.target + 1..].iter().flatten())
            .cloned()
            .collect();

        let mut taken: Vec<Taken> = sources
            .iter()
            .map(|run| Taken {
                level: job.level,
                run: run.id,
                at: 0,
                tables: run.tables.clone(),
            })
            .collect();
        taken.push(Taken {
            level: job.target,
            run: job.into,
            at: overlap.start,
            tables: into_tables[overlap].to_vec(),
        });
        let step_bytes = step_bytes(&db.opts, &taken);
        let cut = keep_one_step(&mut taken, step_bytes)?;
        Ok(Some(Step {
            taken_from_sources_then_into: taken,
            older,
            cut,
        }))
    }

    fn older_may_contain(&self, ukey: &[u8]) -> Result<bool> {
        for run in &self.older {
            if run.may_contain_ukey(ukey)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

fn span_of<'a>(runs: &[&'a Run]) -> Result<Option<(&'a [u8], &'a [u8])>> {
    let mut span: Option<(&[u8], &[u8])> = None;
    for &run in runs {
        let (Some(first), Some(last)) = (run.tables.first(), run.tables.last()) else {
            continue;
        };
        let (min, max) = (
            first.table.stats()?.min_ukey(),
            last.table.stats()?.max_ukey(),
        );
        span = Some(match span {
            Some((lo, hi)) => (lo.min(min), hi.max(max)),
            None => (min, max),
        });
    }
    Ok(span)
}

fn overlapping(tables: &[Arc<TableHandle>], (first, last): (&[u8], &[u8])) -> Result<Range<usize>> {
    let from = first_not_before(tables, |stats| stats.max_ukey() < first)?;
    let to = first_not_before(tables, |stats| stats.min_ukey() <= last)?;
    Ok(from..to)
}

fn step_bytes(opts: &Options, taken: &[Taken]) -> u64 {
    let runs = taken.iter().filter(|run| !run.tables.is_empty()).count() as u64;
    let tables_of_each_run = opts.tier_width.max(1) as u64;
    opts.target_file_size
        .saturating_mul(tables_of_each_run)
        .saturating_mul(runs)
}

fn keep_one_step(taken: &mut [Taken], step_bytes: u64) -> Result<Option<Vec<u8>>> {
    let mut started = vec![0usize; taken.len()];
    let mut ended = vec![0usize; taken.len()];
    let mut bytes = 0u64;
    let mut cut: Option<Vec<u8>> = None;
    loop {
        let mut nearest_end: Option<&[u8]> = None;
        for (run, &ended) in taken.iter().zip(&ended) {
            let Some(table) = run.tables.get(ended) else {
                continue;
            };
            let end = table.table.stats()?.max_ukey();
            nearest_end = Some(nearest_end.map_or(end, |nearest| nearest.min(end)));
        }
        let Some(nearest_end) = nearest_end else {
            break;
        };

        let mut started_by_then = started.clone();
        let mut bytes_by_then = bytes;
        for (run, started) in taken.iter().zip(&mut started_by_then) {
            while let Some(table) = run.tables.get(*started) {
                if table.table.stats()?.min_ukey() > nearest_end {
                    break;
                }
                bytes_by_then += table.size;
                *started += 1;
            }
        }
        let step_is_full = cut.is_some() && bytes_by_then > step_bytes;
        if step_is_full {
            break;
        }

        for ((run, ended), &started) in taken.iter().zip(&mut ended).zip(&started_by_then) {
            while *ended < started {
                if run.tables[*ended].table.stats()?.max_ukey() > nearest_end {
                    break;
                }
                *ended += 1;
            }
        }
        cut = Some(nearest_end.to_vec());
        started = started_by_then;
        bytes = bytes_by_then;
    }
    for (run, &started) in taken.iter_mut().zip(&started) {
        run.tables.truncate(started);
    }
    let every_table_ends_by_the_cut = started == ended;
    Ok(cut.filter(|_| !every_table_ends_by_the_cut))
}

/// Tables written one after another, split between user keys at `target_file_size`.
#[derive(Default)]
struct Written {
    tables: Vec<Arc<TableHandle>>,
    open: Option<(u64, TableBuilder)>,
}

impl Written {
    fn add(&mut self, db: &DbInner, ikey: &[u8], value: &[u8]) -> Result<()> {
        let full = self.open.take_if(|(_, table)| {
            table.estimated_size() >= db.opts.target_file_size
                && ikey_ukey(ikey) != table.last_ukey()
        });
        if let Some((id, table)) = full {
            self.tables.push(db.finish_table(id, table)?);
        }
        if self.open.is_none() {
            let id = db.alloc_file_id();
            let file = db.io.create_new(&db.paths.table(id))?;
            let table = TableBuilder::new(
                file,
                db.opts.block_size,
                db.opts.bloom_bits_per_key,
                db.opts.compression,
            );
            self.open = Some((id, table));
        }
        let Some((_, table)) = self.open.as_mut() else {
            unreachable!("opened above")
        };
        table.add(ikey, value)
    }

    fn finish(mut self, db: &DbInner) -> Result<Vec<Arc<TableHandle>>> {
        if let Some((id, table)) = self.open.take() {
            self.tables.push(db.finish_table(id, table)?);
        }
        Ok(self.tables)
    }
}

/// A rewrite in flight: the step being merged, and what the installed ones came to.
struct RunningJob {
    job: Job,
    step: Option<RunningStep>,
    installed: Installed,
    started: Instant,
    slices: u32,
    worked: Duration,
}

/// What the installed steps of a job took in and wrote.
#[derive(Default)]
struct Installed {
    steps: u32,
    input_tables: usize,
    input_bytes: u64,
    out_tables: usize,
    out_bytes: u64,
    carried_bytes: u64,
    discard_bytes: u64,
}

/// A step in flight, untouched while the other levels' jobs take their turns between two slices.
struct RunningStep {
    step: Step,
    readable: Readable,
    merge: MergeIterator,
    merged: Written,
    past_the_cut: Vec<Written>,
    discard: HashMap<u64, u64>,
    cur_ukey: Vec<u8>,
    have_key: bool,
    the_next_newer: Option<SeqNo>,
    deletes_with_nothing_older_yet: Vec<(Vec<u8>, Vec<u8>)>,
}

/// The single compaction executor. Each level with runs to merge has one job, and the jobs take
/// turns, a slice each. With `force` (`compact_all`) any two runs of a level merge, top down.
struct Scheduler {
    running: Vec<RunningJob>,
    level_of_the_last_turn: Option<usize>,
    force: bool,
}

/// What the runs of a level call for.
enum Due {
    /// A rewrite of some of them.
    Merge(Job),
    /// A move of these, files untouched, into a new level below the bottom.
    Deepen(Vec<Run>),
}

/// Levels can grow (deepening) but never past this: 16 tiers at any sane
/// `tier_width` is more data than a single node stores.
const MAX_DYNAMIC_LEVELS: usize = 16;

/// One pass of the maintenance loop; returns whether any work happened.
pub(crate) fn maintenance_pass(db: &Arc<DbInner>) -> Result<bool> {
    let mut did = {
        let _guard = db.compaction_mu.lock();
        Scheduler::new(false).run(db)?
    };
    did |= process_retired(db)?;
    did |= auto_gc(db)?;
    Ok(did)
}

/// Manual full compaction: merges regardless of the configured triggers
/// until every level holds at most one run.
pub(crate) fn compact_until_quiet(db: &Arc<DbInner>) -> Result<()> {
    db.check_bg_error()?;
    let compacted = {
        let _guard = db.compaction_mu.lock();
        Scheduler::new(true).run(db)
    };
    db.compact_signal.notify();
    compacted.map(|_| ())
}

impl Scheduler {
    fn new(force: bool) -> Self {
        Self {
            running: Vec::new(),
            level_of_the_last_turn: None,
            force,
        }
    }

    /// Step until nothing is runnable or the store is shutting down; whether
    /// any step ran.
    fn run(mut self, db: &Arc<DbInner>) -> Result<bool> {
        let mut did_work = false;
        while self.step(db)? {
            did_work = true;
            if db.shutdown.load(Ordering::Acquire) {
                break;
            }
        }
        Ok(did_work)
    }

    /// Deepen the tree, or run one bounded slice of the job whose turn it is;
    /// false once no level has work.
    fn step(&mut self, db: &Arc<DbInner>) -> Result<bool> {
        let version = db.state.read().version.clone();
        let bottom = version.levels.len() - 1;
        for level in 0..=bottom {
            match self.due(db, &version, level)? {
                Some(Due::Merge(job)) => self.running.push(RunningJob::new(db, job)?),
                Some(Due::Deepen(runs)) => {
                    install_deepen(db, level, &runs)?;
                    db.progress_signal.notify();
                    return Ok(true);
                }
                None => {}
            }
            let deeper_levels_wait = self.force && self.running_at(level).is_some();
            if deeper_levels_wait {
                break;
            }
        }
        let Some(turn) = self.next_turn() else {
            return Ok(false);
        };
        self.level_of_the_last_turn = Some(self.running[turn].job.level);
        if self.running[turn].run_slice(db)? {
            self.running.remove(turn);
        }
        Ok(true)
    }

    fn running_at(&self, level: usize) -> Option<&RunningJob> {
        self.running
            .iter()
            .find(|running| running.job.level == level)
    }

    fn next_turn(&self) -> Option<usize> {
        let level = |&at: &usize| self.running[at].job.level;
        let has_waited = |at: &usize| Some(level(at)) > self.level_of_the_last_turn;
        let all = 0..self.running.len();
        let deeper = all.clone().filter(has_waited).min_by_key(level);
        deeper.or_else(|| all.min_by_key(level))
    }

    fn is_being_filled(&self, run: &Run) -> bool {
        self.running
            .iter()
            .any(|running| running.job.into == run.id)
    }

    fn due(&self, db: &DbInner, version: &Version, level: usize) -> Result<Option<Due>> {
        if self.running_at(level).is_some() {
            return Ok(None);
        }
        let not_being_filled: Vec<&Run> = version.levels[level]
            .iter()
            .filter(|run| !self.is_being_filled(run))
            .collect();
        let is_the_bottom = level + 1 == version.levels.len();
        if is_the_bottom {
            return self.due_at_the_bottom(db, level, &not_being_filled);
        }
        let merges_at = match (self.force, level) {
            (true, _) => 2,
            (false, 0) => db.opts.l0_compaction_trigger,
            (false, _) => db.opts.tier_width,
        };
        let is_a_full_tier = not_being_filled.len() >= merges_at;
        Ok(is_a_full_tier.then(|| {
            Due::Merge(Job {
                level,
                target: level + 1,
                sources: not_being_filled.iter().map(|run| run.id).collect(),
                into: db.alloc_file_id(),
            })
        }))
    }

    fn due_at_the_bottom(&self, db: &DbInner, level: usize, runs: &[&Run]) -> Result<Option<Due>> {
        let Some((&base, above @ [_, ..])) = runs.split_last() else {
            return Ok(None);
        };
        let is_the_only_level = level == 0;
        if is_the_only_level {
            return Ok(Some(Due::Deepen(runs.iter().copied().cloned().collect())));
        }
        let width = db.opts.tier_width.max(2);
        let base_takes_them_in = self.force || bring_enough(above, base, width as u64)?;
        let is_a_full_tier = above.len() >= width;
        let may_deepen = level + 1 < MAX_DYNAMIC_LEVELS;
        Ok(match (base_takes_them_in, is_a_full_tier, may_deepen) {
            (true, ..) | (false, true, false) => Some(Due::Merge(Job {
                level,
                target: level,
                sources: above.iter().map(|run| run.id).collect(),
                into: base.id,
            })),
            (false, true, true) => Some(Due::Deepen(vec![base.clone()])),
            (false, false, _) => None,
        })
    }
}

fn bring_enough(above: &[&Run], base: &Run, width: u64) -> Result<bool> {
    let Some(span) = span_of(above)? else {
        return Ok(true);
    };
    let rewritten = Held::by(&base.tables[overlapping(&base.tables, span)?])?;
    let brought = Held::by(above.iter().flat_map(|run| &run.tables))?;
    Ok(rewritten.bytes <= brought.bytes.saturating_mul(width)
        || rewritten.rows <= brought.rows.saturating_mul(width))
}

/// What some tables hold.
#[derive(Default)]
struct Held {
    bytes: u64,
    rows: u64,
}

impl Held {
    fn by<'a>(tables: impl IntoIterator<Item = &'a Arc<TableHandle>>) -> Result<Held> {
        let mut held = Held::default();
        for table in tables {
            held.bytes += table.size;
            held.rows += table.table.stats()?.entries;
        }
        Ok(held)
    }
}

impl RunningJob {
    fn new(db: &Arc<DbInner>, job: Job) -> Result<Self> {
        Ok(Self {
            step: RunningStep::next(db, &job)?,
            job,
            installed: Installed::default(),
            started: Instant::now(),
            slices: 0,
            worked: Duration::ZERO,
        })
    }

    fn run_slice(&mut self, db: &Arc<DbInner>) -> Result<bool> {
        let slice_began = Instant::now();
        let is_done = self.merge_slice_and_is_done(db)?;
        self.slices += 1;
        self.worked += slice_began.elapsed();
        if !is_done {
            return Ok(false);
        }
        info!(
            parent: &db.span,
            level = self.job.level,
            target = self.job.target,
            kind = self.job.kind(),
            input_runs = self.job.sources.len(),
            steps = self.installed.steps,
            input_tables = self.installed.input_tables,
            input_bytes = self.installed.input_bytes,
            out_tables = self.installed.out_tables,
            out_bytes = self.installed.out_bytes,
            carried_bytes = self.installed.carried_bytes,
            discard_bytes = self.installed.discard_bytes,
            slices = self.slices,
            worked_ms = self.worked.as_millis() as u64,
            elapsed_ms = self.started.elapsed().as_millis() as u64,
            "compacted"
        );
        Ok(true)
    }

    fn merge_slice_and_is_done(&mut self, db: &Arc<DbInner>) -> Result<bool> {
        let Some(mut step) = self.step.take() else {
            return Ok(true);
        };
        if !step.merge_slice_and_is_read_out(db)? {
            self.step = Some(step);
            return Ok(false);
        }
        step.install(db, &self.job, &mut self.installed)?;
        db.progress_signal.notify();
        self.step = RunningStep::next(db, &self.job)?;
        Ok(self.step.is_none())
    }
}

impl RunningStep {
    fn next(db: &Arc<DbInner>, job: &Job) -> Result<Option<Self>> {
        let Some(step) = Step::next(db, job)? else {
            return Ok(None);
        };
        let taken = &step.taken_from_sources_then_into;
        let children: Vec<Box<dyn InternalIterator>> = taken
            .iter()
            .map(|run| {
                Box::new(RunIter::to_rewrite(run.tables.clone())) as Box<dyn InternalIterator>
            })
            .collect();
        let past_the_cut = taken.iter().map(|_| Written::default()).collect();
        let mut merge = MergeIterator::new(children, false);
        merge.seek_to_first()?;
        Ok(Some(Self {
            step,
            readable: db.readable(),
            merge,
            merged: Written::default(),
            past_the_cut,
            discard: HashMap::new(),
            cur_ukey: Vec::new(),
            have_key: false,
            the_next_newer: None,
            deletes_with_nothing_older_yet: Vec::new(),
        }))
    }

    fn merge_slice_and_is_read_out(&mut self, db: &DbInner) -> Result<bool> {
        let budget = db.opts.compaction_slice_bytes.max(1);
        let mut processed = 0u64;
        while self.merge.valid() {
            let new_user_key =
                !self.have_key || ikey_ukey(self.merge.ikey()) != self.cur_ukey.as_slice();
            let slice_spent = processed >= budget && new_user_key;
            if slice_spent {
                return Ok(false);
            }

            let entry_bytes =
                (self.merge.ikey().len() as u64).saturating_add(self.merge.value().len() as u64);
            let ukey = ikey_ukey(self.merge.ikey());
            let past_the_cut = self.step.cut.as_deref().is_some_and(|cut| ukey > cut);
            if past_the_cut {
                let run = &mut self.past_the_cut[self.merge.source()];
                run.add(db, self.merge.ikey(), self.merge.value())?;
                self.merge.next()?;
                processed = processed.saturating_add(entry_bytes);
                continue;
            }
            if new_user_key {
                self.end_the_key(db)?;
                self.cur_ukey.clear();
                self.cur_ukey
                    .extend_from_slice(ikey_ukey(self.merge.ikey()));
                self.have_key = true;
            }
            let seq = ikey_seqno(self.merge.ikey());
            let kind = ikey_kind(self.merge.ikey())?;
            let read = self.readable.reads(seq, self.the_next_newer);
            let may_delete_nothing =
                kind == ValueKind::Delete && !self.readable.every_state_reads_past(seq);
            self.the_next_newer = Some(seq);
            match (read, kind) {
                (true, _) if may_delete_nothing => {
                    let delete = (self.merge.ikey().to_vec(), self.merge.value().to_vec());
                    self.deletes_with_nothing_older_yet.push(delete);
                }
                (true, _) => {
                    self.keep_deletes(db)?;
                    self.merged.add(db, self.merge.ikey(), self.merge.value())?;
                }
                (false, ValueKind::Put) => {
                    if let ReprRef::Ptr(p) = decode_repr(self.merge.value())? {
                        *self.discard.entry(p.file).or_insert(0) += u64::from(p.len);
                    }
                }
                (false, ValueKind::Delete) => {}
            }
            self.merge.next()?;
            processed = processed.saturating_add(entry_bytes);
        }
        self.end_the_key(db)?;
        Ok(true)
    }

    fn keep_deletes(&mut self, db: &DbInner) -> Result<()> {
        for (ikey, value) in self.deletes_with_nothing_older_yet.drain(..) {
            self.merged.add(db, &ikey, &value)?;
        }
        Ok(())
    }

    fn end_the_key(&mut self, db: &DbInner) -> Result<()> {
        self.the_next_newer = None;
        if self.deletes_with_nothing_older_yet.is_empty() {
            return Ok(());
        }
        if self.step.older_may_contain(&self.cur_ukey)? {
            return self.keep_deletes(db);
        }
        self.deletes_with_nothing_older_yet.clear();
        Ok(())
    }

    fn install(self, db: &DbInner, job: &Job, installed: &mut Installed) -> Result<()> {
        let merged = self.merged.finish(db)?;
        let mut left = Vec::with_capacity(self.past_the_cut.len());
        for written in self.past_the_cut {
            left.push(written.finish(db)?);
        }
        crate::io::sync_dir(&db.paths.dir)?;

        let taken = self.step.taken_from_sources_then_into;
        installed.steps += 1;
        installed.input_tables += taken.iter().map(|run| run.tables.len()).sum::<usize>();
        installed.input_bytes += taken.iter().map(|run| bytes_of(&run.tables)).sum::<u64>();
        installed.out_tables += merged.len();
        installed.out_bytes += bytes_of(&merged);
        installed.carried_bytes += left.iter().map(|tables| bytes_of(tables)).sum::<u64>();
        installed.discard_bytes += self.discard.values().sum::<u64>();

        let into = left
            .last_mut()
            .expect("a step takes from the run it merges into");
        into.splice(0..0, merged);
        install(db, job, &taken, left, self.discard)?;
        let given_up = taken.iter().flat_map(|run| run.tables.iter());
        given_up.for_each(|table| table.mark_obsolete());
        Ok(())
    }
}

fn bytes_of(tables: &[Arc<TableHandle>]) -> u64 {
    tables.iter().map(|table| table.size).sum()
}

#[cfg(test)]
fn due_at(db: &Arc<DbInner>, level: usize) -> Option<Job> {
    let version = db.state.read().version.clone();
    match Scheduler::new(false).due(db, &version, level).unwrap()? {
        Due::Merge(job) => Some(job),
        Due::Deepen(_) => None,
    }
}

#[cfg(test)]
fn run_job(db: &Arc<DbInner>, job: Job) -> Result<()> {
    let mut running = RunningJob::new(db, job)?;
    while !running.run_slice(db)? {}
    Ok(())
}

fn install_deepen(db: &Arc<DbInner>, level: usize, inputs: &[Run]) -> Result<()> {
    let started = Instant::now();
    let input_ids: Vec<u64> = inputs.iter().map(|r| r.id).collect();

    let mut manifest = db.manifest.lock();
    let mut data = manifest.data.clone();
    debug_assert_eq!(level + 1, data.levels.len(), "deepening moves the bottom");
    data.levels[level].retain(|run| !input_ids.contains(&run.id));
    data.levels.push(inputs.iter().map(Run::meta).collect());
    data.next_file_id = db.next_file_id.load(Ordering::SeqCst);
    manifest.commit(&db.paths, &db.span, data)?;

    let mut state = db.state.write();
    let mut version = state.version.clone_shape();
    debug_assert_eq!(
        level + 1,
        version.levels.len(),
        "deepening moves the bottom"
    );
    version.levels[level].retain(|run| !input_ids.contains(&run.id));
    version.levels.push(inputs.to_vec());
    state.version = Arc::new(version);
    info!(
        parent: &db.span,
        level,
        target = level + 1,
        kind = "deepen",
        input_runs = inputs.len(),
        input_tables = inputs.iter().map(|r| r.tables.len()).sum::<usize>(),
        input_bytes = inputs.iter().map(|r| r.size()).sum::<u64>(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "compacted"
    );
    Ok(())
}

fn levels_after(
    levels: &[Vec<Run>],
    job: &Job,
    taken: &[Taken],
    replacing: Vec<Vec<Arc<TableHandle>>>,
) -> Vec<Vec<Run>> {
    let mut levels = levels.to_vec();
    let target_runs = &mut levels[job.target];
    if target_runs.iter().all(|run| run.id != job.into) {
        let place = job.behind_the_sources(target_runs);
        let run = Run {
            id: job.into,
            tables: Vec::new(),
        };
        target_runs.insert(place, run);
    }
    for (taken, tables) in taken.iter().zip(replacing) {
        let run = levels[taken.level]
            .iter_mut()
            .find(|run| run.id == taken.run)
            .expect("only its own job changes a run it takes from");
        run.tables
            .splice(taken.at..taken.at + taken.tables.len(), tables);
    }
    for level in [job.level, job.target] {
        levels[level].retain(|run| !run.tables.is_empty());
    }
    levels
}

fn install(
    db: &DbInner,
    job: &Job,
    taken: &[Taken],
    replacing: Vec<Vec<Arc<TableHandle>>>,
    discard: HashMap<u64, u64>,
) -> Result<()> {
    let mut m = db.manifest.lock();
    let levels = levels_after(&db.state.read().version.levels, job, taken, replacing);
    let mut data = m.data.clone();
    data.levels = levels
        .iter()
        .map(|runs| runs.iter().map(Run::meta).collect())
        .collect();
    if !discard.is_empty() {
        // only files still in the resolution map (and not already retired)
        // accumulate stats: pointers into retired/deleted files would pin
        // dead entries in the manifest forever. NB: manifest vlog_live lags
        // rotation (new heads are persisted at a flush, reopen or GC), so the
        // version map — not vlog_live — is the live-set authority here.
        let resolvable: std::collections::HashSet<u64> =
            db.state.read().version.vlogs.keys().copied().collect();
        let mut map = data.discard_map();
        for (f, b) in &discard {
            let is_retired = data.vlog_retired.iter().any(|(id, _)| id == f);
            if resolvable.contains(f) && !is_retired {
                *map.entry(*f).or_insert(0) += *b;
            }
        }
        data.discard = map.into_iter().collect();
    }
    data.next_file_id = db.next_file_id.load(Ordering::SeqCst);
    m.commit(&db.paths, &db.span, data)?;

    let mut s = db.state.write();
    let mut v = s.version.clone_shape();
    v.levels = levels;
    s.version = Arc::new(v);
    Ok(())
}

// ---------------------------------------------------------------------------
// Value-log GC
// ---------------------------------------------------------------------------

/// Retired victims become deletable once BOTH gates pass:
/// - snapshot watermark strictly above the retirement seqno (no reader can
///   resolve a version that dereferences the victim), and
/// - flush watermark at/above it (the relocations are durable in tables, so
///   recovery can never resurrect pointers into the deleted file).
fn process_retired(db: &Arc<DbInner>) -> Result<bool> {
    let watermark = db.watermark();
    let flushed = db.manifest.lock().data.last_flushed_seqno;
    let ready: Vec<RetiredVlog> = {
        let mut list = db.retired.lock();
        let mut ready = Vec::new();
        let mut keep = Vec::new();
        for r in list.drain(..) {
            if watermark > r.retired_at && flushed >= r.retired_at {
                ready.push(r);
            } else {
                keep.push(r);
            }
        }
        *list = keep;
        ready
    };
    if ready.is_empty() {
        return Ok(false);
    }
    {
        let mut m = db.manifest.lock();
        let mut data = m.data.clone();
        data.vlog_retired
            .retain(|(id, _)| !ready.iter().any(|r| r.id == *id));
        m.commit(&db.paths, &db.span, data)?;

        // only now drop the victims from the resolution map: the gates
        // guarantee no current or future reader can resolve a version that
        // dereferences them (older pinned Versions keep their own Arcs)
        let mut s = db.state.write();
        let mut v = s.version.clone_shape();
        for r in &ready {
            v.vlogs.remove(&r.id);
        }
        s.version = Arc::new(v);
    }
    let released: Vec<u64> = ready.iter().map(|r| r.id).collect();
    for r in ready {
        // actual unlink happens when the last pinned Version drops its Arc
        r.handle.mark_obsolete();
    }
    info!(parent: &db.span, vlogs = ?released, "released retired value-log files");
    Ok(true)
}

fn auto_gc(db: &Arc<DbInner>) -> Result<bool> {
    Ok(gc_vlog(db)?.is_some())
}

/// Bytes of each vlog file to sample when estimating liveness.
const GC_SAMPLE_BYTES: u64 = 1 << 20;
/// Skip files smaller than this: relocating them wholesale is cheap enough
/// that sampling adds nothing.
const GC_SAMPLE_MIN_FILE: u64 = 4 << 20;
/// Don't resample a below-ratio file until this many new writes have
/// happened — its dead ratio can only change with writes. A vlog head
/// rotation by a write (never by GC's own relocations) also expires the
/// cooldown: for large-value workloads a sealed
/// ~vlog_file_size of new data is massive garbage potential while the
/// seqno counter barely moves (the maintenance loop samples files EARLY,
/// while they are still mostly live — without the rotation escape those
/// early verdicts would blind GC on low-seqno-volume stores).
const GC_RESAMPLE_SEQ_DELTA: u64 = 10_000;

/// Discard-stat fallback: estimate one sealed vlog file's dead ratio by
/// probing a bounded oldest-first sample of its records against the LSM
/// (the same liveness test relocation uses). Returns a victim when the
/// estimate clears the configured GC ratio.
///
/// The oldest-first sample biases toward dead data, which makes the probe
/// eager rather than blind: a false positive costs one relocation pass
/// whose live records are simply rewritten (relocation itself is ground
/// truth), while the old behavior — waiting for compaction to happen to
/// observe the garbage — could defer reclaiming a mostly-dead file
/// indefinitely under lazy leveling.
fn written_marks(db: &DbInner) -> (SeqNo, u64) {
    let relocated = db.relocated_seqnos.load(Ordering::Acquire);
    let visible = db.visible_seqno.load(Ordering::Acquire);
    let rotations = db.written_rotations.load(Ordering::Acquire);
    (visible.saturating_sub(relocated), rotations)
}

fn due_for_sampling(
    db: &DbInner,
    (written, rotations): (SeqNo, u64),
    oldest_first: &[Arc<VlogFileHandle>],
) -> Result<Option<Arc<VlogFileHandle>>> {
    for handle in oldest_first {
        let sampled = db.gc_sampled_at.lock().get(&handle.id).copied();
        let is_due = sampled.is_none_or(|(at_seq, at_rotations)| {
            written.saturating_sub(at_seq) >= GC_RESAMPLE_SEQ_DELTA || at_rotations != rotations
        });
        let is_big_enough = handle.file.len()? >= GC_SAMPLE_MIN_FILE;
        let is_candidate = is_due && is_big_enough;
        if is_candidate {
            return Ok(Some(handle.clone()));
        }
    }
    Ok(None)
}

pub(crate) fn samples_wait(db: &DbInner) -> Result<bool> {
    let due = due_for_sampling(db, written_marks(db), &collectable_files(db)?)?;
    Ok(due.is_some())
}

fn sample_victim(
    db: &Arc<DbInner>,
    oldest_first: &[Arc<VlogFileHandle>],
) -> Result<Option<Arc<VlogFileHandle>>> {
    let (written, rotations) = written_marks(db);
    let Some(handle) = due_for_sampling(db, (written, rotations), oldest_first)? else {
        return Ok(None);
    };
    let id = handle.id;

    let (records, sampled_len) = vlog::sample_records(handle.file.as_ref(), GC_SAMPLE_BYTES)?;
    if sampled_len == 0 {
        db.gc_sampled_at.lock().insert(id, (written, rotations));
        return Ok(None);
    }
    let view = db.read_view();
    let mut dead: u64 = 0;
    for (off, len, key, _vlen) in &records {
        let live = match view.get_versioned(key, MAX_SEQNO)? {
            Some((ValueKind::Put, _, repr)) => match decode_repr(&repr)? {
                ReprRef::Ptr(p) => p.file == id && p.offset == *off && p.len == *len,
                ReprRef::Inline(_) => false,
            },
            _ => false,
        };
        if !live {
            dead += u64::from(*len);
        }
    }
    let ratio = dead as f64 / sampled_len as f64;
    debug!(parent: &db.span, vlog = id, sampled_bytes = sampled_len, dead_ratio = ratio, "sampled value-log liveness");
    if ratio >= db.opts.vlog_gc_ratio {
        Ok(Some(handle))
    } else {
        db.gc_sampled_at.lock().insert(id, (written, rotations));
        Ok(None)
    }
}

/// A sealed value-log file one pass collects, and what chose it.
struct Victim {
    handle: Arc<VlogFileHandle>,
    picked_by: &'static str,
}

fn collectable_files(db: &DbInner) -> Result<Vec<Arc<VlogFileHandle>>> {
    let (view, retired) = {
        let m = db.manifest.lock();
        let retired: HashSet<u64> = m.data.vlog_retired.iter().map(|(id, _)| *id).collect();
        (db.read_view(), retired)
    };
    let unread_from = db.vlogs_unread_from.lock().clone();
    let mut collectable = Vec::new();
    for handle in view.version.vlogs.values() {
        let is_head = handle.id == view.version.vlog_head_id;
        let is_sealed_and_live = !is_head && !retired.contains(&handle.id);
        if !is_sealed_and_live {
            continue;
        }
        let is_kept = match unread_from.get(&handle.id) {
            Some(&offset) => view.may_point_at_or_behind(handle.id, offset)?,
            None => false,
        };
        if !is_kept {
            collectable.push(handle.clone());
        }
    }
    Ok(collectable)
}

fn pick_victim(db: &Arc<DbInner>) -> Result<Option<Victim>> {
    let collectable = collectable_files(db)?;
    let discard = db.manifest.lock().data.discard_map();
    let mut most_dead: Option<(&Arc<VlogFileHandle>, f64)> = None;
    for handle in &collectable {
        let Some(&dead) = discard.get(&handle.id) else {
            continue;
        };
        let ratio = dead as f64 / handle.file.len()?.max(1) as f64;
        let is_dead_enough = ratio >= db.opts.vlog_gc_ratio;
        let is_the_most_dead = most_dead.is_none_or(|(_, most)| ratio > most);
        let is_better = is_dead_enough && is_the_most_dead;
        if is_better {
            most_dead = Some((handle, ratio));
        }
    }
    if let Some((handle, _)) = most_dead {
        return Ok(Some(Victim {
            handle: handle.clone(),
            picked_by: "discard-stats",
        }));
    }
    Ok(sample_victim(db, &collectable)?.map(|handle| Victim {
        handle,
        picked_by: "sample",
    }))
}

/// The value pointer `key` resolves to in `view`, when it still names the
/// record at `offset` of vlog file `file`.
fn live_pointer(
    view: &ReadView,
    key: &[u8],
    file: u64,
    offset: u64,
    len: u32,
) -> Result<Option<ValuePtr>> {
    let Some((ValueKind::Put, _, repr)) = view.get_versioned(key, MAX_SEQNO)? else {
        return Ok(None);
    };
    let ReprRef::Ptr(p) = decode_repr(&repr)? else {
        return Ok(None);
    };
    let here = p.file == file && p.offset == offset && p.len == len;
    Ok(here.then_some(p))
}

/// One GC pass: pick the most-garbage sealed vlog file above the configured
/// ratio, relocate its still-live values through the write path, and
/// retire it at S = the visible seqno after the last relocation. Each
/// chunk's liveness probes and value reads run outside the write mutex;
/// under it, a chunk only re-checks that each pointer is unchanged and
/// applies, with no fsync: the one sync before the manifest flip makes the
/// relocations durable, and any write that syncs the WAL syncs the vlog head
/// first while it holds their appends. A writer waits at most one chunk's
/// re-check.
pub(crate) fn gc_vlog(db: &Arc<DbInner>) -> Result<Option<u64>> {
    let _g = db.gc_mu.lock();
    gc_vlog_locked(db)
}

/// `gc_vlog` for a caller already holding `gc_mu`.
pub(crate) fn gc_vlog_locked(db: &Arc<DbInner>) -> Result<Option<u64>> {
    db.check_bg_error()?;
    let started = Instant::now();
    let (Victim { handle, picked_by }, mut records) = loop {
        let Some(victim) = pick_victim(db)? else {
            return Ok(None);
        };
        let scanned = vlog::scan_records(victim.handle.file.as_ref())?;
        let Some(unread_from) = scanned.unread_from else {
            break (victim, scanned.records);
        };
        let file = victim.handle.id;
        if !db.read_view().may_point_at_or_behind(file, unread_from)? {
            break (victim, scanned.records);
        }
        db.vlogs_unread_from.lock().insert(file, unread_from);
        error!(
            parent: &db.span,
            path = %victim.handle.path.display(),
            unread_from,
            "value-log file cannot be read to its end and a value in use may lie behind; gc keeps it"
        );
    };
    let victim_id = handle.id;

    // ---- relocate live records --------------------------------------------
    // key order gives the LSM liveness probes locality
    records.sort_by(|a, b| a.2.cmp(&b.2));
    let scanned = records.len();
    let mut relocated: usize = 0;
    let mut relocated_bytes: u64 = 0;

    for chunk in records.chunks(256) {
        let read = db.read_view();
        let mut moves = Vec::new();
        for (off, len, key, _vlen) in chunk {
            let Some(p) = live_pointer(&read, key, victim_id, *off, *len)? else {
                continue; // relocated or overwritten already — garbage now
            };
            #[cfg(test)]
            if let Some(hook) = db.relocation_read.lock().clone() {
                hook();
            }
            let value = vlog::read_value(&handle, &p, key, None)?;
            moves.push((key, p, value));
        }
        if moves.is_empty() {
            continue;
        }
        let mut ws = db.write_mu.lock();
        let view = db.read_view();
        let mut ops: Vec<BatchOp> = Vec::with_capacity(moves.len());
        for (key, p, value) in moves {
            let unchanged = live_pointer(&view, key, victim_id, p.offset, p.len)?.is_some();
            if !unchanged {
                continue; // a write replaced it while the value was read
            }
            relocated += 1;
            relocated_bytes += value.len() as u64;
            ops.push(BatchOp::Put {
                key: key.clone(),
                value,
            });
        }
        if !ops.is_empty() {
            // relocations change placement, not logical state: never capture
            db.apply_locked(&mut ws, &ops, false, Placed::Relocated)?;
        }
    }

    // The retirement manifest flip below is DURABLE; the relocations it
    // depends on must be durable first (in relaxed sync modes they so far
    // live only in the unsynced WAL / vlog head). Payload before pointer,
    // pointer before the metadata that disowns the old copy.
    {
        let ws = db.write_mu.lock();
        db.vlog.sync_head()?;
        ws.wal.sync()?;
    }

    // S: sampled after every relocation is committed. Any key we skipped was
    // already shadowed by a write with seqno <= S, so every reader at
    // snapshot > S resolves victim-free versions.
    let retired_at: SeqNo = db.visible_seqno.load(Ordering::Acquire);

    {
        let mut m = db.manifest.lock();
        let mut data = m.data.clone();
        data.vlog_live.retain(|&id| id != victim_id);
        data.vlog_retired.push((victim_id, retired_at));
        data.discard.retain(|(id, _)| *id != victim_id);
        m.commit(&db.paths, &db.span, data)?;
        // NOTE: the victim deliberately STAYS in Version::vlogs — registered
        // snapshots at/below S still resolve old versions that point into
        // it. process_retired removes it from the resolution map only once
        // the gates prove no reader can ever need it again.
    }
    db.vlogs_unread_from.lock().remove(&victim_id);
    db.retired.lock().push(RetiredVlog {
        id: victim_id,
        retired_at,
        handle,
    });
    db.compact_signal.notify();
    info!(
        parent: &db.span,
        vlog = victim_id,
        picked_by,
        scanned,
        relocated,
        relocated_bytes,
        retired_at,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "value-log gc: live records relocated, file retired"
    );
    Ok(Some(victim_id))
}

#[cfg(test)]
mod relocation_tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;

    use super::*;
    use crate::config::{Options, SyncMode};

    fn opts() -> Options {
        Options {
            sync: SyncMode::Always,
            value_threshold: 1024,
            vlog_file_size: GC_SAMPLE_MIN_FILE,
            ..Options::default()
        }
    }

    fn key(i: usize) -> String {
        format!("key/{i:06}")
    }

    fn written(db: &crate::Db, keys: std::ops::Range<usize>, value: &[u8]) {
        let all: Vec<usize> = keys.collect();
        for part in all.chunks(256) {
            let mut batch = crate::WriteBatch::new();
            for &i in part {
                batch.put(key(i), value.to_vec());
            }
            db.write(batch).unwrap();
        }
    }

    // fills two vlog files, then overwrites the oldest quarter of the keys:
    // the first file's head is dead and the rest of it is live, so its
    // relocation moves many chunks
    fn garbage(db: &crate::Db) -> (usize, usize) {
        let value = vec![7u8; 1500];
        let keys = 2 * GC_SAMPLE_MIN_FILE as usize / value.len();
        written(db, 0..keys, &value);
        let dead = keys / 4;
        written(db, 0..dead, &[9u8; 1500]);
        (keys, dead)
    }

    #[test]
    fn a_relocation_of_many_chunks_syncs_the_wal_for_none_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let inner = db.inner.clone();
        let _gc = inner.gc_mu.lock();
        let (keys, dead) = garbage(&db);
        let syncs = inner.wal_syncs.load(Ordering::Acquire);
        let relocated_before = inner.relocated_seqnos.load(Ordering::Acquire);
        let victim = gc_vlog_locked(&inner).unwrap();
        assert!(victim.is_some());
        let relocated = inner.relocated_seqnos.load(Ordering::Acquire) - relocated_before;
        assert!(relocated > 256, "{relocated} relocations fit one chunk");
        assert_eq!(inner.wal_syncs.load(Ordering::Acquire), syncs);
        for i in 0..keys {
            let expected = if i < dead { 9u8 } else { 7u8 };
            assert_eq!(
                db.get(key(i).as_bytes()).unwrap(),
                Some(vec![expected; 1500])
            );
        }
    }

    #[test]
    fn relocations_do_not_rearm_the_sample_cooldown() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let inner = db.inner.clone();
        let _gc = inner.gc_mu.lock();
        garbage(&db);
        let before = written_marks(&inner);
        gc_vlog_locked(&inner).unwrap().unwrap();
        assert_eq!(written_marks(&inner), before);
    }

    #[test]
    fn a_write_lands_while_a_relocation_reads_its_values() {
        let dir = tempfile::tempdir().unwrap();
        let db = Arc::new(crate::Db::open(dir.path(), opts()).unwrap());
        let inner = db.inner.clone();
        let (reading, read) = mpsc::channel::<()>();
        let (release, released) = mpsc::channel::<()>();
        let released = parking_lot::Mutex::new(released);
        let fired = AtomicBool::new(false);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let first = !fired.swap(true, Ordering::AcqRel);
            if first {
                reading.send(()).unwrap();
                released.lock().recv().unwrap();
            }
        });
        *inner.relocation_read.lock() = Some(hook);
        {
            let _gc = inner.gc_mu.lock();
            garbage(&db);
        }
        let collector = std::thread::spawn({
            let inner = inner.clone();
            move || gc_vlog(&inner)
        });
        read.recv().unwrap();
        db.put("written/while-relocating", "landed").unwrap();
        assert_eq!(
            db.get(b"written/while-relocating").unwrap(),
            Some(b"landed".to_vec())
        );
        release.send(()).unwrap();
        collector.join().unwrap().unwrap();
    }

    // a power cut now: every file as the OS holds it, except the vlog head,
    // which keeps only what its last fdatasync made durable
    fn crash_image(inner: &DbInner, to: &std::path::Path) {
        let (head, _, synced) = inner.vlog.head_state();
        for entry in std::fs::read_dir(&inner.paths.dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
            }
        }
        let name = inner.paths.vlog(head);
        std::fs::OpenOptions::new()
            .write(true)
            .open(to.join(name.file_name().unwrap()))
            .unwrap()
            .set_len(synced)
            .unwrap();
    }

    #[test]
    fn an_inline_write_after_a_relocated_chunk_makes_the_chunk_durable_first() {
        let dir = tempfile::tempdir().unwrap();
        let image = tempfile::tempdir().unwrap();
        let db = Arc::new(crate::Db::open(dir.path(), opts()).unwrap());
        let inner = db.inner.clone();
        let (reading, read) = mpsc::channel::<()>();
        let (release, released) = mpsc::channel::<()>();
        let released = parking_lot::Mutex::new(released);
        let fired = AtomicBool::new(false);
        let watched = Arc::downgrade(&inner);
        let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let applied = watched
                .upgrade()
                .is_some_and(|inner| inner.relocated_seqnos.load(Ordering::Acquire) > 0);
            if applied && !fired.swap(true, Ordering::AcqRel) {
                reading.send(()).unwrap();
                released.lock().recv().unwrap();
            }
        });
        *inner.relocation_read.lock() = Some(hook);
        let (keys, dead) = {
            let _gc = inner.gc_mu.lock();
            garbage(&db)
        };
        let collector = std::thread::spawn({
            let inner = inner.clone();
            move || gc_vlog(&inner)
        });
        read.recv().unwrap();
        let (_, written, synced) = inner.vlog.head_state();
        assert!(
            written > synced,
            "a relocated chunk left the vlog head synced"
        );
        db.put("written/after-relocation", "inline").unwrap();
        crash_image(&inner, image.path());
        release.send(()).unwrap();
        collector.join().unwrap().unwrap();
        drop(inner);
        drop(db);
        let db = crate::Db::open(image.path(), opts()).unwrap();
        assert_eq!(
            db.get(b"written/after-relocation").unwrap(),
            Some(b"inline".to_vec())
        );
        for i in 0..keys {
            let expected = if i < dead { 9u8 } else { 7u8 };
            assert_eq!(
                db.get(key(i).as_bytes()).unwrap(),
                Some(vec![expected; 1500])
            );
        }
    }

    fn pointer(db: &crate::Db, i: usize) -> ValuePtr {
        let view = db.inner.read_view();
        let (_, _, repr) = view
            .get_versioned(key(i).as_bytes(), MAX_SEQNO)
            .unwrap()
            .unwrap();
        match decode_repr(&repr).unwrap() {
            ReprRef::Ptr(p) => p,
            ReprRef::Inline(_) => panic!("{} holds its value inline", key(i)),
        }
    }

    fn damage(db: &crate::Db, i: usize) -> u64 {
        let p = pointer(db, i);
        let path = db.inner.paths.vlog(p.file);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[(p.offset + u64::from(p.len)) as usize - 1] ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();
        p.file
    }

    fn every_value_is(db: &crate::Db, keys: std::ops::Range<usize>, byte: u8) {
        for i in keys {
            assert_eq!(
                db.get(key(i).as_bytes()).unwrap(),
                Some(vec![byte; 1500]),
                "{}",
                key(i)
            );
        }
    }

    #[test]
    fn values_behind_a_damaged_record_outlive_a_collection() {
        let dir = tempfile::tempdir().unwrap();
        let (keys, dead, damaged) = {
            let db = crate::Db::open(dir.path(), opts()).unwrap();
            let inner = db.inner.clone();
            let _gc = inner.gc_mu.lock();
            let (keys, dead) = garbage(&db);
            let damaged = dead + 1;
            damage(&db, damaged);
            gc_vlog_locked(&inner).unwrap();
            written(&db, keys..keys + 1, &[5u8; 1500]);
            db.flush().unwrap();
            process_retired(&inner).unwrap();
            assert_eq!(db.stats().vlog_unreadable, 1);
            (keys, dead, damaged)
        };
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        every_value_is(&db, 0..dead, 9);
        every_value_is(&db, dead..damaged, 7);
        every_value_is(&db, damaged + 1..keys, 7);
        every_value_is(&db, keys..keys + 1, 5);
        let read = db.get(key(damaged).as_bytes());
        assert!(matches!(read, Err(crate::Error::Corruption(_))));
    }

    #[test]
    fn a_damaged_value_in_use_keeps_its_file_with_nothing_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let inner = db.inner.clone();
        let _gc = inner.gc_mu.lock();
        let (keys, dead) = garbage(&db);
        let file = pointer(&db, dead).file;
        let last = (dead..keys)
            .take_while(|&i| pointer(&db, i).file == file)
            .last()
            .unwrap();
        damage(&db, last);
        assert_eq!(gc_vlog_locked(&inner).unwrap(), None);
    }

    #[test]
    fn a_kept_file_blocks_no_other_before_or_after_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let (kept, keys, dead) = {
            let db = crate::Db::open(dir.path(), opts()).unwrap();
            let inner = db.inner.clone();
            let _gc = inner.gc_mu.lock();
            let (keys, dead) = garbage(&db);
            db.flush().unwrap();
            let kept = damage(&db, dead + 1);
            assert_eq!(gc_vlog_locked(&inner).unwrap(), None);
            (kept, keys, dead)
        };
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let inner = db.inner.clone();
        let _gc = inner.gc_mu.lock();
        let in_the_second = (dead..keys)
            .find(|&i| pointer(&db, i).file != kept)
            .unwrap();
        let second = pointer(&db, in_the_second).file;
        written(&db, in_the_second..in_the_second + dead, &[9u8; 1500]);
        inner.gc_sampled_at.lock().clear();
        assert_eq!(gc_vlog_locked(&inner).unwrap(), Some(second));
        assert_eq!(db.stats().vlog_unreadable, 1);
        every_value_is(&db, dead + 2..in_the_second, 7);
    }

    fn holds_every_value() -> Options {
        Options {
            vlog_file_size: 4 * GC_SAMPLE_MIN_FILE,
            ..opts()
        }
    }

    fn reopened_after_a_crash_tore_a_file(
        image: &std::path::Path,
        opts: Options,
    ) -> (crate::Db, u64, usize) {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let keys = 2 * GC_SAMPLE_MIN_FILE as usize / 1500;
        let torn = {
            let db = crate::Db::open(dir.path(), opts.clone()).unwrap();
            written(&db, 0..keys, &[7u8; 1500]);
            let inner = db.inner.clone();
            let _gc = inner.gc_mu.lock();
            crash_image(&inner, image);
            let torn = pointer(&db, 0).file;
            let path = inner.paths.vlog(torn);
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(image.join(path.file_name().unwrap()))
                .unwrap();
            let record = vlog::encode_record(key(keys).as_bytes(), &[7u8; 1500]);
            file.write_all(&record[..700]).unwrap();
            torn
        };
        (crate::Db::open(image, opts).unwrap(), torn, keys)
    }

    #[test]
    fn a_file_whose_last_record_a_crash_cut_short_is_collected() {
        let image = tempfile::tempdir().unwrap();
        let (db, torn, keys) =
            reopened_after_a_crash_tore_a_file(image.path(), holds_every_value());
        let inner = db.inner.clone();
        let _gc = inner.gc_mu.lock();
        written(&db, 0..keys / 2, &[9u8; 1500]);
        inner.gc_sampled_at.lock().clear();
        assert_eq!(gc_vlog_locked(&inner).unwrap(), Some(torn));
        assert_eq!(db.stats().vlog_unreadable, 0);
        every_value_is(&db, 0..keys / 2, 9);
        every_value_is(&db, keys / 2..keys, 7);
    }

    #[test]
    fn a_kept_file_is_collected_once_no_table_points_into_its_unread_part() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let inner = db.inner.clone();
        let _gc = inner.gc_mu.lock();
        let (keys, dead) = garbage(&db);
        db.flush().unwrap();
        let kept = damage(&db, dead + 1);
        assert_eq!(gc_vlog_locked(&inner).unwrap(), None);
        written(&db, dead..keys, &[8u8; 1500]);
        db.flush().unwrap();
        assert_eq!(db.stats().vlog_unreadable, 1);
        db.compact_all().unwrap();
        let collected: Vec<u64> = std::iter::from_fn(|| gc_vlog_locked(&inner).unwrap()).collect();
        assert!(collected.contains(&kept), "{collected:?}");
        assert_eq!(db.stats().vlog_unreadable, 0);
        every_value_is(&db, 0..dead, 9);
        every_value_is(&db, dead..keys, 8);
    }
}

#[cfg(test)]
mod shape_tests {
    use super::*;
    use crate::config::{Options, SyncMode};

    fn tiny_opts() -> Options {
        Options {
            sync: SyncMode::Never,
            memtable_size: 32 << 10,
            l0_compaction_trigger: 2,
            tier_width: 2,
            max_levels: 2,
            compaction_slice_bytes: 1,
            value_threshold: 4096,
            ..Options::default()
        }
    }

    fn flush_run(db: &crate::Db, prefix: &str, count: u32) {
        for i in 0..count {
            db.put(format!("{prefix}/{i:06}"), vec![i as u8; 32])
                .unwrap();
        }
        db.flush().unwrap();
    }

    #[test]
    fn l0_takes_its_turn_between_two_slices_of_a_deep_job() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = tiny_opts();
        opts.max_levels = 3;
        opts.memtable_size = 16 << 20;
        opts.l0_stall_trigger = 2;
        opts.compaction_slice_bytes = 1;
        let reopen_opts = opts.clone();
        let db = Arc::new(crate::Db::open(dir.path(), opts).unwrap());
        let inner = db.inner.clone();
        let hold = inner.compaction_mu.lock();

        // Build two L1 runs, then begin (but do not finish) their L1->L2 job.
        for generation in 0..2 {
            flush_run(&db, &format!("old/{generation}/a"), 200);
            flush_run(&db, &format!("old/{generation}/b"), 200);
            run_job(&inner, due_at(&inner, 0).expect("L0 tier job")).unwrap();
        }
        let mut scheduler = Scheduler::new(false);
        assert!(scheduler.step(&inner).unwrap());
        assert_eq!(scheduler.level_of_the_last_turn, Some(1));

        // Fill L0 to the write-stall threshold between two slices of the deep job.
        flush_run(&db, "new/a", 40);
        flush_run(&db, "new/b", 40);
        assert_eq!(inner.state.read().version.levels[0].len(), 2);

        let (sent, received) = std::sync::mpsc::channel();
        let writer_db = db.clone();
        let writer = std::thread::spawn(move || {
            sent.send(writer_db.put("writer/after-stall", "ok"))
                .unwrap();
        });
        assert!(received
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err());

        assert!(scheduler.step(&inner).unwrap());
        assert_eq!(scheduler.level_of_the_last_turn, Some(0));
        assert!(scheduler.step(&inner).unwrap());
        assert_eq!(scheduler.level_of_the_last_turn, Some(1));
        for _ in 0..10_000 {
            if inner.state.read().version.levels[0].is_empty() {
                break;
            }
            assert!(scheduler.step(&inner).unwrap());
        }
        received
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("writer stayed stalled behind the deep job")
            .unwrap();
        writer.join().unwrap();

        while scheduler.step(&inner).unwrap() {}
        assert_eq!(
            db.get(b"old/1/b/000199").unwrap().as_deref(),
            Some(&[199; 32][..])
        );
        assert_eq!(
            db.get(b"writer/after-stall").unwrap().as_deref(),
            Some(&b"ok"[..])
        );

        drop(hold);
        drop(inner);
        drop(db);
        let db = crate::Db::open(dir.path(), reopen_opts).unwrap();
        assert_eq!(
            db.get(b"writer/after-stall").unwrap().as_deref(),
            Some(&b"ok"[..])
        );
    }

    #[test]
    fn l0_takes_its_turn_between_two_slices_of_a_bottom_splice_without_losing_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = tiny_opts();
        opts.max_levels = 2;
        opts.memtable_size = 16 << 20;
        opts.l0_stall_trigger = 2;
        opts.compaction_slice_bytes = 1;
        let reopen_opts = opts.clone();
        let db = Arc::new(crate::Db::open(dir.path(), opts).unwrap());
        let inner = db.inner.clone();
        let hold = inner.compaction_mu.lock();

        db.put("victim", "alive").unwrap();
        flush_run(&db, "base/a", 200);
        flush_run(&db, "base/b", 200);
        run_job(&inner, due_at(&inner, 0).expect("base L0 tier job")).unwrap();

        db.delete("victim").unwrap();
        flush_run(&db, "upper/a", 200);
        flush_run(&db, "upper/b", 200);
        run_job(&inner, due_at(&inner, 0).expect("upper L0 tier job")).unwrap();

        let mut scheduler = Scheduler::new(false);
        assert!(scheduler.step(&inner).unwrap());
        assert_eq!(scheduler.running[0].job.kind(), "bottom-splice");

        flush_run(&db, "newer/a", 40);
        flush_run(&db, "newer/b", 40);
        let (sent, received) = std::sync::mpsc::channel();
        let writer_db = db.clone();
        let writer = std::thread::spawn(move || {
            sent.send(writer_db.put("writer/through-bottom", "ok"))
                .unwrap();
        });
        assert!(received
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err());

        assert!(scheduler.step(&inner).unwrap());
        assert_eq!(scheduler.level_of_the_last_turn, Some(0));
        for _ in 0..10_000 {
            if inner.state.read().version.levels[0].is_empty() {
                break;
            }
            assert!(scheduler.step(&inner).unwrap());
        }
        received
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("writer stayed stalled behind the bottom splice")
            .unwrap();
        writer.join().unwrap();
        while scheduler.step(&inner).unwrap() {}

        assert_eq!(db.get(b"victim").unwrap(), None);
        assert_eq!(
            db.get(b"newer/a/000000").unwrap().as_deref(),
            Some(&[0; 32][..])
        );
        assert_eq!(
            db.get(b"writer/through-bottom").unwrap().as_deref(),
            Some(&b"ok"[..])
        );

        drop(hold);
        db.compact_all().unwrap();
        drop(inner);
        drop(db);
        let db = crate::Db::open(dir.path(), reopen_opts).unwrap();
        assert_eq!(db.get(b"victim").unwrap(), None);
        assert_eq!(
            db.get(b"writer/through-bottom").unwrap().as_deref(),
            Some(&b"ok"[..])
        );
    }

    #[test]
    fn deepening_moves_existing_tables_by_identity() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = tiny_opts();
        opts.max_levels = 1;
        opts.memtable_size = 16 << 20;
        let db = crate::Db::open(dir.path(), opts).unwrap();
        let inner = db.inner.clone();
        let _hold = inner.compaction_mu.lock();

        flush_run(&db, "first", 40);
        flush_run(&db, "second", 40);
        let before: Vec<u64> = inner.state.read().version.levels[0]
            .iter()
            .flat_map(|run| run.tables.iter().map(|table| table.id))
            .collect();
        let mut scheduler = Scheduler::new(false);
        assert!(scheduler.step(&inner).unwrap());
        assert!(scheduler.running.is_empty(), "a one-level tree must deepen");

        let state = inner.state.read();
        assert!(state.version.levels[0].is_empty());
        let after: Vec<u64> = state.version.levels[1]
            .iter()
            .flat_map(|run| run.tables.iter().map(|table| table.id))
            .collect();
        assert_eq!(after, before, "deepening rewrote an existing table");
    }

    /// Regression (review finding): a 3+-run bottom must read the NEWEST
    /// value after splicing. The broken version merged the FRONT run into
    /// the base, leaving middle runs positioned "newer" than newer data.
    #[test]
    fn three_run_bottom_reads_newest_after_splices() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = tiny_opts();
        opts.max_levels = 1; // L0 IS the bottom: flushes build bottom runs
        let db = crate::Db::open(dir.path(), opts).unwrap();

        // build bottom = [r3(k=v3), r2(k=v2), r1(k=v1)] with the background
        // compactor held off so all three runs coexist
        {
            let _hold = db.inner.compaction_mu.lock();
            for v in ["v1", "v2", "v3"] {
                db.put("k", v).unwrap();
                db.put(format!("pad/{v}"), v).unwrap();
                db.flush().unwrap();
            }
            assert!(
                db.inner.state.read().version.levels[0].len() >= 3,
                "need a 3-run bottom"
            );
        }
        // splice to quiet
        for _ in 0..50 {
            if !maintenance_pass(&db.inner).unwrap() {
                break;
            }
        }
        assert_eq!(
            db.get(b"k").unwrap().as_deref(),
            Some(b"v3".as_ref()),
            "newest value must win after incremental bottom merges"
        );
    }

    /// Regression (review finding): a tombstone in a newer bottom run must
    /// NOT be dropped while a stranded middle run still holds an older Put
    /// — the broken version resurrected deleted keys permanently.
    #[test]
    fn tombstone_survives_multi_run_bottom_splices() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = tiny_opts();
        opts.max_levels = 1;
        let db = crate::Db::open(dir.path(), opts).unwrap();

        {
            let _hold = db.inner.compaction_mu.lock();
            db.put("k", "v1").unwrap();
            db.put("keep/1", "x").unwrap();
            db.flush().unwrap();
            db.put("k", "v2").unwrap();
            db.put("keep/2", "x").unwrap();
            db.flush().unwrap();
            db.delete("k").unwrap();
            db.put("keep/3", "x").unwrap();
            db.flush().unwrap();
            assert!(db.inner.state.read().version.levels[0].len() >= 3);
        }
        for _ in 0..50 {
            if !maintenance_pass(&db.inner).unwrap() {
                break;
            }
        }
        assert_eq!(
            db.get(b"k").unwrap(),
            None,
            "deleted key resurrected through bottom splices"
        );
        for i in 1..=3 {
            assert!(db.get(format!("keep/{i}").as_bytes()).unwrap().is_some());
        }
        // and it stays dead across recovery
        drop(db);
        let mut opts = tiny_opts();
        opts.max_levels = 1;
        let db = crate::Db::open(dir.path(), opts).unwrap();
        assert_eq!(db.get(b"k").unwrap(), None, "resurrected after reopen");
    }

    /// A newer bottom run disjoint from most of the base must splice: base
    /// tables outside the overlap survive by identity (no rewrite).
    #[test]
    fn bottom_merge_keeps_untouched_base_tables() {
        let dir = tempfile::tempdir().unwrap();
        let mut opts = tiny_opts();
        opts.max_levels = 2;
        opts.target_file_size = 16 << 10; // many small fragments in the base
        let db = crate::Db::open(dir.path(), opts).unwrap();

        // phase 1: a wide base at the bottom
        let val = vec![3u8; 500];
        for i in 0..1500u32 {
            db.put(format!("a/{i:06}"), val.clone()).unwrap();
        }
        db.flush().unwrap();
        db.compact_all().unwrap();
        let base_ids: Vec<u64> = {
            let s = db.inner.state.read();
            let last = s.version.levels.len() - 1;
            let base = s.version.levels[last].last().unwrap();
            assert!(base.tables.len() > 3, "need several base fragments");
            base.tables.iter().map(|t| t.id).collect()
        };

        // phase 2: a narrow update touching only the very start of the
        // keyspace, pushed down to the bottom by the tiered merges
        for i in 0..40u32 {
            db.put(format!("a/{i:06}"), vec![9u8; 500]).unwrap();
        }
        db.flush().unwrap();
        for _ in 0..200 {
            if !maintenance_pass(&db.inner).unwrap() {
                break;
            }
        }

        let survived: usize = {
            let s = db.inner.state.read();
            let last = s.version.levels.len() - 1;
            let bottom_ids: Vec<u64> = s.version.levels[last]
                .iter()
                .flat_map(|r| r.tables.iter().map(|t| t.id))
                .collect();
            base_ids.iter().filter(|id| bottom_ids.contains(id)).count()
        };
        assert!(
            survived > 0,
            "an incremental bottom merge must keep base tables outside the \
             overlap by identity (all {} were rewritten)",
            base_ids.len()
        );

        // and the data is right: updated head, untouched tail
        assert_eq!(
            db.get(b"a/000000").unwrap().as_deref(),
            Some(&vec![9u8; 500][..])
        );
        assert_eq!(
            db.get(b"a/001400").unwrap().as_deref(),
            Some(&vec![3u8; 500][..])
        );
    }

    #[test]
    fn bottom_splice_must_not_resurrect_deleted_keys() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), tiny_opts()).unwrap();
        let inner = db.inner.clone();

        // Block the background maintenance thread; we drive jobs manually.
        let guard = inner.compaction_mu.lock();

        let bottom_len = |inner: &Arc<DbInner>| -> usize {
            let s = inner.state.read();
            let last = s.version.levels.len() - 1;
            s.version.levels[last].len()
        };

        for key in ["a", "k", "z"] {
            db.put(key, vec![0u8; 16]).unwrap();
        }
        db.flush().unwrap();
        db.put("zz", vec![0u8; 16]).unwrap();
        db.flush().unwrap();
        let job = due_at(&inner, 0).expect("tier L0->bottom (B)");
        run_job(&inner, job).unwrap();
        assert_eq!(bottom_len(&inner), 1, "bottom = [B]");

        db.put("k", b"resurrected".to_vec()).unwrap();
        db.flush().unwrap();
        db.put("zz", vec![1u8; 16]).unwrap();
        db.flush().unwrap();
        let job = due_at(&inner, 0).expect("tier L0->bottom (M)");
        run_job(&inner, job).unwrap();
        assert_eq!(bottom_len(&inner), 2, "bottom = [M, B]");

        db.delete("k").unwrap();
        db.flush().unwrap();
        db.put("zz", vec![2u8; 16]).unwrap();
        db.flush().unwrap();
        let job = due_at(&inner, 0).expect("tier L0->bottom (F)");
        run_job(&inner, job).unwrap();
        assert_eq!(bottom_len(&inner), 3, "bottom = [F(del k), M(put k), B]");
        assert_eq!(db.get(b"k").unwrap(), None, "delete visible pre-splice");

        let job = due_at(&inner, 1).expect("bottom splice");
        assert_eq!(job.kind(), "bottom-splice");
        let step = Step::next(&inner, &job).unwrap().unwrap();
        assert!(step.older.is_empty(), "splice job carries no older runs");
        run_job(&inner, job).unwrap();

        let after_splice = db.get(b"k").unwrap();
        drop(guard);

        // Permanence: full compaction, then reopen.
        db.compact_all().unwrap();
        let after_full = db.get(b"k").unwrap();
        // the DbInner clone owns the process lock file — release it too
        drop(inner);
        drop(db);
        let db = crate::Db::open(dir.path(), tiny_opts()).unwrap();
        let after_reopen = db.get(b"k").unwrap();

        assert!(
            after_splice.is_none() && after_full.is_none() && after_reopen.is_none(),
            "deleted key resurrected: after_splice={:?} after_full_compaction={:?} after_reopen={:?}",
            after_splice.as_deref().map(String::from_utf8_lossy),
            after_full.as_deref().map(String::from_utf8_lossy),
            after_reopen.as_deref().map(String::from_utf8_lossy),
        );
    }
}

#[cfg(test)]
mod step_tests {
    use std::collections::{BTreeMap, HashSet};
    use std::path::Path;

    use super::*;
    use crate::config::{Options, SyncMode};

    const FILE: u64 = 16 << 10;
    const ROOM_FOR_ONE_STEP: u64 = 5 * FILE;
    const A_TRIGGER_THREAD_READS_THE_STORE_TOO: bool = false;

    type Contents = BTreeMap<Vec<u8>, Vec<u8>>;
    type Replace = fn(&crate::Db, u32);

    fn opts() -> Options {
        Options {
            sync: SyncMode::Never,
            wasm_enabled: A_TRIGGER_THREAD_READS_THE_STORE_TOO,
            memtable_size: 64 << 20,
            block_size: 1 << 10,
            l0_compaction_trigger: 2,
            tier_width: 2,
            max_levels: 2,
            target_file_size: FILE,
            compaction_slice_bytes: 4 << 10,
            ..Options::default()
        }
    }

    fn key(i: u32) -> Vec<u8> {
        format!("key/{i:08}").into_bytes()
    }

    fn table_bytes(dir: &Path) -> u64 {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap())
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tbl"))
            .map(|entry| entry.metadata().unwrap().len())
            .sum()
    }

    fn flush_every(db: &crate::Db, keys: u32, from: u32, every: usize, value: u8) {
        for i in (from..keys).step_by(every) {
            db.put(key(i), vec![value; 100]).unwrap();
        }
        db.flush().unwrap();
    }

    fn contents(db: &crate::Db) -> Contents {
        let entries = db.iter(None, None, false).unwrap();
        entries.map(|entry| entry.unwrap()).collect()
    }

    fn installs(db: &crate::Db) -> u64 {
        db.inner.manifest.lock().gen
    }

    fn most_a_job_grew_the_store(db: &crate::Db, dir: &Path) -> u64 {
        let mut scheduler = Scheduler::new(true);
        let mut when_the_job_began = table_bytes(dir);
        let mut most = 0;
        while scheduler.step(&db.inner).unwrap() {
            let now = table_bytes(dir);
            most = most.max(now.saturating_sub(when_the_job_began));
            if scheduler.running.is_empty() {
                when_the_job_began = now;
            }
        }
        most
    }

    #[test]
    fn a_rewrite_grows_the_store_by_one_step_however_much_the_store_holds() {
        for (keys, every) in [(4_000, 7), (4_000, 1_000), (16_000, 7), (16_000, 4_000)] {
            let dir = tempfile::tempdir().unwrap();
            let db = crate::Db::open(dir.path(), opts()).unwrap();
            let _hold = db.inner.compaction_mu.lock();

            flush_every(&db, keys, 0, 2, 1);
            flush_every(&db, keys, 1, 2, 1);
            let grown = most_a_job_grew_the_store(&db, dir.path());
            assert!(
                grown <= ROOM_FOR_ONE_STEP,
                "a tier merge of {keys} keys grew the store by {grown}"
            );
            assert!(table_bytes(dir.path()) > 5 * ROOM_FOR_ONE_STEP);

            flush_every(&db, keys, 0, every, 2);
            flush_every(&db, keys, 1, every, 3);
            let grown = most_a_job_grew_the_store(&db, dir.path());
            assert!(
                grown <= ROOM_FOR_ONE_STEP,
                "a bottom merge over {keys} keys grew the store by {grown}"
            );

            let version = db.inner.state.read().version.clone();
            assert!(version.levels[0].is_empty());
            assert_eq!(version.levels[1].len(), 1);
            let held = contents(&db);
            assert_eq!(held.len(), keys as usize);
            assert_eq!(held[&key(0)], vec![2; 100]);
            assert_eq!(held[&key(1)], vec![3; 100]);
            assert_eq!(held[&key(2)], vec![1; 100]);
        }
    }

    fn image(dir: &Path) -> tempfile::TempDir {
        let to = tempfile::tempdir().unwrap();
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_file() {
                std::fs::copy(entry.path(), to.path().join(entry.file_name())).unwrap();
            }
        }
        to
    }

    fn base_tables_ahead_of_the_upper_run(db: &crate::Db) -> Vec<u64> {
        let version = db.inner.state.read().version.clone();
        let [upper, base] = version.levels[1].as_slice() else {
            return Vec::new();
        };
        let upper_starts = upper.tables[0].table.stats().unwrap().min_ukey();
        base.tables
            .iter()
            .filter(|table| table.table.stats().unwrap().max_ukey() < upper_starts)
            .map(|table| table.id)
            .collect()
    }

    fn bottom_tables(db: &crate::Db) -> Vec<u64> {
        let version = db.inner.state.read().version.clone();
        let bottom = version.levels.last().unwrap();
        let tables = bottom.iter().flat_map(|run| run.tables.iter());
        tables.map(|table| table.id).collect()
    }

    #[test]
    fn a_stop_between_two_steps_keeps_what_the_finished_ones_merged() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let _hold = db.inner.compaction_mu.lock();
        flush_every(&db, 4_000, 0, 2, 1);
        flush_every(&db, 4_000, 1, 2, 1);
        most_a_job_grew_the_store(&db, dir.path());

        flush_every(&db, 4_000, 0, 7, 2);
        for i in (0..4_000).step_by(11) {
            db.delete(key(i)).unwrap();
        }
        db.flush().unwrap();
        let written = contents(&db);

        let mut scheduler = Scheduler::new(true);
        let mut seen = installs(&db);
        let mut stops_that_kept_a_table = 0;
        while scheduler.step(&db.inner).unwrap() {
            if installs(&db) == seen {
                continue;
            }
            seen = installs(&db);
            let kept = base_tables_ahead_of_the_upper_run(&db);
            let stopped = image(dir.path());
            let reopened = crate::Db::open(stopped.path(), opts()).unwrap();
            assert_eq!(contents(&reopened), written);
            reopened.compact_all().unwrap();
            assert_eq!(contents(&reopened), written);
            let bottom = bottom_tables(&reopened);
            assert!(kept.iter().all(|id| bottom.contains(id)));
            stops_that_kept_a_table += usize::from(!kept.is_empty());
        }
        assert!(
            stops_that_kept_a_table > 3,
            "{stops_that_kept_a_table} stops kept part of the bottom merge"
        );
    }

    fn with_a_base_of(keys: u32, dir: &Path) -> crate::Db {
        let db = crate::Db::open(dir, opts()).unwrap();
        flush_every(&db, keys, 0, 2, 1);
        flush_every(&db, keys, 1, 2, 1);
        db.compact_all().unwrap();
        db
    }

    fn runs_of_each_level(db: &crate::Db) -> Vec<usize> {
        let version = db.inner.state.read().version.clone();
        version.levels.iter().map(Vec::len).collect()
    }

    fn sizes_of_the_tables(db: &crate::Db) -> BTreeMap<u64, u64> {
        let version = db.inner.state.read().version.clone();
        let tables = version.levels.iter().flatten().flat_map(|run| &run.tables);
        tables.map(|table| (table.id, table.size)).collect()
    }

    #[test]
    fn what_merging_writes_follows_what_comes_in_and_not_what_the_store_holds() {
        for keys in [4_000, 32_000] {
            let dir = tempfile::tempdir().unwrap();
            let db = with_a_base_of(keys, dir.path());
            let _hold = db.inner.compaction_mu.lock();
            let mut seen = sizes_of_the_tables(&db);
            let mut new_tables = || -> u64 {
                let now = sizes_of_the_tables(&db);
                let new = now.iter().filter(|(id, _)| !seen.contains_key(*id));
                let bytes = new.map(|(_, size)| size).sum();
                seen.extend(now);
                bytes
            };
            let (mut came_in, mut written) = (0, 0);
            for flush in 0..32 {
                flush_every(&db, keys, flush, keys as usize / 80, 2);
                came_in += new_tables();
                let mut scheduler = Scheduler::new(false);
                while scheduler.step(&db.inner).unwrap() {
                    written += new_tables();
                }
            }
            let once_a_level = runs_of_each_level(&db).len() as u64;
            let of_the_base = db.inner.opts.tier_width as u64;
            let written_back_past_the_cuts = came_in * (once_a_level + of_the_base) / 2;
            let most = came_in * (once_a_level + of_the_base) + written_back_past_the_cuts;
            assert!(
                written <= most,
                "over {keys} keys, {came_in} bytes came in and merging wrote {written}"
            );
        }
    }

    #[test]
    fn a_full_tier_too_light_for_its_base_merges_first_and_the_base_keeps_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_a_base_of(4_000, dir.path());
        let hold = db.inner.compaction_mu.lock();
        let base = bottom_tables(&db);
        assert_eq!(runs_of_each_level(&db), [0, 1]);

        let flush_two = |values: [u8; 2]| {
            for value in values {
                flush_every(&db, 4_000, value.into(), 1_000, value);
            }
            let mut scheduler = Scheduler::new(false);
            while scheduler.step(&db.inner).unwrap() {}
        };
        flush_two([2, 3]);
        assert_eq!(runs_of_each_level(&db), [0, 2], "one run waits above");
        flush_two([4, 5]);
        assert_eq!(runs_of_each_level(&db), [0, 0, 2], "the two are one run");
        assert!(bottom_tables(&db).ends_with(&base));

        let written = contents(&db);
        assert_eq!(written.len(), 4_000);
        for value in 2..=5u8 {
            assert_eq!(written[&key(value.into())], vec![value; 100]);
        }
        drop(hold);
        drop(db);
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        assert_eq!(runs_of_each_level(&db), [0, 0, 2]);
        assert_eq!(contents(&db), written);
        db.compact_all().unwrap();
        assert_eq!(runs_of_each_level(&db), [0, 0, 1]);
        assert_eq!(contents(&db), written);
    }

    fn held_by_the_store(db: &crate::Db) -> Held {
        let version = db.inner.state.read().version.clone();
        let runs = version.levels.iter().flatten();
        Held::by(runs.flat_map(|run| &run.tables)).unwrap()
    }

    #[test]
    fn rows_deleted_or_made_small_leave_the_base_however_light_what_replaces_them() {
        let delete = |db: &crate::Db, i: u32| db.delete(key(i)).unwrap();
        let make_small = |db: &crate::Db, i: u32| db.put(key(i), vec![1]).unwrap();
        let ways: [(Replace, u64); 2] = [(delete, 0), (make_small, 4_000)];
        for (replace, rows_left) in ways {
            let dir = tempfile::tempdir().unwrap();
            let db = with_a_base_of(4_000, dir.path());
            let _hold = db.inner.compaction_mu.lock();
            let base = held_by_the_store(&db);
            for half in 0..2 {
                (half..4_000).step_by(2).for_each(|i| replace(&db, i));
                db.flush().unwrap();
            }
            let came_in = held_by_the_store(&db).bytes - base.bytes;
            let is_light = came_in * db.inner.opts.tier_width as u64 <= base.bytes / 2;
            assert!(is_light, "{came_in} bytes over {}", base.bytes);

            let mut scheduler = Scheduler::new(false);
            while scheduler.step(&db.inner).unwrap() {}
            assert_eq!(held_by_the_store(&db).rows, rows_left);
            assert_eq!(contents(&db).len() as u64, rows_left);
        }
    }

    #[test]
    fn what_a_stop_left_of_a_bottom_merge_is_still_due() {
        let dir = tempfile::tempdir().unwrap();
        let db = with_a_base_of(4_000, dir.path());
        let _hold = db.inner.compaction_mu.lock();
        flush_every(&db, 4_000, 0, 3, 2);
        flush_every(&db, 4_000, 1, 3, 3);
        run_job(&db.inner, due_at(&db.inner, 0).unwrap()).unwrap();

        let mut merge = RunningJob::new(&db.inner, due_at(&db.inner, 1).unwrap()).unwrap();
        let mut stops = 0;
        while !merge.run_slice(&db.inner).unwrap() {
            let version = db.inner.state.read().version.clone();
            let [above, base] = version.levels[1].as_slice() else {
                panic!("the run above goes away with the merge's last step");
            };
            let more_than_one_step_is_left = above.tables.len() > 2 * db.inner.opts.tier_width;
            if more_than_one_step_is_left {
                let due = due_at(&db.inner, 1).expect("the rest of the merge");
                assert_eq!((due.sources, due.into), (vec![above.id], base.id));
                stops += 1;
            }
        }
        assert!(stops > 0);
    }

    fn work_of_the_next_rewrite(db: &crate::Db, flushes_after_a_slice: usize) -> (u32, u64, u64) {
        let version = || db.inner.state.read().version.clone();
        let tables = version()
            .levels
            .iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        let tables = tables.iter().flat_map(|run| run.tables.iter());
        let mut seen: HashSet<u64> = tables.map(|table| table.id).collect();
        let mut scheduler = Scheduler::new(false);
        scheduler.step(&db.inner).unwrap();
        let job = &scheduler.running[0].job;
        let (level, sources) = (job.level, job.sources.clone());
        let (mut slices, mut written) = (0, 0);
        loop {
            let now = version();
            let into = now.levels[1].last();
            let left = now.levels[level]
                .iter()
                .filter(|run| sources.contains(&run.id));
            let tables = left.clone().chain(into).flat_map(|run| run.tables.iter());
            for table in tables {
                if seen.insert(table.id) {
                    written += table.size;
                }
            }
            if left.count() == 0 {
                return (slices, written, into.unwrap().size());
            }
            let the_rewrite_ran = scheduler.level_of_the_last_turn == Some(level);
            if the_rewrite_ran {
                slices += 1;
                for _ in 0..flushes_after_a_slice {
                    if version().levels[0].len() < db.inner.opts.l0_stall_trigger {
                        flush_every(db, 2_000, slices, 500, 9);
                    }
                }
            }
            scheduler.step(&db.inner).unwrap();
        }
    }

    #[test]
    fn a_merge_leaves_the_block_cache_to_the_reads() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        {
            let _hold = db.inner.compaction_mu.lock();
            for value in 1..=3 {
                flush_every(&db, 2_000, 0, 1, value);
            }
        }
        let lookups_before_the_merge = db.inner.cache.hit_rate();
        db.compact_all().unwrap();
        assert_eq!(db.inner.cache.hit_rate(), lookups_before_the_merge);
        assert_eq!(db.get(&key(7)).unwrap(), Some(vec![3; 100]));
        assert_ne!(db.inner.cache.hit_rate(), lookups_before_the_merge);
    }

    #[test]
    fn a_rewrite_does_the_same_work_and_ends_however_many_writes_land_during_it() {
        let four_runs_a_merge = Options {
            l0_compaction_trigger: 4,
            tier_width: 4,
            block_size: 256,
            target_file_size: 2 << 10,
            ..opts()
        };
        for over_a_base in [false, true] {
            let work = |flushes_after_a_slice| {
                let dir = tempfile::tempdir().unwrap();
                let db = crate::Db::open(dir.path(), four_runs_a_merge.clone()).unwrap();
                let _hold = db.inner.compaction_mu.lock();
                for every in [3, 4, 5, 7] {
                    flush_every(&db, 2_000, 0, every, 1);
                }
                if over_a_base {
                    most_a_job_grew_the_store(&db, dir.path());
                    for every in [11, 13, 17, 19] {
                        flush_every(&db, 2_000, 0, every, 2);
                    }
                    let mut tier = Scheduler::new(false);
                    while db.inner.state.read().version.levels[1].len() < 2
                        || !tier.running.is_empty()
                    {
                        tier.step(&db.inner).unwrap();
                    }
                }
                work_of_the_next_rewrite(&db, flushes_after_a_slice)
            };
            let undisturbed = work(0);
            assert_eq!(work(four_runs_a_merge.l0_compaction_trigger), undisturbed);
            let (_, written, merged) = undisturbed;
            assert!(
                written * 4 <= merged * 5,
                "a rewrite to {merged} bytes wrote {written}"
            );
        }
    }

    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % sides
        }
    }

    const KEYS: u32 = 300;

    fn write_some(db: &crate::Db, dice: &mut Dice, model: &mut Contents) {
        for _ in 0..60 {
            let key = key(dice.roll(u64::from(KEYS)) as u32);
            if dice.roll(4) == 0 {
                db.delete(key.clone()).unwrap();
                model.remove(&key);
            } else {
                let value = vec![dice.roll(256) as u8; 1 + dice.roll(120) as usize];
                db.put(key.clone(), value.clone()).unwrap();
                model.insert(key, value);
            }
        }
        db.flush().unwrap();
    }

    fn answers_as_written(db: &crate::Db, model: &Contents, held: &[(crate::Snapshot, Contents)]) {
        assert_eq!(&contents(db), model);
        let backwards = db.iter(None, None, true).unwrap();
        assert_eq!(
            &backwards.map(|entry| entry.unwrap()).collect::<Contents>(),
            model
        );
        for i in 0..KEYS {
            assert_eq!(db.get(&key(i)).unwrap().as_ref(), model.get(&key(i)));
        }
        for (snapshot, then) in held {
            let entries = db.iter_at(None, None, false, snapshot).unwrap();
            assert_eq!(
                &entries.map(|entry| entry.unwrap()).collect::<Contents>(),
                then
            );
            for i in 0..KEYS {
                assert_eq!(
                    db.get_at(&key(i), snapshot).unwrap().as_ref(),
                    then.get(&key(i))
                );
            }
        }
    }

    fn filters_read(run: &Run) -> usize {
        let has_read = |table: &&Arc<TableHandle>| table.table.has_read_its_filter();
        run.tables.iter().filter(has_read).count()
    }

    fn base_filters_a_merge_reads(writes: impl Fn(&crate::Db)) -> usize {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        flush_every(&db, 4_000, 0, 1, 0);
        flush_every(&db, 4_000, 0, 1, 1);
        db.compact_all().unwrap();
        drop(db);

        let db = crate::Db::open(dir.path(), opts()).unwrap();
        let _hold = db.inner.compaction_mu.lock();
        writes(&db);
        db.flush().unwrap();
        writes(&db);
        db.flush().unwrap();
        let version = db.inner.state.read().version.clone();
        let base = version.levels.last().unwrap().last().unwrap();
        let read_before = filters_read(base);
        run_job(&db.inner, due_at(&db.inner, 0).unwrap()).unwrap();
        filters_read(base) - read_before
    }

    #[test]
    fn a_merge_asks_the_older_runs_for_a_deleted_key_and_for_no_other() {
        let puts = |db: &crate::Db| {
            for i in 0..4_000 {
                db.put(key(i), vec![2; 100]).unwrap();
            }
        };
        assert_eq!(base_filters_a_merge_reads(puts), 0);
        let puts_and_a_delete = |db: &crate::Db| {
            puts(db);
            db.delete(key(2_000)).unwrap();
        };
        assert_eq!(base_filters_a_merge_reads(puts_and_a_delete), 1);
    }

    #[test]
    fn no_level_piles_up_behind_one_that_is_always_full() {
        let options = Options {
            max_levels: 5,
            ..opts()
        };
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), options).unwrap();
        let _hold = db.inner.compaction_mu.lock();
        let mut scheduler = Scheduler::new(false);
        let runs = || -> Vec<usize> {
            let version = db.inner.state.read().version.clone();
            version.levels.iter().map(Vec::len).collect()
        };
        let merging = db.inner.opts.tier_width;
        let landed_meanwhile = db.inner.opts.tier_width;
        let being_filled = 1;
        for flush in 0..60 {
            flush_every(&db, 2_000, flush % 7, 7, flush as u8);
            while runs()[0] >= db.inner.opts.l0_compaction_trigger {
                scheduler.step(&db.inner).unwrap();
            }
            let most = runs().into_iter().max().unwrap();
            assert!(
                most <= merging + landed_meanwhile + being_filled,
                "{:?}",
                runs()
            );
        }
    }

    fn versions_kept_of_a_row_rewritten_after(take: impl Fn(&crate::Db) -> crate::Snapshot) -> u64 {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        flush_every(&db, 1, 0, 1, 0);
        let held = take(&db);
        for value in 1..=9 {
            flush_every(&db, 1, 0, 1, value);
        }
        db.compact_all().unwrap();
        assert_eq!(db.get(&key(0)).unwrap(), Some(vec![9; 100]));
        assert_eq!(db.get_at(&key(0), &held).unwrap(), Some(vec![0; 100]));
        entries(&db)
    }

    fn entries(db: &crate::Db) -> u64 {
        let version = db.inner.state.read().version.clone();
        let tables = version.levels.iter().flatten().flat_map(|run| &run.tables);
        let mut entries = 0;
        for table in tables {
            let mut of_the_table = RunIter::to_rewrite(vec![table.clone()]);
            of_the_table.seek_to_first().unwrap();
            while of_the_table.valid() {
                entries += 1;
                of_the_table.next().unwrap();
            }
        }
        entries
    }

    #[test]
    fn a_snapshot_alone_costs_a_rewritten_row_one_version_however_often_it_is_rewritten() {
        assert_eq!(
            versions_kept_of_a_row_rewritten_after(crate::Db::snapshot_alone),
            2
        );
        assert_eq!(
            versions_kept_of_a_row_rewritten_after(crate::Db::snapshot),
            10
        );
    }

    #[test]
    fn a_delete_stays_while_a_snapshot_alone_reads_what_it_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        flush_every(&db, 1, 0, 1, 1);
        let held = db.snapshot_alone();
        db.delete(key(0)).unwrap();
        db.flush().unwrap();
        db.compact_all().unwrap();
        assert_eq!(db.get(&key(0)).unwrap(), None);
        assert_eq!(db.get_at(&key(0), &held).unwrap(), Some(vec![1; 100]));
        drop(held);

        for _ in 0..2 {
            db.delete(key(0)).unwrap();
            db.flush().unwrap();
        }
        db.compact_all().unwrap();
        assert_eq!(entries(&db), 0);
    }

    #[test]
    fn only_an_onward_snapshot_keeps_the_seqnos_after_it_addressable() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Db::open(dir.path(), opts()).unwrap();
        db.put(key(0), "first").unwrap();
        let alone = db.snapshot_alone();
        let onward = db.snapshot();
        db.put(key(0), "second").unwrap();
        let second = db.seqno();
        db.put(key(0), "third").unwrap();
        assert!(db.snapshot_at(second).is_ok());
        drop(onward);
        assert!(db.snapshot_at(second).is_err());
        assert!(db.snapshot_at(alone.seqno()).is_err());
        assert!(db.snapshot_at(db.seqno()).is_ok());
    }

    #[test]
    fn reads_and_held_snapshots_answer_as_written_after_every_step() {
        let every_install = usize::MAX;
        for (seed, installs_a_round) in [(1u64, every_install), (2, every_install), (3, 4)] {
            let options = Options {
                block_size: 256,
                target_file_size: 1 << 10,
                max_levels: 3,
                compaction_slice_bytes: 1,
                value_threshold: 100,
                ..opts()
            };
            let dir = tempfile::tempdir().unwrap();
            let db = crate::Db::open(dir.path(), options.clone()).unwrap();
            let hold = db.inner.compaction_mu.lock();
            let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut model = Contents::new();
            let mut held = Vec::new();
            let mut scheduler = Scheduler::new(false);
            let mut most_jobs_at_once = 0;
            for round in 0..14 {
                write_some(&db, &mut dice, &mut model);
                if round % 5 == 0 {
                    held.push((db.snapshot(), model.clone()));
                }
                if round % 2 == 1 {
                    held.push((db.snapshot_alone(), model.clone()));
                }
                if round % 7 == 6 {
                    held.remove(0);
                }
                let mut seen = installs(&db);
                let mut writes_between_steps = 1;
                let mut installs_left = installs_a_round;
                let l0_runs = || db.inner.state.read().version.levels[0].len();
                while installs_left > 0 || l0_runs() + 2 >= options.l0_stall_trigger {
                    if !scheduler.step(&db.inner).unwrap() {
                        break;
                    }
                    most_jobs_at_once = most_jobs_at_once.max(scheduler.running.len());
                    if installs(&db) == seen {
                        continue;
                    }
                    installs_left = installs_left.saturating_sub(1);
                    let a_write_lands_here = writes_between_steps > 0 && dice.roll(4) == 0;
                    if a_write_lands_here {
                        writes_between_steps -= 1;
                        write_some(&db, &mut dice, &mut model);
                    }
                    answers_as_written(&db, &model, &held);
                    seen = installs(&db);
                }
            }
            let every_level_merged_at_once = most_jobs_at_once >= options.max_levels;
            assert!(installs_a_round == every_install || every_level_merged_at_once);
            held.clear();
            drop(scheduler);
            drop(hold);
            drop(db);
            let db = crate::Db::open(dir.path(), options).unwrap();
            db.compact_all().unwrap();
            answers_as_written(&db, &model, &held);
        }
    }
}
