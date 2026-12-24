// A pack taken a run at a time: a store that has room for so many objects a run gets the whole pack
// in the end, and holds after every run all that what it holds names.

#[path = "common/mod.rs"]
mod common;

use common::{blob, commit, file_tree};
use gitcore::server::{Taken, take_pack};
use gitcore::{
    Commit, Error, Hash, Kind, Limits, MemoryObjects, Object, Objects, Oid, Tree, WriteObjects,
    pack,
};
use std::collections::BTreeSet;

const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;

#[derive(Debug, PartialEq)]
enum Asked {
    Inflate(usize),
    Make(usize),
}

struct Rationed {
    store: MemoryObjects,
    objects: usize,
    bytes: usize,
    kept: usize,
    asked: Vec<Asked>,
}

impl Rationed {
    fn of(objects: usize, bytes: usize) -> Rationed {
        Rationed {
            store: MemoryObjects::new(Hash::Sha1),
            objects,
            bytes,
            kept: 0,
            asked: Vec::new(),
        }
    }

    fn run(&mut self, pack: &[u8], from: usize, shallow: &[Oid]) -> gitcore::Result<Taken> {
        self.kept = 0;
        self.asked.clear();
        let shallow: BTreeSet<Oid> = shallow.iter().copied().collect();
        take_pack(self, pack, from, &shallow, Hash::Sha1, &Limits::generous())
    }

    fn whole(&mut self, pack: &[u8]) -> Vec<Vec<Oid>> {
        let mut runs = Vec::new();
        let mut from = 0;
        loop {
            let taken = self.run(pack, from, &[]).unwrap();
            assert!(!taken.stored.is_empty(), "each run gets on");
            runs.push(taken.stored);
            self.is_closed();
            let Some(next) = taken.next else {
                return runs;
            };
            from = next;
        }
    }

    fn is_closed(&self) {
        for id in self.store.ids() {
            let object = self.store.get(id).unwrap().unwrap();
            for named in named_by(&object) {
                assert!(self.store.has(&named).unwrap(), "{id} names {named}");
            }
        }
    }
}

fn named_by(object: &Object) -> Vec<Oid> {
    match object.kind {
        Kind::Blob | Kind::Tag => Vec::new(),
        Kind::Tree => {
            let tree = Tree::parse(&object.body, Hash::Sha1).unwrap();
            tree.entries.iter().map(|entry| entry.id).collect()
        }
        Kind::Commit => {
            let commit = Commit::parse(&object.body, Hash::Sha1).unwrap();
            commit.parents.into_iter().chain([commit.tree]).collect()
        }
    }
}

impl Objects for Rationed {
    fn get(&self, id: &Oid) -> gitcore::Result<Option<Object>> {
        self.store.get(id)
    }

    fn has(&self, id: &Oid) -> gitcore::Result<bool> {
        self.store.has(id)
    }
}

impl WriteObjects for Rationed {
    fn keep(&mut self, id: Oid, object: Object) -> gitcore::Result<()> {
        let full = self.kept == self.objects;
        if full {
            return Err(Error::CapReached);
        }
        self.kept += 1;
        self.store.keep(id, object)
    }

    fn may_inflate(&mut self, bytes: usize) -> gitcore::Result<()> {
        self.asked.push(Asked::Inflate(bytes));
        Ok(())
    }

    fn may_make(&mut self, bytes: usize) -> gitcore::Result<()> {
        self.asked.push(Asked::Make(bytes));
        let too_much = self.kept > 0 && bytes > self.bytes;
        match too_much {
            true => Err(Error::CapReached),
            false => Ok(()),
        }
    }
}

struct Line {
    store: MemoryObjects,
    commits: Vec<Oid>,
    ordered: Vec<Oid>,
}

fn line(length: i64) -> Line {
    let mut store = MemoryObjects::new(Hash::Sha1);
    let mut commits: Vec<Oid> = Vec::new();
    let mut ordered = Vec::new();
    for step in 0..length {
        let content = format!("step {step}\n");
        let file = blob(&mut store, content.as_bytes());
        let tree = file_tree(&mut store, &[("file", &content)]);
        let parents: Vec<Oid> = commits.last().copied().into_iter().collect();
        let made = commit(&mut store, tree, &parents, step, "step");
        commits.push(made);
        ordered.extend([file, tree, made]);
    }
    Line {
        store,
        commits,
        ordered,
    }
}

impl Line {
    fn entry(&self, id: &Oid) -> Vec<u8> {
        let object = self.store.get(id).unwrap().unwrap();
        pack::entry(object.kind, &object.body)
    }

    fn pack(&self, ids: &[Oid]) -> Vec<u8> {
        packed(&ids.iter().map(|id| self.entry(id)).collect::<Vec<_>>())
    }
}

fn packed(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut sink = |bytes: &[u8]| out.extend_from_slice(bytes);
    let mut writer = pack::PackWriter::new(&mut sink, Hash::Sha1, entries.len() as u32);
    for entry in entries {
        writer.add_entry(entry);
    }
    writer.finish().unwrap();
    out
}

fn delta_entry(kind: u8, base: &[u8], base_len: u8, target: &[u8]) -> Vec<u8> {
    let len = u8::try_from(target.len()).unwrap();
    let mut delta = vec![base_len, len, len];
    delta.extend_from_slice(target);
    let whole = pack::entry(Kind::Blob, &delta);
    let header = 1 + whole.iter().position(|byte| byte & 0x80 == 0).unwrap();
    let mut out = whole[..header].to_vec();
    out[0] = (out[0] & 0x8f) | (kind << 4);
    out.extend_from_slice(base);
    out.extend_from_slice(&whole[header..]);
    out
}

#[test]
fn a_pack_is_taken_in_as_many_runs_as_its_store_needs() {
    let line = line(10);
    let pack = line.pack(&line.ordered);
    let mut store = Rationed::of(7, usize::MAX);
    let runs = store.whole(&pack);
    let lengths: Vec<usize> = runs.iter().map(Vec::len).collect();
    assert_eq!(lengths, [7, 7, 7, 7, 2]);
    assert_eq!(runs.concat(), line.ordered);
}

#[test]
fn an_object_too_large_for_what_is_left_of_a_run_is_the_first_of_the_next() {
    let mut line = line(1);
    let large = blob(&mut line.store, &[b'a'; 4_096]);
    let small = blob(&mut line.store, b"small\n");
    let ids = [line.ordered.clone(), vec![large, small]].concat();
    let mut store = Rationed::of(usize::MAX, 1_000);
    let runs = store.whole(&line.pack(&ids));
    assert_eq!(runs, [line.ordered, vec![large, small]]);
}

#[test]
fn a_run_past_the_last_entry_takes_nothing_and_is_at_the_end() {
    let line = line(1);
    let pack = line.pack(&line.ordered);
    let end = pack.len() - Hash::Sha1.size();
    let mut store = Rationed::of(usize::MAX, usize::MAX);
    assert_eq!(store.run(&pack, end, &[]), Ok(Taken::default()));
    assert_eq!(store.run(&pack, end + 1, &[]), Err(Error::Truncated));
}

#[test]
fn a_delta_is_made_from_a_base_an_earlier_run_took() {
    let mut line = line(0);
    let base = blob(&mut line.store, b"one\n");
    let made = blob(&mut line.store, b"another\n");
    let delta = delta_entry(REF_DELTA, base.as_bytes(), 4, b"another\n");
    let pack = packed(&[line.entry(&base), delta]);
    let mut store = Rationed::of(1, usize::MAX);
    assert_eq!(store.whole(&pack), [vec![base], vec![made]]);
    assert_eq!(store.get(&made).unwrap().unwrap().body, b"another\n");
}

#[test]
fn a_store_is_asked_before_each_piece_of_work_on_an_entry() {
    let mut line = line(0);
    let base = blob(&mut line.store, b"one\n");
    blob(&mut line.store, b"another\n");
    let delta = delta_entry(REF_DELTA, base.as_bytes(), 4, b"another\n");
    let pack = packed(&[line.entry(&base), delta]);
    let mut store = Rationed::of(usize::MAX, usize::MAX);
    store.run(&pack, 0, &[]).unwrap();
    let whole = [Asked::Make(4), Asked::Inflate(4)];
    let from_a_delta = [Asked::Inflate(3 + 8), Asked::Make(8)];
    assert_eq!(
        store.asked,
        whole.into_iter().chain(from_a_delta).collect::<Vec<_>>()
    );
}

#[test]
fn an_entry_before_what_it_needs_is_refused() {
    let line = line(1);
    let [file, tree, made] = [line.ordered[0], line.ordered[1], line.ordered[2]];
    let mut store = Rationed::of(usize::MAX, usize::MAX);
    let commit_first = store.run(&line.pack(&[made, tree, file]), 0, &[]);
    assert_eq!(commit_first, Err(Error::MissingObject(tree)));
    let delta = delta_entry(REF_DELTA, made.as_bytes(), 4, b"another\n");
    let without_its_base = store.run(&packed(&[delta]), 0, &[]);
    assert_eq!(without_its_base, Err(Error::MissingBase(made)));
    let base = line.entry(&file);
    let distance = u8::try_from(base.len()).unwrap();
    let delta = delta_entry(OFS_DELTA, &[distance], 7, b"another\n");
    let by_place = store.run(&packed(&[base, delta]), 0, &[]);
    assert_eq!(by_place, Err(Error::BaseByOffset));
}

#[test]
fn a_commit_named_shallow_is_taken_without_its_parents() {
    let line = line(3);
    let cut = line.commits[1];
    let pack = line.pack(&line.ordered[3..]);
    let mut store = Rationed::of(4, usize::MAX);
    let refused = store.run(&pack, 0, &[]);
    assert_eq!(refused, Err(Error::MissingObject(line.commits[0])));
    let mut store = Rationed::of(4, usize::MAX);
    let first = store.run(&pack, 0, &[cut]).unwrap();
    assert_eq!(first.stored, line.ordered[3..7]);
    let rest = store.run(&pack, first.next.unwrap(), &[cut]).unwrap();
    assert_eq!(rest.stored, line.ordered[7..]);
    assert_eq!(rest.next, None);
}
