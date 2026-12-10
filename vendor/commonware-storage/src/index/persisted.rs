//! A snapshot index whose chains live in a store its owner provides. Reads fall through the chains
//! changed since the owner last took them, and taking them hands the owner what to write.

use crate::{
    index::{Cursor as CursorTrait, Factory, Unordered, unordered::Index as Built},
    merkle::{Family, Location},
    translator::Translator,
};
use std::collections::{HashMap, hash_map::Entry};

/// Where an index's chains are kept between takes: each translated key's locations as the owner
/// last wrote them, empty for a key it holds no chain for.
pub trait Backing: Send + Sync {
    fn chain(&self, key: u64) -> Vec<u64>;
}

/// Where the chains not changed since the last take are read: the compact index a build from the
/// log fills, until the owner writes it whole, and then the owner's backing.
enum Base<F: Family, T: Translator<Key = u64>> {
    Built(Built<T, Location<F>>),
    Kept(Box<dyn Backing>),
}

impl<F: Family, T: Translator<Key = u64>> Base<F, T> {
    fn chain(&self, key: u64) -> Vec<u64> {
        match self {
            Base::Built(built) => built.chain(key).map(|location| *location).collect(),
            Base::Kept(backing) => backing.chain(key),
        }
    }
}

struct Changed<F: Family> {
    original: Vec<u64>,
    current: Vec<Location<F>>,
}

/// What a take hands the owner: each changed chain as it now stands (empty for a key whose chain
/// is gone), and every location some chain held at the last take and holds no more.
pub struct Taken {
    pub chains: Vec<(u64, Vec<u64>)>,
    pub removed: Vec<u64>,
}

pub struct Index<F: Family, T: Translator<Key = u64>> {
    translator: T,
    base: Base<F, T>,
    changed: HashMap<u64, Changed<F>>,
    pruned: usize,
}

impl<F: Family, T: Translator<Key = u64>> Index<F, T> {
    /// An index over the chains `backing` holds.
    pub fn new(translator: T, backing: Box<dyn Backing>) -> Self {
        Self {
            translator,
            base: Base::Kept(backing),
            changed: HashMap::new(),
            pruned: 0,
        }
    }

    /// The compact index a build from the log fills, while it is the only place chains live.
    pub(crate) fn building(&mut self) -> Option<&mut Built<T, Location<F>>> {
        let unchanged = self.changed.is_empty();
        match &mut self.base {
            Base::Built(built) if unchanged => Some(built),
            _ => None,
        }
    }

    /// Hands `write` every chain the index holds, each once, then reads the chains not changed
    /// since from `backing`. Only an index built in memory is written whole: one its owner keeps
    /// is already written.
    pub fn persist<X>(
        &mut self,
        backing: Box<dyn Backing>,
        mut write: impl FnMut(u64, &[u64]) -> Result<(), X>,
    ) -> Result<(), X> {
        let Base::Built(built) = &self.base else {
            panic!("an index its owner keeps is never written whole");
        };
        let mut chain = Vec::new();
        for (key, values) in built.chains() {
            if self.changed.contains_key(&key) {
                continue;
            }
            chain.clear();
            chain.extend(values.map(|location| *location));
            write(key, &chain)?;
        }
        for (key, changed) in &self.changed {
            if changed.current.is_empty() {
                continue;
            }
            chain.clear();
            chain.extend(changed.current.iter().map(|location| **location));
            write(*key, &chain)?;
        }
        self.changed.clear();
        self.base = Base::Kept(backing);
        Ok(())
    }

    pub fn take(&mut self) -> Taken {
        let mut chains = Vec::new();
        let mut removed = Vec::new();
        for (key, changed) in self.changed.drain() {
            let current: Vec<u64> = changed.current.iter().map(|location| **location).collect();
            removed.extend(
                changed
                    .original
                    .iter()
                    .copied()
                    .filter(|location| !current.contains(location)),
            );
            if current != changed.original {
                chains.push((key, current));
            }
        }
        Taken { chains, removed }
    }

    fn chain(&mut self, key: u64) -> (&mut Vec<Location<F>>, &mut usize) {
        let base = &self.base;
        let changed = match self.changed.entry(key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let original = base.chain(key);
                let current = original.iter().copied().map(Location::new).collect();
                entry.insert(Changed { original, current })
            }
        };
        (&mut changed.current, &mut self.pruned)
    }
}

impl<F: Family, T: Translator<Key = u64>> Factory for Index<F, T> {
    type Translator = T;

    fn new(ctx: impl commonware_runtime::Metrics, translator: T) -> Self {
        Self {
            translator: translator.clone(),
            base: Base::Built(Built::new(ctx, translator)),
            changed: HashMap::new(),
            pruned: 0,
        }
    }
}

impl<F: Family, T: Translator<Key = u64>> Unordered for Index<F, T> {
    type Value = Location<F>;
    type Cursor<'a>
        = Cursor<'a, F>
    where
        Self: 'a;

    fn get<'a>(&'a self, key: &[u8]) -> impl Iterator<Item = Location<F>> + Send + 'a
    where
        Location<F>: 'a,
    {
        let key = self.translator.transform(key);
        let chain: Vec<Location<F>> = match self.changed.get(&key) {
            Some(changed) => changed.current.clone(),
            None => self
                .base
                .chain(key)
                .into_iter()
                .map(Location::new)
                .collect(),
        };
        chain.into_iter()
    }

    fn get_mut<'a>(&'a mut self, key: &[u8]) -> Option<Self::Cursor<'a>> {
        let (chain, pruned) = self.chain(self.translator.transform(key));
        (!chain.is_empty()).then(|| Cursor::new(chain, pruned))
    }

    fn get_mut_or_insert<'a>(
        &'a mut self,
        key: &[u8],
        value: Location<F>,
    ) -> Option<Self::Cursor<'a>> {
        let (chain, pruned) = self.chain(self.translator.transform(key));
        if chain.is_empty() {
            chain.push(value);
            return None;
        }
        Some(Cursor::new(chain, pruned))
    }

    fn insert(&mut self, key: &[u8], value: Location<F>) {
        self.chain(self.translator.transform(key)).0.push(value);
    }

    fn insert_and_retain(
        &mut self,
        key: &[u8],
        value: Location<F>,
        should_retain: impl Fn(&Location<F>) -> bool,
    ) {
        let (chain, pruned) = self.chain(self.translator.transform(key));
        let before = chain.len();
        chain.retain(|location| should_retain(location));
        *pruned += before - chain.len();
        if should_retain(&value) {
            chain.push(value);
        }
    }

    fn remove(&mut self, key: &[u8]) {
        let (chain, pruned) = self.chain(self.translator.transform(key));
        *pruned += chain.len();
        chain.clear();
    }

    #[cfg(test)]
    fn keys(&self) -> usize {
        self.changed
            .values()
            .filter(|changed| !changed.current.is_empty())
            .count()
    }

    #[cfg(test)]
    fn items(&self) -> usize {
        self.changed
            .values()
            .map(|changed| changed.current.len())
            .sum()
    }

    #[cfg(test)]
    fn pruned(&self) -> usize {
        self.pruned
    }
}

enum At {
    Before,
    On(usize),
    After(usize),
    Done,
}

pub struct Cursor<'a, F: Family> {
    chain: &'a mut Vec<Location<F>>,
    pruned: &'a mut usize,
    at: At,
}

impl<'a, F: Family> Cursor<'a, F> {
    fn new(chain: &'a mut Vec<Location<F>>, pruned: &'a mut usize) -> Self {
        Self {
            chain,
            pruned,
            at: At::Before,
        }
    }
}

impl<F: Family> CursorTrait for Cursor<'_, F> {
    type Value = Location<F>;

    fn next(&mut self) -> Option<&Location<F>> {
        let next = match self.at {
            At::Before => 0,
            At::On(at) => at + 1,
            At::After(at) => at,
            At::Done => return None,
        };
        if next >= self.chain.len() {
            self.at = At::Done;
            return None;
        }
        self.at = At::On(next);
        self.chain.get(next)
    }

    fn insert(&mut self, value: Location<F>) {
        match self.at {
            At::Before => panic!("must call Cursor::next()"),
            At::On(at) => {
                self.chain.insert(at + 1, value);
                self.at = At::On(at + 1);
            }
            At::After(at) => {
                self.chain.insert(at, value);
                self.at = At::On(at);
            }
            At::Done => self.chain.push(value),
        }
    }

    fn delete(&mut self) {
        let At::On(at) = self.at else {
            panic!("must call Cursor::next()");
        };
        self.chain.remove(at);
        *self.pruned += 1;
        self.at = At::After(at);
    }

    fn update(&mut self, value: Location<F>) {
        let At::On(at) = self.at else {
            panic!("must call Cursor::next()");
        };
        self.chain[at] = value;
    }
}
