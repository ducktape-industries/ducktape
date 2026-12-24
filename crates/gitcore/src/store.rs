// The Objects trait the host supplies, and MemoryObjects, a BTreeMap-backed store for tests and small uses.

use crate::error::{Error, Result};
use crate::object::{Commit, Kind, Object, Tag};
use crate::oid::{Hash, Oid, oid_of};
use std::collections::BTreeMap;

// What a commit names and when it was committed: all a history walk reads of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitLink {
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub time: i64,
}

// What an object leads a walk of commits and tags to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Commit(CommitLink),
    Tag(Oid),
    Tree,
    Blob,
}

impl Link {
    pub fn of(object: &Object, hash: Hash) -> Result<Link> {
        Ok(match object.kind {
            Kind::Commit => {
                let commit = Commit::parse(&object.body, hash)?;
                Link::Commit(CommitLink {
                    tree: commit.tree,
                    parents: commit.parents,
                    time: commit.committer.time,
                })
            }
            Kind::Tag => Link::Tag(Tag::parse(&object.body, hash)?.object),
            Kind::Tree => Link::Tree,
            Kind::Blob => Link::Blob,
        })
    }
}

// Walks of history and peeled refs ask `link` alone, so a host that keeps links apart from the
// objects answers them without reading one.
pub trait Objects {
    fn get(&self, id: &Oid) -> Result<Option<Object>>;
    fn has(&self, id: &Oid) -> Result<bool>;

    fn link(&self, id: &Oid) -> Result<Option<Link>> {
        let object = self.get(id)?;
        object
            .map(|object| Link::of(&object, id.hash()))
            .transpose()
    }
}

// `CapReached` from a store ends a run of `take_pack` before the object in hand.
pub trait WriteObjects: Objects {
    fn keep(&mut self, id: Oid, object: Object) -> Result<()>;

    fn may_inflate(&mut self, _bytes: usize) -> Result<()> {
        Ok(())
    }

    fn may_make(&mut self, _bytes: usize) -> Result<()> {
        Ok(())
    }
}

impl<S: Objects + ?Sized> Objects for &S {
    fn get(&self, id: &Oid) -> Result<Option<Object>> {
        (**self).get(id)
    }

    fn has(&self, id: &Oid) -> Result<bool> {
        (**self).has(id)
    }

    fn link(&self, id: &Oid) -> Result<Option<Link>> {
        (**self).link(id)
    }
}

#[derive(Clone, Debug)]
pub struct MemoryObjects {
    hash: Hash,
    objects: BTreeMap<Oid, Object>,
}

impl MemoryObjects {
    pub fn new(hash: Hash) -> MemoryObjects {
        MemoryObjects {
            hash,
            objects: BTreeMap::new(),
        }
    }

    pub fn hash(&self) -> Hash {
        self.hash
    }

    pub fn count(&self) -> usize {
        self.objects.len()
    }

    pub fn ids(&self) -> impl Iterator<Item = &Oid> {
        self.objects.keys()
    }

    pub fn put(&mut self, kind: Kind, body: &[u8]) -> Result<Oid> {
        let id = oid_of(self.hash, kind, body)?;
        self.objects
            .entry(id)
            .or_insert_with(|| Object::new(kind, body.to_vec()));
        Ok(id)
    }
}

impl Objects for MemoryObjects {
    fn get(&self, id: &Oid) -> Result<Option<Object>> {
        Ok(self.objects.get(id).cloned())
    }

    fn has(&self, id: &Oid) -> Result<bool> {
        Ok(self.objects.contains_key(id))
    }
}

impl WriteObjects for MemoryObjects {
    fn keep(&mut self, id: Oid, object: Object) -> Result<()> {
        self.objects.entry(id).or_insert(object);
        Ok(())
    }
}

pub(crate) fn load<S: Objects + ?Sized>(store: &S, id: &Oid) -> Result<Object> {
    store.get(id)?.ok_or(Error::MissingObject(*id))
}

pub(crate) fn load_link<S: Objects + ?Sized>(store: &S, id: &Oid) -> Result<Link> {
    store.link(id)?.ok_or(Error::MissingObject(*id))
}

pub(crate) fn load_kind<S: Objects + ?Sized>(store: &S, id: &Oid, kind: Kind) -> Result<Object> {
    let object = load(store, id)?;
    let right_kind = object.kind == kind;
    if !right_kind {
        return Err(Error::WrongKind {
            id: *id,
            expected: kind,
        });
    }
    Ok(object)
}
