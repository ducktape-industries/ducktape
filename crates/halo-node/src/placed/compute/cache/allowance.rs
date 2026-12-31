//! How much of the disk a computer's owner lends to the caches of its halo. They share it, so it is
//! held here for all of them: whichever cache settles, the line that gives way is the next in turn of
//! every cache's, and one pass at a time reads what they keep and empties what is too much.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{
    Line, Lines, Weighed, all_removed, before_given_way, given_way, in_turn, poisoned, summed,
    weighed,
};

#[derive(Clone)]
struct Sharing {
    root: PathBuf,
    lines: Arc<Lines>,
}

/// The disk a cache lies on, which may be another than its halo's: which one it is, and the bytes taken there.
pub(super) struct Under {
    pub(super) disk: u64,
    pub(super) taken: u64,
}

#[derive(Default)]
pub struct Allowance {
    disk: Mutex<Option<u64>>,
    caches: Mutex<Vec<Sharing>>,
    /// Counts the leases of all of them, so that the stalest line is one across them.
    leased: AtomicU64,
    emptying: Mutex<()>,
}

impl Allowance {
    fn disk(&self) -> MutexGuard<'_, Option<u64>> {
        self.disk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is(&self, disk: Option<u64>) {
        *self.disk() = disk;
    }

    pub(super) fn joined(
        &self,
        root: &Path,
        lines: &Arc<Lines>,
        leased_before: u64,
    ) -> Result<(), String> {
        self.leased.fetch_max(leased_before, Ordering::Relaxed);
        self.caches.lock().map_err(poisoned)?.push(Sharing {
            root: root.to_owned(),
            lines: lines.clone(),
        });
        Ok(())
    }

    pub(super) fn leased_so_far(&self) -> u64 {
        self.leased.load(Ordering::Relaxed)
    }

    pub(super) fn leased(&self) -> u64 {
        self.leased.fetch_add(1, Ordering::Relaxed)
    }

    fn caches(&self) -> Result<Vec<Sharing>, String> {
        Ok(self.caches.lock().map_err(poisoned)?.clone())
    }

    fn summed(&self, bytes: fn(&Line) -> u64) -> Result<u64, String> {
        let caches = self.caches()?;
        (caches.iter())
            .map(|cache| summed(&cache.lines, bytes))
            .sum()
    }

    /// The bytes their lines keep, as their files say, and of no disk more than is taken there. None before
    /// there is a cache.
    pub fn kept(&self) -> Result<Option<u64>, String> {
        self.kept_on(super::under)
    }

    pub(super) fn kept_on(
        &self,
        under: impl Fn(&Path) -> Result<Under, String>,
    ) -> Result<Option<u64>, String> {
        let mut disks: BTreeMap<u64, (u64, u64)> = BTreeMap::new();
        for cache in self.caches()? {
            let Under { disk, taken } = under(&cache.root)?;
            let (kept, _) = disks.entry(disk).or_insert((0, taken));
            *kept += summed(&cache.lines, Line::kept_bytes)?;
        }
        let each = disks.values().map(|(kept, taken)| kept.min(taken));
        Ok((!disks.is_empty()).then(|| each.sum()))
    }

    /// What the runs going on leave of it, none where the owner set no limit.
    pub(super) fn room(&self) -> Result<Option<u64>, String> {
        let Some(disk) = *self.disk() else {
            return Ok(None);
        };
        let held = self.summed(Line::held_bytes)?;
        Ok(Some(disk.saturating_sub(held)))
    }

    fn is_passed(&self) -> Result<bool, String> {
        let Some(disk) = *self.disk() else {
            return Ok(false);
        };
        Ok(self.summed(Line::kept_bytes)? > disk)
    }

    /// Empties lines until all caches together keep no more than the owner lends, and answers how many.
    pub fn settle(&self) -> Result<usize, String> {
        let _one_at_a_time = self.emptying.lock().map_err(poisoned)?;
        let mut to_remove = Vec::new();
        let emptied = self.emptied(&mut to_remove);
        all_removed(&to_remove)?;
        emptied
    }

    fn emptied(&self, to_remove: &mut Vec<PathBuf>) -> Result<usize, String> {
        let mut lines: Vec<Weighed> = Vec::new();
        for cache in self.caches()? {
            lines.extend(weighed(&cache.lines)?);
        }
        let lines = in_turn(lines);
        for Weighed { line, .. } in &lines {
            if !self.is_passed()? {
                break;
            }
            to_remove.extend(before_given_way(line)?);
        }
        let mut lines_emptied = 0;
        for Weighed { line, .. } in lines {
            if !self.is_passed()? {
                break;
            }
            lines_emptied += usize::from(given_way(&line, to_remove)?.is_some());
        }
        Ok(lines_emptied)
    }
}
