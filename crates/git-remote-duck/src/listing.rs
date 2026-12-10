// A git fetch answered from forge and a node's blobs: forge lists the commits (History, else
// Closure; Shallow for a depth), which it holds without their parents (Boundaries) and how each
// object is stored (Entries); packed entries go as stored, loose ones as the node's bytes arrive.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, mpsc};

use abi::{BlobId, HashKind, reason};
use borsh::{BorshDeserialize, BorshSerialize};
use forge_contract::{Query, Reply};
use gitcore::walk::{Closed, Deep, Deepened, Listed, Listing, ShallowListing, Trees};
use gitcore::wire::upload::{Fetch, ShallowInfo, respond_shallow};
use gitcore::{Commit, Error as GitError, Hash, Kind, MemoryObjects, Objects, Oid};

use crate::Failure;
use crate::entries::{Storage, held, planned};

pub fn git_hash(hash: HashKind) -> Hash {
    match hash {
        HashKind::Sha1 => Hash::Sha1,
        HashKind::Sha256 => Hash::Sha256,
    }
}

const HISTORY: u8 = 24;

fn history(repo: &str, walk: gitcore::walk::Walk) -> Vec<u8> {
    let mut request = vec![HISTORY];
    request.extend(abi::encode(&(
        repo.to_owned(),
        forge_contract::Walk::of(walk),
    )));
    request
}

const SHALLOW: u8 = 25;
const SHALLOW_PAGE: u8 = 22;

#[derive(BorshSerialize, BorshDeserialize)]
struct DeepWalk {
    walk: forge_contract::Walk,
    deepen: Option<u32>,
    client_shallows: Vec<String>,
    depths: Vec<(String, u32)>,
    frontier: Vec<(String, u32)>,
}

#[derive(BorshSerialize, BorshDeserialize)]
struct ShallowPage {
    _height: u64,
    listed: Vec<forge_contract::Listed>,
    next: DeepWalk,
    shallow: Vec<String>,
    unshallow: Vec<String>,
}

pub struct Fetched {
    pub listed: Vec<Listed>,
    pub boundary: ShallowInfo,
}

impl Fetched {
    fn whole(listed: Vec<Listed>) -> Fetched {
        Fetched {
            listed,
            boundary: ShallowInfo::default(),
        }
    }
}

pub fn listed<A, R>(
    repo: &str,
    hash: HashKind,
    command: &Fetch,
    mut ask: A,
    mut read: R,
) -> Result<Fetched, Failure>
where
    A: FnMut(Vec<u8>) -> Result<Vec<u8>, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let shallow_client = command.deepen.is_some() || !command.shallows.is_empty();
    if shallow_client {
        return shallow(repo, hash, command, ask, read);
    }
    let mut listing = Listing::of(&command.wants, &command.haves);
    let mut first = true;
    while let Some(walk) = listing.pending() {
        match ask(history(repo, walk)) {
            Ok(answer) => listing.receive(closed(hash, &answer)?),
            Err(Failure::Refused(refusal)) if first && refusal.reason == reason::INVALID_INPUT => {
                return closure(repo, hash, command, ask).map(Fetched::whole);
            }
            Err(failure) => return Err(failure),
        }
        first = false;
    }
    let mut storage = Storage::new(repo, hash, &mut ask);
    let (listed, shallow) = with_trees(
        &mut storage,
        listing.into_listed(),
        &BTreeSet::new(),
        &mut read,
    )?;
    Ok(Fetched {
        listed,
        boundary: ShallowInfo {
            shallow,
            unshallow: Vec::new(),
        },
    })
}

fn shallow<A, R>(
    repo: &str,
    hash: HashKind,
    command: &Fetch,
    mut ask: A,
    mut read: R,
) -> Result<Fetched, Failure>
where
    A: FnMut(Vec<u8>) -> Result<Vec<u8>, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let mut listing = ShallowListing::of(
        &command.wants,
        &command.haves,
        command.deepen,
        &command.shallows,
    );
    let mut first = true;
    while let Some(deep) = listing.pending() {
        match ask(shallow_request(repo, deep)) {
            Ok(answer) => listing.receive(deepened(hash, &answer)?),
            Err(Failure::Refused(refusal)) if first && refusal.reason == reason::INVALID_INPUT => {
                return Err(Failure::Host(format!(
                    "forge here serves no shallow fetch ({refusal}): fetch without --depth"
                )));
            }
            Err(failure) => return Err(failure),
        }
        first = false;
    }
    let mut boundary = ShallowInfo {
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
    let (listed, held_shallow) = with_trees(&mut storage, listing.into_listed(), &cut, &mut read)?;
    boundary.shallow.extend(held_shallow);
    Ok(Fetched { listed, boundary })
}

fn shallow_request(repo: &str, deep: Deep) -> Vec<u8> {
    let mut request = vec![SHALLOW];
    request.extend(abi::encode(&(repo.to_owned(), deep_walk(deep))));
    request
}

fn deep_walk(deep: Deep) -> DeepWalk {
    let at = |pairs: &[(Oid, u32)]| -> Vec<(String, u32)> {
        pairs
            .iter()
            .map(|(id, depth)| (id.to_hex(), *depth))
            .collect()
    };
    DeepWalk {
        walk: forge_contract::Walk::of(deep.walk),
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

fn deepened(hash: HashKind, answer: &[u8]) -> Result<Deepened, Failure> {
    let Some((&SHALLOW_PAGE, page)) = answer.split_first() else {
        return Err(Failure::Host(
            "forge answered a shallow fetch's page with another reply".into(),
        ));
    };
    let page: ShallowPage = abi::decode(page).map_err(Failure::Refused)?;
    let listed = page
        .listed
        .iter()
        .map(|item| item.parse(hash).ok_or_else(foreign))
        .collect::<Result<_, _>>()?;
    Ok(Deepened {
        listed,
        next: deep_of(hash, page.next)?,
        shallow: oids_of(hash, &page.shallow)?,
        unshallow: oids_of(hash, &page.unshallow)?,
    })
}

fn closure(
    repo: &str,
    hash: HashKind,
    command: &Fetch,
    mut ask: impl FnMut(Vec<u8>) -> Result<Vec<u8>, Failure>,
) -> Result<Vec<Listed>, Failure> {
    let mut listing = Listing::of(&command.wants, &command.haves);
    while let Some(walk) = listing.pending() {
        let query = Query::Closure {
            repo: repo.to_owned(),
            walk: forge_contract::Walk::of(walk),
        };
        listing.receive(closed(hash, &ask(abi::encode(&query))?)?);
    }
    Ok(listing.into_listed())
}

fn with_trees<A, R>(
    storage: &mut Storage<A>,
    listed: Vec<Listed>,
    cut: &BTreeSet<Oid>,
    read: &mut R,
) -> Result<(Vec<Listed>, Vec<Oid>), Failure>
where
    A: FnMut(Vec<u8>) -> Result<Vec<u8>, Failure>,
    R: FnMut(&[BlobId]) -> Result<Vec<Option<Vec<u8>>>, Failure>,
{
    let hash = storage.hash();
    let mut commits = MemoryObjects::new(git_hash(hash));
    let ids: Vec<Oid> = listed
        .iter()
        .filter(|item| item.kind == Kind::Commit)
        .map(|item| item.id)
        .collect();
    held(&mut commits, &ids, storage, read)?;
    let listed_commits: BTreeSet<Oid> = ids.iter().copied().collect();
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
    let mut trees = Trees::default();
    for item in &listed {
        match item.kind {
            Kind::Commit if cut_here(&item.id) => {
                trees.commit(parsed(&commits, &item.id)?.tree, Vec::new());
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
        held(&mut level, &trees.wanted(), storage, read)?;
        trees
            .expand(&level)
            .map_err(|error| Failure::Host(format!("the trees: {error}")))?;
    }
    let mut all = listed;
    all.extend(trees.into_listed());
    Ok((all, boundaries.into_iter().collect()))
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

fn closed(hash: HashKind, answer: &[u8]) -> Result<Closed, Failure> {
    let reply: Reply = abi::decode(answer).map_err(Failure::Refused)?;
    let Reply::Closure { listed, next, .. } = reply else {
        return Err(Failure::Host(format!(
            "forge answered a closure with {reply:?}"
        )));
    };
    let foreign =
        || Failure::Host("forge listed an id of another hash than the repository's".into());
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
    fetched: &Fetched,
    mut ask: A,
) -> Result<Planned, Failure>
where
    A: FnMut(Vec<u8>) -> Result<Vec<u8>, Failure>,
{
    planned(&mut Storage::new(repo, hash, &mut ask), &fetched.listed)
}

type Arrived = (usize, Result<Option<Vec<u8>>, Failure>);
type Made = (usize, Result<Vec<u8>, Failure>);

pub fn packed<I>(
    hash: HashKind,
    command: &Fetch,
    fetched: &Fetched,
    planned: Planned,
    framed: I,
    sink: &mut dyn FnMut(&[u8]),
) -> Result<(), Failure>
where
    I: Iterator<Item = Result<Option<Vec<u8>>, Failure>> + Send,
{
    let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let Planned {
        spool,
        packed,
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
            spooled: packed.into_iter(),
            asked: loose.len(),
            done,
            waiting: BTreeMap::new(),
            next: 0,
            failure: None,
        };
        let written = respond_shallow(command, &fetched.boundary, &mut entries, sink);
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
    let hashed = blob == forge_contract::blob_id_of(id);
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
    use gitcore::{Mode, Signature, Tree, TreeEntry};

    use super::*;

    fn default_bounds() -> forge_contract::Bounds {
        forge_contract::Bounds {
            max_objects: 1_000_000,
            max_delta_depth: 64,
            max_object_size: 256 << 20,
            push_walk: 10_000,
            fetch_walk: 1_000_000,
            merge_cost: 1024,
            page_size: 128,
            log_walk: 10_000,
            tree_walk: 1024,
            diff_bytes: 32 << 20,
            blob_bytes: 256 << 10,
            record_bytes: 64 << 10,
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
                (forge_contract::blob_id_of(id), framed)
            })
            .collect()
    }

    fn ids(fetched: &Fetched) -> BTreeSet<Oid> {
        fetched.listed.iter().map(|item| item.id).collect()
    }

    fn refused() -> Result<Vec<u8>, Failure> {
        let refusal = abi::Refusal::new(reason::INVALID_INPUT, "forge: query did not decode");
        Err(Failure::Refused(refusal))
    }

    fn shallow_forge(store: &MemoryObjects, request: &[u8]) -> Result<Vec<u8>, Failure> {
        let (_, walk): (String, DeepWalk) = abi::decode(request).unwrap();
        let deep = deep_of(HashKind::Sha1, walk).unwrap();
        let page = gitcore::walk::shallow_history(store, deep, 2).unwrap();
        let hexes = |ids: &[Oid]| -> Vec<String> { ids.iter().map(Oid::to_hex).collect() };
        let page = ShallowPage {
            _height: 1,
            listed: page
                .listed
                .into_iter()
                .map(forge_contract::Listed::of)
                .collect(),
            next: deep_walk(page.next),
            shallow: hexes(&page.shallow),
            unshallow: hexes(&page.unshallow),
        };
        let mut answer = vec![SHALLOW_PAGE];
        answer.extend(abi::encode(&page));
        Ok(answer)
    }

    fn forge(
        store: &MemoryObjects,
        knows_history: bool,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, Failure> {
        if request[0] == SHALLOW {
            if !knows_history {
                return refused();
            }
            return shallow_forge(store, &request[1..]);
        }
        let (walk, whole) = if request[0] == HISTORY {
            if !knows_history {
                return refused();
            }
            let (_, walk): (String, forge_contract::Walk) = abi::decode(&request[1..]).unwrap();
            (walk, false)
        } else {
            match abi::decode(&request).unwrap() {
                Query::Closure { walk, .. } => (walk, true),
                Query::Bounds => {
                    return Ok(abi::encode(&Reply::Bounds {
                        height: 1,
                        bounds: default_bounds(),
                    }));
                }
                Query::Boundaries { oids, .. } => {
                    let boundaries = oids
                        .into_iter()
                        .filter(|hex| {
                            let id = Oid::from_hex(Hash::Sha1, hex).unwrap();
                            let body = store.get(&id).unwrap().unwrap().body;
                            let commit = Commit::parse(&body, Hash::Sha1).unwrap();
                            gitcore::walk::held_without_parents(store, &commit).unwrap()
                        })
                        .collect();
                    return Ok(abi::encode(&Reply::Boundaries {
                        height: 1,
                        boundaries,
                    }));
                }
                Query::Entries { oids, .. } => {
                    let entries = oids
                        .into_iter()
                        .map(|oid| forge_contract::ObjectEntry {
                            oid,
                            stored: forge_contract::StoredEntry::Loose,
                        })
                        .collect();
                    return Ok(abi::encode(&Reply::Entries { height: 1, entries }));
                }
                query => panic!("a fetch asks no {query:?}"),
            }
        };
        let walk = walk.parse(HashKind::Sha1).unwrap();
        let closed = if whole {
            gitcore::walk::closure(store, walk, 2)
        } else {
            gitcore::walk::history(store, walk, 2)
        }
        .unwrap();
        Ok(abi::encode(&Reply::Closure {
            height: 1,
            listed: closed
                .listed
                .into_iter()
                .map(forge_contract::Listed::of)
                .collect(),
            next: forge_contract::Walk::of(closed.next),
        }))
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
            let whole = listed(
                "p",
                HashKind::Sha1,
                &fetch,
                |r| forge(&store, false, r),
                &mut read,
            );
            let split = listed(
                "p",
                HashKind::Sha1,
                &fetch,
                |r| forge(&store, true, r),
                &mut read,
            );
            assert_eq!(
                ids(&split.unwrap()),
                ids(&whole.unwrap()),
                "haves {haves:?}"
            );
        }
        assert!(reads > 0);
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
        let fetched = listed("p", HashKind::Sha1, &fetch, |r| forge(&seed, true, r), read).unwrap();
        assert_eq!(ids(&fetched), reachable(&store, merge));
        assert_eq!(fetched.boundary.shallow, vec![merge]);
        let mut response = Vec::new();
        let mut sink = |chunk: &[u8]| response.extend_from_slice(chunk);
        let planned = stored("p", HashKind::Sha1, &fetched, |r| forge(&seed, true, r)).unwrap();
        let arriving = planned
            .blob_ids()
            .into_iter()
            .map(|id| Ok(framed.get(&id).cloned()));
        packed(
            HashKind::Sha1,
            &fetch,
            &fetched,
            planned,
            arriving,
            &mut sink,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&response);
        let info = text.find("shallow-info").expect("a shallow-info section");
        assert!(text[info..].contains(&format!("shallow {merge}")));
        assert!(info < text.find("packfile").expect("a packfile section"));
    }

    #[test]
    fn a_forge_without_boundaries_holds_none_and_a_fetch_reads_on() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, _, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let fetch = fetch_of(&[merge], &[root], None);
        let knowing = listed(
            "p",
            HashKind::Sha1,
            &fetch,
            |r| forge(&store, true, r),
            read,
        )
        .unwrap();
        let older = |request: Vec<u8>| {
            let boundaries = request[0] != HISTORY
                && request[0] != SHALLOW
                && matches!(abi::decode(&request), Ok(Query::Boundaries { .. }));
            match boundaries {
                true => refused(),
                false => forge(&store, true, request),
            }
        };
        let without = listed("p", HashKind::Sha1, &fetch, older, read).unwrap();
        assert_eq!(ids(&without), ids(&knowing));
        assert!(without.boundary.shallow.is_empty());
        assert!(knowing.boundary.shallow.is_empty());
    }

    #[test]
    fn a_fetch_with_a_depth_lists_what_lies_within_it_and_names_the_boundary() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [root, left, right, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let ask = |request| forge(&store, true, request);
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
        let planned = stored("p", HashKind::Sha1, &one, |r| forge(&store, true, r)).unwrap();
        let arriving = planned
            .blob_ids()
            .into_iter()
            .map(|id| Ok(framed.get(&id).cloned()));
        packed(
            HashKind::Sha1,
            &one_deep,
            &one,
            planned,
            arriving,
            &mut sink,
        )
        .unwrap();
        let text = String::from_utf8_lossy(&response);
        let info = text.find("shallow-info").expect("a shallow-info section");
        assert!(text[info..].contains(&format!("shallow {merge}")));
        assert!(info < text.find("packfile").expect("a packfile section"));
    }

    #[test]
    fn a_forge_without_shallow_refuses_a_fetch_with_a_depth_and_never_sends_it_whole() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [_, _, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let fetch = fetch_of(&[merge], &[], Some(1));
        let refusal = listed(
            "p",
            HashKind::Sha1,
            &fetch,
            |r| forge(&store, false, r),
            read,
        );
        let Err(Failure::Host(why)) = refusal else {
            panic!("a fetch with a depth was answered without forge's Shallow");
        };
        assert!(why.contains("--depth"), "{why}");
    }

    #[test]
    fn a_pack_is_written_in_listed_order_as_blobs_arrive_and_a_short_answer_fails_it() {
        let mut store = MemoryObjects::new(Hash::Sha1);
        let [_, _, _, merge] = history_of(&mut store);
        let framed = framed_of(&store);
        let read = |ids: &[BlobId]| Ok(ids.iter().map(|id| framed.get(id).cloned()).collect());
        let fetch = fetch_of(&[merge], &[], None);
        let fetched = listed(
            "p",
            HashKind::Sha1,
            &fetch,
            |r| forge(&store, true, r),
            read,
        )
        .unwrap();
        let planned = || stored("p", HashKind::Sha1, &fetched, |r| forge(&store, true, r)).unwrap();
        let arriving = || {
            planned()
                .blob_ids()
                .into_iter()
                .map(|id| Ok(framed.get(&id).cloned()))
        };
        let mut whole = Vec::new();
        let mut sink = |chunk: &[u8]| whole.extend_from_slice(chunk);
        packed(
            HashKind::Sha1,
            &fetch,
            &fetched,
            planned(),
            arriving(),
            &mut sink,
        )
        .unwrap();
        let mut listed_order = Vec::new();
        let mut sink = |chunk: &[u8]| listed_order.extend_from_slice(chunk);
        let entries = fetched.listed.iter().map(|item| {
            Ok(gitcore::pack::entry(
                item.kind,
                &store.get(&item.id).unwrap().unwrap().body,
            ))
        });
        gitcore::wire::upload::respond_entries(&fetch, entries, &mut sink).unwrap();
        assert_eq!(whole, listed_order);
        let short = arriving().take(fetched.listed.len() - 1);
        let mut sink = |_: &[u8]| {};
        let Err(Failure::Host(why)) = packed(
            HashKind::Sha1,
            &fetch,
            &fetched,
            planned(),
            short,
            &mut sink,
        ) else {
            panic!("a short answer wrote a pack");
        };
        assert!(why.contains("blobs asked"), "{why}");
        let cut = arriving().enumerate().map(|(at, read)| {
            if at == 2 {
                Err(Failure::Host("cut".into()))
            } else {
                read
            }
        });
        let mut sink = |_: &[u8]| {};
        let failed = packed(HashKind::Sha1, &fetch, &fetched, planned(), cut, &mut sink);
        assert_eq!(failed, Err(Failure::Host("cut".into())));
    }

    type Packs = BTreeMap<Oid, (Kind, Option<Oid>, Vec<u8>)>;

    fn packing_forge(
        store: &MemoryObjects,
        packs: &Packs,
        request: Vec<u8>,
    ) -> Result<Vec<u8>, Failure> {
        let entries = match abi::decode::<Query>(&request) {
            Ok(Query::Bounds) => {
                let bounds = forge_contract::Bounds {
                    tree_walk: 2,
                    ..default_bounds()
                };
                return Ok(abi::encode(&Reply::Bounds { height: 1, bounds }));
            }
            Ok(Query::Entries {
                oids,
                first_entry_from,
                ..
            }) => (oids, first_entry_from),
            _ => return forge(store, true, request),
        };
        let (oids, mut from) = entries;
        let mut budget = 7;
        let mut entries = Vec::new();
        for oid in oids {
            let id = Oid::from_hex(Hash::Sha1, &oid).unwrap();
            let Some((kind, base, entry)) = packs.get(&id) else {
                entries.push(forge_contract::ObjectEntry {
                    oid,
                    stored: forge_contract::StoredEntry::Loose,
                });
                continue;
            };
            if budget == 0 {
                break;
            }
            let start = from as usize;
            let end = entry.len().min(start + budget);
            budget -= end - start;
            entries.push(forge_contract::ObjectEntry {
                oid,
                stored: forge_contract::StoredEntry::Packed {
                    kind: (*kind).into(),
                    len: store.get(&id).unwrap().unwrap().body.len() as u64,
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
        Ok(abi::encode(&Reply::Entries { height: 1, entries }))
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
            .filter(|(id, _)| {
                !packs
                    .keys()
                    .any(|packed| forge_contract::blob_id_of(packed) == *id)
            })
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
            |r| forge(&store, true, r),
            |ids: &[BlobId]| Ok(ids.iter().map(|id| every.get(id).cloned()).collect()),
        )
        .unwrap();
        assert_eq!(ids(&fetched), ids(&loose));
        let planned = stored("p", HashKind::Sha1, &fetched, ask).unwrap();
        let asked: BTreeSet<BlobId> = planned.blob_ids().into_iter().collect();
        assert!(asked.contains(&forge_contract::blob_id_of(&outside)));
        assert!(
            packs
                .keys()
                .all(|id| !asked.contains(&forge_contract::blob_id_of(id)))
        );
        let arriving = planned
            .blob_ids()
            .into_iter()
            .map(|id| Ok(framed.get(&id).cloned()));
        let mut response = Vec::new();
        let mut sink = |chunk: &[u8]| response.extend_from_slice(chunk);
        packed(
            HashKind::Sha1,
            &fetch,
            &fetched,
            planned,
            arriving,
            &mut sink,
        )
        .unwrap();
        let limits = gitcore::pack::Limits::generous();
        let sent =
            gitcore::pack::index(&pack_of(&response), Hash::Sha1, &limits, |_| Ok(None)).unwrap();
        let mut expected = ids(&fetched);
        expected.insert(outside);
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
