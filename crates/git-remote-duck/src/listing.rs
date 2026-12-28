// A git fetch answered from forge, which lists the commits (History, or Shallow for a depth) and how
// each object is stored (Entries), and from a node's blobs. The pack holds what the listing read
// first, then packed entries as stored, then the other loose ones as the node's bytes arrive.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, mpsc};

use abi::{BlobId, HashKind};
use gitcore::walk::{Closed, Deep, Deepened, Listed, Listing, ShallowListing, Trees};
use gitcore::wire::upload::{Fetch, ShallowInfo, respond_shallow};
use gitcore::{Commit, Error as GitError, Kind, MemoryObjects, Objects, Oid};

use crate::Failure;
use crate::entries::{Spool, Storage, held, planned};
use crate::forge::{self, DeepWalk, Query, Reply, git_hash};

pub struct Fetched {
    pub listed: Vec<Listed>,
    pub boundary: ShallowInfo,
    pub spool: Spool,
}

pub fn listed<A, R>(
    repo: &str,
    hash: HashKind,
    command: &Fetch,
    mut ask: A,
    mut read: R,
) -> Result<Fetched, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let shallow_client = command.deepen.is_some() || !command.shallows.is_empty();
    if shallow_client {
        return shallow(repo, hash, command, ask, read);
    }
    let mut listing = Listing::of(&command.wants, &command.haves);
    while let Some(walk) = listing.pending() {
        let query = Query::History {
            repo: repo.to_owned(),
            walk: forge::Walk::of(walk),
        };
        listing.receive(closed(hash, ask(query)?)?);
    }
    let mut storage = Storage::new(repo, hash, &mut ask);
    with_trees(
        &mut storage,
        listing.into_listed(),
        ShallowInfo::default(),
        &BTreeSet::new(),
        command,
        &mut read,
    )
}

fn shallow<A, R>(
    repo: &str,
    hash: HashKind,
    command: &Fetch,
    mut ask: A,
    mut read: R,
) -> Result<Fetched, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let mut listing = ShallowListing::of(
        &command.wants,
        &command.haves,
        command.deepen,
        &command.shallows,
    );
    while let Some(deep) = listing.pending() {
        let query = Query::Shallow {
            repo: repo.to_owned(),
            walk: deep_walk(deep),
        };
        listing.receive(deepened(hash, ask(query)?)?);
    }
    let boundary = ShallowInfo {
        shallow: listing.shallow().to_vec(),
        unshallow: listing.unshallow().to_vec(),
    };
    let cut: BTreeSet<Oid> = boundary
        .shallow
        .iter()
        .chain(&command.shallows)
        .copied()
        .collect();
    let mut storage = Storage::new(repo, hash, &mut ask);
    with_trees(
        &mut storage,
        listing.into_listed(),
        boundary,
        &cut,
        command,
        &mut read,
    )
}

fn deep_walk(deep: Deep) -> DeepWalk {
    let at = |pairs: &[(Oid, u32)]| -> Vec<(String, u32)> {
        pairs
            .iter()
            .map(|(id, depth)| (id.to_hex(), *depth))
            .collect()
    };
    DeepWalk {
        walk: forge::Walk::of(deep.walk),
        deepen: deep.deepen,
        client_shallows: deep.client_shallows.iter().map(Oid::to_hex).collect(),
        depths: at(&deep.depths),
        frontier: at(&deep.frontier),
    }
}

fn foreign() -> Failure {
    Failure::Host("forge listed an id of another hash than the repository's".into())
}

fn oids_of(hash: HashKind, hexes: &[String]) -> Result<Vec<Oid>, Failure> {
    hexes
        .iter()
        .map(|hex| Oid::from_hex(git_hash(hash), hex).map_err(|_| foreign()))
        .collect()
}

fn depths_of(hash: HashKind, pairs: &[(String, u32)]) -> Result<Vec<(Oid, u32)>, Failure> {
    pairs
        .iter()
        .map(|(hex, depth)| {
            let id = Oid::from_hex(git_hash(hash), hex).map_err(|_| foreign())?;
            Ok((id, *depth))
        })
        .collect()
}

fn deep_of(hash: HashKind, walk: DeepWalk) -> Result<Deep, Failure> {
    Ok(Deep {
        walk: walk.walk.parse(hash).ok_or_else(foreign)?,
        deepen: walk.deepen,
        client_shallows: oids_of(hash, &walk.client_shallows)?,
        depths: depths_of(hash, &walk.depths)?,
        frontier: depths_of(hash, &walk.frontier)?,
    })
}

fn deepened(hash: HashKind, reply: Reply) -> Result<Deepened, Failure> {
    let Reply::Shallow {
        listed,
        next,
        shallow,
        unshallow,
    } = reply
    else {
        return Err(Failure::Host(
            "forge answered a shallow fetch's page with another reply".into(),
        ));
    };
    let listed = listed
        .iter()
        .map(|item| item.parse(hash).ok_or_else(foreign))
        .collect::<Result<_, _>>()?;
    Ok(Deepened {
        listed,
        next: deep_of(hash, next)?,
        shallow: oids_of(hash, &shallow)?,
        unshallow: oids_of(hash, &unshallow)?,
    })
}

fn with_trees<A, R>(
    storage: &mut Storage<A>,
    mut listed: Vec<Listed>,
    mut boundary: ShallowInfo,
    cut: &BTreeSet<Oid>,
    command: &Fetch,
    read: &mut R,
) -> Result<Fetched, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let hash = storage.hash();
    let mut commits = MemoryObjects::new(git_hash(hash));
    let ids: Vec<Oid> = listed
        .iter()
        .filter(|item| item.kind == Kind::Commit)
        .map(|item| item.id)
        .collect();
    let loose = held(&mut commits, &ids, storage, read)?;
    let listed_commits: BTreeSet<Oid> = ids.iter().copied().collect();
    let mut spool = Spool::new()?;
    for id in loose.iter().filter(|id| listed_commits.contains(id)) {
        spool.keep(&commits, *id)?;
    }
    let mut unlisted_parents = Vec::new();
    for id in ids.iter().filter(|id| !cut.contains(id)) {
        let parents = parsed(&commits, id)?.parents;
        if parents
            .iter()
            .any(|parent| !listed_commits.contains(parent))
        {
            unlisted_parents.push(*id);
        }
    }
    let boundaries = storage.boundaries(&unlisted_parents)?;
    let cut_here = |id: &Oid| cut.contains(id) || boundaries.contains(id);
    let mut parents = BTreeSet::new();
    for id in ids.iter().filter(|id| !cut_here(id)) {
        parents.extend(parsed(&commits, id)?.parents);
    }
    let outside: Vec<Oid> = parents
        .into_iter()
        .filter(|id| !matches!(commits.has(id), Ok(true)))
        .collect();
    held(&mut commits, &outside, storage, read)?;
    let compared_with = match ids.iter().any(cut_here) {
        true => tree_the_reader_holds(&mut commits, &command.haves, storage, read)?,
        false => None,
    };
    let mut trees = Trees::default();
    for item in &listed {
        match item.kind {
            Kind::Commit if cut_here(&item.id) => {
                let tree = parsed(&commits, &item.id)?.tree;
                trees.commit(tree, compared_with.into_iter().collect());
            }
            Kind::Commit => {
                let commit = parsed(&commits, &item.id)?;
                let parent_trees = commit
                    .parents
                    .iter()
                    .map(|parent| parsed(&commits, parent).map(|parent| parent.tree))
                    .collect::<Result<_, _>>()?;
                trees.commit(commit.tree, parent_trees);
            }
            Kind::Tree => trees.tree(item.id),
            Kind::Blob | Kind::Tag => {}
        }
    }
    while !trees.is_done() {
        let mut level = MemoryObjects::new(git_hash(hash));
        let loose = held(&mut level, &trees.wanted(), storage, read)?;
        trees
            .expand(&level)
            .map_err(|error| Failure::Host(format!("the trees: {error}")))?;
        for id in loose.iter().filter(|id| trees.lists(id)) {
            spool.keep(&level, *id)?;
        }
    }
    let in_trees = trees.listed_by_path().into_iter();
    listed.extend(in_trees.filter(|item| !(command.without_blobs && item.kind == Kind::Blob)));
    boundary.shallow.extend(boundaries);
    Ok(Fetched {
        listed,
        boundary,
        spool,
    })
}

fn tree_the_reader_holds<A, R>(
    commits: &mut MemoryObjects,
    haves: &[Oid],
    storage: &mut Storage<A>,
    read: &mut R,
) -> Result<Option<Oid>, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    for have in haves {
        match held(commits, &[*have], storage, read) {
            Ok(_) => return Ok(Some(parsed(commits, have)?.tree)),
            Err(Failure::Refused(refusal)) if refusal.reason == abi::reason::NOT_FOUND => {}
            Err(failure) => return Err(failure),
        }
    }
    Ok(None)
}

fn parsed(store: &MemoryObjects, id: &Oid) -> Result<Commit, Failure> {
    let object = store
        .get(id)
        .ok()
        .flatten()
        .ok_or_else(|| Failure::Host(format!("commit {id} was not read")))?;
    Commit::parse(&object.body, store.hash())
        .map_err(|error| Failure::Host(format!("commit {id}: {error}")))
}

fn closed(hash: HashKind, reply: Reply) -> Result<Closed, Failure> {
    let Reply::Closure { listed, next } = reply else {
        return Err(Failure::Host(format!(
            "forge answered a history with {reply:?}"
        )));
    };
    let listed = listed
        .iter()
        .map(|item| item.parse(hash).ok_or_else(foreign))
        .collect::<Result<_, _>>()?;
    let next = next.parse(hash).ok_or_else(foreign)?;
    Ok(Closed { listed, next })
}

pub use crate::entries::Planned;

pub fn stored<A>(
    repo: &str,
    hash: HashKind,
    fetched: Fetched,
    mut ask: A,
) -> Result<Planned, Failure>
where
    A: FnMut(Query) -> Result<Reply, Failure>,
{
    let Fetched {
        listed,
        boundary,
        spool,
    } = fetched;
    let mut storage = Storage::new(repo, hash, &mut ask);
    planned(&mut storage, &listed, boundary, spool)
}

type Arrived = (usize, Result<Option<Vec<u8>>, Failure>);
type Made = (usize, Result<Vec<u8>, Failure>);

pub fn packed<I>(
    hash: HashKind,
    command: &Fetch,
    planned: Planned,
    framed: I,
    sink: &mut dyn FnMut(&[u8]),
) -> Result<(), Failure>
where
    I: Iterator<Item = Result<Option<Vec<u8>>, Failure>> + Send,
{
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let Planned {
        boundary,
        spool,
        spooled,
        loose,
    } = planned;
    let loose = &loose;
    std::thread::scope(|scope| {
        let (work, queued) = mpsc::sync_channel::<Arrived>(cores);
        let queued = Arc::new(Mutex::new(queued));
        let (made, done) = mpsc::sync_channel::<Made>(cores);
        scope.spawn(move || {
            for arrived in framed.enumerate() {
                if work.send(arrived).is_err() {
                    return;
                }
            }
        });
        for _ in 0..cores {
            let (queued, made) = (Arc::clone(&queued), made.clone());
            scope.spawn(move || {
                while let Some((at, read)) = next_arrived(&queued) {
                    let entry = read.and_then(|framed| match loose.get(at) {
                        Some((id, kind)) => entry_of(hash, id, *kind, framed.as_deref()),
                        None => Err(Failure::Host(
                            "the node answered more blobs than were asked".into(),
                        )),
                    });
                    if made.send((at, entry)).is_err() {
                        return;
                    }
                }
            });
        }
        drop((made, queued));
        let mut entries = Entries {
            spool,
            spooled: spooled.into_iter(),
            asked: loose.len(),
            done,
            waiting: BTreeMap::new(),
            next: 0,
            failure: None,
        };
        let written = respond_shallow(command, &boundary, &mut entries, sink);
        let Entries { failure, .. } = entries;
        if let Some(failure) = failure {
            return Err(failure);
        }
        written.map_err(|error| Failure::Host(format!("the pack: {error}")))
    })
}

fn next_arrived(queued: &Mutex<mpsc::Receiver<Arrived>>) -> Option<Arrived> {
    queued.lock().ok()?.recv().ok()
}

struct Entries {
    spool: BufReader<File>,
    spooled: std::vec::IntoIter<usize>,
    asked: usize,
    done: mpsc::Receiver<Made>,
    waiting: BTreeMap<usize, Result<Vec<u8>, Failure>>,
    next: usize,
    failure: Option<Failure>,
}

impl Iterator for Entries {
    type Item = gitcore::Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.failure.is_some() {
            return None;
        }
        if let Some(len) = self.spooled.next() {
            let mut entry = vec![0; len];
            return Some(match self.spool.read_exact(&mut entry) {
                Ok(()) => Ok(entry),
                Err(error) => {
                    self.failure = Some(Failure::Host(format!("the packed entries: {error}")));
                    Err(GitError::Storage)
                }
            });
        }
        if self.next == self.asked {
            return None;
        }
        let made = loop {
            if let Some(made) = self.waiting.remove(&self.next) {
                break made;
            }
            match self.done.recv() {
                Ok((at, made)) => {
                    self.waiting.insert(at, made);
                }
                Err(_) => {
                    break Err(Failure::Host(format!(
                        "the node answered {} of the {} blobs asked",
                        self.next, self.asked
                    )));
                }
            }
        };
        self.next += 1;
        match made {
            Ok(entry) => Some(Ok(entry)),
            Err(failure) => {
                self.failure = Some(failure);
                Some(Err(GitError::Storage))
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let left = self.spooled.len() + self.asked - self.next;
        (left, Some(left))
    }
}

impl ExactSizeIterator for Entries {}

fn entry_of(
    hash: HashKind,
    id: &Oid,
    named: Option<Kind>,
    framed: Option<&[u8]>,
) -> Result<Vec<u8>, Failure> {
    let Some(framed) = framed else {
        return Err(Failure::Host(format!(
            "the node holds no blob for object {id}"
        )));
    };
    let blob = blob::id_of(hash, framed).map_err(|collision| Failure::Refused(collision.into()))?;
    let hashed = blob == forge::blob_id_of(id);
    let parsed = blob::parse(framed).filter(|_| hashed);
    let unread = || Failure::Host(format!("the node's blob for {id} does not hash to it"));
    let (header, body) = parsed.ok_or_else(unread)?;
    let kind = Kind::parse(header.kind.as_bytes()).map_err(|_| unread())?;
    if named.is_some_and(|named| named != kind) {
        return Err(Failure::Host(format!(
            "forge listed {id} as another kind than the node holds, a {}",
            header.kind
        )));
    }
    Ok(gitcore::pack::entry(kind, body))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gitcore::wire::pktline;
    use gitcore::wire::upload::{Command, parse_command};
    use gitcore::{Hash, Mode, Signature, Tree, TreeEntry};

    use super::*;
    use crate::forge::{Bounds, ObjectEntry, StoredEntry};

    fn default_bounds() -> Bounds {
        Bounds {
            max_object_size: 256 << 20,
            push_walk: 10_000,
            page_size: 128,
            tree_walk: 100_000,
        }
    }

    fn tree(store: &mut MemoryObjects, entries: &[(&str, Mode, Oid)]) -> Oid {
        let entries = entries
            .iter()
            .map(|(name, mode, id)| TreeEntry {
                mode: *mode,
                name: name.as_bytes().to_vec(),
                id: *id,
            })
            .collect();
        store
            .put(Kind::Tree, &Tree { entries }.serialize())
            .unwrap()
    }

    fn commit(store: &mut MemoryObjects, tree: Oid, parents: &[Oid], time: i64) -> Oid {
        let signature = Signature {
            name: b"Ada".to_vec(),
            email: b"ada@example.com".to_vec(),
            time,
            offset_minutes: 0,
        };
        let commit = Commit {
            tree,
            parents: parents.to_vec(),
            author: signature.clone(),
            committer: signature,
            extra: Vec::new(),
            message: b"step\n".to_vec(),
        };
        store.put(Kind::Commit, &commit.serialize()).unwrap()
    }

    fn history_of(store: &mut MemoryObjects) -> [Oid; 4] {
        let [a, b, c, d] = ["a\n", "b\n", "c\n", "d\n"]
            .map(|text| store.put(Kind::Blob, text.as_bytes()).unwrap());
        let file = Mode::Regular;
        let dir = Mode::Directory;
        let src = tree(store, &[("b", file, b)]);
        let top = tree(store, &[("a", file, a), ("src", dir, src)]);
        let root = commit(store, top, &[], 1);
        let src_c = tree(store, &[("b", file, b), ("c", file, c)]);
        let left = tree(store, &[("a", file, a), ("src", dir, src_c)]);
        let left = commit(store, left, &[root], 2);
        let right = tree(store, &[("a", file, d), ("src", dir, src)]);
        let right = commit(store, right, &[root], 3);
        let merged = tree(store, &[("a", file, d), ("src", dir, src_c)]);
        let merge = commit(store, merged, &[left, right], 4);
        [root, left, right, merge]
    }

    fn reachable(store: &MemoryObjects, commit: Oid) -> BTreeSet<Oid> {
        let body = |id: &Oid| store.get(id).unwrap().unwrap().body;
        let mut held = BTreeSet::from([commit]);
        let mut trees = vec![Commit::parse(&body(&commit), Hash::Sha1).unwrap().tree];
        while let Some(id) = trees.pop() {
            held.insert(id);
            for entry in Tree::parse(&body(&id), Hash::Sha1).unwrap().entries {
                match entry.mode {
                    Mode::Directory => trees.push(entry.id),
                    _ => {
                        held.insert(entry.id);
                    }
                }
            }
        }
        held
    }

    fn framed_of(store: &MemoryObjects) -> BTreeMap<BlobId, Vec<u8>> {
        store
            .ids()
            .map(|id| {
                let object = store.get(id).unwrap().unwrap();
                let framed = blob::frame(object.kind.as_str(), &object.body).unwrap();
                (forge::blob_id_of(id), framed)
            })
            .collect()
    }

    fn arriving(
        planned: &Planned,
        framed: &BTreeMap<BlobId, Vec<u8>>,
    ) -> impl Iterator<Item = Result<Option<Vec<u8>>, Failure>> + Send + use<> {
        let asked = planned.blob_ids();
        let blobs: Vec<_> = asked.iter().map(|id| Ok(framed.get(id).cloned())).collect();
        blobs.into_iter()
    }

    fn ids(fetched: &Fetched) -> BTreeSet<Oid> {
        fetched.listed.iter().map(|item| item.id).collect()
    }

    fn shallow_page(store: &MemoryObjects, walk: DeepWalk) -> Reply {
        let deep = deep_of(HashKind::Sha1, walk).unwrap();
        let page = gitcore::walk::shallow_history(store, deep, 2).unwrap();
        let hexes = |ids: &[Oid]| -> Vec<String> { ids.iter().map(Oid::to_hex).collect() };
        Reply::Shallow {
            listed: page.listed.into_iter().map(forge::Listed::of).collect(),
            next: deep_walk(page.next),
            shallow: hexes(&page.shallow),
            unshallow: hexes(&page.unshallow),
        }
    }

    fn closure_page(closed: Closed) -> Reply {
        Reply::Closure {
            listed: closed.listed.into_iter().map(forge::Listed::of).collect(),
            next: forge::Walk::of(closed.next),
        }
    }

    fn held_alone(store: &MemoryObjects, hex: &str) -> bool {
        let id = Oid::from_hex(Hash::Sha1, hex).unwrap();
        let body = store.get(&id).unwrap().unwrap().body;
        let commit = Commit::parse(&body, Hash::Sha1).unwrap();
        gitcore::walk::held_without_parents(store, &commit.parents).unwrap()
    }

    fn answered(store: &MemoryObjects, query: Query) -> Result<Reply, Failure> {
        let walked = |walk: forge::Walk| walk.parse(HashKind::Sha1).unwrap();
        Ok(match query {
            Query::Shallow { walk, .. } => shallow_page(store, walk),
            Query::History { walk, .. } => {
                closure_page(gitcore::walk::history(store, walked(walk), 2).unwrap())
            }
            Query::Bounds => Reply::Bounds {
                bounds: default_bounds(),
            },
            Query::Boundaries { oids, .. } => Reply::Boundaries {
                boundaries: oids
                    .into_iter()
                    .filter(|hex| held_alone(store, hex))
                    .collect(),
            },
            Query::Entries { oids, .. } => Reply::Entries {
                entries: oids
                    .into_iter()
                    .map(|oid| ObjectEntry {
                        oid,
                        stored: StoredEntry::Loose,
                    })
                    .collect(),
            },
            query => panic!("a fetch asks no {query:?}"),
        })
    }

    fn closure_of(store: &MemoryObjects, fetch: &Fetch) -> BTreeSet<Oid> {
        let mut listing = Listing::of(&fetch.wants, &fetch.haves);
        while let Some(walk) = listing.pending() {
            listing.receive(gitcore::walk::closure(store, walk, 2).unwrap());
        }
        listing
            .into_listed()
            .into_iter()
            .map(|item| item.id)
            .collect()
    }

    fn fetch_of(wants: &[Oid], haves: &[Oid], deepen: Option<u32>) -> Fetch {
        let mut request = Vec::new();
        pktline::push_line(&mut request, b"command=fetch");
        pktline::push_line(&mut request, b"object-format=sha1");
        request.extend_from_slice(pktline::delim());
        for want in wants {
            pktline::push_line(&mut request, format!("want {want}").as_bytes());
        }
        for have in haves {
            pktline::push_line(&mut request, format!("have {have}").as_bytes());
        }
        if let Some(depth) = deepen {
            pktline::push_line(&mut request, format!("deepen {depth}").as_bytes());
        }
        pktline::push_line(&mut request, b"done");
        request.extend_from_slice(pktline::flush());
        let Ok(Some(Command::Fetch(fetch))) = parse_command(&request, Hash::Sha1) else {
            panic!("a fetch");
        };
        fetch
    }

    #[test]
    fn a_history_and_the_trees_read_from_the_node_list_what_a_closure_lists() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, left, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let mut reads = 0;
        let mut read = |ids: &[BlobId]| {
            reads += 1;
            Ok(ids.iter().map(|id| framed.get(id).cloned()).collect())
        };
        for haves in [vec![], vec![root], vec![left]] {
            let fetch = fetch_of(&[merge], &haves, None);
            let split = listed(
                "p",
                HashKind::Sha1,
                &fetch,
                |r| answered(&store, r),
                &mut read,
            );
            assert_eq!(
                ids(&split.unwrap()),
                closure_of(&store, &fetch),
                "haves {haves:?}"
            );
        }
        assert!(reads > 0);
    }

    #[test]
    fn a_fetch_without_blobs_lists_every_commit_and_tree_and_the_blobs_it_names() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, left, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let is_blob = |id: &Oid| store.get(id).unwrap().unwrap().kind == Kind::Blob;
        let blobs: Vec<Oid> = store.ids().filter(|id| is_blob(id)).copied().collect();
        let cases = [
            (vec![merge], vec![], None),
            (vec![merge], vec![left], None),
            (vec![merge], vec![root], Some(1)),
            (vec![merge, blobs[0]], vec![], None),
            (blobs.clone(), vec![], None),
        ];
        for (wants, haves, deepen) in cases {
            let whole = fetch_of(&wants, &haves, deepen);
            let without = Fetch {
                without_blobs: true,
                ..whole.clone()
            };
            let listed_for = |fetch: &Fetch| {
                let fetched = listed("p", HashKind::Sha1, fetch, |r| answered(&store, r), read);
                ids(&fetched.unwrap())
            };
            let mut expected = listed_for(&whole);
            expected.retain(|id| wants.contains(id) || !is_blob(id));
            assert_eq!(listed_for(&without), expected, "{whole:?}");
        }
    }

    fn seeded(store: &MemoryObjects, tip: Oid) -> MemoryObjects {
        let mut seed = MemoryObjects::new(Hash::Sha1);
        for id in reachable(store, tip) {
            let object = store.get(&id).unwrap().unwrap();
            seed.put(object.kind, &object.body).unwrap();
        }
        seed
    }

    #[test]
    fn a_whole_fetch_of_a_commit_held_without_its_parents_names_it_shallow() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [_, _, _, merge] = history_of(&mut store);
        let seed = seeded(&store, merge);
        let framed = framed_of(&seed);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let fetch = fetch_of(&[merge], &[], None);
        let fetched = listed("p", HashKind::Sha1, &fetch, |r| answered(&seed, r), read).unwrap();
        assert_eq!(ids(&fetched), reachable(&store, merge));
        assert_eq!(fetched.boundary.shallow, vec![merge]);
        let mut response = Vec::new();
        let mut sink = |chunk: &[u8]| response.extend_from_slice(chunk);
        let planned = stored("p", HashKind::Sha1, fetched, |r| answered(&seed, r)).unwrap();
        let arriving = arriving(&planned, &framed);
        packed(HashKind::Sha1, &fetch, planned, arriving, &mut sink).unwrap();
        let text = String::from_utf8_lossy(&response);
        let info = text.find("shallow-info").expect("a shallow-info section");
        assert!(text[info..].contains(&format!("shallow {merge}")));
        assert!(info < text.find("packfile").expect("a packfile section"));
    }

    #[test]
    fn what_forge_refuses_of_a_fetch_reaches_git_as_forge_said_it() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, _, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let said = abi::Refusal::new(abi::reason::INVALID_INPUT, "forge walks no such commit");
        let asks_history = |query: &Query| matches!(query, Query::History { .. });
        let asks_shallow = |query: &Query| matches!(query, Query::Shallow { .. });
        let asks_boundaries = |query: &Query| matches!(query, Query::Boundaries { .. });
        let whole = fetch_of(&[merge], &[root], None);
        let deep = fetch_of(&[merge], &[], Some(1));
        type Refuses = fn(&Query) -> bool;
        let refusing: [(&Fetch, Refuses); 3] = [
            (&whole, asks_history),
            (&deep, asks_shallow),
            (&whole, asks_boundaries),
        ];
        for (fetch, refuses) in refusing {
            let ask = |query: Query| match refuses(&query) {
                true => Err(Failure::Refused(said.clone())),
                false => answered(&store, query),
            };
            let refused = listed("p", HashKind::Sha1, fetch, ask, read);
            assert!(matches!(refused, Err(Failure::Refused(refusal)) if refusal == said));
        }
    }

    #[test]
    fn a_fetch_with_a_depth_lists_what_lies_within_it_and_names_the_boundary() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, left, right, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let ask = |request| answered(&store, request);
        let one_deep = fetch_of(&[merge], &[], Some(1));
        let one = listed("p", HashKind::Sha1, &one_deep, ask, read).unwrap();
        assert_eq!(ids(&one), reachable(&store, merge));
        assert_eq!(one.boundary.shallow, vec![merge]);
        let two = listed(
            "p",
            HashKind::Sha1,
            &fetch_of(&[merge], &[], Some(2)),
            ask,
            read,
        )
        .unwrap();
        let within: BTreeSet<Oid> = [merge, left, right]
            .into_iter()
            .flat_map(|id| reachable(&store, id))
            .collect();
        assert_eq!(ids(&two), within);
        assert!(!ids(&two).contains(&root));
        let boundary: BTreeSet<Oid> = two.boundary.shallow.iter().copied().collect();
        assert_eq!(boundary, BTreeSet::from([left, right]));
        let mut response = Vec::new();
        let mut sink = |chunk: &[u8]| response.extend_from_slice(chunk);
        let planned = stored("p", HashKind::Sha1, one, |r| answered(&store, r)).unwrap();
        let arriving = arriving(&planned, &framed);
        packed(HashKind::Sha1, &one_deep, planned, arriving, &mut sink).unwrap();
        let text = String::from_utf8_lossy(&response);
        let info = text.find("shallow-info").expect("a shallow-info section");
        assert!(text[info..].contains(&format!("shallow {merge}")));
        assert!(info < text.find("packfile").expect("a packfile section"));
    }

    #[test]
    fn a_depth_lists_only_what_a_commit_the_reader_holds_has_not() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [_, left, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let pushed_nowhere = Oid::from_hex(Hash::Sha1, "ab".repeat(20)).unwrap();
        let not_held = abi::Refusal::new(abi::reason::NOT_FOUND, "forge holds no such object");
        let asks_it = |query: &Query| match query {
            Query::Entries { oids, .. } => oids.contains(&pushed_nowhere.to_hex()),
            _ => false,
        };
        let ask = |query: Query| match asks_it(&query) {
            true => Err(Failure::Refused(not_held.clone())),
            false => answered(&store, query),
        };
        let fetch = fetch_of(&[merge], &[pushed_nowhere, left], Some(1));
        let fetched = listed("p", HashKind::Sha1, &fetch, ask, read).unwrap();
        let moved: BTreeSet<Oid> = reachable(&store, merge)
            .difference(&reachable(&store, left))
            .copied()
            .collect();
        assert_eq!(ids(&fetched), moved);
        assert_eq!(fetched.boundary.shallow, vec![merge]);
    }

    #[test]
    fn a_fetch_asks_the_node_for_each_object_once_and_for_the_versions_of_a_file_together() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [_, _, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let mut read = Vec::new();
        let reading = |ids: &[BlobId]| {
            read.extend_from_slice(ids);
            Ok(ids.iter().map(|id| framed.get(id).cloned()).collect())
        };
        let fetch = fetch_of(&[merge], &[], None);
        let ask = |r| answered(&store, r);
        let fetched = listed("p", HashKind::Sha1, &fetch, ask, reading).unwrap();
        let expected = ids(&fetched);
        let planned = stored("p", HashKind::Sha1, fetched, ask).unwrap();
        assert_eq!(planned.objects(), expected.len());
        let [a, b, c, d] = ["a\n", "b\n", "c\n", "d\n"]
            .map(|text| store.put(Kind::Blob, text.as_bytes()).unwrap());
        let newest_of_a_first = [d, a, b, c].map(|id| forge::blob_id_of(&id));
        assert_eq!(planned.blob_ids(), newest_of_a_first);
        read.extend(planned.blob_ids());
        let once: BTreeSet<BlobId> = read.iter().copied().collect();
        assert_eq!(once.len(), read.len());
        let arriving = arriving(&planned, &framed);
        let mut response = Vec::new();
        let mut sink = |chunk: &[u8]| response.extend_from_slice(chunk);
        packed(HashKind::Sha1, &fetch, planned, arriving, &mut sink).unwrap();
        let limits = gitcore::pack::Limits::generous();
        let sent =
            gitcore::pack::index(&pack_of(&response), Hash::Sha1, &limits, |_| Ok(None)).unwrap();
        let sent: BTreeSet<Oid> = sent.iter().map(|entry| entry.id).collect();
        assert_eq!(sent, expected);
    }

    #[test]
    fn an_answer_that_stops_short_or_breaks_fails_the_pack() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [_, _, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let fetch = fetch_of(&[merge], &[], None);
        let planned = || {
            let ask = |r| answered(&store, r);
            let fetched = listed("p", HashKind::Sha1, &fetch, ask, read).unwrap();
            stored("p", HashKind::Sha1, fetched, ask).unwrap()
        };
        let mut sink = |_: &[u8]| {};
        let whole = planned();
        let short = arriving(&whole, &framed).take(whole.blob_ids().len() - 1);
        let Err(Failure::Host(why)) = packed(HashKind::Sha1, &fetch, whole, short, &mut sink)
        else {
            panic!("a short answer wrote a pack");
        };
        assert!(why.contains("blobs asked"), "{why}");
        let whole = planned();
        let cut = arriving(&whole, &framed)
            .enumerate()
            .map(|(at, read)| match at {
                2 => Err(Failure::Host("cut".into())),
                _ => read,
            });
        let failed = packed(HashKind::Sha1, &fetch, whole, cut, &mut sink);
        assert_eq!(failed, Err(Failure::Host("cut".into())));
    }

    type Packs = BTreeMap<Oid, (Kind, Option<Oid>, Vec<u8>)>;

    fn packing_forge(store: &MemoryObjects, packs: &Packs, query: Query) -> Result<Reply, Failure> {
        let (oids, mut from) = match query {
            Query::Bounds => {
                let bounds = Bounds {
                    tree_walk: 2,
                    ..default_bounds()
                };
                return Ok(Reply::Bounds { bounds });
            }
            Query::Entries {
                oids,
                first_entry_from,
                ..
            } => (oids, first_entry_from),
            query => return answered(store, query),
        };
        let mut budget = 7;
        let mut entries = Vec::new();
        for oid in oids {
            let id = Oid::from_hex(Hash::Sha1, &oid).unwrap();
            let Some((kind, base, entry)) = packs.get(&id) else {
                entries.push(ObjectEntry {
                    oid,
                    stored: StoredEntry::Loose,
                });
                continue;
            };
            if budget == 0 {
                break;
            }
            let start = from as usize;
            let end = entry.len().min(start + budget);
            budget -= end - start;
            entries.push(ObjectEntry {
                oid,
                stored: StoredEntry::Packed {
                    kind: (*kind).into(),
                    base: base.map(|base| base.to_hex()),
                    entry_len: entry.len() as u64,
                    from,
                    bytes: entry[start..end].to_vec(),
                },
            });
            if end < entry.len() {
                break;
            }
            from = 0;
        }
        Ok(Reply::Entries { entries })
    }

    fn entry_header(type_code: u8, size: usize) -> Vec<u8> {
        let mut header = Vec::new();
        let mut byte = (type_code << 4) | (size & 0x0f) as u8;
        let mut rest = size >> 4;
        while rest > 0 {
            header.push(byte | 0x80);
            byte = (rest & 0x7f) as u8;
            rest >>= 7;
        }
        header.push(byte);
        header
    }

    fn varint(mut value: usize, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push((value & 0x7f) as u8 | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    fn delta_entry(store: &MemoryObjects, id: &Oid, base: &Oid, by_offset: bool) -> Vec<u8> {
        use std::io::Write as _;
        let body = |id: &Oid| store.get(id).unwrap().unwrap().body;
        let (base_body, result) = (body(base), body(id));
        let mut delta = Vec::new();
        varint(base_body.len(), &mut delta);
        varint(result.len(), &mut delta);
        let common = base_body
            .iter()
            .zip(&result)
            .take_while(|(a, b)| a == b)
            .count()
            .min(255);
        if common > 0 {
            delta.extend([0x90, common as u8]);
        }
        for chunk in result[common..].chunks(127) {
            delta.push(chunk.len() as u8);
            delta.extend_from_slice(chunk);
        }
        let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        zlib.write_all(&delta).unwrap();
        let mut entry = entry_header(if by_offset { 6 } else { 7 }, delta.len());
        if by_offset {
            entry.push(0x05);
        } else {
            entry.extend_from_slice(base.as_bytes());
        }
        entry.extend(zlib.finish().unwrap());
        entry
    }

    fn whole_entry(store: &MemoryObjects, id: &Oid) -> (Kind, Option<Oid>, Vec<u8>) {
        let object = store.get(id).unwrap().unwrap();
        (
            object.kind,
            None,
            gitcore::pack::entry(object.kind, &object.body),
        )
    }

    fn pack_of(response: &[u8]) -> Vec<u8> {
        let mut pack = Vec::new();
        let mut in_pack = false;
        for pkt in pktline::Reader::new(response) {
            let pktline::Pkt::Data(data) = pkt.unwrap() else {
                continue;
            };
            let is_pack_data = in_pack && data.first() == Some(&1);
            if is_pack_data {
                pack.extend_from_slice(&data[1..]);
            }
            in_pack |= data == b"packfile\n";
        }
        pack
    }

    fn tree_of(store: &MemoryObjects, commit: &Oid) -> Oid {
        parsed(store, commit).unwrap().tree
    }

    #[test]
    fn packed_objects_read_for_the_trees_and_travel_into_the_pack_with_their_bases() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, left, _, merge] = history_of(&mut store);
        let outside = store.put(Kind::Blob, b"c\nand more besides\n").unwrap();
        let [b, c] = ["b\n", "c\n"].map(|text| store.put(Kind::Blob, text.as_bytes()).unwrap());
        let (top, left_tree, merged) = (
            tree_of(&store, &root),
            tree_of(&store, &left),
            tree_of(&store, &merge),
        );
        let packs = Packs::from([
            (root, whole_entry(&store, &root)),
            (top, whole_entry(&store, &top)),
            (
                merged,
                (
                    Kind::Tree,
                    Some(left_tree),
                    delta_entry(&store, &merged, &left_tree, false),
                ),
            ),
            (
                c,
                (
                    Kind::Blob,
                    Some(outside),
                    delta_entry(&store, &c, &outside, false),
                ),
            ),
            (b, (Kind::Blob, Some(c), delta_entry(&store, &b, &c, true))),
        ]);
        let framed: BTreeMap<BlobId, Vec<u8>> = framed_of(&store)
            .into_iter()
            .filter(|(id, _)| !packs.keys().any(|packed| forge::blob_id_of(packed) == *id))
            .collect();
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let ask = |r| packing_forge(&store, &packs, r);
        let fetch = fetch_of(&[merge], &[], None);
        let fetched = listed("p", HashKind::Sha1, &fetch, ask, read).unwrap();
        let every = framed_of(&store);
        let loose = listed(
            "p",
            HashKind::Sha1,
            &fetch,
            |r| answered(&store, r),
            |ids: &[BlobId]| Ok(ids.iter().map(|id| every.get(id).cloned()).collect()),
        )
        .unwrap();
        assert_eq!(ids(&fetched), ids(&loose));
        let mut expected = ids(&fetched);
        expected.insert(outside);
        let planned = stored("p", HashKind::Sha1, fetched, ask).unwrap();
        let asked: BTreeSet<BlobId> = planned.blob_ids().into_iter().collect();
        assert!(asked.contains(&forge::blob_id_of(&outside)));
        assert!(
            packs
                .keys()
                .all(|id| !asked.contains(&forge::blob_id_of(id)))
        );
        let arriving = arriving(&planned, &framed);
        let mut response = Vec::new();
        let mut sink = |chunk: &[u8]| response.extend_from_slice(chunk);
        packed(HashKind::Sha1, &fetch, planned, arriving, &mut sink).unwrap();
        let limits = gitcore::pack::Limits::generous();
        let sent =
            gitcore::pack::index(&pack_of(&response), Hash::Sha1, &limits, |_| Ok(None)).unwrap();
        assert_eq!(
            sent.iter().map(|entry| entry.id).collect::<BTreeSet<_>>(),
            expected
        );
        let base_of = |id: Oid| sent.iter().find(|entry| entry.id == id).unwrap().base;
        assert_eq!(base_of(merged), Some(left_tree));
        assert_eq!(base_of(c), Some(outside));
        assert_eq!(base_of(b), Some(c));
        assert_eq!(base_of(root), None);
    }

    #[test]
    fn trees_whose_deltas_name_each_other_never_resolve_and_fail_the_fetch() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, left, _, merge] = history_of(&mut store);
        let (top, left_tree) = (tree_of(&store, &root), tree_of(&store, &left));
        let packs = Packs::from([
            (
                top,
                (
                    Kind::Tree,
                    Some(left_tree),
                    delta_entry(&store, &top, &left_tree, false),
                ),
            ),
            (
                left_tree,
                (
                    Kind::Tree,
                    Some(top),
                    delta_entry(&store, &left_tree, &top, false),
                ),
            ),
        ]);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let fetch = fetch_of(&[merge], &[], None);
        let failed = listed(
            "p",
            HashKind::Sha1,
            &fetch,
            |r| packing_forge(&store, &packs, r),
            read,
        );
        let Err(Failure::Host(why)) = failed else {
            panic!("deltas naming each other resolved");
        };
        assert!(why.contains("never resolve"), "{why}");
    }
}
