// The open bundles this node has not settled (it lacks one of their blobs, or owes or awaits their
// receipt) and the highest bundle number it has recorded, kept as rows, so a start reads those
// bundles and the ones put since instead of every open bundle.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use fluent31::{Db, Options, WriteBatch};

use super::Result;

pub(super) const DIR: &str = "bundles";
const UNSETTLED: u8 = b'u';
const HIGHEST: &[u8] = b"n";

pub struct Unsettled {
    db: Db,
    listed: Mutex<Listed>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub numbers: BTreeSet<u64>,
    pub highest: Option<u64>,
}

impl Unsettled {
    pub(super) fn fork_to(&self, to: &Path) -> Result<()> {
        super::Blobs::fork_rows(&self.db, to, DIR)
    }

    pub(super) fn open(dir: &Path) -> Result<Unsettled> {
        let options = Options {
            wasm_enabled: false,
            ..Options::default()
        };
        let db = Db::open(dir.join(DIR), options)?;
        let mut numbers = BTreeSet::new();
        for row in db.iter(Some(&[UNSETTLED][..]), Some(&[UNSETTLED + 1][..]), false)? {
            let (key, _) = row?;
            numbers.extend(number_of(&key));
        }
        let highest = match db.get(HIGHEST)? {
            Some(row) => Some(be8(row)?),
            None => None,
        };
        Ok(Unsettled {
            db,
            listed: Mutex::new(Listed { numbers, highest }),
        })
    }

    pub fn listed(&self) -> Listed {
        self.guard().clone()
    }

    pub fn settle(&self, touched: &BTreeMap<u64, bool>) -> Result<()> {
        let Some(top) = touched.keys().next_back().copied() else {
            return Ok(());
        };
        let mut listed = self.guard();
        let mut batch = WriteBatch::new();
        for (n, unsettled) in touched {
            match (*unsettled, listed.numbers.contains(n)) {
                (true, false) => batch.put(key(*n), Vec::new()),
                (false, true) => batch.delete(key(*n)),
                _ => {}
            }
        }
        let highest = listed.highest.map_or(top, |highest| highest.max(top));
        batch.put(HIGHEST.to_vec(), highest.to_be_bytes().to_vec());
        self.db.write(batch)?;
        for (n, unsettled) in touched {
            match unsettled {
                true => listed.numbers.insert(*n),
                false => listed.numbers.remove(n),
            };
        }
        listed.highest = Some(highest);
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
            "the highest bundle recorded is not eight bytes",
        )
    })?;
    Ok(u64::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::Unsettled;

    #[test]
    fn what_a_start_reads_is_the_bundles_left_unsettled_and_the_highest_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let unsettled = Unsettled::open(dir.path()).unwrap();
        assert_eq!(
            unsettled.listed().highest,
            None,
            "a first start reads every bundle"
        );
        unsettled
            .settle(&BTreeMap::from([(3, true), (5, false), (9, true)]))
            .unwrap();
        unsettled
            .settle(&BTreeMap::from([(3, false), (4, true)]))
            .unwrap();
        drop(unsettled);
        let reopened = Unsettled::open(dir.path()).unwrap();
        let listed = reopened.listed();
        assert_eq!(listed.numbers.into_iter().collect::<Vec<_>>(), vec![4, 9]);
        assert_eq!(
            listed.highest,
            Some(9),
            "a lower bundle settled later leaves the highest where it was"
        );
    }
}
