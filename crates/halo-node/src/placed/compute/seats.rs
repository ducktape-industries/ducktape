//! Whose turn a line's seat is, on a machine that lends each line's own path to one run at a time: a
//! run waits for the one in the seat to end, and a run that writes the line goes before those that
//! only read it, since every run of the line starts from what a writer leaves.
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;

#[derive(Default)]
pub(crate) struct Seats {
    taken: Mutex<BTreeMap<String, Waiting>>,
}

#[derive(Default)]
struct Waiting {
    writers: VecDeque<oneshot::Sender<Turn>>,
    readers: VecDeque<oneshot::Sender<Turn>>,
}

/// A line's seat, one run's until it drops this and the next run in turn has it.
pub(crate) struct Turn {
    seats: Arc<Seats>,
    line: String,
}

/// What a run that asks for its line's seat is answered.
pub(crate) enum Place {
    /// Every run has a path of its own on this machine, so none waits.
    Unshared,
    /// The seat was free and is the run's.
    Seated(Turn),
    /// Another run holds the seat, and this hears once it is the run's.
    Queued(oneshot::Receiver<Turn>),
}

impl Seats {
    pub(crate) fn asked(self: &Arc<Self>, line: &str, writes: bool) -> Place {
        let mut taken = self.taken();
        let Some(waiting) = taken.get_mut(line) else {
            taken.insert(line.to_owned(), Waiting::default());
            return Place::Seated(Turn {
                seats: self.clone(),
                line: line.to_owned(),
            });
        };
        let (next, heard) = oneshot::channel();
        match writes {
            true => waiting.writers.push_back(next),
            false => waiting.readers.push_back(next),
        }
        Place::Queued(heard)
    }

    fn next(&self, line: &str) -> Option<oneshot::Sender<Turn>> {
        let mut taken = self.taken();
        let waiting = taken.get_mut(line)?;
        let next = (waiting.writers.pop_front()).or_else(|| waiting.readers.pop_front());
        if next.is_none() {
            taken.remove(line);
        }
        next
    }

    fn taken(&self) -> MutexGuard<'_, BTreeMap<String, Waiting>> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let Some(next) = self.seats.next(&self.line) else {
            return;
        };
        let turn = Turn {
            seats: self.seats.clone(),
            line: std::mem::take(&mut self.line),
        };
        drop(next.send(turn));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const READS: bool = false;
    const WRITES: bool = true;

    fn seated(place: Place) -> Turn {
        match place {
            Place::Seated(turn) => turn,
            Place::Unshared | Place::Queued(_) => panic!("the seat is another run's"),
        }
    }

    fn queued(place: Place) -> oneshot::Receiver<Turn> {
        match place {
            Place::Queued(heard) => heard,
            Place::Unshared | Place::Seated(_) => panic!("the seat was free"),
        }
    }

    #[test]
    fn a_lines_runs_take_its_seat_one_at_a_time_a_writer_first_then_in_the_order_they_asked() {
        let seats = Arc::new(Seats::default());
        let first = seated(seats.asked("core", READS));
        let mut early = queued(seats.asked("core", READS));
        let mut late = queued(seats.asked("core", READS));
        let mut writer = queued(seats.asked("core", WRITES));
        drop(first);
        let written = writer.try_recv().expect("the writer is next");
        assert!(early.try_recv().is_err(), "one run at a time");
        drop(written);
        let second = early.try_recv().expect("the reader that asked first");
        assert!(late.try_recv().is_err());
        drop(second);
        drop(late.try_recv().expect("the last reader"));
        seated(seats.asked("core", READS));
    }

    #[test]
    fn runs_of_two_lines_never_wait_for_each_other() {
        let seats = Arc::new(Seats::default());
        let _core = seated(seats.asked("core", WRITES));
        let _app = seated(seats.asked("app", WRITES));
    }

    #[test]
    fn a_run_that_stops_waiting_loses_its_turn_to_the_next_even_once_it_was_handed_to_it() {
        let seats = Arc::new(Seats::default());
        let first = seated(seats.asked("core", READS));
        let stopped = queued(seats.asked("core", READS));
        let handed_and_stopped = queued(seats.asked("core", READS));
        let mut waits = queued(seats.asked("core", READS));
        drop(stopped);
        drop(first);
        assert!(waits.try_recv().is_err(), "the turn is the one before's");
        drop(handed_and_stopped);
        assert!(waits.try_recv().is_ok());
    }
}
