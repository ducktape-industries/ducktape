// How Forge stores the objects a fetch sends: `Entries` names each one loose (the node serves its
// blob) or packed (its pack entry's bytes, a delta naming its base). A loose one the listing read is
// spooled as it is read, so nothing is asked of the node twice.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, Seek, Write};

use abi::{BlobId, HashKind};
use gitcore::pack::Stored;
use gitcore::walk::Listed;
use gitcore::wire::upload::ShallowInfo;
use gitcore::{Kind, MemoryObjects, Objects, Oid};

use crate::Failure;
use crate::forge::{ObjectEntry, Query, Reply, StoredEntry, blob_id_of, git_hash};

pub enum Entry {
    Loose,
    Packed {
        kind: Kind,
        base: Option<Oid>,
        bytes: Vec<u8>,
    },
}

#[derive(Clone, Copy)]
struct Paged {
    walk: usize,
    page: usize,
    max_object_size: usize,
}

pub struct Storage<'a, A> {
    repo: &'a str,
    hash: HashKind,
    ask: &'a mut A,
    paged: Option<Paged>,
}

impl<'a, A> Storage<'a, A>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
{
    pub fn new(repo: &'a str, hash: HashKind, ask: &'a mut A) -> Self {
        Storage {
            repo,
            hash,
            ask,
            paged: None,
        }
    }

    pub fn hash(&self) -> HashKind {
        self.hash
    }

    pub fn max_object_size(&mut self) -> Result<usize, Failure> {
        Ok(self.paged()?.max_object_size)
    }

    fn paged(&mut self) -> Result<Paged, Failure> {
        if let Some(paged) = self.paged {
            return Ok(paged);
        }
        let reply = (self.ask)(Query::Bounds)?;
        let Reply::Bounds { bounds } = reply else {
            return Err(Failure::Host(format!(
                "forge answered its bounds with {reply:?}"
            )));
        };
        let size = |bound: u64| usize::try_from(bound).unwrap_or(usize::MAX);
        let paged = Paged {
            walk: size(bounds.tree_walk).max(1),
            page: size(u64::from(bounds.page_size)).max(1),
            max_object_size: size(bounds.max_object_size),
        };
        self.paged = Some(paged);
        Ok(paged)
    }

    pub fn boundaries(&mut self, ids: &[Oid]) -> Result<BTreeSet<Oid>, Failure> {
        let mut boundaries = BTreeSet::new();
        let page = self.paged()?.page;
        for asked in ids.chunks(page) {
            let query = Query::Boundaries {
                repo: self.repo.to_owned(),
                oids: asked.iter().map(Oid::to_hex).collect(),
            };
            let reply = (self.ask)(query)?;
            let Reply::Boundaries { boundaries: named } = reply else {
                return Err(Failure::Host(format!(
                    "forge answered boundaries with {reply:?}"
                )));
            };
            for hex in named {
                let Some(&id) = asked.iter().find(|id| id.to_hex() == hex) else {
                    return Err(Failure::Host(format!(
                        "forge named {hex} a boundary, which the fetch did not ask"
                    )));
                };
                boundaries.insert(id);
            }
        }
        Ok(boundaries)
    }

    pub fn each<F>(&mut self, ids: &[Oid], mut each: F) -> Result<(), Failure>
    where
        F: FnMut(Oid, Entry) -> Result<(), Failure>,
    {
        let mut at = 0;
        let mut cut = Vec::new();
        while let Some(&id) = ids.get(at) {
            let walk = self.paged()?.walk;
            let query = Query::Entries {
                repo: self.repo.to_owned(),
                oids: ids[at..ids.len().min(at + walk)]
                    .iter()
                    .map(Oid::to_hex)
                    .collect(),
                first_entry_from: cut.len() as u64,
            };
            let reply = (self.ask)(query)?;
            let Reply::Entries { entries } = reply else {
                return Err(Failure::Host(format!(
                    "forge answered entries with {reply:?}"
                )));
            };
            let before = (at, cut.len());
            for ObjectEntry { oid, stored } in entries {
                let Some(&id) = ids.get(at).filter(|id| id.to_hex() == oid) else {
                    return Err(Failure::Host(format!(
                        "forge answered the entry of {oid} out of order"
                    )));
                };
                match stored {
                    StoredEntry::Loose if cut.is_empty() => each(id, Entry::Loose)?,
                    StoredEntry::Loose => {
                        return Err(Failure::Host(format!(
                            "forge answered {id} loose partway through its entry"
                        )));
                    }
                    StoredEntry::Packed {
                        kind,
                        base,
                        entry_len,
                        from,
                        bytes,
                    } => {
                        if from != cut.len() as u64 {
                            return Err(Failure::Host(format!(
                                "forge answered {id}'s entry from byte {from}, not {}",
                                cut.len()
                            )));
                        }
                        cut.extend_from_slice(&bytes);
                        if (cut.len() as u64) < entry_len {
                            break;
                        }
                        if cut.len() as u64 > entry_len {
                            return Err(Failure::Host(format!(
                                "forge answered {id}'s entry past its {entry_len} bytes"
                            )));
                        }
                        let base = base
                            .map(|hex| Oid::from_hex(git_hash(self.hash), &hex))
                            .transpose()
                            .map_err(|_| {
                                Failure::Host(format!("forge named {id}'s base in another hash"))
                            })?;
                        let bytes = std::mem::take(&mut cut);
                        each(
                            id,
                            Entry::Packed {
                                kind: kind.into(),
                                base,
                                bytes,
                            },
                        )?;
                    }
                }
                at += 1;
            }
            if (at, cut.len()) == before {
                return Err(Failure::Host(format!("forge answered no entry of {id}")));
            }
        }
        Ok(())
    }
}

/// Entries of the pack to come, in a file.
pub struct Spool {
    file: BufWriter<File>,
    lens: Vec<usize>,
    read: BTreeSet<Oid>,
}

impl Spool {
    pub fn new() -> Result<Spool, Failure> {
        Ok(Spool {
            file: BufWriter::new(tempfile::tempfile().map_err(spooled)?),
            lens: Vec::new(),
            read: BTreeSet::new(),
        })
    }

    pub fn keep(&mut self, store: &MemoryObjects, id: Oid) -> Result<(), Failure> {
        let again = !self.read.insert(id);
        if again {
            return Ok(());
        }
        let object = store.get(&id).ok().flatten();
        let object = object.ok_or_else(|| Failure::Host(format!("{id} was not read")))?;
        self.push(&gitcore::pack::entry(object.kind, &object.body))
    }

    fn push(&mut self, entry: &[u8]) -> Result<(), Failure> {
        self.file.write_all(entry).map_err(spooled)?;
        self.lens.push(entry.len());
        Ok(())
    }

    fn rewound(self) -> Result<(BufReader<File>, Vec<usize>), Failure> {
        let file = self.file.into_inner();
        let mut file = file.map_err(|error| spooled(error.into_error()))?;
        file.rewind().map_err(spooled)?;
        Ok((BufReader::new(file), self.lens))
    }
}

type Packed = (Kind, Option<Oid>, Vec<u8>);

pub fn held<A, R>(
    store: &mut MemoryObjects,
    ids: &[Oid],
    storage: &mut Storage<A>,
    read: &mut R,
) -> Result<Vec<Oid>, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let mut asked = BTreeSet::new();
    let mut asking: Vec<Oid> = ids
        .iter()
        .filter(|id| !matches!(store.has(id), Ok(true)))
        .filter(|id| asked.insert(**id))
        .copied()
        .collect();
    let mut loose = Vec::new();
    let mut packed: BTreeMap<Oid, Packed> = BTreeMap::new();
    while !asking.is_empty() {
        let mut bases = Vec::new();
        storage.each(&asking, |id, entry| {
            match entry {
                Entry::Loose => loose.push(id),
                Entry::Packed { kind, base, bytes } => {
                    bases.extend(base);
                    packed.insert(id, (kind, base, bytes));
                }
            }
            Ok(())
        })?;
        asking = bases
            .into_iter()
            .filter(|id| !matches!(store.has(id), Ok(true)))
            .filter(|id| asked.insert(*id))
            .collect();
    }
    loose_held(store, &loose, read)?;
    let max = storage.max_object_size()?;
    while !packed.is_empty() {
        let ready: Vec<Oid> = packed
            .iter()
            .filter(|(_, (_, base, _))| {
                base.is_none_or(|base| matches!(store.has(&base), Ok(true)))
            })
            .map(|(id, _)| *id)
            .collect();
        if ready.is_empty() {
            return Err(Failure::Host(format!(
                "{} packed objects name bases that never resolve",
                packed.len()
            )));
        }
        for id in ready {
            let Some((kind, base, bytes)) = packed.remove(&id) else {
                continue;
            };
            let body = object(store, &id, kind, base.as_ref(), &bytes, max)?;
            let put = store
                .put(kind, &body)
                .map_err(|error| Failure::Host(format!("{id}'s pack entry: {error}")))?;
            if put != id {
                return Err(Failure::Host(format!(
                    "{id}'s pack entry does not hash to it"
                )));
            }
        }
    }
    Ok(loose)
}

fn object(
    store: &MemoryObjects,
    id: &Oid,
    kind: Kind,
    base: Option<&Oid>,
    bytes: &[u8],
    max: usize,
) -> Result<Vec<u8>, Failure> {
    let unread = |why: String| Failure::Host(format!("{id}'s pack entry: {why}"));
    match gitcore::pack::stored(bytes, store.hash(), max)
        .map_err(|error| unread(error.to_string()))?
    {
        Stored::Whole(stored, body) if stored == kind => Ok(body),
        Stored::Whole(stored, _) => Err(unread(format!(
            "a {} where forge named a {}",
            stored.as_str(),
            kind.as_str()
        ))),
        Stored::Delta(delta) => {
            let base = base
                .and_then(|base| store.get(base).ok().flatten())
                .filter(|base| base.kind == kind)
                .ok_or_else(|| unread(format!("a delta with no {} base", kind.as_str())))?;
            gitcore::pack::apply_delta(&base.body, &delta, max)
                .map_err(|error| unread(error.to_string()))
        }
    }
}

fn loose_held<R>(store: &mut MemoryObjects, ids: &[Oid], read: &mut R) -> Result<(), Failure>
where
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    if ids.is_empty() {
        return Ok(());
    }
    let asked: Vec<BlobId> = ids.iter().map(blob_id_of).collect();
    let answered = read(&asked)?;
    if answered.len() != ids.len() {
        return Err(Failure::Host(format!(
            "the node answered {} of {} blobs asked",
            answered.len(),
            ids.len()
        )));
    }
    for (id, framed) in ids.iter().zip(answered) {
        let unread = || Failure::Host(format!("the node holds no readable blob for {id}"));
        let framed = framed.ok_or_else(unread)?;
        let (header, body) = blob::parse(&framed).ok_or_else(unread)?;
        let kind = Kind::parse(header.kind.as_bytes()).map_err(|_| unread())?;
        let put = store.put(kind, body).map_err(|_| unread())?;
        if put != *id {
            return Err(Failure::Host(format!(
                "the node's blob for {id} does not hash to it"
            )));
        }
    }
    Ok(())
}

pub struct Planned {
    pub(crate) boundary: ShallowInfo,
    pub(crate) spool: BufReader<File>,
    pub(crate) spooled: Vec<usize>,
    pub(crate) loose: Vec<(Oid, Option<Kind>)>,
}

impl Planned {
    pub fn objects(&self) -> usize {
        self.spooled.len() + self.loose.len()
    }

    pub fn blob_ids(&self) -> Vec<BlobId> {
        self.loose.iter().map(|(id, _)| blob_id_of(id)).collect()
    }
}

fn spooled(error: std::io::Error) -> Failure {
    Failure::Host(format!("spooling the packed entries: {error}"))
}

pub fn planned<A>(
    storage: &mut Storage<A>,
    listed: &[Listed],
    boundary: ShallowInfo,
    mut spool: Spool,
) -> Result<Planned, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
{
    let hash = git_hash(storage.hash());
    let named: BTreeMap<Oid, Kind> = listed.iter().map(|item| (item.id, item.kind)).collect();
    let mut sent: BTreeSet<Oid> = named.keys().copied().collect();
    let mut asking: Vec<Oid> = listed
        .iter()
        .map(|item| item.id)
        .filter(|id| !spool.read.contains(id))
        .collect();
    let mut loose = Vec::new();
    while !asking.is_empty() {
        let mut bases = Vec::new();
        storage.each(&asking, |id, entry| {
            let named = named.get(&id).copied();
            match entry {
                Entry::Loose => loose.push((id, named)),
                Entry::Packed { kind, base, bytes } => {
                    if named.is_some_and(|named| named != kind) {
                        return Err(Failure::Host(format!(
                            "forge listed {id} as another kind than its entry, a {}",
                            kind.as_str()
                        )));
                    }
                    let entry = gitcore::pack::standalone(&bytes, hash, base.as_ref())
                        .map_err(|error| Failure::Host(format!("{id}'s pack entry: {error}")))?;
                    spool.push(&entry)?;
                    bases.extend(base.filter(|base| sent.insert(*base)));
                }
            }
            Ok(())
        })?;
        asking = bases;
    }
    let (spool, spooled) = spool.rewound()?;
    Ok(Planned {
        boundary,
        spool,
        spooled,
        loose,
    })
}
