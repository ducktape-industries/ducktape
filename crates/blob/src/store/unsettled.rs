// The open bundles this node has not settled (it lacks one of their blobs, or owes or awaits their
// receipt) and how far it has looked through the bundles the blobs program numbered, kept as rows,
// so a start reads those bundles alone and its walk goes on past where it stopped.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use disk::Table;
use fluent31::{Options, WriteBatch};

use super::{Result, reopened};

pub(super) const DIR: &str = "bundles";
const UNSETTLED: u8 = b'u';
const LOOKED: &[u8] = b"n";

pub struct Unsettled {
    db: Table,
    listed: Mutex<Listed>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub numbers: BTreeSet<u64>,
    pub looked: Option<u64>,
}

impl Unsettled {
    pub(super) fn fork_to(&self, to: &Path) -> Result<()> {
        Ok(self.db.fork_to(to, DIR)?)
    }

    pub(super) fn open(dir: &Path) -> Result<Unsettled> {
        reopened(|| Unsettled::read(dir))
    }

    fn read(dir: &Path) -> Result<Unsettled> {
        let options = || Options {
            wasm_enabled: false,
            ..Options::default()
        };
        let db = Table::open(&dir.join(DIR), options)?;
        let mut numbers = BTreeSet::new();
        for row in db.iter(Some(&[UNSETTLED][..]), Some(&[UNSETTLED + 1][..]), false)? {
            let (key, _) = row?;
            numbers.extend(number_of(&key));
        }
        let looked = match db.get(LOOKED)? {
            Some(row) => Some(be8(row)?),
            None => None,
        };
        Ok(Unsettled {
            db,
            listed: Mutex::new(Listed { numbers, looked }),
        })
    }

    pub fn listed(&self) -> Listed {
        self.guard().clone()
    }

    pub fn settle(&self, touched: &BTreeMap<u64, bool>, looked: Option<u64>) -> Result<()> {
        let mut listed = self.guard();
        let looked = looked.or(listed.looked);
        let unchanged = touched.is_empty() && listed.looked == looked;
        if unchanged {
            return Ok(());
        }
        let mut batch = WriteBatch::new();
        for (n, unsettled) in touched {
            match (*unsettled, listed.numbers.contains(n)) {
                (true, false) => batch.put(key(*n), Vec::new()),
                (false, true) => batch.delete(key(*n)),
                _ => {}
            }
        }
        if let Some(looked) = looked {
            batch.put(LOOKED.to_vec(), looked.to_be_bytes().to_vec());
        }
        self.db.write(batch)?;
        for (n, unsettled) in touched {
            match unsettled {
                true => listed.numbers.insert(*n),
                false => listed.numbers.remove(n),
            };
        }
        listed.looked = looked;
        Ok(())
    }

    fn guard(&self) -> MutexGuard<'_, Listed> {
        self.listed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn key(n: u64) -> Vec<u8> {
    [&[UNSETTLED][..], &n.to_be_bytes()].concat()
}

fn number_of(key: &[u8]) -> Option<u64> {
    Some(u64::from_be_bytes(key.get(1..9)?.try_into().ok()?))
}

fn be8(row: Vec<u8>) -> Result<u64> {
    let bytes: [u8; 8] = row.try_into().map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the bundle the walk looked at last is not eight bytes",
        )
    })?;
    Ok(u64::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::Unsettled;

    #[test]
    fn what_a_start_reads_is_the_bundles_left_unsettled_and_how_far_the_walk_looked() {
        let dir = tempfile::tempdir().unwrap();
        let unsettled = Unsettled::open(dir.path()).unwrap();
        assert_eq!(
            unsettled.listed().looked,
            None,
            "a first start walks from the first bundle"
        );
        unsettled
            .settle(&BTreeMap::from([(3, true), (5, false), (9, true)]), Some(9))
            .unwrap();
        unsettled
            .settle(&BTreeMap::from([(3, false), (4, true)]), None)
            .unwrap();
        drop(unsettled);
        let reopened = Unsettled::open(dir.path()).unwrap();
        let listed = reopened.listed();
        assert_eq!(listed.numbers.into_iter().collect::<Vec<_>>(), vec![4, 9]);
        assert_eq!(
            listed.looked,
            Some(9),
            "a block the walk did not move leaves it where it stopped"
        );
    }
}
