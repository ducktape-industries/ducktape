// What the clients of the flushed layer were told it holds, and the keys that move for them when a
// predicted frame flushes or a block pairs with the layer the pool rebuilt over it: one it lands as
// it was told moves only what was read as of the last block. Steps decide; the fanout tells.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use abi::{ProgramId, Root};
use host::{Flushed, Written};
use state::{Overlay, Writes};

pub(crate) struct Heard {
    pub(crate) height: u64,
    pub(crate) root: Root,
    pub(crate) closes: bool,
    pub(crate) writes: Arc<Writes>,
    pub(crate) changed: Arc<Written>,
}

pub(crate) struct Rebuilt<V> {
    pub(crate) base: u64,
    pub(crate) flushed: Overlay,
    pub(crate) view: V,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Paired {
    pub(crate) height: u64,
    pub(crate) root: Root,
    pub(crate) closes: bool,
}

pub(crate) struct Reconciled<V> {
    pub(crate) base: u64,
    pub(crate) block: Option<Paired>,
    pub(crate) moved: Written,
    pub(crate) landed_as_told: Written,
    pub(crate) view: V,
}

pub(crate) struct Showing<V> {
    told: Overlay,
    heard: Vec<Heard>,
    rebuilt: Option<Rebuilt<V>>,
}

impl<V> Default for Showing<V> {
    fn default() -> Showing<V> {
        Showing {
            told: Overlay::default(),
            heard: Vec::new(),
            rebuilt: None,
        }
    }
}

impl<V: Clone> Showing<V> {
    pub(crate) fn frame(&mut self, base: u64, writes: &Flushed, view: V) -> Reconciled<V> {
        let mut moved = Written::new();
        let mut pending = self.rebuilt.as_mut();
        for (program, slots) in writes {
            for (key, slot) in slots {
                let told_already = self.told.get(program, key) == Some(slot.as_deref());
                if !told_already {
                    moved
                        .entry(program.clone())
                        .or_default()
                        .insert(key.clone());
                }
                self.told.put(program, key, slot.as_deref());
                if let Some(rebuilt) = pending.as_deref_mut() {
                    rebuilt.flushed.put(program, key, slot.as_deref());
                }
            }
        }
        if let Some(rebuilt) = pending {
            rebuilt.view = view.clone();
        }
        Reconciled {
            base,
            block: None,
            moved,
            landed_as_told: Written::new(),
            view,
        }
    }

    pub(crate) fn block(&mut self, heard: Heard) -> Option<Reconciled<V>> {
        self.heard.push(heard);
        self.paired()
    }

    pub(crate) fn rebuilt(&mut self, rebuilt: Rebuilt<V>) -> Option<Reconciled<V>> {
        self.rebuilt = Some(rebuilt);
        self.paired()
    }

    fn paired(&mut self) -> Option<Reconciled<V>> {
        let base = self.rebuilt.as_ref()?.base;
        let newest = self.heard.last()?.height;
        let base_unheard = newest < base;
        if base_unheard {
            return None;
        }
        let rebuilt = self.rebuilt.take()?;
        let through = self.heard.partition_point(|heard| heard.height <= base);
        let paired: Vec<Heard> = self.heard.drain(..through).collect();
        let (moved, landed_as_told) = moved(&self.told, &paired, &rebuilt.flushed);
        self.told = rebuilt.flushed;
        let block = paired.last().map(|last| Paired {
            height: last.height,
            root: last.root,
            closes: paired.iter().any(|heard| heard.closes),
        });
        Some(Reconciled {
            base,
            block,
            moved,
            landed_as_told,
            view: rebuilt.view,
        })
    }
}

fn moved(told: &Overlay, paired: &[Heard], flushed: &Overlay) -> (Written, Written) {
    let mut confirmed: BTreeMap<(ProgramId, Vec<u8>), Option<&[u8]>> = BTreeMap::new();
    for heard in paired {
        for (program, slots) in &heard.writes.programs {
            for (key, slot) in slots {
                confirmed.insert((program.clone(), key.clone()), slot.as_deref());
            }
        }
    }
    let changed = |program: &str, key: &[u8]| {
        let mut changed = paired.iter().filter_map(|heard| heard.changed.get(program));
        changed.any(|keys| keys.contains(key))
    };
    let mut candidates: BTreeSet<(ProgramId, Vec<u8>)> = confirmed.keys().cloned().collect();
    for entry in told.entries().chain(flushed.entries()) {
        candidates.insert((entry.program.to_owned(), entry.key.to_vec()));
    }
    let (mut moved, mut landed_as_told) = (Written::new(), Written::new());
    for candidate in candidates {
        let (program, key) = &candidate;
        let before = told.get(program, key);
        let still_flushed = flushed.get(program, key);
        let after = still_flushed.or_else(|| confirmed.get(&candidate).copied());
        let predicted = before.is_some() || still_flushed.is_some();
        let is_as_it_was = !predicted && !changed(program, key);
        let shown_as_it_was = before.is_some() && before == after;
        let keys = match (shown_as_it_was, confirmed.contains_key(&candidate)) {
            (false, _) => &mut moved,
            (true, true) => &mut landed_as_told,
            (true, false) => continue,
        };
        let (program, key) = candidate;
        let keys = keys.entry(program).or_default();
        if !is_as_it_was {
            keys.insert(key);
        }
    }
    (moved, landed_as_told)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Arc;

    use abi::Root;
    use host::{Flushed, Written};
    use state::{Overlay, Writes};

    use super::{Heard, Rebuilt, Showing};

    fn slots(pairs: &[(&str, Option<&str>)]) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
        pairs
            .iter()
            .map(|(key, value)| {
                (
                    key.as_bytes().to_vec(),
                    value.map(|v| v.as_bytes().to_vec()),
                )
            })
            .collect()
    }

    fn flushed(pairs: &[(&str, Option<&str>)]) -> Flushed {
        Flushed::from([("chat".to_owned(), slots(pairs))])
    }

    fn layer(pairs: &[(&str, Option<&str>)]) -> Overlay {
        let mut layer = Overlay::default();
        for (key, value) in pairs {
            layer.put("chat", key.as_bytes(), value.map(str::as_bytes));
        }
        layer
    }

    fn heard(height: u64, pairs: &[(&str, Option<&str>)]) -> Heard {
        let mut writes = Writes::default();
        writes.programs.insert("chat".to_owned(), slots(pairs));
        let changed = pairs.iter().map(|(key, _)| key.as_bytes().to_vec());
        Heard {
            height,
            root: Root([height as u8; 32]),
            closes: false,
            changed: Arc::new([("chat".to_owned(), changed.collect())].into()),
            writes: Arc::new(writes),
        }
    }

    fn keys(written: &Written) -> Vec<String> {
        written
            .values()
            .flat_map(BTreeSet::iter)
            .map(|key| String::from_utf8(key.clone()).unwrap())
            .collect()
    }

    fn rebuilt(base: u64, pairs: &[(&str, Option<&str>)]) -> Rebuilt<u64> {
        Rebuilt {
            base,
            flushed: layer(pairs),
            view: base,
        }
    }

    #[test]
    fn a_flushed_frame_moves_each_key_it_wrote_unless_it_was_told_that_value_already() {
        let mut showing = Showing::default();
        let first = showing.frame(1, &flushed(&[("a", Some("1")), ("b", Some("2"))]), 0);
        assert_eq!(keys(&first.moved), ["a", "b"]);
        assert_eq!(first.block, None);
        let again = showing.frame(1, &flushed(&[("a", Some("1")), ("b", None)]), 0);
        assert_eq!(keys(&again.moved), ["b"]);
    }

    #[test]
    fn a_block_waits_for_the_layer_rebuilt_over_it_and_moves_only_what_differs_from_what_was_told()
    {
        let mut showing = Showing::default();
        showing.frame(
            1,
            &flushed(&[("same", Some("1")), ("diverged", Some("2"))]),
            0,
        );
        showing.frame(
            1,
            &flushed(&[("dropped", Some("3")), ("held", Some("4"))]),
            0,
        );
        let block = heard(
            2,
            &[
                ("same", Some("1")),
                ("diverged", Some("9")),
                ("other", Some("5")),
            ],
        );
        assert!(showing.block(block).is_none());
        let reconciled = showing.rebuilt(rebuilt(2, &[("held", Some("4"))])).unwrap();
        assert_eq!(keys(&reconciled.moved), ["diverged", "dropped", "other"]);
        assert_eq!(keys(&reconciled.landed_as_told), ["same"]);
        assert_eq!(reconciled.block.map(|block| block.height), Some(2));
        assert_eq!(reconciled.view, 2);
    }

    #[test]
    fn a_row_a_block_wrote_as_it_was_moves_nothing_unless_it_was_told_otherwise() {
        let left_as_they_were = |height| Heard {
            changed: Arc::new(Written::from([("chat".to_owned(), BTreeSet::new())])),
            ..heard(height, &[("quiet", Some("1")), ("told", Some("2"))])
        };
        let mut showing = Showing::default();
        showing.frame(1, &flushed(&[("told", Some("9"))]), 0);
        assert!(showing.block(left_as_they_were(2)).is_none());
        let reconciled = showing.rebuilt(rebuilt(2, &[])).unwrap();
        assert_eq!(keys(&reconciled.moved), ["told"]);
        assert!(showing.block(left_as_they_were(3)).is_none());
        let reconciled = showing.rebuilt(rebuilt(3, &[])).unwrap();
        assert_eq!(keys(&reconciled.moved), Vec::<String>::new());
        assert!(
            reconciled.moved.contains_key("chat"),
            "whoever read the program's root is told that a block wrote there"
        );
        assert!(showing.block(heard(4, &[("quiet", Some("2"))])).is_none());
        assert!(showing.block(left_as_they_were(5)).is_none());
        let reconciled = showing.rebuilt(rebuilt(5, &[])).unwrap();
        assert_eq!(keys(&reconciled.moved), ["quiet"]);
    }

    #[test]
    fn a_layer_rebuilt_before_its_block_is_heard_waits_for_it_and_pairs_every_block_through_its_base()
     {
        let mut showing = Showing::default();
        showing.frame(1, &flushed(&[("a", Some("1"))]), 0);
        assert!(showing.rebuilt(rebuilt(3, &[])).is_none());
        assert!(showing.block(heard(2, &[("a", Some("1"))])).is_none());
        let reconciled = showing.block(heard(3, &[("c", Some("3"))])).unwrap();
        assert_eq!(keys(&reconciled.moved), ["c"]);
        assert_eq!(reconciled.block.map(|block| block.height), Some(3));
        assert!(showing.block(heard(4, &[])).is_none());
    }

    #[test]
    fn a_frame_predicted_over_a_layer_rebuilt_before_its_block_is_heard_stays_shown_with_its_view()
    {
        let mut showing = Showing::default();
        assert!(showing.rebuilt(rebuilt(2, &[])).is_none());
        let frame = showing.frame(2, &flushed(&[("x", Some("1"))]), 3);
        assert_eq!(keys(&frame.moved), ["x"]);
        let reconciled = showing.block(heard(2, &[("other", Some("5"))])).unwrap();
        assert_eq!(keys(&reconciled.moved), ["other"]);
        assert_eq!(reconciled.view, 3);
    }
}
