//! Whose run is next of those a block came to owe and did not run. Each account has a line of its
//! own, the oldest first, and the lines take turns: one whose run came stands behind every other. So
//! what one account left waiting makes nobody else wait longer than a turn of its own.
//!
//! Rows leave a line at its front, and a removed row stays in the store until its files are merged.
//! So nothing here is looked for from the front of a table: `oldest/` names the first of each line,
//! and the turns are numbered without a gap.
use abi::Scan;
use state::{Overlay, Reads, View};

use crate::namespace::PARKED;
use crate::parked::{Due, counter, number_after, take};
use crate::{Error, Result, corrupt};

const LINES: &[u8] = b"line/";
const OLDEST: &[u8] = b"oldest/";
const TURNS: &[u8] = b"turn/";

const NEXT_GIVEN: &[u8] = b"next/turn";
const NEXT_HAD: &[u8] = b"next/turn_had";

fn line(whose: &[u8]) -> Vec<u8> {
    [LINES, whose].concat()
}

fn place(whose: &[u8], id: u64) -> Vec<u8> {
    [LINES, whose, &id.to_be_bytes()].concat()
}

fn oldest_key(whose: &[u8]) -> Vec<u8> {
    [OLDEST, whose].concat()
}

fn turn_key(turn: u64) -> Vec<u8> {
    [TURNS, &turn.to_be_bytes()].concat()
}

fn give_a_turn(storage: &Reads, overlay: &mut Overlay, whose: Vec<u8>) -> Result<()> {
    let turn = take(storage, overlay, NEXT_GIVEN)?;
    overlay.set(PARKED, turn_key(turn), whose);
    Ok(())
}

/// Stands a run in its account's line, by its number wherever that is: one that went past its turn
/// comes back to where it stood.
pub fn stand(storage: &Reads, overlay: &mut Overlay, due: &Due) -> Result<()> {
    let whose = abi::encode(&due.whose);
    let first = oldest_key(&whose);
    let view = View::new(storage, vec![&*overlay]);
    let has_a_turn = view.get(PARKED, &first)?.is_some();
    let leads = !has_a_turn || due.id < counter(&view, PARKED, &first)?;
    overlay.set(PARKED, place(&whose, due.id), abi::encode(&due.owed));
    if leads {
        overlay.set(PARKED, first, due.id.to_be_bytes().to_vec());
    }
    match has_a_turn {
        true => Ok(()),
        false => give_a_turn(storage, overlay, whose),
    }
}

/// The run whose turn it is.
pub fn next(view: &View<'_>) -> Result<Option<Due>> {
    let turn = counter(view, PARKED, NEXT_HAD)?;
    let Some(whose) = view.get(PARKED, &turn_key(turn))? else {
        return Ok(None);
    };
    let id = counter(view, PARKED, &oldest_key(&whose))?;
    let owed = view.get(PARKED, &place(&whose, id))?.ok_or_else(|| {
        Error::Corrupt(format!(
            "turn {turn} is a line's whose oldest, {id}, is gone"
        ))
    })?;
    Ok(Some(Due {
        id,
        whose: abi::decode(&whose).map_err(corrupt)?,
        owed: abi::decode(&owed).map_err(corrupt)?,
    }))
}

/// Takes the run that was `next` out of its line, which stands behind every other then.
pub fn had(storage: &Reads, overlay: &mut Overlay, due: &Due) -> Result<()> {
    let whose = abi::encode(&due.whose);
    let turn = take(storage, overlay, NEXT_HAD)?;
    overlay.delete(PARKED, turn_key(turn));
    overlay.delete(PARKED, place(&whose, due.id));
    let line = line(&whose);
    let behind = Scan {
        lo: place(&whose, due.id.saturating_add(1)),
        ..Scan::prefix(&line)
    };
    let view = View::new(storage, vec![&*overlay]);
    let Some(entry) = view.scan(PARKED, &behind.limit(1))?.pop() else {
        overlay.delete(PARKED, oldest_key(&whose));
        return Ok(());
    };
    let id = number_after(line.len(), &entry.key)?;
    overlay.set(PARKED, oldest_key(&whose), id.to_be_bytes().to_vec());
    give_a_turn(storage, overlay, whose)
}

#[cfg(test)]
mod tests {
    use abi::Principal;
    use state::Storage;

    use super::*;
    use crate::parked::Owed;

    const ADA: Option<Principal> = Some(Principal::Account(1));
    const BEN: Option<Principal> = Some(Principal::Account(2));
    const NOBODY: Option<Principal> = None;

    fn due(id: u64, whose: &Option<Principal>) -> Due {
        Due {
            id,
            whose: whose.clone(),
            owed: Owed::Answer { frame: id },
        }
    }

    fn standing(storage: &Storage, runs: &[(u64, Option<Principal>)]) -> Overlay {
        let mut overlay = Overlay::default();
        for (id, whose) in runs {
            stand(storage, &mut overlay, &due(*id, whose)).unwrap();
        }
        overlay
    }

    fn comes(storage: &Storage, overlay: &mut Overlay) -> Option<u64> {
        let first = next(&View::new(storage, vec![&*overlay])).unwrap()?;
        had(storage, overlay, &first).unwrap();
        assert_eq!(first, due(first.id, &first.whose));
        Some(first.id)
    }

    fn all_that_comes(storage: &Storage, overlay: &mut Overlay) -> Vec<u64> {
        std::iter::from_fn(|| comes(storage, overlay)).collect()
    }

    #[test]
    fn lines_take_turns_and_each_runs_its_oldest_first() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let runs = [
            (1, ADA),
            (2, ADA),
            (3, ADA),
            (4, ADA),
            (5, BEN),
            (6, NOBODY),
            (7, BEN),
        ];
        let mut overlay = standing(&storage, &runs);
        assert_eq!(
            all_that_comes(&storage, &mut overlay),
            [1, 5, 6, 2, 7, 3, 4]
        );
    }

    #[test]
    fn whoever_comes_while_a_crowd_runs_waits_for_one_run_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let crowd: Vec<_> = (0..100).map(|id| (id, ADA)).collect();
        let mut overlay = standing(&storage, &crowd);
        for ran in 0..50 {
            assert_eq!(comes(&storage, &mut overlay), Some(ran));
        }
        stand(&storage, &mut overlay, &due(100, &BEN)).unwrap();
        assert_eq!(comes(&storage, &mut overlay), Some(50));
        assert_eq!(comes(&storage, &mut overlay), Some(100));
        assert_eq!(comes(&storage, &mut overlay), Some(51));
    }

    #[test]
    fn a_run_put_back_leads_its_line_again_and_an_empty_line_leaves_only_the_count_of_turns() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(dir.path()).unwrap();
        let mut overlay = standing(&storage, &[(1, ADA), (2, ADA), (3, BEN)]);
        assert_eq!(comes(&storage, &mut overlay), Some(1));
        stand(&storage, &mut overlay, &due(1, &ADA)).unwrap();
        assert_eq!(all_that_comes(&storage, &mut overlay), [3, 1, 2]);
        stand(&storage, &mut overlay, &due(3, &BEN)).unwrap();
        assert_eq!(all_that_comes(&storage, &mut overlay), [3]);
        let left = View::new(&storage, vec![&overlay])
            .scan(PARKED, &Scan::prefix(b""))
            .unwrap();
        let left: Vec<_> = left.into_iter().map(|entry| entry.key).collect();
        assert_eq!(left, [NEXT_GIVEN.to_vec(), NEXT_HAD.to_vec()]);
    }
}
