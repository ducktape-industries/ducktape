// The thread a node's blob store deletes and tidies on, never a block's: each wake asks for one more
// round, a page of released blobs and one segment's budget, and a full page asks for the next itself.
// Wakes heard while a round runs fold into one, and a placement runs before the next round.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::pack::Refitted;
use super::{Blobs, Packer, Result};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tidied {
    pub copied: u64,
    pub moved: u64,
    pub retired: u64,
}

pub struct Tidier {
    bell: Arc<Bell>,
    thread: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct Bell {
    state: Mutex<Rung>,
    rung: Condvar,
}

#[derive(Default)]
struct Rung {
    due: bool,
    stop: bool,
    placing: Option<Box<dyn FnOnce() + Send>>,
    placed: u64,
    #[cfg(test)]
    running: bool,
    #[cfg(test)]
    rounds: u64,
}

impl Bell {
    fn state(&self) -> MutexGuard<'_, Rung> {
        self.state.lock().expect("the tidy bell is never poisoned")
    }

    fn wait<'a>(&self, state: MutexGuard<'a, Rung>) -> MutexGuard<'a, Rung> {
        self.rung
            .wait(state)
            .expect("the tidy bell is never poisoned")
    }
}

impl Tidier {
    pub fn spawn(
        blobs: Blobs,
        said: impl FnMut(&Tidied, Duration) + Send + 'static,
    ) -> Result<Tidier> {
        Tidier::spawn_packing(blobs, packing().then(Packer::new), said)
    }

    /// With a packer, each round packs once after it tidies.
    fn spawn_packing(
        blobs: Blobs,
        packer: Option<Packer>,
        mut said: impl FnMut(&Tidied, Duration) + Send + 'static,
    ) -> Result<Tidier> {
        let bell = Arc::new(Bell::default());
        let heard = bell.clone();
        let thread = std::thread::Builder::new()
            .name("blob-tidy".to_owned())
            .spawn(move || {
                tidying(&blobs, &heard, packer, &mut said);
                blobs.retention().uncommitted();
            })?;
        Ok(Tidier {
            bell,
            thread: Some(thread),
        })
    }

    pub fn wake(&self) {
        self.bell.state().due = true;
        self.bell.rung.notify_all();
    }

    pub fn place(&self, step_aside: impl FnOnce() + Send + 'static) {
        let mut state = self.bell.state();
        state.placing = Some(Box::new(step_aside));
        let wanted = state.placed + 1;
        self.bell.rung.notify_all();
        loop {
            let ended = state.placed >= wanted || state.stop;
            if ended {
                return;
            }
            state = self.bell.wait(state);
        }
    }

    #[cfg(test)]
    fn settled(&self) -> u64 {
        let mut state = self.bell.state();
        while state.due || state.running {
            state = self.bell.wait(state);
        }
        state.rounds
    }
}

impl Drop for Tidier {
    fn drop(&mut self) {
        self.bell.state().stop = true;
        self.bell.rung.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A tidy round at least this long is logged, so a slow block can be lined up with it.
const SLOW_ROUND: Duration = Duration::from_millis(200);

/// One page of the released blobs; whether another may be due.
fn swept(blobs: &Blobs) -> bool {
    let began = Instant::now();
    let swept = blobs.sweep();
    let spent = began.elapsed();
    if spent >= SLOW_ROUND {
        tracing::info!(
            target: "ducktape::blobs",
            event = "blob_swept",
            spent_ms = spent.as_millis() as u64,
            "a page of released blobs took longer to delete than a fifth of a block"
        );
    }
    match swept {
        Ok(more) => more,
        Err(error) => {
            tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_sweep_failed",
                %error,
                "the blob store kept a page of released blobs; the next wake tries again"
            );
            false
        }
    }
}

/// Whether this node packs its blob store into deltas between tidy rounds: off unless
/// `DUCKTAPE_BLOB_PACK=1`, so a build that carries packing still rolls back to one that cannot
/// read a delta until an operator turns it on.
fn packing() -> bool {
    std::env::var_os("DUCKTAPE_BLOB_PACK").is_some_and(|value| value == "1")
}

fn tidying(
    blobs: &Blobs,
    bell: &Bell,
    mut packer: Option<Packer>,
    said: &mut impl FnMut(&Tidied, Duration),
) {
    let mut walk_ended = false;
    loop {
        let mut state = bell.state();
        while !state.due && !state.stop && state.placing.is_none() {
            state = bell.wait(state);
        }
        if state.stop {
            return;
        }
        if let Some(step_aside) = state.placing.take() {
            drop(state);
            step_aside();
            bell.state().placed += 1;
            bell.rung.notify_all();
            continue;
        }
        state.due = false;
        #[cfg(test)]
        {
            state.running = true;
            state.rounds += 1;
        }
        drop(state);
        let more = swept(blobs);
        let began = Instant::now();
        let round = blobs.tidy();
        let spent = began.elapsed();
        match &round {
            Ok(tidied) => {
                if spent >= SLOW_ROUND {
                    tracing::info!(
                        target: "ducktape::blobs",
                        event = "blob_tidied",
                        copied = tidied.copied,
                        moved = tidied.moved,
                        retired = tidied.retired,
                        spent_ms = spent.as_millis() as u64,
                        "a blob store tidy round took longer than a fifth of a block"
                    );
                }
                said(tidied, spent)
            }
            Err(error) => tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_tidy_failed",
                %error,
                "the blob store kept a worn segment or an old file this round; the next wake tries again"
            ),
        }
        if more {
            bell.state().due = true;
            continue;
        }
        match blobs.refit() {
            Ok(Refitted { whole, more }) => {
                if whole > 0 {
                    tracing::info!(
                        target: "ducktape::blobs",
                        event = "blob_refitted",
                        whole,
                        more,
                        "the blob store rewrote deltas whole that decode more than their blobs may ask for"
                    );
                }
                let ends_now = !more && !walk_ended;
                if ends_now {
                    walk_ended = true;
                    tracing::info!(
                        target: "ducktape::blobs",
                        event = "blob_refit_ended",
                        "the blob store has judged every delta it holds"
                    );
                }
            }
            Err(error) => tracing::warn!(
                target: "ducktape::blobs",
                event = "blob_refit_failed",
                %error,
                "the blob store kept its unfit deltas this round; the next wake tries again"
            ),
        }
        // One pack call per wake and no more: the host rings the bell once a block commits, so
        // packing runs in the gap between blocks and never re-arms itself while records remain.
        if let Some(packer) = packer.as_mut() {
            let began = Instant::now();
            match blobs.pack(packer) {
                Ok(packed) => {
                    if packed.packed > 0 {
                        tracing::info!(
                            target: "ducktape::blobs",
                            event = "blob_packed",
                            read = packed.read,
                            packed = packed.packed,
                            written = packed.written,
                            replaced = packed.replaced,
                            spent_ms = began.elapsed().as_millis() as u64,
                            "the blob store rewrote records as deltas against similar ones"
                        );
                    }
                }
                Err(error) => tracing::warn!(
                    target: "ducktape::blobs",
                    event = "blob_pack_failed",
                    %error,
                    "the blob store kept its records whole this round; the next wake tries again"
                ),
            }
        }
        #[cfg(test)]
        {
            bell.state().running = false;
            bell.rung.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use abi::HashKind;

    use super::*;
    use crate::store::Sizes;
    use crate::{frame, id_of, name_of};

    #[test]
    fn a_wake_packs_once_and_the_next_pack_waits_for_the_next_wake() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        for i in 0..6u64 {
            let body: Vec<u8> = (0..4000u64).map(|j| (i + j * 7) as u8).collect();
            let framed = frame("part", &body).unwrap();
            let id = id_of(HashKind::Sha256, &framed).unwrap();
            blobs.write(&id, &framed).unwrap();
        }
        let mut packer = Packer::new();
        packer.budget = Some(1);
        let tidier = Tidier::spawn_packing(blobs, Some(packer), |_, _| {}).unwrap();
        tidier.wake();
        assert_eq!(
            tidier.settled(),
            1,
            "a wake runs one round though records are left"
        );
        assert_eq!(tidier.settled(), 1, "no round starts without a wake");
        tidier.wake();
        assert_eq!(tidier.settled(), 2, "the next wake runs the next round");
    }

    #[test]
    fn wakes_heard_while_a_round_runs_fold_into_one_more_round() {
        let dir = tempfile::tempdir().unwrap();
        let sizes = Sizes {
            segment: 4096,
            frame: 512,
        };
        for i in 0..20u64 {
            let body: Vec<u8> = (0..1000u64).map(|j| (i * 31 + j * 7) as u8).collect();
            let framed = frame("part", &body).unwrap();
            let id = id_of(HashKind::Sha256, &framed).unwrap();
            fs::write(dir.path().join(name_of(&id)), &framed).unwrap();
        }
        let blobs = Blobs::sized(dir.path(), sizes).unwrap();
        let rounds = Arc::new(Mutex::new(Vec::new()));
        let heard = rounds.clone();
        let tidier = Tidier::spawn(blobs.clone(), move |tidied, _| {
            heard.lock().unwrap().push(*tidied);
        })
        .unwrap();

        let held = blobs.gate_copies();
        tidier.wake();
        held.reached();
        for _ in 0..5 {
            tidier.wake();
        }
        let next = blobs.gate_copies();
        drop(held);
        next.reached();
        drop(next);
        assert_eq!(
            tidier.settled(),
            2,
            "five wakes heard while a round ran ask for one more round"
        );
        assert_eq!(
            rounds.lock().unwrap().len(),
            2,
            "each round says what it did"
        );
    }

    #[test]
    fn a_placement_has_run_on_the_tidy_thread_once_place_returns() {
        let dir = tempfile::tempdir().unwrap();
        let blobs = Blobs::open(dir.path()).unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        let rounds = told.clone();
        let tidier = Tidier::spawn(blobs, move |_, _| {
            let _ = rounds.send("a round".to_owned());
        })
        .unwrap();
        tidier.place(move || {
            let thread = std::thread::current();
            let _ = told.send(thread.name().unwrap_or_default().to_owned());
        });
        assert_eq!(heard.try_recv().unwrap(), "blob-tidy");
        tidier.wake();
        assert_eq!(heard.recv().unwrap(), "a round");
    }
}
