//! How much of the disk a computer's owner lends to the caches of its halo. They share it, so it is
//! held here for all of them: whichever cache settles, the line that gives way is the next in turn of
//! every cache's, and one pass at a time reads what they keep and empties what is too much.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{Line, Lines, Weighed, all_removed, given_way, in_turn, layered, poisoned, weighed};

#[derive(Default)]
pub struct Allowance {
    disk: Mutex<Option<u64>>,
    caches: Mutex<Vec<Arc<Lines>>>,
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

    pub(super) fn joined(&self, lines: &Arc<Lines>, leased_before: u64) -> Result<(), String> {
        self.leased.fetch_max(leased_before, Ordering::Relaxed);
        self.caches.lock().map_err(poisoned)?.push(lines.clone());
        Ok(())
    }

    pub(super) fn leased_so_far(&self) -> u64 {
        self.leased.load(Ordering::Relaxed)
    }

    pub(super) fn leased(&self) -> u64 {
        self.leased.fetch_add(1, Ordering::Relaxed)
    }

    fn caches(&self) -> Result<Vec<Arc<Lines>>, String> {
        Ok(self.caches.lock().map_err(poisoned)?.clone())
    }

    fn layered(&self, counts: fn(&Line) -> bool) -> Result<u64, String> {
        let caches = self.caches()?;
        caches.iter().map(|lines| layered(lines, counts)).sum()
    }

    /// The bytes their lines keep on a disk with so much `taken`, none before there is a cache.
    pub fn kept(&self, taken: u64) -> Result<Option<u64>, String> {
        match self.caches()?.is_empty() {
            true => Ok(None),
            false => self.layered(|_| true).map(|kept| Some(kept.min(taken))),
        }
    }

    /// What the runs going on leave of it, none where the owner set no limit.
    pub(super) fn room(&self) -> Result<Option<u64>, String> {
        let Some(disk) = *self.disk() else {
            return Ok(None);
        };
        let held = self.layered(|line| line.leases > 0)?;
        Ok(Some(disk.saturating_sub(held)))
    }

    fn is_passed(&self) -> Result<bool, String> {
        let Some(disk) = *self.disk() else {
            return Ok(false);
        };
        Ok(self.layered(|_| true)? > disk)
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
            lines.extend(weighed(&cache)?);
        }
        let mut lines_emptied = 0;
        for Weighed { line, .. } in in_turn(lines) {
            if !self.is_passed()? {
                break;
            }
            lines_emptied += usize::from(given_way(&line, to_remove)?.is_some());
        }
        Ok(lines_emptied)
    }
}
