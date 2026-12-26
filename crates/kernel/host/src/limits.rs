//! What a frame and a block may spend, where the network has limits. A run opens on an allowance, a
//! frame's whole fuel whatever ran before it; what it burns comes off the block's meter, and a step
//! of the block that finds the meter empty leaves the pieces it has not begun to a later block.
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub use abi::kernel::validators::Limits;
use state::View;

use crate::namespace::{self, NETWORK};
use crate::{Result, corrupt};

const STEPS: u64 = 5;

pub(crate) fn recorded(view: &View<'_>) -> Result<Option<Limits>> {
    match view.get(NETWORK, namespace::BOUNDS)? {
        Some(row) => abi::decode(&row).map_err(corrupt),
        None => Ok(None),
    }
}

struct Open {
    share: u64,
    left: u64,
    begun: bool,
}

/// What the open block has left. Each of its steps adds an equal share to what the one before left
/// over, so no step can spend what another needs. Closed, as on a network without limits, it lets
/// everything run.
#[derive(Default)]
pub(crate) struct Meter(Mutex<Option<Open>>);

impl Meter {
    fn open(&self) -> MutexGuard<'_, Option<Open>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn open_block(&self, limits: Option<Limits>) {
        *self.open() = limits.map(|limits| Open {
            share: limits.block_fuel / STEPS,
            left: 0,
            begun: false,
        });
    }

    pub(crate) fn open_step(&self) {
        if let Some(open) = self.open().as_mut() {
            open.left = open.left.saturating_add(open.share);
            open.begun = false;
        }
    }

    pub(crate) fn room(&self) -> bool {
        let mut open = self.open();
        let Some(open) = open.as_mut() else {
            return true;
        };
        let first = !std::mem::replace(&mut open.begun, true);
        first || open.left > 0
    }

    pub(crate) fn spend(&self, fuel: u64) {
        if let Some(open) = self.open().as_mut() {
            open.left = open.left.saturating_sub(fuel);
        }
    }
}

/// The fuel one frame runs on, `None` where the network meters none. What it burned comes off the
/// block's meter as it is dropped.
pub struct Allowance<'a> {
    given: Option<u64>,
    left: Option<u64>,
    meter: Option<&'a Meter>,
}

impl<'a> Allowance<'a> {
    pub(crate) fn of(fuel: Option<u64>, meter: Option<&'a Meter>) -> Allowance<'a> {
        Allowance {
            given: fuel,
            left: fuel,
            meter,
        }
    }

    pub(crate) fn burned(&self) -> u64 {
        let burned = self.given.zip(self.left);
        burned.map_or(0, |(given, left)| given.saturating_sub(left))
    }
}

impl Deref for Allowance<'_> {
    type Target = Option<u64>;

    fn deref(&self) -> &Option<u64> {
        &self.left
    }
}

impl DerefMut for Allowance<'_> {
    fn deref_mut(&mut self) -> &mut Option<u64> {
        &mut self.left
    }
}

impl Drop for Allowance<'_> {
    fn drop(&mut self) {
        if let Some(meter) = self.meter {
            meter.spend(self.burned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Allowance, Limits, Meter};

    fn opened(block_fuel: u64) -> Meter {
        let meter = Meter::default();
        meter.open_block(Some(Limits {
            block_fuel,
            ..Limits::default()
        }));
        meter.open_step();
        meter
    }

    #[test]
    fn a_step_begins_pieces_until_its_share_is_burned_and_always_begins_one() {
        let meter = opened(50);
        assert!(meter.room());
        *Allowance::of(Some(30), Some(&meter)) = Some(21);
        assert!(meter.room());
        *Allowance::of(Some(30), Some(&meter)) = None;
        *Allowance::of(Some(30), Some(&meter)) = Some(29);
        assert!(!meter.room());
        let nothing = opened(0);
        assert!(nothing.room());
        assert!(!nothing.room());
    }

    #[test]
    fn what_a_step_leaves_is_the_next_ones_and_what_it_overspends_is_not_taken_from_them() {
        let meter = opened(50);
        meter.spend(4);
        meter.open_step();
        assert!(meter.room());
        meter.spend(15);
        assert!(meter.room());
        meter.spend(1_000);
        assert!(!meter.room());
        meter.open_step();
        assert!(meter.room());
        meter.spend(9);
        assert!(meter.room());
    }

    #[test]
    fn a_closed_meter_lets_everything_run() {
        let meter = Meter::default();
        meter.spend(u64::MAX);
        assert!(meter.room());
        assert!(meter.room());
    }
}
