//! What a run that speaks with others has this computer hold: a server outside, or whoever came by one of its
//! lanes, may send without end, or much and then nothing. So from its first ask of either a run counts as a
//! connection of its program's does, and is ended where there is no room, its program holds the most and its last
//! such ask, or the last chunk a server sent it, is longest ago.
#[cfg(test)]
pub(crate) mod tests;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use abi::role::halo::{HTTP, HTTP_OPEN, HTTP_WHILE, LAND, LANE, SUBMIT};
use connections::{Connections, Held, Kept, Owner};
use tokio::sync::watch;

use super::run::Awaited;

const NO_ROOM: &str = "this computer had no more room for what others had it hold, so it ended the run this was \
                       asked in";

pub(crate) struct Outside {
    connections: Arc<Connections>,
    program: String,
    memory: Mutex<Memory>,
    asked: watch::Sender<Option<Held>>,
}

/// The run's own memory as it last parked, counted once it asked outside.
#[derive(Default)]
struct Memory {
    bytes: u64,
    counted: Option<(Held, Kept)>,
}

impl Outside {
    pub(crate) fn new(connections: Arc<Connections>, program: &str) -> Outside {
        Outside {
            connections,
            program: program.to_owned(),
            memory: Mutex::default(),
            asked: watch::channel(None).0,
        }
    }

    pub(crate) fn asks(&self) -> Held {
        let mut memory = self.memory();
        let bytes = memory.bytes;
        let (held, _) = memory.counted.get_or_insert_with(|| {
            let held = self.connections.open(0);
            held.belongs(Owner::Program(self.program.clone()));
            self.asked.send_replace(Some(held.clone()));
            let kept = held.keeps(bytes);
            (held, kept)
        });
        held.moved();
        held.clone()
    }

    pub(crate) fn holds(&self, bytes: u64) {
        let mut memory = self.memory();
        memory.bytes = bytes;
        if let Some((_, kept)) = &mut memory.counted {
            kept.set(bytes);
        }
    }

    pub(crate) fn sends(&self, calls: &VecDeque<Awaited>) -> Vec<Option<Kept>> {
        let goes_outside = |(_, target, _): &Awaited| {
            matches!(target.as_str(), HTTP | HTTP_OPEN | HTTP_WHILE | LANE)
        };
        if calls.iter().any(goes_outside) {
            self.asks();
        }
        let memory = self.memory();
        let counted = memory.counted.as_ref();
        let sent = |(_, target, says): &Awaited| {
            let bytes = copies_of(target) * says.len() as u64;
            counted.map(|(held, _)| held.keeps(bytes))
        };
        calls.iter().map(sent).collect()
    }

    pub(crate) async fn ended_for_room(
        &self,
        run: impl Future<Output = Result<(), String>>,
    ) -> Result<(), String> {
        tokio::select! {
            ended = run => ended,
            () = self.let_go() => Err(NO_ROOM.to_owned()),
        }
    }

    async fn let_go(&self) {
        let mut asked = self.asked.subscribe();
        let held = {
            let first = asked.wait_for(Option::is_some).await;
            first.expect("the run keeps the sender").clone()
        };
        if let Some(held) = held {
            held.over().await;
        }
    }

    fn memory(&self) -> MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn copies_of(target: &str) -> u64 {
    let [said, read, signed, sent] = [1; 4];
    match target {
        SUBMIT | LAND => said + read + signed + sent,
        _ => said + read,
    }
}
