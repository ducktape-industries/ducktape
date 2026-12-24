// git's push pack as packs that each fit a part: each entry comes after every object it names and
// after the base of its delta, which it names by its id, so forge admits them one by one.

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap, HashMap};
use std::fs::File;
use std::io::{BufReader, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};

use gitcore::{Commit, Hash, Kind, Oid, Tag, Tree};
use sha1::Digest as _;

const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;

const PACK_ROOM: usize = 12 + 32;

struct Entry {
    oid: Oid,
    kind: Kind,
    offset: u64,
    end: u64,

    base: Option<Oid>,
}

enum Encoding {
    Copied,

    Named(Oid),

    Whole(Vec<u8>),
}

pub struct Split {
    pack: File,
    hash: Hash,
    entries: Vec<Entry>,
    encodings: Vec<Encoding>,
    pub parts: Vec<Vec<usize>>,

    _dir: tempfile::TempDir,
}

pub fn split(dir: tempfile::TempDir, len: u64, hash: Hash, slice: usize) -> Result<Split, String> {
    let spool = dir.path().join("git.pack");
    let indexed = dir.path().join("push.pack");
    let status = Command::new("git")
        .args(["index-pack", "--fix-thin", "--stdin"])
        .arg(&indexed)
        .stdin(File::open(&spool).map_err(|error| error.to_string())?)
        .stdout(Stdio::null())
        .status()
        .map_err(|error| format!("git index-pack: {error}"))?;
    if !status.success() {
        return Err("git index-pack could not read the pack git sent".into());
    }

    let body_end = len - hash.size() as u64;
    let mut entries: Vec<Entry> = listed(&dir.path().join("push.idx"), hash)?
        .into_iter()
        .filter(|entry| entry.offset < body_end)
        .collect();
    entries.sort_by_key(|entry| entry.offset);
    let at: HashMap<Oid, usize> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.oid, index))
        .collect();
    let named = names(&entries, hash)?;
    let (order, whole) = order(&entries, &named, &at);

    let mut pack = File::open(&indexed).map_err(|error| error.to_string())?;
    let mut encodings = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let encoding = match (whole.contains(&index), entry.base) {
            (true, _) => Encoding::Whole(whole_entry(entry)?),
            (false, Some(base)) if first_byte(&mut pack, entry)? >> 4 & 7 == OFS_DELTA => {
                Encoding::Named(base)
            }
            _ => Encoding::Copied,
        };
        encodings.push(encoding);
    }
    let mut split = Split {
        pack,
        hash,
        entries,
        encodings,
        parts: Vec::new(),
        _dir: dir,
    };
    let mut part = Vec::new();
    let mut bytes = PACK_ROOM;
    for index in order {
        let size = split.size(index)?;
        if !part.is_empty() && bytes + size > slice {
            split.parts.push(std::mem::take(&mut part));
            bytes = PACK_ROOM;
        }
        part.push(index);
        bytes += size;
    }
    if !part.is_empty() {
        split.parts.push(part);
    }
    Ok(split)
}

impl Split {
    pub fn pack(&mut self, n: usize) -> Result<Vec<u8>, String> {
        let part = self.parts[n].clone();
        let mut out = Vec::new();
        out.extend_from_slice(b"PACK");
        out.extend_from_slice(&2u32.to_be_bytes());
        out.extend_from_slice(&(part.len() as u32).to_be_bytes());
        for index in part {
            self.write(index, &mut out)?;
        }
        let checksum = match self.hash {
            Hash::Sha1 => sha1::Sha1::digest(&out).to_vec(),
            Hash::Sha256 => sha2::Sha256::digest(&out).to_vec(),
        };
        out.extend_from_slice(&checksum);
        Ok(out)
    }

    fn size(&mut self, index: usize) -> Result<usize, String> {
        let mut out = Vec::new();
        self.write(index, &mut out)?;
        Ok(out.len())
    }

    fn write(&mut self, index: usize, out: &mut Vec<u8>) -> Result<(), String> {
        let entry = &self.entries[index];
        match &self.encodings[index] {
            Encoding::Whole(bytes) => out.extend_from_slice(bytes),
            Encoding::Copied => out.extend_from_slice(&read(&mut self.pack, entry)?),
            Encoding::Named(base) => {
                let bytes = read(&mut self.pack, entry)?;
                let (size, header) = entry_header(&bytes)?;

                let mut at = header;
                while bytes.get(at).is_some_and(|byte| byte & 0x80 != 0) {
                    at += 1;
                }
                out.extend_from_slice(&header_of(REF_DELTA, size));
                out.extend_from_slice(base.as_bytes());
                out.extend_from_slice(&bytes[at + 1..]);
            }
        }
        Ok(())
    }
}

fn listed(idx: &Path, hash: Hash) -> Result<Vec<Entry>, String> {
    let output = Command::new("git")
        .arg("verify-pack")
        .arg("-v")
        .arg(idx)
        .output()
        .map_err(|error| format!("git verify-pack: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git verify-pack: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(oid), Some(kind), Some(in_pack), Some(offset)) =
            (fields.first(), fields.get(1), fields.get(3), fields.get(4))
        else {
            continue;
        };
        let (Ok(oid), Ok(kind)) = (Oid::from_hex(hash, oid), Kind::parse(kind.as_bytes())) else {
            continue;
        };
        let number = |text: &str| {
            text.parse::<u64>()
                .map_err(|_| format!("verify-pack: {line}"))
        };
        let offset = number(offset)?;
        let base = match fields.get(6) {
            Some(base) => {
                Some(Oid::from_hex(hash, base).map_err(|_| format!("verify-pack: {line}"))?)
            }
            None => None,
        };
        entries.push(Entry {
            oid,
            kind,
            offset,
            end: offset + number(in_pack)?,
            base,
        });
    }
    Ok(entries)
}

fn names(entries: &[Entry], hash: Hash) -> Result<Vec<Vec<Oid>>, String> {
    let mut named = vec![Vec::new(); entries.len()];
    let asked: Vec<usize> = (0..entries.len())
        .filter(|&index| entries[index].kind != Kind::Blob)
        .collect();
    if asked.is_empty() {
        return Ok(named);
    }
    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("git cat-file: {error}"))?;
    let mut stdin = child.stdin.take().expect("piped");
    let ids: Vec<String> = asked
        .iter()
        .map(|&index| entries[index].oid.to_hex())
        .collect();
    let feeding = std::thread::spawn(move || {
        for id in ids {
            if writeln!(stdin, "{id}").is_err() {
                return;
            }
        }
    });
    let mut out = BufReader::new(child.stdout.take().expect("piped"));
    for index in asked {
        let body = batch_body(&mut out)?;
        let entry = &entries[index];
        let parsed = match entry.kind {
            Kind::Commit => Commit::parse(&body, hash).map(|commit| {
                let mut ids = commit.parents;
                ids.push(commit.tree);
                ids
            }),
            Kind::Tree => Tree::parse(&body, hash).map(|tree| {
                tree.entries
                    .into_iter()
                    .filter(|entry| entry.mode != gitcore::Mode::Gitlink)
                    .map(|entry| entry.id)
                    .collect()
            }),
            Kind::Tag => Tag::parse(&body, hash).map(|tag| vec![tag.object]),
            Kind::Blob => Ok(Vec::new()),
        };
        named[index] = parsed.map_err(|error| format!("{}: {error}", entry.oid))?;
    }
    let _ = feeding.join();
    let _ = child.wait();
    Ok(named)
}

fn batch_body(out: &mut impl std::io::BufRead) -> Result<Vec<u8>, String> {
    let mut header = String::new();
    out.read_line(&mut header)
        .map_err(|error| format!("git cat-file: {error}"))?;
    let size = header
        .split_whitespace()
        .nth(2)
        .and_then(|size| size.parse::<usize>().ok())
        .ok_or_else(|| format!("git cat-file: {}", header.trim()))?;
    let mut body = vec![0; size + 1];
    out.read_exact(&mut body)
        .map_err(|error| format!("git cat-file: {error}"))?;
    body.pop();
    Ok(body)
}

fn order(
    entries: &[Entry],
    named: &[Vec<Oid>],
    at: &HashMap<Oid, usize>,
) -> (Vec<usize>, BTreeSet<usize>) {
    let count = entries.len();
    let mut hard = vec![0usize; count];
    let mut soft = vec![0usize; count];
    let mut after: Vec<Vec<(usize, bool)>> = vec![Vec::new(); count];
    for index in 0..count {
        let mut before: BTreeSet<usize> = named[index]
            .iter()
            .filter_map(|id| at.get(id).copied())
            .collect();
        before.remove(&index);
        for &earlier in &before {
            after[earlier].push((index, true));
            hard[index] += 1;
        }
        if let Some(base) = entries[index].base.and_then(|base| at.get(&base).copied()) {
            after[base].push((index, false));
            soft[index] += 1;
        }
    }
    let mut ready: BinaryHeap<Reverse<usize>> = (0..count)
        .filter(|&index| hard[index] == 0 && soft[index] == 0)
        .map(Reverse)
        .collect();
    let mut waiting_on_base: BinaryHeap<Reverse<usize>> = (0..count)
        .filter(|&index| hard[index] == 0 && soft[index] > 0)
        .map(Reverse)
        .collect();
    let mut placed = vec![false; count];
    let mut whole = BTreeSet::new();
    let mut order = Vec::with_capacity(count);
    while order.len() < count {
        let next = match ready.pop() {
            Some(Reverse(index)) => index,
            None => {
                let Some(Reverse(index)) = waiting_on_base.pop() else {
                    unreachable!("what git objects name has no cycle");
                };
                if placed[index] || soft[index] == 0 {
                    continue;
                }
                whole.insert(index);
                soft[index] = 0;
                index
            }
        };
        if placed[next] {
            continue;
        }
        placed[next] = true;
        order.push(next);
        for &(later, is_hard) in &after[next] {
            if placed[later] || (!is_hard && whole.contains(&later)) {
                continue;
            }
            match is_hard {
                true => hard[later] -= 1,
                false => soft[later] -= 1,
            }
            match (hard[later], soft[later]) {
                (0, 0) => ready.push(Reverse(later)),
                (0, _) => waiting_on_base.push(Reverse(later)),
                _ => {}
            }
        }
    }
    (order, whole)
}

fn whole_entry(entry: &Entry) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .args(["cat-file", entry.kind.as_str(), &entry.oid.to_hex()])
        .output()
        .map_err(|error| format!("git cat-file: {error}"))?;
    if !output.status.success() {
        return Err(format!("git cat-file: {} is not here", entry.oid));
    }
    let mut out = header_of(kind_code(entry.kind), output.stdout.len());
    let mut deflate = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    deflate
        .write_all(&output.stdout)
        .map_err(|error| error.to_string())?;
    out.extend_from_slice(&deflate.finish().map_err(|error| error.to_string())?);
    Ok(out)
}

fn kind_code(kind: Kind) -> u8 {
    match kind {
        Kind::Commit => 1,
        Kind::Tree => 2,
        Kind::Blob => 3,
        Kind::Tag => 4,
    }
}

fn read(pack: &mut File, entry: &Entry) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; (entry.end - entry.offset) as usize];
    pack.seek(SeekFrom::Start(entry.offset))
        .and_then(|_| pack.read_exact(&mut bytes))
        .map_err(|error| format!("the indexed pack: {error}"))?;
    Ok(bytes)
}

fn first_byte(pack: &mut File, entry: &Entry) -> Result<u8, String> {
    let mut byte = [0u8];
    pack.seek(SeekFrom::Start(entry.offset))
        .and_then(|_| pack.read_exact(&mut byte))
        .map_err(|error| format!("the indexed pack: {error}"))?;
    Ok(byte[0])
}

fn entry_header(bytes: &[u8]) -> Result<(usize, usize), String> {
    let mut size = usize::from(bytes[0] & 0x0f);
    let mut shift = 4;
    let mut at = 0;
    while bytes.get(at).is_some_and(|byte| byte & 0x80 != 0) {
        at += 1;
        let byte = *bytes.get(at).ok_or("a pack entry's header is cut short")?;
        size |= usize::from(byte & 0x7f) << shift;
        shift += 7;
    }
    Ok((size, at + 1))
}

fn header_of(type_code: u8, size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    let mut byte = (type_code << 4) | (size & 0x0f) as u8;
    let mut rest = size >> 4;
    while rest > 0 {
        out.push(byte | 0x80);
        byte = (rest & 0x7f) as u8;
        rest >>= 7;
    }
    out.push(byte);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(n: u8, base: Option<u8>) -> Entry {
        let oid = |n: u8| Oid::from_bytes(Hash::Sha1, &[n; 20]).unwrap();
        Entry {
            oid: oid(n),
            kind: Kind::Tree,
            offset: n as u64,
            end: n as u64 + 1,
            base: base.map(oid),
        }
    }

    #[test]
    fn the_order_keeps_what_forge_checks_and_breaks_a_cycle_by_a_whole_object() {
        let entries = vec![
            entry(0, None),
            entry(1, None),
            entry(2, Some(3)),
            entry(3, Some(0)),
        ];
        let at: HashMap<Oid, usize> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.oid, index))
            .collect();
        let named = vec![vec![entries[1].oid, entries[2].oid], vec![], vec![], vec![]];
        let (first, whole) = order(&entries, &named, &at);
        assert_eq!(whole, BTreeSet::from([2]));
        assert_eq!(first, [1, 2, 0, 3]);

        let entries = vec![entry(0, None), entry(1, Some(0)), entry(2, None)];
        let at = entries
            .iter()
            .enumerate()
            .map(|(i, e)| (e.oid, i))
            .collect();
        let named = vec![vec![], vec![], vec![entries[0].oid]];
        let (second, whole) = order(&entries, &named, &at);
        assert!(whole.is_empty());
        assert_eq!(second, [0, 1, 2]);
    }

    #[test]
    fn an_entry_header_reads_back_as_written() {
        for size in [0, 15, 16, 1 << 20, (6 << 20) + 7] {
            let mut bytes = header_of(REF_DELTA, size);
            let len = bytes.len();
            bytes.extend_from_slice(b"rest");
            assert_eq!(entry_header(&bytes).unwrap(), (size, len));
        }
    }
}
