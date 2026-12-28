//! One slot's stay on this halo, whichever code its program runs in it: the runs of every version,
//! the work they left open, what the chain allows the slot now, and the runtime they compute in.
//! Work a run was handed stays open until a run over it ended well.
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use abi::role::halo::{Capability, Event, Seeding};
use runtime::{Limits, Runtime};
use tokio::task::{AbortHandle, JoinSet};

use super::aside::aside;
use super::feeds::Feeds;
use super::follow::Follow;

pub(crate) struct Tenancy {
    pub(crate) runtime: Runtime,
    pub(crate) compiled: super::query::Compiled,
    pub(crate) runs: Runs,
    pub(crate) feeds: Feeds,
    allowed: Mutex<Allowed>,
    open: Mutex<BTreeMap<Option<Follow>, Open>>,
}

/// What the slot's code may ask of this halo, and the programs it may sign for.
struct Allowed {
    grants: Vec<Capability>,
    targets: Vec<String>,
}

/// Work no run ended well over yet, and why the last one did not.
struct Open {
    left: Left,
    why: String,
}

impl Open {
    fn again(&self, asked: &[(u32, Follow)]) -> Vec<Work> {
        let Open { left, why } = self;
        let (since, height) = (left.since, left.height);
        let work = |event| Work {
            event,
            left: Some(left.clone()),
        };
        let Some(follow) = &left.follow else {
            let why = why.clone();
            return vec![work(Event::Unfinished { since, height, why })];
        };
        let numbers = asked.iter().filter(|(_, asked)| asked == follow);
        numbers
            .map(|(id, _)| {
                work(Event::Unanswered {
                    id: *id,
                    since,
                    height,
                    why: why.clone(),
                    writes: left.told(),
                })
            })
            .collect()
    }
}

impl Tenancy {
    pub(crate) fn new(grants: &[Capability], targets: &[String]) -> Tenancy {
        let unmetered = Limits {
            fuel: None,
            memory_bytes: None,
        };
        Tenancy {
            runtime: Runtime::interruptible(unmetered),
            compiled: Default::default(),
            runs: Runs::default(),
            feeds: Feeds::default(),
            allowed: Mutex::new(Allowed {
                grants: grants.to_vec(),
                targets: targets.to_vec(),
            }),
            open: Mutex::default(),
        }
    }

    pub(crate) fn allow(&self, grants: &[Capability], targets: &[String]) {
        *self.allowed() = Allowed {
            grants: grants.to_vec(),
            targets: targets.to_vec(),
        };
    }

    pub(crate) fn grants(&self) -> Vec<Capability> {
        self.allowed().grants.clone()
    }

    pub(crate) fn targets(&self) -> Vec<String> {
        self.allowed().targets.clone()
    }

    pub(crate) fn leave(&self, mut left: Left, why: String) {
        left.refused += 1;
        let mut open = self.open();
        let left = match open.remove(&left.follow) {
            Some(held) => held.left.joined(left),
            None => left,
        };
        open.insert(left.follow.clone(), Open { left, why });
    }

    pub(crate) fn reopened(&self, asked: &[(u32, Follow)]) -> Vec<Work> {
        let mut works = Vec::new();
        self.open().retain(|_, open| {
            let again = open.again(asked);
            let of_a_follow_not_asked = again.is_empty();
            works.extend(again);
            of_a_follow_not_asked
        });
        works
    }

    pub(crate) async fn end(&self) {
        self.runtime.interrupt();
        self.runs.end().await;
        self.feeds.end().await;
    }

    fn allowed(&self) -> std::sync::MutexGuard<'_, Allowed> {
        self.allowed
            .lock()
            .expect("the allowed lock is never poisoned")
    }

    fn open(&self) -> std::sync::MutexGuard<'_, BTreeMap<Option<Follow>, Open>> {
        self.open.lock().expect("the open lock is never poisoned")
    }
}

/// An event to run, and the work that stays open until a run over it ends well.
pub(crate) struct Work {
    pub(crate) event: Event,
    pub(crate) left: Option<Left>,
}

impl Work {
    pub(crate) fn of(event: Event, height: u64) -> Work {
        let left = Left::of_blocks(&event, height);
        Work { event, left }
    }

    pub(crate) fn followed(follow: Follow, event: Event) -> Work {
        let left = Left::of_follow(follow, &event);
        Work { event, left }
    }
}

/// The blocks an event covers and, of a follow, the last write to each key in them with its height.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Left {
    follow: Option<Follow>,
    since: u64,
    height: u64,
    writes: BTreeMap<Vec<u8>, (u64, Option<Vec<u8>>)>,
    refused: u64,
}

impl Left {
    /// Whether the log tells of a run over it: its first two, then each time its refusals doubled.
    pub(crate) fn is_news(&self) -> bool {
        self.refused == 0 || self.refused.is_power_of_two()
    }

    pub(crate) fn window(since: u64, height: u64) -> Left {
        Left {
            follow: None,
            since,
            height,
            writes: BTreeMap::new(),
            refused: 0,
        }
    }

    fn of_blocks(event: &Event, height: u64) -> Option<Left> {
        match event {
            Event::Placed { .. } => Some(Left::window(0, height)),
            Event::Head { since, height } => Some(Left::window(*since, *height)),
            Event::Lane { .. }
            | Event::Unfinished { .. }
            | Event::Seeded { .. }
            | Event::Changed { .. }
            | Event::Cut { .. }
            | Event::Unanswered { .. } => None,
        }
    }

    fn of_follow(follow: Follow, event: &Event) -> Option<Left> {
        let (since, height, writes): (u64, u64, Vec<_>) = match event {
            Event::Changed {
                since,
                height,
                writes,
                ..
            } => (*since, *height, writes.clone()),
            Event::Seeded {
                since,
                height,
                entries,
                after,
                ..
            } => {
                let since = match after {
                    Seeding::Load => 0,
                    Seeding::Cut => *since,
                };
                let rows = entries.iter().cloned();
                (
                    since,
                    *height,
                    rows.map(|(key, value)| (key, Some(value))).collect(),
                )
            }
            Event::Placed { .. }
            | Event::Head { .. }
            | Event::Lane { .. }
            | Event::Unfinished { .. }
            | Event::Cut { .. }
            | Event::Unanswered { .. } => return None,
        };
        let writes = writes.into_iter();
        Some(Left {
            follow: Some(follow),
            since,
            height,
            writes: writes.map(|(key, value)| (key, (height, value))).collect(),
            refused: 0,
        })
    }

    fn joined(mut self, later: Left) -> Left {
        for (key, (height, value)) in later.writes {
            let last = self
                .writes
                .get(&key)
                .is_none_or(|(held, _)| *held <= height);
            if last {
                self.writes.insert(key, (height, value));
            }
        }
        self.since = self.since.min(later.since);
        self.height = self.height.max(later.height);
        self.refused = self.refused.max(later.refused);
        self
    }

    fn told(&self) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
        let writes = self.writes.iter();
        writes
            .map(|(key, (_, value))| (key.clone(), value.clone()))
            .collect()
    }
}

pub(crate) struct Runs {
    set: Mutex<Option<JoinSet<()>>>,
    begun: AtomicU64,
}

impl Default for Runs {
    fn default() -> Runs {
        Runs {
            set: Mutex::new(Some(JoinSet::new())),
            begun: AtomicU64::new(0),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Begun {
    pub(crate) number: u64,
    at: Instant,
}

impl Begun {
    pub(crate) fn lived_ms(self) -> u64 {
        u64::try_from(self.at.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Runs {
    pub(crate) fn start(
        &self,
        run: impl Future<Output = ()> + Send + 'static,
    ) -> Option<AbortHandle> {
        let mut runs = self.set.lock().expect("the runs lock is never poisoned");
        let runs = runs.as_mut()?;
        while runs.try_join_next().is_some() {}
        Some(runs.spawn(aside(run)))
    }

    pub(crate) fn begin(&self) -> Begun {
        Begun {
            number: self.begun.fetch_add(1, Ordering::Relaxed),
            at: Instant::now(),
        }
    }

    async fn end(&self) {
        let runs = self
            .set
            .lock()
            .expect("the runs lock is never poisoned")
            .take();
        if let Some(mut runs) = runs {
            runs.shutdown().await;
        }
    }
}
