//! A program's keys as its op log is followed into the store: what each operation changes of them,
//! staged a step at a time, and how many they are and their bytes once the log's end is reached,
//! where they were counted before.
use abi::{Entry, ProgramId};

use std::collections::BTreeMap;

use crate::storage::{Change, Followed, Moved, Totals, namespaced, totals_key};
use crate::{Error, Result, Slot, Storage};

pub(crate) struct Keys {
    storage: Storage,
    program: ProgramId,
    _followed: Followed,
    counted: Option<Totals>,
    moved: Moved,
    changed: BTreeMap<Vec<u8>, Slot>,
}

impl Keys {
    pub(crate) fn of(storage: &Storage, program: &str) -> Result<Keys> {
        Ok(Keys {
            _followed: storage.followed(program),
            storage: storage.clone(),
            program: program.to_owned(),
            counted: storage.counted(program)?,
            moved: Moved::default(),
            changed: BTreeMap::new(),
        })
    }

    pub(crate) fn clear(&mut self) -> Result<()> {
        self.changed.clear();
        self.counted = Some(Totals::default());
        self.moved = Moved::default();
        self.storage.remove(&self.program)
    }

    /// Takes in one key's operation: the entry it had before, and the one it has after.
    pub(crate) fn moved(&mut self, before: Option<&[u8]>, after: Option<&[u8]>) -> Result<()> {
        if before == after {
            return Ok(());
        }
        if let Some(Entry { key, value }) = before.map(entry).transpose()? {
            self.moved.went.came(&key, &value);
            self.changed.insert(key, None);
        }
        if let Some(Entry { key, value }) = after.map(entry).transpose()? {
            self.moved.came.came(&key, &value);
            self.changed.insert(key, Some(value));
        }
        Ok(())
    }

    pub(crate) fn staged(&mut self, at_the_end: bool) -> Change {
        let mut change = Change::default();
        for (key, slot) in std::mem::take(&mut self.changed) {
            let key = namespaced(&self.program, &key);
            match slot {
                Some(value) => change.puts.push((key, value)),
                None => change.deletes.push(key),
            }
        }
        if let Some(counted) = self.counted.filter(|_| at_the_end) {
            let totals = counted.after(self.moved);
            let row = (totals_key(&self.program), stored::encode(&totals));
            change.puts.push(row);
        }
        change
    }
}

fn entry(leaf: &[u8]) -> Result<Entry> {
    abi::decode(leaf).map_err(|refusal| Error::Corrupt(refusal.sentence))
}
