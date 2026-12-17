// Packing: versions of one file become deltas, read back as their original frames whole, by range
// and streamed, across reopens, tidy rounds and a crash between the pack's copy and its landing;
// a base a removal names keeps its bytes until its last delta goes.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use super::*;

fn sized(dir: &Path) -> Blobs {
    Blobs::sized(
        dir,
        Sizes {
            segment: 64 << 10,
            frame: 16 << 10,
        },
    )
    .unwrap()
}

fn version(v: u64) -> Vec<u8> {
    (0..400u64)
        .map(|line| match line % 37 == v % 37 {
            true => format!("line {line} as version {v} changed it\n"),
            false => format!("line {line} of a file that changes a little in each version\n"),
        })
        .collect::<String>()
        .into_bytes()
}

fn put_versions(blobs: &Blobs, count: u64) -> Vec<(BlobId, Vec<u8>)> {
    (0..count)
        .map(|v| {
            let body = version(v);
            let mut stage = Stage::default();
            let id = stage.put(HashKind::Sha256, "chunk", &body).unwrap();
            blobs.promote(stage).unwrap();
            (id, body)
        })
        .collect()
}

fn packed_all(blobs: &Blobs) -> Packed {
    let mut packer = Packer::new();
    let mut all = Packed::default();
    loop {
        let round = blobs.pack(&mut packer).unwrap();
        all.read += round.read;
        all.packed += round.packed;
        all.written += round.written;
        all.replaced += round.replaced;
        if !round.more {
            return all;
        }
    }
}

fn reads(blobs: &Blobs, versions: &[(BlobId, Vec<u8>)]) {
    for (id, body) in versions {
        let blob = blobs.get(id).unwrap().expect("a packed blob is held");
        assert_eq!((blob.kind.as_str(), &blob.body), ("chunk", body));
        assert_eq!(
            blobs
                .read(id, 100, 50, &Decoded::default())
                .unwrap()
                .unwrap(),
            body[100..150].to_vec()
        );
        assert_eq!(blobs.stat(id).unwrap().unwrap().len, body.len() as u64);
        let mut reader = blobs.reader(id, 0).unwrap().unwrap();
        let mut streamed = Vec::new();
        while let Some(piece) = reader.piece().unwrap() {
            streamed.extend(piece);
        }
        assert_eq!(streamed, frame("chunk", body).unwrap());
    }
}

fn deltas(blobs: &Blobs, versions: &[(BlobId, Vec<u8>)]) -> usize {
    let mut log = blobs.log();
    versions
        .iter()
        .filter(|(id, _)| matches!(log.hit(id).unwrap(), Some(Hit::Logged { logged, .. }) if logged.base().is_some()))
        .count()
}

fn a_base(blobs: &Blobs, versions: &[(BlobId, Vec<u8>)]) -> usize {
    let log = blobs.log();
    versions
        .iter()
        .position(|(id, _)| log.dependents(id).unwrap() > 0)
        .expect("some version is another's base")
}

#[test]
fn versions_pack_into_deltas_that_read_back_whole_by_range_and_streamed() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    let packed = packed_all(&blobs);
    assert!(packed.packed >= 25, "{packed:?}");
    assert_eq!(
        packed.read,
        versions
            .iter()
            .map(|(_, body)| frame("chunk", body).unwrap().len() as u64)
            .sum::<u64>(),
        "one pass reads every record once"
    );
    assert_eq!(deltas(&blobs, &versions) as u64, packed.packed);
    assert!(
        packed.written * 3 < packed.replaced,
        "deltas take a fraction of the whole records: {packed:?}"
    );
    reads(&blobs, &versions);
    let again = packed_all(&blobs);
    assert_eq!(
        again.packed, 0,
        "a packer that saw everything packs nothing more"
    );
}

#[test]
fn a_packed_store_reopens_and_tidies_with_every_blob_reading_back() {
    let dir = tempfile::tempdir().unwrap();
    let versions = {
        let blobs = sized(dir.path());
        let versions = put_versions(&blobs, 30);
        packed_all(&blobs);
        versions
    };
    let blobs = sized(dir.path());
    assert!(deltas(&blobs, &versions) >= 25, "deltas survive a reopen");
    reads(&blobs, &versions);
    for _ in 0..50 {
        let tidied = blobs.tidy().unwrap();
        if tidied == Tidied::default() {
            break;
        }
    }
    assert!(
        deltas(&blobs, &versions) >= 25,
        "a tidy round carries deltas as they are"
    );
    reads(&blobs, &versions);
    drop(blobs);
    let blobs = sized(dir.path());
    reads(&blobs, &versions);
}

#[test]
fn a_removed_base_keeps_its_bytes_until_its_last_delta_goes_even_across_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (base, versions) = {
        let blobs = sized(dir.path());
        let versions = put_versions(&blobs, 30);
        packed_all(&blobs);
        let base = a_base(&blobs, &versions);
        blobs.remove(&versions[base].0).unwrap();
        assert!(blobs.log().doomed(&versions[base].0));
        reads(&blobs, &versions);
        (base, versions)
    };
    let blobs = sized(dir.path());
    assert!(
        blobs.log().doomed(&versions[base].0),
        "the doom outlives a reopen"
    );
    reads(&blobs, &versions);
    for (n, (id, _)) in versions.iter().enumerate() {
        if n != base {
            blobs.remove(id).unwrap();
        }
    }
    assert!(
        !blobs.has(&versions[base].0).unwrap(),
        "the base goes with its last delta"
    );
    assert!(!blobs.log().doomed(&versions[base].0));
    drop(blobs);
    let blobs = sized(dir.path());
    assert!(versions.iter().all(|(id, _)| !blobs.has(id).unwrap()));
}

#[test]
fn a_doomed_base_put_again_stays_once_its_deltas_go() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    packed_all(&blobs);
    let base = a_base(&blobs, &versions);
    let (id, body) = &versions[base];
    blobs.remove(id).unwrap();
    let mut stage = Stage::default();
    assert_eq!(stage.put(HashKind::Sha256, "chunk", body).unwrap(), *id);
    blobs.promote(stage).unwrap();
    assert!(!blobs.log().doomed(id), "a put again lifts the doom");
    for (n, (other, _)) in versions.iter().enumerate() {
        if n != base {
            blobs.remove(other).unwrap();
        }
    }
    drop(blobs);
    let blobs = sized(dir.path());
    reads(&blobs, &versions[base..=base]);
}

fn copy_dir(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => {
                fs::create_dir_all(&target).unwrap();
                copy_dir(&entry.path(), &target);
            }
            false => {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
}

#[test]
fn a_pack_cut_between_its_copy_and_its_landing_reopens_with_every_blob() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    let gate = blobs.gate_copies();
    let packing = blobs.clone();
    let round = std::thread::spawn(move || packed_all(&packing));
    gate.reached();
    blobs.remove(&versions[0].0).unwrap();
    let crashed = tempfile::tempdir().unwrap();
    copy_dir(dir.path(), crashed.path());
    drop(gate);
    round.join().unwrap();
    reads(&blobs, &versions[1..]);
    let (based, doomed) = {
        let log = blobs.log();
        (
            log.dependents(&versions[0].0).unwrap() > 0,
            log.doomed(&versions[0].0),
        )
    };
    assert!(based, "the first version is the second's base");
    assert!(
        doomed,
        "a base removed mid-pack stays, doomed, while a delta names it"
    );
    assert!(blobs.has(&versions[0].0).unwrap());
    drop(blobs);
    let crashed = sized(crashed.path());
    reads(&crashed, &versions[1..]);
}

fn store_bytes(dir: &Path) -> u64 {
    let mut total = 0;
    for sub in [SEGMENTS, FRAMED] {
        let Ok(entries) = fs::read_dir(dir.join(sub)) else {
            continue;
        };
        for entry in entries {
            let meta = entry.unwrap().metadata().unwrap();
            if meta.is_file() {
                total += meta.len();
            }
        }
    }
    total
}

/// BLOB_BENCH_GIT=<a bare git repository>: every object reachable from its refs is put as a block
/// would put a forge push (sha1 ids, git kinds), oldest first; then the store packs and tidies
/// until both settle, and every object reads back by its id.
#[test]
#[ignore]
fn bench_pack_a_git_history() {
    use std::io::{BufRead as _, Read as _, Write as _};
    use std::process::{Command, Stdio};
    let Some(repo) = std::env::var_os("BLOB_BENCH_GIT") else {
        return;
    };
    let listed = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-list", "--objects", "--all", "--reverse"])
        .output()
        .unwrap();
    let mut seen = HashSet::new();
    let oids: Vec<String> = String::from_utf8(listed.stdout)
        .unwrap()
        .lines()
        .map(|line| line.split(' ').next().unwrap().to_owned())
        .filter(|oid| seen.insert(oid.clone()))
        .collect();
    let mut cat = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = cat.stdin.take().unwrap();
    let mut output = std::io::BufReader::new(cat.stdout.take().unwrap());
    let dir =
        tempfile::tempdir_in(std::env::var_os("BLOB_BENCH_DIR").unwrap_or("/tmp".into())).unwrap();
    let blobs = Blobs::open(dir.path()).unwrap();
    let mut ids = Vec::new();
    let mut raw = 0u64;
    let mut stage = Stage::default();
    for (n, oid) in oids.iter().enumerate() {
        writeln!(input, "{oid}").unwrap();
        input.flush().unwrap();
        let mut head = String::new();
        output.read_line(&mut head).unwrap();
        let parts: Vec<&str> = head.split_whitespace().collect();
        let (kind, len) = (parts[1].to_owned(), parts[2].parse::<usize>().unwrap());
        let mut body = vec![0u8; len + 1];
        output.read_exact(&mut body).unwrap();
        body.pop();
        raw += len as u64;
        let id = stage.put(HashKind::Sha1, &kind, &body).unwrap();
        ids.push(id);
        if n % 256 == 255 {
            blobs.promote(std::mem::take(&mut stage)).unwrap();
        }
    }
    blobs.promote(stage).unwrap();
    drop(input);
    cat.wait().unwrap();
    let settle = |blobs: &Blobs| {
        for _ in 0..100_000 {
            if blobs.tidy().unwrap() == Tidied::default() {
                return;
            }
        }
    };
    settle(&blobs);
    let before = store_bytes(dir.path());
    let whole_reading = Instant::now();
    for id in &ids {
        assert!(blobs.framed(id).unwrap().is_some());
    }
    let whole_read = whole_reading.elapsed();
    let mut packer = Packer::new();
    let mut all = Packed::default();
    let mut rounds = 0;
    let mut longest = Duration::ZERO;
    let began = Instant::now();
    loop {
        let round = Instant::now();
        let packed = blobs.pack(&mut packer).unwrap();
        longest = longest.max(round.elapsed());
        rounds += 1;
        all.read += packed.read;
        all.packed += packed.packed;
        all.written += packed.written;
        all.replaced += packed.replaced;
        if !packed.more {
            break;
        }
    }
    let packing = began.elapsed();
    settle(&blobs);
    let after = store_bytes(dir.path());
    let reading = Instant::now();
    for id in &ids {
        assert!(
            blobs.framed(id).unwrap().is_some(),
            "{} reads back",
            name_of(id)
        );
    }
    let read = reading.elapsed();
    drop(blobs);
    let blobs = Blobs::open(dir.path()).unwrap();
    for id in &ids {
        assert!(
            blobs.framed(id).unwrap().is_some(),
            "{} reads back after a reopen",
            name_of(id)
        );
    }
    eprintln!(
        "objects {} raw {raw} store before {before} after {after}; packed {} of them, {} -> {} bytes, \
         {rounds} rounds in {packing:?}, the longest {longest:?}; every object read back in {read:?} (whole, before packing: {whole_read:?})",
        ids.len(),
        all.packed,
        all.replaced,
        all.written
    );
}

fn others(versions: &[(BlobId, Vec<u8>)], but: usize) -> Vec<BlobId> {
    versions
        .iter()
        .enumerate()
        .filter(|(n, _)| *n != but)
        .map(|(_, (id, _))| *id)
        .collect()
}

/// Review 460 #1: a stop after a doomed base's last dependent is tombed and before the base is
/// buried reopens, and the reopen buries the base.
#[test]
fn a_stop_between_a_last_dependents_tomb_and_its_bases_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let base = {
        let blobs = sized(dir.path());
        let versions = put_versions(&blobs, 30);
        packed_all(&blobs);
        let base = a_base(&blobs, &versions);
        blobs.remove(&versions[base].0).unwrap();
        for id in others(&versions, base) {
            blobs.log().bury_undrained(&id).unwrap();
        }
        blobs.promote(Stage::default()).unwrap();
        assert!(
            blobs.has(&versions[base].0).unwrap(),
            "the stop came before the base's tomb"
        );
        versions[base].0
    };
    let blobs = sized(dir.path());
    assert!(
        !blobs.has(&base).unwrap(),
        "the reopen buries the freed base"
    );
    assert!(!blobs.log().doomed(&base));
}

#[test]
fn a_blob_put_after_its_doomed_bases_go_inherits_none_of_their_doom() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    packed_all(&blobs);
    let base = a_base(&blobs, &versions);
    blobs.remove(&versions[base].0).unwrap();
    assert!(blobs.log().doomed(&versions[base].0));
    for id in others(&versions, base) {
        blobs.remove(&id).unwrap();
    }
    assert!(versions.iter().all(|(id, _)| !blobs.has(id).unwrap()));
    let body = version(1000);
    let mut stage = Stage::default();
    let fresh = stage.put(HashKind::Sha256, "chunk", &body).unwrap();
    blobs.promote(stage).unwrap();
    assert!(!blobs.log().doomed(&fresh));
    assert_eq!(blobs.log().dependents(&fresh).unwrap(), 0);
    blobs.remove(&fresh).unwrap();
    assert!(
        !blobs.has(&fresh).unwrap(),
        "a blob nothing names as its base goes at once"
    );
}

fn break_journal(dir: &Path) -> PathBuf {
    let journal = dir.join(SEGMENTS).join("doomed");
    let aside = dir.join(SEGMENTS).join("doomed.aside");
    fs::rename(&journal, &aside).unwrap();
    fs::create_dir(&journal).unwrap();
    aside
}

fn mend_journal(dir: &Path, aside: &Path) {
    let journal = dir.join(SEGMENTS).join("doomed");
    fs::remove_dir(&journal).unwrap();
    fs::rename(aside, &journal).unwrap();
}

/// Review 460 #2: a put again whose journal write fails leaves the doom in memory too, so its
/// retry writes it; a removal likewise.
#[test]
fn a_journal_write_that_fails_is_written_again_by_the_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (base, body) = {
        let blobs = sized(dir.path());
        let versions = put_versions(&blobs, 30);
        packed_all(&blobs);
        let base = a_base(&blobs, &versions);
        let (id, body) = versions[base].clone();
        blobs.remove(&id).unwrap();
        let put = || {
            let mut stage = Stage::default();
            stage.put(HashKind::Sha256, "chunk", &body).unwrap();
            blobs.promote(stage)
        };
        let aside = break_journal(dir.path());
        assert!(put().is_err(), "the journal cannot take the line");
        assert!(
            blobs.log().doomed(&id),
            "memory keeps the doom the journal still holds"
        );
        mend_journal(dir.path(), &aside);
        put().unwrap();
        assert!(!blobs.log().doomed(&id));
        for other in others(&versions, base) {
            blobs.remove(&other).unwrap();
        }
        blobs.promote(Stage::default()).unwrap();
        (id, body)
    };
    let blobs = sized(dir.path());
    assert_eq!(
        blobs.get(&base).unwrap().map(|blob| blob.body),
        Some(body),
        "the retried put outlives a reopen"
    );

    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    packed_all(&blobs);
    let base = a_base(&blobs, &versions);
    blobs.remove(&versions[(base + 1) % 30].0).unwrap();
    let aside = break_journal(dir.path());
    assert!(blobs.remove(&versions[base].0).is_err());
    assert!(!blobs.log().doomed(&versions[base].0));
    mend_journal(dir.path(), &aside);
    blobs.remove(&versions[base].0).unwrap();
    drop(blobs);
    let blobs = sized(dir.path());
    assert!(
        blobs.log().doomed(&versions[base].0),
        "the retried removal outlives a reopen"
    );
}

/// Review 460 #3: a refill takes a bounded page of the log under its lock, and a cursor at the end
/// finds only what was written since.
#[test]
fn a_refill_takes_a_bounded_page_and_goes_on_from_its_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    let mut cursor = segments::Cursor::default();
    let mut all = Vec::new();
    loop {
        let page = blobs.log().packable(&mut cursor, 7).unwrap();
        assert!(page.ids.len() <= 7 && page.examined <= 14);
        all.extend(page.ids);
        if page.ended {
            break;
        }
    }
    let mut held: Vec<BlobId> = versions.iter().map(|(id, _)| *id).collect();
    held.sort();
    all.sort();
    assert_eq!(all, held, "the pages cover the log once");
    let more = put_versions(&blobs, 32);
    let page = blobs.log().packable(&mut cursor, 100).unwrap();
    assert_eq!(
        page.ids,
        vec![more[30].0, more[31].0],
        "only what was written since"
    );
}

/// Review 460 (48eee062) #2: a record written to the open applied segment after a refill that
/// reached the copied stream is still packed.
#[test]
fn a_record_written_after_a_refill_reached_the_copied_stream_is_packed() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    put_versions(&blobs, 3);
    let mut packer = Packer::new();
    while blobs.pack(&mut packer).unwrap().more {}
    assert_eq!(blobs.pack(&mut packer).unwrap().read, 0, "an idle refill");
    let fresh = put_versions(&blobs, 4).pop().unwrap();
    let packed = blobs.pack(&mut packer).unwrap();
    assert!(
        packer.seen.contains(&fresh.0),
        "the fresh record was read: {packed:?}"
    );
}

/// Review 460 (48eee062) #1: a delta whose base is no longer held when an older build's store lays
/// its index (a failed round's durable copy, its base unpinned and removed) gives way to the blob's
/// whole record.
#[test]
fn a_delta_whose_base_went_gives_way_to_its_whole_record_at_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let versions = {
        let blobs = sized(dir.path());
        let versions = put_versions(&blobs, 30);
        packed_all(&blobs);
        let base = a_base(&blobs, &versions);
        blobs.log().bury_regardless(&versions[base].0).unwrap();
        blobs.promote(Stage::default()).unwrap();
        let mut left = versions.clone();
        left.remove(base);
        left
    };
    fs::remove_dir_all(dir.path().join(INDEX)).unwrap();
    let blobs = sized(dir.path());
    reads(&blobs, &versions);
}

/// Review 460 #4: a pack that fails writing its copy releases the bases it pinned.
#[test]
fn a_pack_whose_copy_fails_releases_its_pins() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 3);
    let segments = dir.path().join(SEGMENTS);
    let aside = dir.path().join("seg.aside");
    fs::rename(&segments, &aside).unwrap();
    let failed = blobs.pack(&mut Packer::new());
    fs::rename(&aside, &segments).unwrap();
    assert!(matches!(failed, Err(Error::Io(_))), "{failed:?}");
    for (id, _) in &versions {
        blobs.remove(id).unwrap();
    }
    assert!(
        versions.iter().all(|(id, _)| !blobs.has(id).unwrap()),
        "no base stays pinned after the failed round"
    );
}

/// Review 460 #5: a read that found a delta rebuilds it from the bases it found with it, even once
/// a release took them, as a whole record's read finishes from its captured file.
#[test]
fn a_read_that_found_a_delta_survives_its_bases_release() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 30);
    packed_all(&blobs);
    let last = versions.len() - 1;
    let (id, body) = &versions[last];
    let hit = blobs.log().hit(id).unwrap().unwrap();
    assert!(matches!(&hit, Hit::Logged { logged, .. } if logged.base().is_some()));
    for (other, _) in &versions {
        blobs.remove(other).unwrap();
    }
    let framed = blobs.whole(id, hit, false).unwrap().unwrap();
    assert_eq!(framed, frame("chunk", body).unwrap());
}

/// Review 460 (062b4004): a refill visits at most its limit of segments, and once a cursor has
/// passed every older segment an idle refill visits only each stream's newest, however many
/// segments either stream holds.
#[test]
fn an_idle_refill_visits_only_each_streams_newest_segment() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 600);
    for (id, _) in &versions[100..500] {
        blobs.remove(id).unwrap();
    }
    packed_all(&blobs);
    let (applied, copied) = {
        let log = blobs.log();
        (log.applied_segments(), log.copied_segments())
    };
    assert!(
        applied >= 8 && copied >= 1,
        "{applied} applied and {copied} copied segments"
    );
    let empty = blobs.log().empty_segments();
    assert!(
        empty > 0,
        "packing left segments whose records all went to deltas"
    );
    let mut cursor = segments::Cursor::default();
    let mut pages = 0;
    loop {
        let page = blobs.log().packable(&mut cursor, 1).unwrap();
        assert!(page.examined <= 2 && page.ids.len() <= 1, "{page:?}");
        pages += 1;
        assert!(
            pages < 100_000,
            "a walk of one-segment pages makes progress past empty segments"
        );
        if page.ended {
            break;
        }
    }
    for _ in 0..3 {
        let page = blobs.log().packable(&mut cursor, 4).unwrap();
        assert!(page.ids.is_empty() && page.ended);
        assert!(
            page.examined <= 2,
            "an idle refill visited {} segments",
            page.examined
        );
    }
}

#[test]
fn a_call_stops_at_its_byte_budget_and_the_next_call_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = sized(dir.path());
    let versions = put_versions(&blobs, 8);
    let mut packer = Packer::new();
    packer.budget = Some(1);
    let first = blobs.pack(&mut packer).unwrap();
    let one = versions[0].1.len() as u64;
    assert!(
        first.read > 0 && first.read < 2 * one,
        "a call whose first record passes its budget reads that one record"
    );
    assert!(first.more, "the records it left wait for the next call");
    let mut calls = 1;
    let mut packed = first.packed;
    loop {
        let round = blobs.pack(&mut packer).unwrap();
        calls += 1;
        packed += round.packed;
        if !round.more {
            break;
        }
    }
    assert!(calls >= 8, "each call took one record");
    assert!(packed > 0, "versions still pack, one record a call");
    reads(&blobs, &versions);
}

fn large(v: u64) -> Vec<u8> {
    let mut body = Vec::new();
    while body.len() <= pack::MAX_LEN {
        body.extend_from_slice(&version(v));
    }
    body
}

fn roomy(dir: &Path) -> Blobs {
    Blobs::sized(
        dir,
        Sizes {
            segment: 4 << 20,
            frame: 16 << 10,
        },
    )
    .unwrap()
}

#[test]
fn a_large_blob_stays_whole_and_a_large_delta_goes_back_whole() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = roomy(dir.path());
    let versions: Vec<(BlobId, Vec<u8>)> = (0..4)
        .map(|v| {
            let body = large(v);
            let mut stage = Stage::default();
            let id = stage.put(HashKind::Sha256, "chunk", &body).unwrap();
            blobs.promote(stage).unwrap();
            (id, body)
        })
        .collect();
    assert_eq!(
        packed_all(&blobs).packed,
        0,
        "a blob over MAX_LEN stays whole"
    );

    let mut older = Packer::new();
    older.max_len = Some(usize::MAX);
    while blobs.pack(&mut older).unwrap().more {}
    let packed = deltas(&blobs, &versions);
    assert!(packed > 0, "a build without the bound packed them");
    reads(&blobs, &versions);
    let delta = versions
        .iter()
        .map(|(id, _)| *id)
        .find(|id| matches!(blobs.log().hit(id).unwrap(), Some(Hit::Logged { logged, .. }) if logged.base().is_some()))
        .unwrap();
    let kept = Decoded::default();
    blobs.read(&delta, 0, 8, &kept).unwrap().unwrap();
    assert!(
        kept.last
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|held| held.id == delta && held.piece == Piece::Whole),
        "a reader keeps the delta it rebuilt, so its next range does not rebuild it"
    );
    assert!(
        Decoded::default().last.lock().unwrap().is_none(),
        "the next reader starts with nothing rebuilt"
    );

    let mut calls = Vec::new();
    loop {
        let rewrote = blobs.unpack_large().unwrap();
        if rewrote == 0 {
            break;
        }
        calls.push(rewrote);
    }
    let frames_over_max_len_one_budget_holds = pack::BUDGET.div_ceil(pack::MAX_LEN as u64 + 1);
    assert!(
        calls
            .iter()
            .all(|&rewrote| rewrote <= frames_over_max_len_one_budget_holds),
        "a call stops once it has rewritten BUDGET frame bytes: {calls:?}"
    );
    assert_eq!(calls.iter().sum::<u64>() as usize, packed);
    assert_eq!(deltas(&blobs, &versions), 0);
    reads(&blobs, &versions);
    drop(blobs);
    let blobs = roomy(dir.path());
    assert_eq!(
        deltas(&blobs, &versions),
        0,
        "the whole copies replay as whole"
    );
    reads(&blobs, &versions);
    blobs.tidy().unwrap();
    reads(&blobs, &versions);
}
