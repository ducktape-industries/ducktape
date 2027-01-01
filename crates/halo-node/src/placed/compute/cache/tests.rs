use super::*;

const TOOK: u64 = 1 << 16;

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn put_bytes(path: &Path, len: usize, seed: u64) {
    let mut state = seed | 1;
    let bytes: Vec<u8> = (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        })
        .collect();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn emptied_folder(path: &Path) -> bool {
    fs::read_dir(path).unwrap().next().is_none()
}

/// Each path in a folder with its mode, when it was written, and its bytes or where it leads.
type Holding = BTreeMap<PathBuf, (u32, Stamp, Vec<u8>)>;

fn held_in(folder: &Path) -> Holding {
    let mut held = Holding::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(at) = folders.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let name = path.strip_prefix(folder).unwrap().to_path_buf();
            let (written, says) = match (meta.is_dir(), meta.is_symlink()) {
                (true, _) => (written_at(&meta), Vec::new()),
                (_, true) => {
                    let leads_to = fs::read_link(&path).unwrap();
                    ((0, 0), leads_to.to_str().unwrap().as_bytes().to_vec())
                }
                _ => (written_at(&meta), fs::read(&path).unwrap()),
            };
            held.insert(name, (meta.mode(), written, says));
            if meta.is_dir() {
                folders.push(path);
            }
        }
    }
    held
}

fn refused(_: &Path, _: &Path, _: Option<&Laid>) -> io::Result<Option<Laid>> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

fn cache_of(root: &Path, lending: Lending) -> Cache {
    Cache::opened(root, lending, copied, &[]).unwrap()
}

fn sharing(root: &Path, allowance: &Arc<Allowance>) -> Cache {
    let cache = cache_of(root, Lending::Bound);
    cache.within(allowance.clone()).unwrap()
}

fn kept_by(cache: &Cache) -> u64 {
    summed(&cache.lines, Line::kept_bytes).unwrap()
}

fn line_of(name: &str) -> LineKey {
    LineKey {
        line: name.to_owned(),
    }
}

fn writing(name: &str) -> Leasing {
    Leasing {
        line: name.to_owned(),
        writes: true,
        builds_from: Some(PathBuf::from("a run with no tree")),
    }
}

fn reading(name: &str) -> Leasing {
    Leasing {
        line: name.to_owned(),
        writes: false,
        builds_from: Some(PathBuf::from("a run with no tree")),
    }
}

fn manifest_of(cache: &Cache, key: &LineKey) -> Manifest {
    cache.line(key).unwrap().lock().unwrap().manifest.clone()
}

fn layers_of(cache: &Cache, name: &str) -> usize {
    usize::from(manifest_of(cache, &line_of(name)).layer.is_some())
}

fn written(cache: &Cache, name: &str, seed: u64, took: u64, free: u64) -> Ended {
    built(cache, name, "target/a", seed, took, free)
}

fn built(cache: &Cache, name: &str, file: &str, seed: u64, took: u64, free: u64) -> Ended {
    let run = cache.leased_with(&writing(name), || Ok(u64::MAX)).unwrap();
    put_bytes(&run.cache.join(file), took as usize, seed);
    let seat = run.seat.clone();
    let ended = ended_in(cache, run, true, free);
    vacated(seat);
    ended
}

struct Ended {
    released: Released,
    emptied: usize,
}

fn ended_in(cache: &Cache, run: Lease, passed: bool, free: u64) -> Ended {
    Ended {
        released: cache.release(run, passed).unwrap(),
        emptied: cache.settled(|| Ok(free)).unwrap(),
    }
}

fn vacated(seat: Option<PathBuf>) {
    if let Some(seat) = seat {
        removed(&seat).unwrap();
    }
}

fn ended_run(cache: &Cache, run: Lease, passed: bool) -> Ended {
    let seat = run.seat.clone();
    let ended = Ended {
        released: cache.release(run, passed).unwrap(),
        emptied: cache.settle().unwrap(),
    };
    vacated(seat);
    ended
}

fn read_from(cache: &Cache, name: &str) {
    let run = cache.lease(&reading(name)).unwrap();
    let ended = ended_run(cache, run, true);
    assert_eq!(ended.released, Released::Unadded(Unadded::Read));
}

#[test]
fn a_passed_run_leaves_its_folder_as_the_lines_layer_and_the_next_starts_from_a_clone_of_it() {
    for lending in [Lending::Bound, Lending::Lent] {
        let root = tempfile::tempdir().unwrap();
        let cache = cache_of(root.path(), lending);
        let first = cache.lease(&writing("7")).unwrap();
        assert!(emptied_folder(&first.cache));
        put(&first.cache.join("registry/crate"), "bytes");
        let ended = ended_run(&cache, first, true);
        assert_eq!(ended.released, Released::Added(0), "{lending:?}");
        let layer = root
            .path()
            .join(LINES)
            .join(line_of("7").dir_name())
            .join(LAYERS)
            .join(named(0));
        let next = cache.lease(&writing("7")).unwrap();
        assert_ne!(next.cache, layer);
        let crate_at = next.cache.join("registry/crate");
        assert_eq!(text(&crate_at).as_deref(), Some("bytes"));
        put(&crate_at, "changed");
        assert_eq!(
            text(&layer.join("registry/crate")).as_deref(),
            Some("bytes"),
            "a run writes its clone, never the layer"
        );
        let ended = ended_run(&cache, next, true);
        assert_eq!(ended.released, Released::Added(1));
        assert!(layer.exists(), "it waits for the next run that writes");
        let on_disk: Manifest = serde_json::from_slice(
            &fs::read(
                root.path()
                    .join(LINES)
                    .join(line_of("7").dir_name())
                    .join(MANIFEST),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(on_disk.layer.map(|layer| layer.number), Some(1));
        let third = cache.lease(&writing("7")).unwrap();
        assert!(!layer.exists(), "the third run started in it");
        assert_eq!(
            text(&third.cache.join("registry/crate")).as_deref(),
            Some("changed")
        );
    }
}

#[test]
fn a_failed_run_and_a_reader_add_nothing_and_leave_the_layer_as_it_was() {
    for lending in [Lending::Bound, Lending::Lent] {
        let root = tempfile::tempdir().unwrap();
        let cache = cache_of(root.path(), lending);
        written(&cache, "a", 1, TOOK, u64::MAX);
        let failing = cache.lease(&writing("a")).unwrap();
        put(&failing.cache.join("broken"), "x");
        let run = failing.run.clone();
        let ended = ended_run(&cache, failing, false);
        assert_eq!(ended.released, Released::Unadded(Unadded::Failed));
        assert!(!run.exists(), "a failed run's folder goes");
        read_from(&cache, "a");
        let next = cache.lease(&writing("a")).unwrap();
        assert!(!next.cache.join("broken").exists(), "{lending:?}");
        assert!(next.cache.join("target/a").exists());
        assert_eq!(manifest_of(&cache, &line_of("a")).layer.unwrap().number, 0);
    }
}

#[test]
fn bound_runs_of_one_line_each_clone_it_and_the_last_to_pass_leaves_the_layer() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let one = cache.lease(&writing("a")).unwrap();
    let two = cache.lease(&writing("a")).unwrap();
    assert_ne!(one.cache, two.cache);
    assert!(one.seat.is_none() && two.seat.is_none());
    put(&one.cache.join("who"), "one");
    put(&two.cache.join("who"), "two");
    assert!(one.cache.join("target/a").exists());
    assert_eq!(cache.release(one, true).unwrap(), Released::Added(1));
    assert_eq!(cache.release(two, true).unwrap(), Released::Added(2));
    assert_eq!(cache.settled(|| Ok(u64::MAX)), Ok(0));
    let present = cache.line(&line_of("a")).unwrap().lock().unwrap().top();
    let layers = present.as_deref().and_then(Path::parent).unwrap();
    let left = fs::read_dir(layers).unwrap().count();
    assert_eq!(left, 1, "it did not start from the layer it replaced");
    let next = cache.lease(&writing("a")).unwrap();
    assert_eq!(text(&next.cache.join("who")).as_deref(), Some("two"));
}

#[test]
fn a_run_that_writes_its_line_starts_in_the_layer_before_and_one_that_reads_it_leaves_that_there() {
    for lending in [Lending::Bound, Lending::Lent] {
        let root = tempfile::tempdir().unwrap();
        let cache = cache_of(root.path(), lending);
        let top = || cache.line(&line_of("a")).unwrap().lock().unwrap().top();
        let inode = |folder: &Path| fs::metadata(folder).unwrap().ino();
        written(&cache, "a", 1, TOOK, u64::MAX);
        let first = top().unwrap();
        let folder = inode(&first);
        built(&cache, "a", "target/b", 2, TOOK, u64::MAX);
        read_from(&cache, "a");
        assert!(first.is_dir(), "{lending:?}: a reader's folder is dropped");
        let present = top().unwrap();
        let next = cache.lease(&writing("a")).unwrap();
        assert!(!first.exists(), "{lending:?}");
        assert_eq!(inode(&next.cache), folder, "{lending:?}");
        assert_eq!(held_in(&next.cache), held_in(&present), "{lending:?}");
        put(&next.cache.join("target/b"), "half");
        ended_run(&cache, next, false);
        let again = cache.lease(&writing("a")).unwrap();
        assert_eq!(
            held_in(&again.cache),
            held_in(&present),
            "{lending:?}: nothing of the run that failed"
        );
    }
}

#[test]
fn a_layer_brought_up_to_date_is_the_present_one_and_only_what_its_run_touched_is_copied() {
    use std::os::unix::fs::symlink;
    let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let as_before = |path: &Path, text: &str| {
        put(path, text);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(then).unwrap();
    };
    let mode = |folder: &Path, mode| {
        fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
    };
    let root = tempfile::tempdir().unwrap();
    let (before, ran) = (root.path().join("before"), root.path().join("ran"));
    let files = [
        "same/a",
        "same/b",
        "rewritten",
        "gone",
        "one/crate",
        "two/crate",
        "file",
        "folder/in",
        "closed/old",
    ];
    for (number, name) in files.iter().enumerate() {
        as_before(&before.join(name), &number.to_string());
    }
    symlink("same/a", before.join("link")).unwrap();
    symlink("same/a", before.join("led")).unwrap();
    mode(&before.join("closed"), 0o555);
    let mut laid = copied(&before, &ran, None).unwrap().unwrap();
    let laid_last = laid.at;
    while laid.at == laid_last {
        laid.at = now_on_the_disk_of(&ran).unwrap();
    }
    as_before(&ran.join("rewritten"), "x");
    fs::remove_file(ran.join("gone")).unwrap();
    put(&ran.join("same/new"), "new");
    for (from, into) in [("one", "aside"), ("two", "one"), ("aside", "two")] {
        fs::rename(ran.join(from), ran.join(into)).unwrap();
    }
    fs::remove_file(ran.join("file")).unwrap();
    put(&ran.join("file/now"), "a folder");
    fs::remove_dir_all(ran.join("folder")).unwrap();
    put(&ran.join("folder"), "a file");
    fs::remove_file(ran.join("led")).unwrap();
    symlink("same/b", ran.join("led")).unwrap();
    mode(&ran.join("closed"), 0o755);
    put(&ran.join("closed/new"), "new");
    mode(&ran.join("closed"), 0o555);
    static COPIES: AtomicUsize = AtomicUsize::new(0);
    let counted: &FileClone = &|mut target, mut source| {
        COPIES.fetch_add(1, Ordering::Relaxed);
        io::copy(&mut source, &mut target).map(drop)
    };
    walked(&ran, &before, Some(&laid), counted).unwrap();
    let (brought, present) = (held_in(&before), held_in(&ran));
    for folder in [&before, &ran] {
        mode(&folder.join("closed"), 0o755);
    }
    assert_eq!(brought, present);
    let touched = [
        "rewritten",
        "same/new",
        "one/crate",
        "two/crate",
        "file/now",
        "folder",
        "closed/new",
    ];
    assert_eq!(COPIES.load(Ordering::Relaxed), touched.len());
}

#[test]
fn the_layer_before_goes_ahead_of_any_line_for_a_build_short_of_room_and_for_what_the_owner_lends()
{
    let root = tempfile::tempdir().unwrap();
    let allowance = Arc::new(Allowance::default());
    let cache = sharing(root.path(), &allowance);
    let replaced = || {
        let top = cache.line(&line_of("a")).unwrap().lock().unwrap().top();
        built(&cache, "a", "target/b", 3, TOOK, u64::MAX);
        let replaced = top.unwrap();
        assert!(replaced.is_dir());
        replaced
    };
    written(&cache, "idle", 1, TOOK, u64::MAX);
    written(&cache, "a", 2, TOOK, u64::MAX);
    let before = replaced();
    let free = || Ok(if before.exists() { 0 } else { u64::MAX });
    let next = cache.leased_with(&writing("b"), free).unwrap();
    assert_eq!(next.emptied, 0);
    assert!(!before.exists());
    cache.release(next, false).unwrap();
    let before = replaced();
    allowance.is(Some(kept_by(&cache) - 1));
    assert_eq!(cache.settled(|| Ok(u64::MAX)), Ok(0));
    assert!(!before.exists());
    assert_eq!((layers_of(&cache, "a"), layers_of(&cache, "idle")), (1, 1));
}

#[test]
fn the_walk_keeps_each_files_mode_and_times_and_each_link_whatever_clones_its_bytes() {
    let then = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let root = tempfile::tempdir().unwrap();
    let (from, into) = (root.path().join("from"), root.path().join("into"));
    let tool = from.join("bin/tool");
    put(&tool, "#!/bin/sh");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let file = fs::File::options().write(true).open(&tool).unwrap();
    file.set_modified(then).unwrap();
    std::os::unix::fs::symlink("bin/tool", from.join("tool")).unwrap();
    for number in 0..100 {
        put(
            &from.join(format!("deps/{number}/file")),
            &number.to_string(),
        );
    }
    let read_only = |folder: &Path, mode| {
        fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
    };
    let bin = fs::File::open(from.join("bin")).unwrap();
    bin.set_modified(then).unwrap();
    read_only(&from.join("bin"), 0o555);
    copied(&from, &into, None).unwrap();
    for number in 0..100 {
        let file = into.join(format!("deps/{number}/file"));
        assert_eq!(text(&file), Some(number.to_string()));
    }
    let meta = fs::metadata(into.join("bin")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o555);
    assert_eq!(meta.modified().unwrap(), then);
    for folder in [&from, &into] {
        read_only(&folder.join("bin"), 0o755);
    }
    let meta = fs::metadata(into.join("bin/tool")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o755);
    assert_eq!(meta.modified().unwrap(), then);
    assert_eq!(text(&into.join("bin/tool")).as_deref(), Some("#!/bin/sh"));
    let link = fs::read_link(into.join("tool")).unwrap();
    assert_eq!(link, Path::new("bin/tool"));
    let again = copied(&from, &into, None).unwrap_err();
    assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
}

#[test]
fn a_cache_on_a_disk_that_makes_no_clone_copies_its_layers() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::opened(root.path(), Lending::Bound, refused, &[]).unwrap();
    assert!(!root.path().join(PROBE).exists());
    let first = cache.lease(&writing("a")).unwrap();
    put(&first.cache.join("who"), "first");
    assert_eq!(cache.release(first, true).unwrap(), Released::Added(0));
    let second = cache.lease(&writing("a")).unwrap();
    let beside = cache.lease(&writing("a")).unwrap();
    put(&second.cache.join("who"), "second");
    assert_eq!(text(&beside.cache.join("who")).as_deref(), Some("first"));
}

#[test]
fn a_line_a_run_copies_is_kept_only_where_the_disk_holds_its_copy_too() {
    let layers_left = |cloner: Cloner, free_for_builds: u64| {
        let root = tempfile::tempdir().unwrap();
        let cache = Cache::opened(root.path(), Lending::Bound, cloner, &[]).unwrap();
        let first = cache.lease(&writing("a")).unwrap();
        put_bytes(&first.cache.join("built"), TOOK as usize, 1);
        let build = measured(&first.cache, &mut BTreeSet::new());
        let free = free_for_builds * build.unwrap().unwrap();
        ended_in(&cache, first, true, free);
        layers_of(&cache, "a")
    };
    assert_eq!(layers_left(refused, 2), 1);
    assert_eq!(layers_left(refused, 1), 0);
    assert_eq!(layers_left(copied, 1), 1);
}

#[test]
fn a_run_whose_copy_does_not_fit_starts_cold_once_the_other_lines_gave_way() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::opened(root.path(), Lending::Bound, refused, &[]).unwrap();
    written(&cache, "other", 1, TOOK, u64::MAX);
    written(&cache, "a", 2, TOOK, u64::MAX);
    let layered = |name: &str| {
        let line = cache.line(&line_of(name)).unwrap();
        let held = line.lock().unwrap();
        held.layered_bytes()
    };
    let (a, other) = (layered("a"), layered("other"));
    let lease = |free: u64| cache.leased_with(&writing("a"), || Ok(free)).unwrap();
    let fits = lease(a);
    assert!(fits.cache.join("target/a").exists());
    assert_eq!(layered("other"), other);
    cache.release(fits, false).unwrap();
    let given_way = lease(a.saturating_sub(other));
    assert!(given_way.cache.join("target/a").exists());
    assert_eq!(layered("other"), 0);
    let cold = lease(a - 1);
    assert!(emptied_folder(&cold.cache));
    assert_eq!(cold.layer, None);
    assert_eq!(layered("a"), a, "the runs that hold the layer keep it");
}

#[test]
fn a_copy_leaves_the_builds_going_what_they_have_yet_to_write() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::opened(root.path(), Lending::Bound, refused, &[]).unwrap();
    written(&cache, "a", 1, TOOK, u64::MAX);
    let manifest = manifest_of(&cache, &line_of("a"));
    let need = manifest.layer.unwrap().bytes + manifest.most_a_run_wrote.unwrap();
    let _going = cache.leased_with(&writing("b"), || Ok(u64::MAX)).unwrap();
    let layer = |free: u64| cache.leased_with(&writing("a"), || Ok(free)).unwrap().layer;
    assert_eq!(layer(need), Some(0));
    assert_eq!(layer(need - 1), None);
}

#[test]
fn a_run_that_leaves_what_a_clone_cannot_carry_keeps_nothing_and_the_layer_stays() {
    for lending in [Lending::Bound, Lending::Lent] {
        let root = tempfile::tempdir().unwrap();
        let cache = cache_of(root.path(), lending);
        written(&cache, "a", 1, TOOK, u64::MAX);
        let run = cache.lease(&writing("a")).unwrap();
        let unread = run.cache.join("unread");
        put(&unread, "x");
        fs::set_permissions(&unread, fs::Permissions::from_mode(0o200)).unwrap();
        let ended = ended_run(&cache, run, true);
        let uncloneable = Released::Unadded(Unadded::Uncloneable);
        assert_eq!(ended.released, uncloneable, "{lending:?}");
        let next = cache.lease(&writing("a")).unwrap();
        assert!(next.cache.join("target/a").exists());
        assert!(!next.cache.join("unread").exists());
    }
}

#[test]
fn overlapping_runs_clone_the_last_pass_not_the_seat_or_one_another() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Lent);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let line = root.path().join(LINES).join(line_of("a").dir_name());
    let seat = line.join(SEAT);
    let lent = seat.join(SEAT_CACHE);
    let first = cache.lease(&writing("a")).unwrap();
    assert_eq!(first.seat.as_deref(), Some(seat.as_path()));
    assert_eq!(first.cache, lent);
    assert!(lent.join("target/a").exists());
    put(&lent.join("held"), "held");
    let tool = seat.join("work/app/target/tool");
    put(&tool, "tool");
    let beside = cache.lease(&writing("a")).unwrap();
    assert_eq!(beside.lent, Lent::Beside);
    assert_eq!(beside.seat, None);
    let committed = fs::read(lent.join("target/a")).unwrap();
    assert_eq!(fs::read(beside.cache.join("target/a")).unwrap(), committed);
    assert!(!beside.cache.join("held").exists());
    put(&beside.cache.join("target/a"), "beside");
    let reader = cache.lease(&reading("a")).unwrap();
    assert_ne!(reader.cache, beside.cache);
    assert_eq!(fs::read(reader.cache.join("target/a")).unwrap(), committed);
    assert_eq!(fs::read(lent.join("target/a")).unwrap(), committed);
    let ended = ended_run(&cache, beside, true);
    assert_eq!(ended.released, Released::Unadded(Unadded::Beside));
    assert_eq!(text(&lent.join("held")).as_deref(), Some("held"));
    let released = cache.release(first, false).unwrap();
    assert_eq!(released, Released::Unadded(Unadded::Failed));
    assert!(!lent.exists());
    assert!(tool.exists(), "a run's tree stays until its run ends");
    let waiting = cache.lease(&writing("a")).unwrap();
    assert_eq!(waiting.lent, Lent::Beside, "the seat is still held");
    ended_run(&cache, waiting, false);
    vacated(Some(seat.clone()));
    let again = cache.lease(&writing("a")).unwrap();
    assert_eq!(again.seat.as_deref(), Some(seat.as_path()));
    assert_eq!(again.cache, lent);
    assert!(!lent.join("held").exists(), "a failed run's changes went");
    assert!(!tool.exists(), "a tree starts anew");
    put(&again.cache.join("passed"), "passed");
    let ended = ended_run(&cache, again, true);
    assert_eq!(ended.released, Released::Added(1));
    assert!(!seat.exists());
    let next = cache.lease(&writing("a")).unwrap();
    assert_eq!(next.cache, lent);
    assert!(!reader.cache.join("passed").exists());
    ended_run(&cache, reader, true);
    assert_eq!(fs::read(lent.join("target/a")).unwrap(), committed);
    assert_eq!(text(&lent.join("passed")).as_deref(), Some("passed"));
}

#[test]
fn overlapping_runs_are_each_left_the_room_their_line_takes() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Lent);
    written(&cache, "a", 1, TOOK, u64::MAX);
    written(&cache, "b", 2, TOOK, u64::MAX);
    let holder = cache.lease(&writing("a")).unwrap();
    assert_eq!(holder.lent, Lent::Line);
    let beside = cache.leased_with(&writing("a"), || Ok(2 * TOOK)).unwrap();
    assert_eq!(beside.lent, Lent::Beside);
    assert_eq!(
        layers_of(&cache, "b"),
        1,
        "the disk holds what both may write"
    );
    let cold = cache.lease(&writing("c")).unwrap();
    let other = cache.leased_with(&writing("c"), || Ok(0)).unwrap();
    assert!(emptied_folder(&other.cache));
    assert_eq!(layers_of(&cache, "b"), 0);
    assert_eq!(layers_of(&cache, "a"), 1, "a is held");
    ended_run(&cache, other, false);
    ended_run(&cache, cold, false);
    cache.release(beside, false).unwrap();
    cache.release(holder, false).unwrap();
}

#[test]
fn a_line_lent_when_its_halo_stopped_is_lent_again_once_the_cache_opens() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Lent);
    let stopped = cache.lease(&writing("a")).unwrap();
    let lent = stopped.cache.clone();
    put(&lent.join("target/a"), "half");
    drop(stopped);
    drop(cache);
    let cache = cache_of(root.path(), Lending::Lent);
    let next = cache.lease(&writing("a")).unwrap();
    assert_eq!(next.cache, lent);
    assert_eq!(next.lent, Lent::Line);
    assert!(text(&lent.join("target/a")).is_none());
}

#[test]
fn a_run_waits_for_its_line_only_where_runs_share_its_path_and_a_found_run_never_waits() {
    let root = tempfile::tempdir().unwrap();
    let bound = cache_of(&root.path().join("bound"), Lending::Bound);
    for _ in 0..2 {
        assert!(matches!(bound.turn(&writing("a")), Place::Unshared));
    }
    let lent = cache_of(&root.path().join("lent"), Lending::Lent);
    let lease = lent.lease(&writing("a")).unwrap();
    let found = lent.turn_of_a_found_run(&lease);
    assert!(found.is_some(), "nothing was in the seat");
    assert!(lent.turn_of_a_found_run(&lease).is_none());
    let Place::Queued(mut next) = lent.turn(&reading("a")) else {
        panic!("the found run holds the seat");
    };
    drop(found);
    assert!(next.try_recv().is_ok());
}

#[test]
fn a_line_others_hold_neither_empties_nor_empties_another_until_its_last_run_ends() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    let one = cache.leased_with(&writing("a"), || Ok(u64::MAX)).unwrap();
    let two = cache.leased_with(&writing("a"), || Ok(u64::MAX)).unwrap();
    put_bytes(&two.cache.join("target/a"), TOOK as usize, 1);
    let ended = ended_in(&cache, two, true, 0);
    assert_eq!(ended.released, Released::Added(0));
    assert_eq!(
        ended.emptied, 0,
        "a is held, and what its clone shares stays"
    );
    assert_eq!((layers_of(&cache, "a"), layers_of(&cache, "idle")), (1, 1));
    put_bytes(&one.cache.join("target/b"), TOOK as usize, 2);
    let ended = ended_in(&cache, one, true, 0);
    assert_eq!(
        ended.released,
        Released::Added(1),
        "its passed work is kept"
    );
    assert_eq!(ended.emptied, 1, "the last to end leaves the room");
    assert_eq!((layers_of(&cache, "a"), layers_of(&cache, "idle")), (1, 0));
}

#[test]
fn what_an_ended_run_leaves_stays_until_the_cache_settles_or_a_build_is_short_of_room() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let replaced = cache.line(&line_of("a")).unwrap().lock().unwrap().top();
    let replaced = replaced.unwrap();
    let ended_over_it = || {
        let run = cache.lease(&writing("a")).unwrap();
        let folder = run.run.clone();
        assert!(matches!(cache.release(run, true), Ok(Released::Added(_))));
        folder
    };
    let run = ended_over_it();
    assert!(
        run.exists() && replaced.exists(),
        "the run's end waits for no removal"
    );
    assert_eq!(cache.settled(|| Ok(u64::MAX)), Ok(0));
    assert!(!run.exists());
    assert!(replaced.exists(), "the next run that writes starts in it");
    let run = ended_over_it();
    cache.leased_with(&writing("c"), || Ok(u64::MAX)).unwrap();
    assert!(
        run.exists(),
        "a build the disk has room for waits for no removal"
    );
    let free = || Ok(if run.exists() { 0 } else { u64::MAX });
    let next = cache.leased_with(&writing("b"), free).unwrap();
    assert_eq!(
        next.emptied, 0,
        "what the ended run left goes before a line does"
    );
    assert_eq!(layers_of(&cache, "a"), 1);
}

#[test]
fn a_run_that_starts_from_a_layer_waits_for_ended_runs_folders_and_then_empties_lines_only_while_the_disk_is_short()
 {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    written(&cache, "a", 2, TOOK, u64::MAX);
    let ended = || {
        let run = cache.leased_with(&reading("a"), || Ok(u64::MAX)).unwrap();
        let folder = run.run.clone();
        cache.release(run, true).unwrap();
        folder
    };
    let left = [ended(), ended(), ended(), ended()];
    let gone = || left.iter().filter(|folder| !folder.exists()).count();
    let begun = |free: &dyn Fn() -> u64| cache.leased_with(&reading("a"), || Ok(free())).unwrap();
    let one = begun(&|| TOOK);
    assert_eq!(gone(), 0, "the disk holds all that this run may write");
    let two = begun(&|| TOOK * gone() as u64);
    assert_eq!(
        gone(),
        2,
        "two runs may write the build twice, and wait no longer"
    );
    let three = begun(&|| 0);
    assert_eq!(gone(), 4);
    let emptied = [&one, &two, &three].map(|run| run.emptied);
    assert_eq!(emptied, [0, 0, 1], "a line goes once no folder is left to");
    let four = begun(&|| 0);
    assert_eq!(four.emptied, 0, "a disk that stays short holds no run");
    for run in [one, two, three, four] {
        cache.release(run, false).unwrap();
    }
}

#[test]
fn a_found_run_that_started_from_a_layer_counts_in_the_room_the_next_one_waits_for() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let held = cache.lease(&reading("a")).unwrap();
    drop(cache);
    let one = std::slice::from_ref(&held);
    let cache = Cache::opened(root.path(), Lending::Bound, copied, one).unwrap();
    let ended = cache.leased_with(&reading("a"), || Ok(u64::MAX)).unwrap();
    let left = ended.run.clone();
    cache.release(ended, true).unwrap();
    let next = cache.leased_with(&reading("a"), || Ok(TOOK)).unwrap();
    assert!(!left.exists(), "the found run may write as much again");
    cache.release(next, false).unwrap();
    cache.release(held, false).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn what_a_run_writes_lies_uncompressed_wherever_the_disk_takes_the_mark() {
    let marked = |path: &Path| {
        let marks = rustix::fs::ioctl_getflags(fs::File::open(path).unwrap());
        marks.is_ok_and(|marks| marks.contains(UNCOMPRESSED))
    };
    let root = tempfile::tempdir().unwrap();
    let (tried, kept) = (root.path().join("tried"), root.path().join("cache"));
    fs::create_dir_all(&tried).unwrap();
    fs::create_dir_all(kept.join(RUNS)).unwrap();
    let _ = kept_whole(&tried);
    let cache = cache_of(&kept, Lending::Bound);
    let run = cache.lease(&writing("a")).unwrap();
    let built = run.cache.join("target/a");
    put(&built, "built");
    assert_eq!(marked(&built), marked(&tried));
    cache.release(run, false).unwrap();
}

#[test]
fn a_line_leased_again_while_what_its_last_run_left_is_removed_empties_no_other() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    written(&cache, "a", 2, TOOK, u64::MAX);
    let run = cache.lease(&writing("a")).unwrap();
    cache.release(run, true).unwrap();
    let next = std::cell::OnceCell::new();
    let holding = Leasing {
        builds_from: None,
        ..reading("a")
    };
    let short_as_the_next_run_begins = || {
        next.get_or_init(|| cache.lease(&holding).unwrap());
        Ok(0)
    };
    assert_eq!(cache.settled(short_as_the_next_run_begins), Ok(0));
    assert_eq!(layers_of(&cache, "idle"), 1);
}

#[test]
fn a_line_is_its_name_apart_from_every_other_and_a_reader_adds_nothing() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    let run = cache.lease(&writing("dev")).unwrap();
    put(&run.cache.join("target/lib.rlib"), "dev's");
    assert_eq!(cache.release(run, true).unwrap(), Released::Added(0));
    let other = cache.lease(&writing("7 dev")).unwrap();
    assert!(emptied_folder(&other.cache), "another line");
    cache.release(other, false).unwrap();
    let read = cache.lease(&reading("dev")).unwrap();
    let built = read.cache.join("target/lib.rlib");
    assert_eq!(text(&built).as_deref(), Some("dev's"));
    put(&built, "a branch's");
    let released = cache.release(read, true).unwrap();
    assert_eq!(released, Released::Unadded(Unadded::Read));
    let again = cache.lease(&writing("dev")).unwrap();
    let kept = again.cache.join("target/lib.rlib");
    assert_eq!(text(&kept).as_deref(), Some("dev's"));
}

#[test]
fn a_line_of_any_name_length_leases_and_opens_again() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    let name = format!("{} refs/heads/dev", "r".repeat(300));
    assert_eq!(
        written(&cache, &name, 1, TOOK, u64::MAX).released,
        Released::Added(0)
    );
    drop(cache);
    let cache = cache_of(root.path(), Lending::Bound);
    let again = cache.lease(&writing(&name)).unwrap();
    assert!(again.cache.join("target/a").exists());
    let other = cache.lease(&writing("core refs/heads/dev")).unwrap();
    assert!(emptied_folder(&other.cache));
}

#[test]
fn opening_keeps_each_lines_manifest_and_its_layer_and_clears_the_rest() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let unreleased = cache.lease(&writing("b")).unwrap();
    put(&unreleased.cache.join("half"), "half");
    let dir = root.path().join(LINES).join(line_of("a").dir_name());
    put(&dir.join("stray"), "stray");
    fs::create_dir_all(dir.join(LAYERS).join(named(9))).unwrap();
    drop(cache);
    let cache = cache_of(root.path(), Lending::Bound);
    assert_eq!(layers_of(&cache, "a"), 1);
    assert!(emptied_folder(&root.path().join(RUNS)));
    assert!(!dir.join("stray").exists());
    assert!(!dir.join(LAYERS).join(named(9)).exists());
    let next = cache.lease(&writing("a")).unwrap();
    assert!(next.cache.join("target/a").exists());
}

#[test]
fn a_line_an_earlier_cache_kept_as_stacked_layers_opens_empty_and_its_layers_go() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(LINES).join(line_of("7").dir_name());
    for number in [0, 1] {
        put(&dir.join(LAYERS).join(named(number)).join("f"), "old");
    }
    let stacked = r#"{"generation":3,"next":2,"line":"7","layers":[{"number":0,"bytes":1},{"number":1,"bytes":1}],"last_leased":5}"#;
    fs::write(dir.join(MANIFEST), stacked).unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    let manifest = manifest_of(&cache, &line_of("7"));
    assert_eq!(manifest.layer, None);
    assert_eq!(manifest.generation, 3);
    assert!(emptied_folder(&dir.join(LAYERS)));
    let next = cache.lease(&writing("7")).unwrap();
    assert!(emptied_folder(&next.cache));
}

#[test]
fn opening_drops_a_layer_laid_under_another_layout_and_keeps_one_laid_under_its_own() {
    for lending in [Lending::Bound, Lending::Lent] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(LINES).join(line_of("7").dir_name());
        put(&dir.join(LAYERS).join(named(0)).join("f"), "old");
        let unmarked = r#"{"generation":1,"next":1,"line":"7","layer":{"number":0,"bytes":1}}"#;
        fs::write(dir.join(MANIFEST), unmarked).unwrap();
        let cache = cache_of(root.path(), lending);
        let kept = manifest_of(&cache, &line_of("7")).layer.is_some();
        assert_eq!(kept, lending == Lending::Bound, "{lending:?}");
        let next = cache.lease(&writing("7")).unwrap();
        assert_eq!(next.cache.join("f").exists(), lending == Lending::Bound);
        assert_eq!(ended_run(&cache, next, true).released, Released::Added(1));
        drop(cache);
        let cache = cache_of(root.path(), lending);
        assert!(
            manifest_of(&cache, &line_of("7")).layer.is_some(),
            "{lending:?}"
        );
    }
}

#[test]
fn short_of_room_to_run_again_the_cache_empties_its_least_recently_leased_lines_first() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    assert_eq!(written(&cache, "b", 2, TOOK, TOOK).emptied, 0);
    read_from(&cache, "a");
    let ended = written(&cache, "c", 3, TOOK, TOOK / 2);
    assert_eq!(ended.emptied, 1);
    assert_eq!(layers_of(&cache, "b"), 0, "b was leased before a was read");
    for name in ["a", "c"] {
        assert_eq!(layers_of(&cache, name), 1, "line {name}");
    }
}

#[test]
fn a_lines_first_run_empties_the_stalest_lines_until_the_largest_build_from_nothing_has_room() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    written(&cache, "b", 2, TOOK, u64::MAX);
    let roomy = cache.leased_with(&writing("c"), || Ok(TOOK)).unwrap();
    let kept = (layers_of(&cache, "a"), layers_of(&cache, "b"));
    assert_eq!(kept, (1, 1), "the disk already has the room a run took");
    assert_eq!(roomy.emptied, 0);
    cache.release(roomy, false).unwrap();
    let short = cache.leased_with(&writing("d"), || Ok(TOOK / 2)).unwrap();
    assert_eq!(short.emptied, 1, "its log says so");
    assert_eq!(layers_of(&cache, "a"), 0, "a was leased before b");
    assert_eq!(layers_of(&cache, "b"), 1);
    cache.release(short, false).unwrap();
}

#[test]
fn a_line_a_run_does_not_build_in_empties_nothing_however_new_it_is() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    written(&cache, "b", 2, TOOK, u64::MAX);
    let beside = Leasing {
        builds_from: None,
        ..writing("fetched")
    };
    let new = cache.leased_with(&beside, || Ok(0)).unwrap();
    assert_eq!(new.emptied, 0);
    put_bytes(&new.cache.join("store"), TOOK as usize, 3);
    drop(cache);
    let held = std::slice::from_ref(&new);
    let cache = Cache::opened(root.path(), Lending::Bound, copied, held).unwrap();
    let going = cache.leased_with(&writing("c"), || Ok(TOOK)).unwrap();
    assert_eq!(going.emptied, 0, "the new line counts as no build going");
    cache.release(going, false).unwrap();
    let ended = ended_in(&cache, new, true, 0);
    assert_eq!(ended.released, Released::Added(0));
    assert_eq!(ended.emptied, 0, "it asks for no room to be fetched again");
    let kept = (layers_of(&cache, "a"), layers_of(&cache, "b"));
    assert_eq!(kept, (1, 1));
}

#[test]
fn only_a_run_built_from_empty_sets_the_room_a_first_run_waits_for() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let ended = built(&cache, "a", "target/b", 2, 1 << 10, u64::MAX);
    assert_eq!(ended.released, Released::Added(1));
    let recorded = manifest_of(&cache, &line_of("a")).most_a_run_wrote;
    assert_eq!(recorded, Some(TOOK), "a's second run stood on its layer");
    let first = cache.leased_with(&writing("c"), || Ok(TOOK / 2)).unwrap();
    assert_eq!(layers_of(&cache, "a"), 0);
    cache.release(first, false).unwrap();
}

#[test]
fn what_other_runs_write_meanwhile_is_no_part_of_the_room_a_build_asks() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let ended = written(&cache, "b", 2, TOOK, TOOK);
    assert_eq!(ended.emptied, 0, "the disk fell to what one build takes");
    let next = cache.leased_with(&writing("c"), || Ok(TOOK)).unwrap();
    assert_eq!(next.emptied, 0, "b asks for its own bytes alone");
    cache.release(next, false).unwrap();
}

#[test]
fn each_run_building_from_nothing_at_once_is_left_its_own_room() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    written(&cache, "b", 2, TOOK, u64::MAX);
    let one = cache.leased_with(&writing("c"), || Ok(TOOK)).unwrap();
    assert_eq!(one.emptied, 0);
    let two = cache.leased_with(&writing("d"), || Ok(TOOK)).unwrap();
    assert_eq!(two.emptied, 1, "c has written nothing yet");
    assert_eq!(layers_of(&cache, "b"), 1);
    cache.release(one, false).unwrap();
    cache.release(two, false).unwrap();
}

#[test]
fn a_build_going_asks_only_for_what_it_has_yet_to_write() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let quarter = TOOK / 4;
    let one = cache.leased_with(&writing("b"), || Ok(TOOK)).unwrap();
    put_bytes(&one.cache.join("target/b"), (TOOK - quarter) as usize, 2);
    let two = cache.leased_with(&writing("c"), || Ok(TOOK + quarter));
    let two = two.unwrap();
    assert_eq!(two.emptied, 0, "b has a quarter left and c the whole");
    cache.release(two, false).unwrap();
    put_bytes(&one.cache.join("target/more"), TOOK as usize, 3);
    let three = cache.leased_with(&writing("d"), || Ok(TOOK)).unwrap();
    assert_eq!(three.emptied, 0, "b is past its record and asks nothing");
    cache.release(three, false).unwrap();
    cache.release(one, false).unwrap();
}

fn once_the_disks_clock_moves(folder: &Path) {
    let now = now_on_the_disk_of(folder).unwrap();
    while now_on_the_disk_of(folder).unwrap() == now {}
}

#[test]
fn a_run_on_a_layer_is_left_the_room_a_run_of_its_line_takes_in_its_tree_as_well() {
    let (root, halo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    let release = |run: &str| Leasing {
        builds_from: Some(halo.path().join(run)),
        ..writing("release")
    };
    let first = cache.lease(&release("first")).unwrap();
    put_bytes(&first.cache.join("cargo/registry"), TOOK as usize, 2);
    for (built, seed) in [("tree/tmp/target/a", 3), ("tree/out/b", 4)] {
        put_bytes(&halo.path().join("first").join(built), TOOK as usize, seed);
    }
    ended_in(&cache, first, true, u64::MAX);
    let recorded = manifest_of(&cache, &line_of("release")).most_a_run_wrote;
    assert_eq!(recorded, Some(3 * TOOK));
    let begun = |run: &str, free: u64| cache.leased_with(&release(run), || Ok(free)).unwrap();
    let roomy = begun("roomy", 3 * TOOK);
    assert!(
        roomy.cache.join("cargo/registry").exists(),
        "it has a layer"
    );
    assert_eq!(roomy.emptied, 0);
    cache.release(roomy, false).unwrap();
    let short = begun("short", 2 * TOOK);
    assert_eq!((short.emptied, layers_of(&cache, "idle")), (1, 0));
    cache.release(short, false).unwrap();
}

#[test]
fn a_run_on_a_layer_is_counted_by_what_it_writes_and_not_by_what_it_was_laid() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    written(&cache, "a", 2, TOOK, u64::MAX);
    let recorded = || manifest_of(&cache, &line_of("a")).most_a_run_wrote;
    let writes = |leasing: &Leasing, files: &[&str]| {
        let run = cache.leased_with(leasing, || Ok(u64::MAX)).unwrap();
        once_the_disks_clock_moves(&run.cache);
        for file in files {
            put_bytes(&run.cache.join(file), TOOK as usize, 3);
        }
        run
    };
    let going = writes(&writing("a"), &["b"]);
    let next = cache.leased_with(&writing("c"), || Ok(TOOK)).unwrap();
    assert_eq!(next.emptied, 0, "the run on a's layer wrote all it may");
    cache.release(next, false).unwrap();
    cache.release(going, true).unwrap();
    assert_eq!(recorded(), Some(TOOK), "its layer holds twice that");
    let more = ["c", "d", "e"];
    cache.release(writes(&writing("a"), &more), false).unwrap();
    assert_eq!(recorded(), Some(TOOK), "a failed run built no whole");
    cache.release(writes(&reading("a"), &more), true).unwrap();
    assert_eq!(recorded(), Some(3 * TOOK), "a's layer stayed, and it grew");
    cache.release(writes(&writing("a"), &["f"]), true).unwrap();
    assert_eq!(recorded(), Some(3 * TOOK), "a later run may take as much");
}

#[test]
fn a_build_from_nothing_counts_until_it_ends_whatever_its_line_gained_meanwhile() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let [one, two] = [1, 2].map(|_| cache.leased_with(&writing("b"), || Ok(u64::MAX)));
    let (one, two) = (one.unwrap(), two.unwrap());
    put_bytes(&one.cache.join("target/b"), TOOK as usize, 2);
    let ended = ended_in(&cache, one, true, u64::MAX);
    assert_eq!(ended.released, Released::Added(0));
    let on_a_layer = cache.leased_with(&writing("b"), || Ok(u64::MAX)).unwrap();
    let next = cache.leased_with(&writing("c"), || Ok(2 * TOOK)).unwrap();
    assert_eq!(next.emptied, 1, "b's second run still has all to write");
    cache.release(next, false).unwrap();
    cache.release(two, false).unwrap();
    written(&cache, "a", 1, TOOK, u64::MAX);
    let last = cache.leased_with(&writing("d"), || Ok(2 * TOOK)).unwrap();
    assert_eq!(last.emptied, 0, "b's second run asks for nothing any more");
    cache.release(last, false).unwrap();
    cache.release(on_a_layer, false).unwrap();
}

#[test]
fn builds_that_begin_together_make_room_one_at_a_time() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let line = cache.line(&line_of("a")).unwrap();
    let layer = line.lock().unwrap().top().unwrap();
    let there_as_the_other_looked = Mutex::new(None);
    let (cache, layer, there) = (&cache, &layer, &there_as_the_other_looked);
    std::thread::scope(|scope| {
        let first = cache.leased_with(&writing("b"), move || {
            scope.spawn(move || {
                let looked = || {
                    *there.lock().unwrap() = Some(layer.exists());
                    Ok(u64::MAX)
                };
                cache.leased_with(&writing("c"), looked).unwrap()
            });
            Ok(0)
        });
        assert_eq!(first.unwrap().emptied, 1);
    });
    let there = *there.lock().unwrap();
    assert_eq!(there, Some(false), "it read the room the first had made");
}

#[test]
fn a_reopened_cache_leaves_room_for_the_builds_its_held_leases_began() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let held = cache.leased_with(&writing("b"), || Ok(TOOK)).unwrap();
    drop(cache);
    let one = std::slice::from_ref(&held);
    let cache = Cache::opened(root.path(), Lending::Bound, copied, one).unwrap();
    let next = cache.leased_with(&writing("c"), || Ok(TOOK)).unwrap();
    assert_eq!(next.emptied, 1, "b still builds");
    cache.release(next, false).unwrap();
    cache.release(held, false).unwrap();
}

fn kept_by_an_earlier_cache(root: &Path, name: &str, bytes: u64, room: u64) {
    let dir = root.join(LINES).join(line_of(name).dir_name());
    put(&dir.join(LAYERS).join(named(0)).join("f"), "old");
    let earlier = format!(
        r#"{{"generation":0,"next":1,"line":"{name}","layer":{{"number":0,"bytes":{bytes}}},"room_a_first_run_took":{room}}}"#
    );
    fs::write(dir.join(MANIFEST), earlier).unwrap();
}

#[test]
fn a_line_an_earlier_cache_kept_asks_for_itself_no_more_than_its_layer_holds() {
    for (room, asked) in [(5, 5), (50, 9), (0, 9)] {
        let root = tempfile::tempdir().unwrap();
        kept_by_an_earlier_cache(root.path(), "7", 9, room);
        let cache = cache_of(root.path(), Lending::Bound);
        written(&cache, "idle", 1, TOOK, u64::MAX);
        let failed = |cache: &Cache, free| {
            let run = cache.leased_with(&writing("7"), || Ok(u64::MAX)).unwrap();
            ended_in(cache, run, false, free).emptied
        };
        failed(&cache, u64::MAX);
        drop(cache);
        let cache = cache_of(root.path(), Lending::Bound);
        assert_eq!(failed(&cache, asked), 0, "{room} taken");
        assert_eq!(failed(&cache, asked - 1), 1, "a full disk makes room");
    }
}

#[test]
fn what_a_line_recorded_of_its_build_from_nothing_alone_is_where_its_record_begins() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(LINES).join(line_of("7").dir_name());
    put(&dir.join(LAYERS).join(named(0)).join("f"), "old");
    let earlier = r#"{"generation":0,"next":1,"line":"7","layer":{"number":0,"bytes":9},"build_from_nothing":5}"#;
    fs::write(dir.join(MANIFEST), earlier).unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    let recorded = manifest_of(&cache, &line_of("7")).own_record();
    assert_eq!(recorded, Some(5));
}

#[test]
fn a_line_an_earlier_cache_kept_never_stands_for_a_build_no_run_measured() {
    let root = tempfile::tempdir().unwrap();
    kept_by_an_earlier_cache(root.path(), "7", TOOK, TOOK);
    let cache = cache_of(root.path(), Lending::Bound);
    let first = cache.leased_with(&writing("8"), || Ok(0)).unwrap();
    assert_eq!(first.emptied, 0, "no build is measured yet");
    cache.release(first, false).unwrap();
    written(&cache, "7", 1, TOOK, u64::MAX);
    let on_its_layer = manifest_of(&cache, &line_of("7")).record();
    assert_eq!(on_its_layer, None, "the run built only what was new");
    let small = TOOK / 4;
    written(&cache, "9", 2, small, u64::MAX);
    let next = cache.leased_with(&writing("8"), || Ok(small)).unwrap();
    assert_eq!(next.emptied, 0, "the largest measured build has room");
    cache.release(next, false).unwrap();
}

#[test]
fn a_line_that_gathered_many_builds_empties_before_the_stale_lines_that_hold_one() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    for name in ["a", "b"] {
        written(&cache, name, 1, TOOK, u64::MAX);
    }
    for file in ["one", "two", "three"] {
        built(&cache, "gathers", file, 2, TOOK, u64::MAX);
    }
    let next = cache.leased_with(&writing("c"), || Ok(0)).unwrap();
    assert_eq!(next.emptied, 1);
    assert_eq!(layers_of(&cache, "gathers"), 0, "though leased last");
    for name in ["a", "b"] {
        assert_eq!(layers_of(&cache, name), 1, "line {name}");
    }
    cache.release(next, false).unwrap();
    for file in ["one", "two"] {
        built(&cache, "gathers", file, 2, TOOK, u64::MAX);
    }
    let ended = built(&cache, "gathers", "three", 2, TOOK, 0);
    assert_eq!(ended.emptied, 1, "it makes room for itself first");
    assert_eq!(layers_of(&cache, "gathers"), 0);
    for name in ["a", "b"] {
        assert_eq!(layers_of(&cache, name), 1, "line {name}");
    }
}

#[test]
fn a_run_that_builds_in_its_tree_hides_no_line_that_gathered_many_builds() {
    let (root, halo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let cache = cache_of(root.path(), Lending::Bound);
    let release = Leasing {
        builds_from: Some(halo.path().to_owned()),
        ..writing("release")
    };
    let run = cache.lease(&release).unwrap();
    put_bytes(&run.cache.join("cargo/registry"), TOOK as usize, 1);
    put_bytes(&halo.path().join("tree/target"), 8 * TOOK as usize, 2);
    ended_in(&cache, run, true, u64::MAX);
    for file in ["one", "two", "three"] {
        built(&cache, "gathers", file, 3, TOOK, u64::MAX);
    }
    let next = cache.leased_with(&writing("c"), || Ok(8 * TOOK)).unwrap();
    assert_eq!(next.emptied, 1, "a run may write nine times as much");
    let stay = (layers_of(&cache, "gathers"), layers_of(&cache, "release"));
    assert_eq!(stay, (0, 1), "though the release was leased least recently");
}

#[test]
fn the_lease_order_holds_across_a_reopen() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    written(&cache, "b", 2, TOOK, u64::MAX);
    read_from(&cache, "a");
    drop(cache);
    let cache = cache_of(root.path(), Lending::Bound);
    let ended = written(&cache, "c", 3, TOOK, TOOK / 2);
    assert_eq!(ended.emptied, 1);
    assert_eq!(layers_of(&cache, "b"), 0, "b was leased least recently");
    assert_eq!(layers_of(&cache, "a"), 1);
}

#[test]
fn a_failed_build_of_a_line_without_a_record_asks_for_no_room() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let run = cache.leased_with(&writing("b"), || Ok(u64::MAX)).unwrap();
    put_bytes(&run.cache.join("target/a"), 1 << 16, 2);
    let ended = ended_in(&cache, run, false, 0);
    assert_eq!(ended.released, Released::Unadded(Unadded::Failed));
    assert_eq!(ended.emptied, 0);
    assert_eq!(layers_of(&cache, "a"), 1);
}

#[test]
fn runs_a_disk_their_line_filled_fails_leave_it_room() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    built(&cache, "a", "target/a", 2, TOOK, u64::MAX);
    built(&cache, "a", "target/b", 3, TOOK, u64::MAX);
    let begun = || cache.leased_with(&writing("a"), || Ok(u64::MAX)).unwrap();
    let (one, two) = (begun(), begun());
    let ended = ended_in(&cache, one, false, 0);
    assert_eq!(ended.emptied, 0, "a is held");
    let ended = ended_in(&cache, two, false, 0);
    assert_eq!(ended.released, Released::Unadded(Unadded::Failed));
    assert_eq!(ended.emptied, 1, "the next run of a has room");
    assert_eq!((layers_of(&cache, "a"), layers_of(&cache, "idle")), (0, 1));
}

#[test]
fn a_reader_that_ends_last_leaves_the_room_a_layer_added_before_it_took() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "idle", 1, TOOK, u64::MAX);
    let reader = cache.leased_with(&reading("a"), || Ok(u64::MAX)).unwrap();
    let ended = written(&cache, "a", 2, TOOK, 0);
    assert_eq!((ended.released, ended.emptied), (Released::Added(0), 0));
    let ended = ended_in(&cache, reader, true, 0);
    assert_eq!(ended.released, Released::Unadded(Unadded::Read));
    assert_eq!(ended.emptied, 1);
    assert_eq!((layers_of(&cache, "a"), layers_of(&cache, "idle")), (1, 0));
}

#[test]
fn caches_that_keep_more_than_the_owner_lends_empty_the_stalest_lines_however_free_the_disk_is() {
    let root = tempfile::tempdir().unwrap();
    let allowance = Arc::new(Allowance::default());
    let cache = sharing(root.path(), &allowance);
    let took = |name: &str, seed: u64| written(&cache, name, seed, TOOK, u64::MAX);
    assert_eq!((took("a", 1).emptied, took("b", 2).emptied), (0, 0));
    let one = kept_by(&cache) / 2;
    assert!(one >= TOOK, "a line keeps what its run wrote");
    allowance.is(Some(2 * one));
    assert_eq!(
        cache.settled(|| Ok(u64::MAX)),
        Ok(0),
        "all of it is no more"
    );
    assert_eq!(took("c", 3).emptied, 1);
    let kept = ["a", "b", "c"].map(|name| layers_of(&cache, name));
    assert_eq!(kept, [0, 1, 1]);
    allowance.is(Some(one));
    assert_eq!(cache.settled(|| Ok(u64::MAX)), Ok(1));
    assert_eq!(kept_by(&cache), one);
    allowance.is(None);
    assert_eq!(took("a", 4).emptied, 0);
}

#[test]
fn what_an_idle_programs_cache_keeps_gives_way_to_the_cache_of_the_one_that_works() {
    let (idles, works) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let allowance = Arc::new(Allowance::default());
    let idle = sharing(idles.path(), &allowance);
    for (name, seed) in [("a", 1), ("b", 2), ("c", 3)] {
        written(&idle, name, seed, TOOK, u64::MAX);
    }
    let one = kept_by(&idle) / 3;
    allowance.is(Some(3 * one));
    let working = sharing(works.path(), &allowance);
    let took = |name: &str, seed: u64| written(&working, name, seed, TOOK, u64::MAX).emptied;
    assert_eq!((took("a", 4), took("b", 5)), (1, 1));
    let left = ["a", "b", "c"].map(|name| layers_of(&idle, name));
    assert_eq!((left, kept_by(&working)), ([0, 0, 1], 2 * one));
    assert_eq!(working.room_within(None), Ok(3 * one));
    assert_eq!(allowance.kept(), Ok(Some(3 * one)));
    let kept_on = |disk_of_the_working: u64, taken_there: u64| {
        allowance.kept_on(|root| {
            Ok(match root == works.path() {
                true => Under {
                    disk: disk_of_the_working,
                    taken: taken_there,
                },
                false => Under {
                    disk: 1,
                    taken: one,
                },
            })
        })
    };
    assert_eq!(
        kept_on(1, one),
        Ok(Some(one)),
        "a disk that compresses holds them in less than they say"
    );
    assert_eq!(
        kept_on(2, u64::MAX),
        Ok(Some(3 * one)),
        "what is taken on one disk says nothing of a cache on another"
    );
    assert_eq!(kept_on(2, one), Ok(Some(2 * one)));
}

#[test]
fn caches_that_settle_at_once_give_up_no_more_than_the_owner_took_back() {
    let roots: Vec<_> = (0..4).map(|_| tempfile::tempdir().unwrap()).collect();
    let allowance = Arc::new(Allowance::default());
    let caches: Vec<Cache> = (roots.iter())
        .map(|root| sharing(root.path(), &allowance))
        .collect();
    for (cache, seed) in caches.iter().zip(1..) {
        written(cache, "a", seed, TOOK, u64::MAX);
    }
    let one = kept_by(&caches[0]);
    allowance.is(Some(3 * one));
    let emptied: usize = std::thread::scope(|threads| {
        let settling: Vec<_> = (caches.iter())
            .map(|cache| threads.spawn(|| cache.settled(|| Ok(u64::MAX)).unwrap()))
            .collect();
        settling
            .into_iter()
            .map(|going| going.join().unwrap())
            .sum()
    });
    assert_eq!(emptied, 1);
    let left: Vec<usize> = caches.iter().map(|cache| layers_of(cache, "a")).collect();
    assert_eq!(left, [0, 1, 1, 1]);
}

#[test]
fn the_room_a_run_has_is_what_is_free_and_what_lines_no_run_holds_would_leave_it() {
    let root = tempfile::tempdir().unwrap();
    let allowance = Arc::new(Allowance::default());
    let cache = sharing(root.path(), &allowance);
    written(&cache, "a", 1, TOOK, u64::MAX);
    written(&cache, "b", 2, TOOK, u64::MAX);
    let one = kept_by(&cache) / 2;
    let room = |available: u64, taken: u64| {
        cache.room_within(Some(disk::Space {
            total: available.saturating_add(taken),
            free: available,
            available,
        }))
    };
    assert_eq!(room(10, 9 * one), Ok(10 + 2 * one));
    assert_eq!(
        room(10, one),
        Ok(10 + one),
        "a disk that compresses gives back no more than was taken on it"
    );
    let going = cache.leased_with(&writing("a"), || Ok(u64::MAX)).unwrap();
    assert_eq!(room(10, 9 * one), Ok(10 + one));
    allowance.is(Some(3 * one));
    assert_eq!(cache.room_within(None), Ok(2 * one));
    assert_eq!(room(10, 9 * one), Ok(10 + one));
    allowance.is(Some(0));
    assert_eq!(cache.room_within(None), Ok(0));
    ended_in(&cache, going, false, u64::MAX);
}

#[test]
fn a_line_a_run_still_holds_never_empties() {
    let root = tempfile::tempdir().unwrap();
    let cache = cache_of(root.path(), Lending::Bound);
    written(&cache, "a", 1, TOOK, u64::MAX);
    let holder = cache.lease(&writing("a")).unwrap();
    let short = cache.leased_with(&writing("c"), || Ok(0)).unwrap();
    assert_eq!(layers_of(&cache, "a"), 1, "a run holds a");
    cache.release(short, false).unwrap();
    cache.release(holder, false).unwrap();
}

#[test]
fn a_reopened_cache_keeps_what_its_held_leases_name_counts_them_and_clears_the_rest() {
    for lending in [Lending::Bound, Lending::Lent] {
        let root = tempfile::tempdir().unwrap();
        let cache = cache_of(root.path(), lending);
        let held = cache.lease(&writing("7")).unwrap();
        let unheld = cache.lease(&writing("7")).unwrap();
        put(&held.cache.join("built"), "kept");
        let carried = serde_json::to_vec(&held).unwrap();
        let held: Lease = serde_json::from_slice(&carried).unwrap();
        drop(cache);
        let reopened = Cache::opened(root.path(), lending, copied, std::slice::from_ref(&held));
        let reopened = reopened.unwrap();
        assert!(held.run.is_dir(), "{lending:?}");
        assert_eq!(text(&held.cache.join("built")).as_deref(), Some("kept"));
        if let Some(seat) = &held.seat {
            assert!(seat.is_dir(), "a held seat stays");
        }
        assert!(!unheld.run.exists(), "a lease no run holds is cleared");
        let line = reopened.line(&line_of("7")).unwrap();
        assert_eq!(line.lock().unwrap().leases, 1);
        reopened.release(held, true).unwrap();
        assert_eq!(line.lock().unwrap().leases, 0);
    }
}
