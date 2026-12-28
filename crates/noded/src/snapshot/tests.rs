use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Barrier, mpsc};

use ::tokio::sync::watch;
use bytes::Bytes;
use clock::Steady;
use commonware_runtime::{Runner as _, Supervisor as _, tokio};
use futures::{Stream, StreamExt as _};
use host::Tip;
use state::{Commitment, Storage, Store, Touched, Writes, commitment_name};
use statesync::{Anchor, Head, Manifest, Place as _};

use super::keeper::Event;
use super::place::{Placing, discarded, moved};
use super::{
    ANCHOR, DIR, Keeper, Lender, MANIFEST, Parts, RUNTIME, Reflink, Refused, Snapshots, fetched,
    resumed, served,
};
use crate::turns::tests::stranger;
use crate::wire::route;
use crate::wire::snapshot::{Ask, Part, Resume};

const STORE: &str = "s";
const EPOCH: u64 = 8;
const QUIET: &str = "a";
const QUIET_BYTES: usize = blob::PIECE_BYTES as usize + 1;
const BUSY: [&str; 2] = ["b", "c"];

type Runtime = Steady<tokio::Context>;

fn prefix(program: &str) -> String {
    state::partition_prefix(&commitment_name(STORE, program))
}

fn keys(height: u64) -> BTreeMap<Vec<u8>, Option<Vec<u8>>> {
    (0..16u64)
        .map(|key| {
            let deleted = (key + height).is_multiple_of(5);
            let value = format!("{height}/{key}").into_bytes();
            (key.to_string().into_bytes(), (!deleted).then_some(value))
        })
        .collect()
}

/// A node's store with the snapshots taken of it, in `dir`.
struct Rig {
    dir: PathBuf,
    store: Store<Runtime>,
    snapshots: Snapshots,
    height: u64,
}

impl Rig {
    async fn open(context: tokio::Context, dir: &Path, reflink: Reflink) -> Rig {
        Rig::following(context, dir, reflink, watch::channel(0).1).await
    }

    async fn following(
        context: tokio::Context,
        dir: &Path,
        reflink: Reflink,
        finalized: watch::Receiver<u64>,
    ) -> Rig {
        let storage = Storage::open(&dir.join("state")).unwrap();
        let context = Steady::new(context).child("store");
        let programs = std::iter::once(QUIET).chain(BUSY).map(str::to_owned);
        let mut store = Store::open(context, STORE, storage, programs)
            .await
            .unwrap();
        let quiet = BTreeMap::from([(b"only".to_vec(), Some(vec![7; QUIET_BYTES]))]);
        let first = Writes {
            programs: BTreeMap::from([(QUIET.to_owned(), quiet)]),
            local: Default::default(),
        };
        store.commit(0, first).await.unwrap();
        let (snapshots, runtime) = (dir.join(DIR), dir.join("runtime"));
        let keeper = Keeper::start(snapshots.clone(), runtime.clone(), reflink).unwrap();
        let snapshots = Snapshots::new(snapshots, runtime, reflink, keeper, finalized, EPOCH);
        Rig {
            dir: dir.to_owned(),
            store,
            snapshots,
            height: 0,
        }
    }

    async fn commit_to(&mut self, height: u64) {
        while self.height < height {
            self.height += 1;
            let height = self.height;
            let busy = self.store.programs().filter(|program| *program != QUIET);
            let writes = Writes {
                programs: busy
                    .map(|program| (program.clone(), keys(height)))
                    .collect(),
                local: Default::default(),
            };
            self.store.commit(height, writes).await.unwrap();
        }
    }

    fn head(&self) -> Head {
        let commitments = self.store.commitments();
        Head {
            tip: empty_head(self.height).tip,
            anchor: anchor(),
            targets: commitments
                .map(|(program, commitment)| (program.clone(), commitment.target().unwrap()))
                .collect(),
        }
    }

    fn keep(&mut self) {
        let head = self.head();
        self.snapshots.keep(&self.store, self.height, || Ok(head));
    }

    fn settled(&self) {
        let (done, settled) = mpsc::channel();
        self.snapshots.keeper.send(Event::Settled(done));
        settled.recv().unwrap();
    }

    async fn closed(&mut self, height: u64) {
        self.commit_to(height).await;
        self.keep();
        self.settled();
    }

    fn lender(&self) -> Lender {
        self.snapshots.keeper.lender()
    }

    fn kept(&self) -> Vec<String> {
        listed(&self.dir.join(DIR))
    }

    fn files(&self, height: u64) -> PathBuf {
        self.dir.join(DIR).join(height.to_string()).join(RUNTIME)
    }

    fn quiet_files(&self, under: &Path) -> Vec<PathBuf> {
        let its_own = prefix(QUIET);
        let files = tree(under).into_keys();
        files
            .filter(|file| file.starts_with(&its_own))
            .map(PathBuf::from)
            .collect()
    }
}

fn runner(runtime: &Path) -> tokio::Runner {
    tokio::Runner::new(tokio::Config::new().with_storage_directory(runtime))
}

fn on_a_node<F: Future<Output = ()>>(run: impl FnOnce(tokio::Context, PathBuf) -> F) {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    runner(&dir.join("runtime")).start(|context| run(context, dir));
}

fn adopting(snapshots: &Path) -> Keeper {
    Keeper::start(snapshots.to_owned(), snapshots.join("none"), copied).unwrap()
}

fn copied(copy: &File, source: &File) -> Result<(), Refused> {
    let (mut copy, mut source) = (copy, source);
    io::copy(&mut source, &mut copy)?;
    Ok(())
}

fn listed(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn empty_manifest(height: u64) -> Manifest {
    empty_head(height).manifest()
}

fn anchor() -> Anchor {
    Anchor::Genesis(node::Block::genesis(b"snapshot", 0))
}

fn empty_head(height: u64) -> Head {
    Head {
        tip: Tip {
            height,
            id: [height as u8; 32],
        },
        anchor: anchor(),
        targets: BTreeMap::new(),
    }
}

fn opened(runtime: &Path, manifest: &Manifest) -> Manifest {
    let programs: Vec<String> = manifest.targets.keys().cloned().collect();
    let targets = runner(runtime).start(|context| async move {
        let mut opened = BTreeMap::new();
        for program in programs {
            let context = context
                .child("snapshot")
                .with_attribute("program", &program);
            let name = commitment_name(STORE, &program);
            let commitment = Commitment::open(context, &name).await.unwrap();
            opened.insert(program, commitment.target().unwrap());
        }
        opened
    });
    Manifest {
        tip: manifest.tip,
        targets,
    }
}

fn copy_tree(from: &Path, to: &Path) {
    for (file, bytes) in tree(from) {
        file_at(to.join(file), &bytes);
    }
}

#[test]
fn every_snapshot_opens_at_the_targets_its_manifest_names_and_only_the_newest_is_kept() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    let copies = dir.join("copies");
    let kept = runner(&dir.join("runtime")).start(|context| {
        let (dir, copies) = (dir.clone(), copies.clone());
        async move {
            let mut rig = Rig::open(context, &dir, copied).await;
            rig.closed(7).await;
            assert!(rig.lender().lent().await.is_none(), "a copy is no snapshot");
            let mut kept = Vec::new();
            for height in [15, 23, 31, 39, 47] {
                match height {
                    23 => rig.store.add_program("d").await.unwrap(),
                    31 => rig.store.remove_program("b").await.unwrap(),
                    39 => {
                        rig.store.remove_program("d").await.unwrap();
                        rig.store.add_program("d").await.unwrap();
                    }
                    _ => {}
                }
                rig.closed(height).await;
                assert_eq!(rig.kept(), [height.to_string()]);
                let written = rig.dir.join(DIR).join(height.to_string()).join(MANIFEST);
                let written: Manifest = abi::decode(&std::fs::read(written).unwrap()).unwrap();
                assert_eq!(written, rig.head().manifest());
                copy_tree(&rig.files(height), &copies.join(height.to_string()));
                kept.push(written);
            }
            kept
        }
    });
    for manifest in kept {
        let copy = copies.join(manifest.tip.height.to_string());
        let partitions = listed(&copy);
        let named = |partition: &String| {
            let mut programs = manifest.targets.keys();
            programs.any(|program| partition.starts_with(&prefix(program)))
        };
        assert!(partitions.iter().all(named), "{partitions:?}");
        assert_eq!(opened(&copy, &manifest), manifest);
    }
}

#[test]
fn a_snapshot_neither_looks_at_nor_links_a_file_its_epoch_left_alone() {
    on_a_node(|context, dir| async move {
        let mut rig = Rig::open(context, &dir, copied).await;
        rig.closed(7).await;
        rig.closed(15).await;
        let before = rig.files(15);
        let quiet = rig.quiet_files(&before);
        assert!(!quiet.is_empty());
        let held: Vec<(Vec<u8>, u64)> = quiet
            .iter()
            .map(|file| {
                let file = before.join(file);
                let inode = std::fs::metadata(&file).unwrap().ino();
                (std::fs::read(file).unwrap(), inode)
            })
            .collect();
        for file in &quiet {
            std::fs::write(rig.dir.join("runtime").join(file), b"unlike what it held").unwrap();
        }
        rig.closed(23).await;
        for (file, (bytes, inode)) in quiet.iter().zip(held) {
            let file = rig.files(23).join(file);
            let metadata = std::fs::metadata(&file).unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), bytes, "{}", file.display());
            assert_eq!((metadata.ino(), metadata.nlink()), (inode, 1));
        }
    });
}

#[cfg(target_os = "linux")]
#[test]
fn the_real_clone_copies_the_bytes_or_is_refused_as_unsupported() {
    let temp = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..=u8::MAX).cycle().take(1 << 16).collect();
    std::fs::write(temp.path().join("source"), &bytes).unwrap();
    let source = File::open(temp.path().join("source")).unwrap();
    let copy = File::create_new(temp.path().join("copy")).unwrap();
    match super::reflink(&copy, &source) {
        Ok(()) => assert_eq!(std::fs::read(temp.path().join("copy")).unwrap(), bytes),
        Err(Refused::Unsupported(error)) => {
            println!("{} does not clone: {error}", temp.path().display())
        }
        Err(Refused::Failed(error)) => panic!("the clone failed: {error}"),
    }
}

static CLONED: AtomicUsize = AtomicUsize::new(0);

fn counted(copy: &File, source: &File) -> Result<(), Refused> {
    CLONED.fetch_add(1, Ordering::SeqCst);
    copied(copy, source)
}

#[test]
fn a_follower_replaying_finalized_epochs_clones_nothing_until_it_reaches_the_newest_one() {
    on_a_node(|context, dir| async move {
        let (finalized, known) = watch::channel(8 * EPOCH + 3);
        let mut rig = Rig::following(context, &dir, counted, known).await;
        for epoch in 1..8 {
            rig.closed(epoch * EPOCH - 1).await;
            assert_eq!(CLONED.load(Ordering::SeqCst), 0, "epoch {epoch}");
        }
        rig.closed(8 * EPOCH - 1).await;
        let copied = CLONED.load(Ordering::SeqCst);
        assert!(copied > 0);
        finalized.send_replace(10 * EPOCH);
        rig.closed(9 * EPOCH - 1).await;
        assert_eq!(CLONED.load(Ordering::SeqCst), copied);
        rig.closed(10 * EPOCH - 1).await;
        rig.closed(11 * EPOCH - 1).await;
        assert_eq!(rig.kept(), [(11 * EPOCH - 1).to_string()]);
        let held = rig.lender().lent().await.unwrap();
        assert_eq!(held.kept.head, rig.head());
    });
}

static UNSUPPORTED: AtomicUsize = AtomicUsize::new(0);

fn unsupported(_: &File, _: &File) -> Result<(), Refused> {
    UNSUPPORTED.fetch_add(1, Ordering::SeqCst);
    Err(Refused::Unsupported(io::Error::from(
        io::ErrorKind::Unsupported,
    )))
}

fn notes_nothing(store: &Store<Runtime>) -> bool {
    store
        .touched()
        .values()
        .all(|touched| *touched == Touched::Any)
}

#[test]
fn a_node_whose_filesystem_does_not_reflink_keeps_no_snapshot_and_asks_once() {
    on_a_node(|context, dir| async move {
        let mut rig = Rig::open(context, &dir, unsupported).await;
        for height in [7, 15, 23] {
            rig.closed(height).await;
            assert!(rig.lender().lent().await.is_none());
        }
        assert_eq!(UNSUPPORTED.load(Ordering::SeqCst), 1);
        assert!(rig.kept().is_empty());
        assert!(notes_nothing(&rig.store));
    });
}

static FAILS: AtomicBool = AtomicBool::new(false);

fn failing(copy: &File, source: &File) -> Result<(), Refused> {
    match FAILS.load(Ordering::SeqCst) {
        true => Err(Refused::Failed(io::Error::from(io::ErrorKind::StorageFull))),
        false => copied(copy, source),
    }
}

#[test]
fn a_snapshot_that_fails_leaves_the_one_before_it_whole_and_the_next_starts_from_a_new_copy() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    let manifest = runner(&dir.join("runtime")).start(|context| {
        let dir = dir.clone();
        async move {
            let mut rig = Rig::open(context, &dir, failing).await;
            rig.closed(7).await;
            rig.closed(15).await;
            let whole = tree(&rig.files(15));
            FAILS.store(true, Ordering::SeqCst);
            for height in [23, 31] {
                rig.closed(height).await;
                assert_eq!(rig.lender().lent().await.unwrap().kept.height, 15);
                assert_eq!(tree(&rig.files(15)), whole);
            }
            FAILS.store(false, Ordering::SeqCst);
            rig.closed(39).await;
            assert_eq!(rig.lender().lent().await.unwrap().kept.height, 15);
            rig.closed(47).await;
            assert_eq!(rig.kept(), ["47"]);
            rig.head().manifest()
        }
    });
    assert_eq!(
        opened(&dir.join(DIR).join("47").join(RUNTIME), &manifest),
        manifest
    );
}

static REACHED: Barrier = Barrier::new(2);
static GOES_ON: Barrier = Barrier::new(2);
static PARKED: AtomicBool = AtomicBool::new(false);

fn parked_once(copy: &File, source: &File) -> Result<(), Refused> {
    let first = !PARKED.swap(true, Ordering::SeqCst);
    if first {
        REACHED.wait();
        GOES_ON.wait();
    }
    copied(copy, source)
}

#[test]
fn blocks_go_on_under_the_first_copy_and_the_snapshot_holds_what_they_wrote() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    let manifest = runner(&dir.join("runtime")).start(|context| {
        let dir = dir.clone();
        async move {
            let mut rig = Rig::open(context, &dir, parked_once).await;
            rig.commit_to(7).await;
            rig.keep();
            REACHED.wait();
            rig.commit_to(15).await;
            rig.keep();
            rig.store.remove_program("b").await.unwrap();
            rig.commit_to(17).await;
            GOES_ON.wait();
            rig.settled();
            rig.closed(23).await;
            assert_eq!(rig.kept(), ["23"]);
            rig.head().manifest()
        }
    });
    let held = dir.join(DIR).join("23").join(RUNTIME);
    assert_eq!(opened(&held, &manifest), manifest);
    let of_the_removed = prefix("b");
    let mut partitions = listed(&held).into_iter();
    assert!(!partitions.any(|partition| partition.starts_with(&of_the_removed)));
}

#[test]
fn a_node_seated_as_a_validator_notes_nothing_and_copies_anew_once_it_follows_again() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().to_owned();
    let manifest = runner(&dir.join("runtime")).start(|context| {
        let dir = dir.clone();
        async move {
            let mut rig = Rig::open(context, &dir, copied).await;
            rig.closed(7).await;
            rig.closed(15).await;
            rig.commit_to(23).await;
            rig.snapshots.rest(&rig.store);
            assert!(notes_nothing(&rig.store));
            rig.snapshots.rest(&rig.store);
            rig.closed(31).await;
            assert_eq!(rig.kept(), [".laid", "15"]);
            rig.closed(39).await;
            assert_eq!(rig.kept(), ["39"]);
            rig.head().manifest()
        }
    });
    assert_eq!(
        opened(&dir.join(DIR).join("39").join(RUNTIME), &manifest),
        manifest
    );
}

const FILES: [(&str, &[u8]); 4] = [
    (
        "commitment-a-log_data/0000",
        b"the first section of a's log",
    ),
    ("commitment-a-log_data/0001", b"a's second"),
    ("commitment-a-merkle-meta/0", b""),
    (
        "commitment-b-log_data/0000",
        b"b's only section, a little longer than the others",
    ),
];

fn written_snapshot(dir: &Path, height: u64) {
    let snapshot = dir.join(height.to_string());
    for (path, bytes) in FILES {
        let path = snapshot.join(RUNTIME).join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    std::fs::write(
        snapshot.join(MANIFEST),
        abi::encode(&empty_manifest(height)),
    )
    .unwrap();
    std::fs::write(snapshot.join(ANCHOR), abi::encode(&anchor())).unwrap();
}

fn files() -> BTreeMap<String, Vec<u8>> {
    FILES
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
        .collect()
}

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![dir.to_owned()];
    while let Some(at) = dirs.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                dirs.push(path);
                continue;
            }
            let name = path.strip_prefix(dir).unwrap().to_str().unwrap().to_owned();
            files.insert(name, std::fs::read(&path).unwrap());
        }
    }
    files
}

fn logs(mut files: BTreeMap<String, Vec<u8>>) -> BTreeMap<String, Vec<u8>> {
    files.retain(|file, _| {
        let partition = file.split('/').next().unwrap();
        state::copy_of(partition).is_some()
    });
    files
}

fn framed(bytes: &[u8]) -> Vec<u8> {
    let mut framed = (bytes.len() as u32).to_le_bytes().to_vec();
    framed.extend_from_slice(bytes);
    framed
}

async fn answered(lender: &Lender, ask: Ask) -> Vec<u8> {
    answered_with(lender, ask, Parts::Logs).await
}

async fn answered_with(lender: &Lender, ask: Ask, parts: Parts) -> Vec<u8> {
    let held = lender.lent().await.unwrap();
    let answer = served(held, ask, parts, stranger()).await.unwrap();
    let mut answer = Box::pin(answer.unwrap());
    let mut bytes = Vec::new();
    while let Some(piece) = answer.next().await {
        bytes.extend_from_slice(&piece.unwrap());
    }
    bytes
}

fn pieces(bytes: &[u8], each: usize) -> impl Stream<Item = crate::Result<Bytes>> + use<> {
    let pieces: Vec<crate::Result<Bytes>> = bytes
        .chunks(each.max(1))
        .map(|piece| Ok(Bytes::copy_from_slice(piece)))
        .collect();
    futures::stream::iter(pieces)
}

#[::tokio::test(crate = "::tokio")]
async fn a_download_cut_at_any_byte_resumes_to_the_snapshot_byte_for_byte() {
    let temp = tempfile::tempdir().unwrap();
    let snapshots_dir = temp.path().join(DIR);
    written_snapshot(&snapshots_dir, 7);
    let keeper = adopting(&snapshots_dir);
    let lender = keeper.lender();
    let whole = answered(&lender, Ask::default()).await;
    for cut in 0..whole.len() {
        let into = temp.path().join(format!("into-{cut}"));
        let short = fetched(pieces(&whole[..cut], 1), &into).await;
        assert!(
            short.is_err(),
            "an answer cut at {cut} of {} reads whole",
            whole.len()
        );
        let resume = resumed(&into).await.unwrap();
        let rest = answered(&lender, Ask { resume }).await;
        assert!(rest.len() <= whole.len(), "a resume at {cut} asks for more");
        let manifest = fetched(pieces(&rest, rest.len()), &into)
            .await
            .unwrap()
            .manifest();
        assert_eq!(manifest, empty_manifest(7), "cut at {cut}");
        assert_eq!(tree(&into.join(RUNTIME)), files(), "cut at {cut}");
    }
    let into = temp.path().join("whole");
    let manifest = fetched(pieces(&whole, 3), &into).await.unwrap().manifest();
    assert_eq!(manifest, empty_manifest(7));
    assert_eq!(tree(&into.join(RUNTIME)), files());
    let written: Manifest = abi::decode(&std::fs::read(into.join(MANIFEST)).unwrap()).unwrap();
    assert_eq!(written, empty_manifest(7));
}

#[::tokio::test(crate = "::tokio")]
async fn a_large_file_is_read_a_piece_at_a_time_and_a_download_cut_in_one_holds_what_came() {
    let temp = tempfile::tempdir().unwrap();
    let snapshots_dir = temp.path().join(DIR);
    written_snapshot(&snapshots_dir, 7);
    let large = "commitment-c-log_data/0000";
    let bytes = vec![7; 2 * blob::PIECE_BYTES as usize + 9];
    let written = snapshots_dir.join("7").join(RUNTIME).join(large);
    std::fs::create_dir_all(written.parent().unwrap()).unwrap();
    std::fs::write(written, &bytes).unwrap();
    let keeper = adopting(&snapshots_dir);
    let held = keeper.lender().lent().await.unwrap();
    let answer = served(held, Ask::default(), Parts::Logs, stranger()).await;
    let pieces_sent = answer.unwrap().unwrap();
    let sent: Vec<Bytes> = pieces_sent.map(|piece| piece.unwrap()).collect().await;
    let longest = sent.iter().map(Bytes::len).max();
    assert_eq!(longest, Some(blob::PIECE_BYTES as usize));
    let whole = sent.concat();
    let into = temp.path().join("into");
    let (end, missing) = (4, 5);
    let cut = &whole[..whole.len() - end - missing];
    assert!(fetched(pieces(cut, 4 << 10), &into).await.is_err());
    let expected = Resume {
        height: 7,
        path: large.to_owned(),
        offset: (bytes.len() - missing) as u64,
    };
    assert_eq!(resumed(&into).await.unwrap(), Some(expected));
}

#[::tokio::test(crate = "::tokio")]
async fn a_download_that_holds_every_file_is_sent_no_byte_of_them_again() {
    let temp = tempfile::tempdir().unwrap();
    let snapshots_dir = temp.path().join(DIR);
    written_snapshot(&snapshots_dir, 7);
    let keeper = adopting(&snapshots_dir);
    let lender = keeper.lender();
    let whole = answered(&lender, Ask::default()).await;
    let into = temp.path().join("into");
    let short = fetched(pieces(&whole[..whole.len() - 4], 5), &into).await;
    assert!(short.is_err());
    let (last, bytes) = FILES[3];
    let len = bytes.len() as u64;
    let resume = resumed(&into).await.unwrap();
    let expected = Resume {
        height: 7,
        path: last.to_owned(),
        offset: len,
    };
    assert_eq!(resume, Some(expected));
    let rest = answered(&lender, Ask { resume }).await;
    let header = Part {
        path: last.to_owned(),
        len,
        from: len,
    };
    let only_the_ends = [
        framed(&abi::encode(&empty_head(7))),
        framed(&abi::encode(&header)),
        vec![0; 4],
    ]
    .concat();
    assert_eq!(rest, only_the_ends);
}

#[test]
fn a_stalled_download_reads_its_snapshot_whole_however_many_newer_ones_land_and_it_goes_then() {
    on_a_node(|context, dir| async move {
        let mut rig = Rig::open(context, &dir, copied).await;
        rig.closed(7).await;
        rig.closed(15).await;
        let whole = tree(&rig.files(15));
        let manifest = rig.head().manifest();
        let held = rig.lender().lent().await.unwrap();
        let mut stalled = Box::pin(
            served(held, Ask::default(), Parts::Logs, stranger())
                .await
                .unwrap()
                .unwrap(),
        );
        let mut read = Vec::new();
        for _ in 0..3 {
            read.push(stalled.next().await.unwrap().unwrap());
        }
        assert!(
            read[2].len() < QUIET_BYTES,
            "it stalls inside its first file"
        );
        for height in [23, 31, 39] {
            rig.closed(height).await;
            assert_eq!(rig.kept(), ["15".to_owned(), height.to_string()]);
        }
        let into = dir.join("into");
        let rest = stalled.map(|piece| piece.map_err(crate::Error::from));
        let answer = futures::stream::iter(read.into_iter().map(Ok)).chain(rest);
        assert_eq!(fetched(answer, &into).await.unwrap().manifest(), manifest);
        assert_eq!(tree(&into.join(RUNTIME)), logs(whole));
        rig.settled();
        assert_eq!(rig.kept(), ["39"], "its snapshot goes once its answer ends");
        rig.closed(47).await;
        let newest = rig.files(47);
        for file in rig.quiet_files(&newest) {
            let links = std::fs::metadata(newest.join(file)).unwrap().nlink();
            assert_eq!(
                links, 1,
                "a snapshot nobody reads is taken over, not linked"
            );
        }
    });
}

#[test]
fn two_downloads_of_one_snapshot_keep_it_until_both_end() {
    on_a_node(|context, dir| async move {
        let mut rig = Rig::open(context, &dir, copied).await;
        rig.closed(7).await;
        rig.closed(15).await;
        let first = rig.lender().lent().await.unwrap();
        let second = rig.lender().lent().await.unwrap();
        rig.closed(23).await;
        drop(first);
        rig.settled();
        assert_eq!(rig.kept(), ["15", "23"]);
        drop(second);
        rig.settled();
        assert_eq!(rig.kept(), ["23"]);
    });
}

#[test]
fn a_download_resumed_after_a_newer_snapshot_took_over_holds_the_newer_one_alone() {
    on_a_node(|context, dir| async move {
        let mut rig = Rig::open(context, &dir, copied).await;
        rig.closed(7).await;
        rig.closed(15).await;
        let lender = rig.lender();
        let whole = answered(&lender, Ask::default()).await;
        let into = dir.join("into");
        let short = fetched(pieces(&whole[..whole.len() / 2], 7), &into).await;
        assert!(short.is_err());
        rig.closed(23).await;
        let resume = resumed(&into).await.unwrap();
        assert_eq!(resume.as_ref().map(|resume| resume.height), Some(15));
        let rest = answered(&lender, Ask { resume }).await;
        let read = fetched(pieces(&rest, rest.len()), &into).await.unwrap();
        assert_eq!(read, rig.head());
        assert_eq!(tree(&into.join(RUNTIME)), logs(tree(&rig.files(23))));
    });
}

fn sent(mut answer: &[u8]) -> BTreeMap<String, u64> {
    let mut frame = || {
        let len = u32::from_le_bytes(*answer.first_chunk().unwrap()) as usize;
        let (frame, after) = answer[4..].split_at(len);
        answer = after;
        let part = (len > 0).then(|| abi::decode::<Part>(frame));
        if let Some(Ok(part)) = &part {
            answer = &answer[(part.len - part.from) as usize..];
        }
        part
    };
    frame();
    std::iter::from_fn(frame)
        .map(|part| part.unwrap())
        .map(|part| (part.path, part.len))
        .collect()
}

#[test]
fn a_join_and_its_source_agree_on_the_logs_whichever_of_them_is_the_older_build() {
    on_a_node(|context, dir| async move {
        let mut rig = Rig::open(context, &dir, copied).await;
        rig.closed(7).await;
        rig.closed(15).await;
        let (lender, held) = (rig.lender(), tree(&rig.files(15)));
        let lens = |files: &BTreeMap<String, Vec<u8>>| {
            let len = |(file, bytes): (&String, &Vec<u8>)| (file.clone(), bytes.len() as u64);
            files.iter().map(len).collect::<BTreeMap<_, _>>()
        };
        let (older, asks) = route::SNAPSHOT_LOGS.split_once('?').unwrap();
        assert_eq!(older, route::SNAPSHOT);
        let to_an_older = answered_with(&lender, Ask::default(), Parts::asked(None)).await;
        assert_eq!(sent(&to_an_older), lens(&held));
        let logs = logs(held);
        for asks in ["logs", asks, &format!("{asks}&a_later_word")] {
            let to_this = answered_with(&lender, Ask::default(), Parts::asked(Some(asks))).await;
            assert_eq!(sent(&to_this), lens(&logs), "asked {asks}");
        }

        let from_an_older = to_an_older;
        for cut in [from_an_older.len() / 3, from_an_older.len() * 2 / 3] {
            let into = dir.join(format!("into-{cut}"));
            let short = fetched(pieces(&from_an_older[..cut], 7), &into).await;
            assert!(short.is_err());
            let resume = resumed(&into).await.unwrap();
            let rest = answered_with(&lender, Ask { resume }, Parts::Every).await;
            let head = fetched(pieces(&rest, 1 << 12), &into).await.unwrap();
            assert_eq!(head, rig.head());
            assert_eq!(tree(&into.join(RUNTIME)), logs, "cut at {cut}");
        }
    });
}

#[::tokio::test(crate = "::tokio")]
async fn a_snapshot_with_packs_goes_whole_to_a_join_that_reads_them_and_to_no_other() {
    let temp = tempfile::tempdir().unwrap();
    let snapshots_dir = temp.path().join(DIR);
    written_snapshot(&snapshots_dir, 7);
    let pack = "commitment-a-packs/0000";
    file_at(snapshots_dir.join("7").join(RUNTIME).join(pack), b"a's");
    let keeper = adopting(&snapshots_dir);
    let lender = keeper.lender();
    let (_, asks) = route::SNAPSHOT_LOGS.split_once('?').unwrap();
    for older in [None, Some("logs"), Some("logs&a_later_word")] {
        let held = lender.lent().await.unwrap();
        let answer = served(held, Ask::default(), Parts::asked(older), stranger()).await;
        assert!(answer.unwrap().is_none(), "asked {older:?}");
    }
    let whole = answered_with(&lender, Ask::default(), Parts::asked(Some(asks))).await;
    let into = temp.path().join("into");
    fetched(pieces(&whole, 3), &into).await.unwrap();
    let mut held = files();
    held.insert(pack.to_owned(), b"a's".to_vec());
    assert_eq!(tree(&into.join(RUNTIME)), held);
}

#[::tokio::test(crate = "::tokio")]
async fn a_download_refuses_a_header_longer_than_a_node_message_before_buffering_it() {
    let temp = tempfile::tempdir().unwrap();
    let past = u32::try_from(node::BLOCK_BYTES + 1).unwrap().to_le_bytes();
    let into = temp.path().join("into");
    let refused = fetched(pieces(&past, past.len()), &into).await;
    assert!(
        matches!(refused, Err(crate::Error::Decode(_))),
        "{refused:?}"
    );
    let header = [framed(&abi::encode(&empty_head(7))), past.to_vec()].concat();
    let refused = fetched(pieces(&header, header.len()), &into).await;
    assert!(
        matches!(refused, Err(crate::Error::Decode(_))),
        "{refused:?}"
    );
}

#[::tokio::test(crate = "::tokio")]
async fn a_download_refuses_a_file_named_outside_its_directory() {
    let temp = tempfile::tempdir().unwrap();
    for path in ["../escaped", "/escaped", ""] {
        let header = Part {
            path: path.to_owned(),
            len: 1,
            from: 0,
        };
        let answer = [
            framed(&abi::encode(&empty_head(7))),
            framed(&abi::encode(&header)),
            b"x".to_vec(),
            vec![0; 4],
        ]
        .concat();
        let into = temp.path().join("into");
        let refused = fetched(pieces(&answer, answer.len()), &into).await;
        assert!(
            matches!(refused, Err(crate::Error::Decode(_))),
            "{path:?}: {refused:?}"
        );
        assert!(!temp.path().join("escaped").exists(), "{path:?}");
    }
}

#[::tokio::test(crate = "::tokio")]
async fn a_restarted_node_serves_its_newest_snapshot_whose_manifest_reads_as_its_own_and_removes_the_rest()
 {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join(DIR);
    for height in [5, 9, 12, 14] {
        written_snapshot(&dir, height);
    }
    std::fs::write(dir.join("12").join(MANIFEST), b"torn").unwrap();
    std::fs::write(
        dir.join("14").join(MANIFEST),
        abi::encode(&empty_manifest(13)),
    )
    .unwrap();
    for left in [".15", ".laid", "stray"] {
        std::fs::create_dir_all(dir.join(left).join(RUNTIME)).unwrap();
    }
    let keeper = adopting(&dir);
    let held = keeper.lender().lent().await.unwrap();
    assert_eq!(held.kept.height, 9);
    assert_eq!(held.kept.head, empty_head(9));
    assert_eq!(listed(&dir), ["9"]);
}

fn file_at(path: PathBuf, bytes: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_placed_snapshot_lays_the_logs_its_head_names_in_place_of_the_store_and_a_discard_removes_them()
{
    let temp = tempfile::tempdir().unwrap();
    let staging = temp.path().join("joining");
    let runtime = temp.path().join("runtime");
    let downloaded = staging.join(RUNTIME);
    let file = |program: &str, kind: &str| format!("{}{kind}/0", prefix(program));
    let copy = |program: &str, kind: &str| {
        let partition = format!("{}{kind}", prefix(program));
        format!("{}/0", state::copy_of(&partition).unwrap())
    };
    file_at(downloaded.join(file("a", "log_data")), b"the snapshot's");
    file_at(downloaded.join(file("a", "merkle-meta")), b"its start");
    file_at(
        downloaded.join(file("unnamed", "log_data")),
        b"no program's",
    );
    file_at(staging.join(MANIFEST), b"manifest");
    file_at(runtime.join(file("a", "log_data")), b"an earlier join's");
    file_at(runtime.join(file("b", "merkle-meta")), b"an earlier join's");
    file_at(runtime.join("elsewhere/0"), b"the node's");

    moved(&staging, &runtime, STORE, vec!["a".to_owned()]).unwrap();
    assert!(!staging.exists(), "the download stays after its move");
    let placed = BTreeMap::from([
        (copy("a", "log_data"), b"the snapshot's".to_vec()),
        (copy("a", "merkle-meta"), b"its start".to_vec()),
        ("elsewhere/0".to_owned(), b"the node's".to_vec()),
    ]);
    assert_eq!(tree(&runtime), placed);

    file_at(runtime.join(file("a", "log_data")), b"half taken in");
    file_at(staging.join(MANIFEST), b"a later download");
    discarded(&staging, &runtime, Some(STORE)).unwrap();
    assert!(!staging.exists(), "the download stays after a discard");
    let left = BTreeMap::from([("elsewhere/0".to_owned(), b"the node's".to_vec())]);
    assert_eq!(tree(&runtime), left);
}

#[::tokio::test(crate = "::tokio")]
async fn a_join_begins_with_none_of_the_copies_one_cut_off_left() {
    let temp = tempfile::tempdir().unwrap();
    let runtime = temp.path().join("runtime");
    let copy = state::copy_of(&format!("{}log_data", prefix("a"))).unwrap();
    file_at(runtime.join(copy).join("0"), b"a cut join's");
    file_at(runtime.join("elsewhere/0"), b"the node's");
    let unreachable = crate::Client::new("http://127.0.0.1:1");
    let mut placing = Placing::new(unreachable, temp.path(), runtime.clone());
    placing.place(STORE).await.unwrap_err();
    let left = BTreeMap::from([("elsewhere/0".to_owned(), b"the node's".to_vec())]);
    assert_eq!(tree(&runtime), left);
}
