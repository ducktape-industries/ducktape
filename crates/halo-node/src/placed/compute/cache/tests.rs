use std::process::Command;

use super::*;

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

fn whited_out(path: &Path) {
    put(path, "");
    let flags = rustix::fs::XattrFlags::empty();
    rustix::fs::lsetxattr(path, "user.overlay.whiteout", b"", flags).unwrap();
}

fn made_opaque(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    let flags = rustix::fs::XattrFlags::empty();
    rustix::fs::lsetxattr(dir, "user.overlay.opaque", b"y", flags).unwrap();
}

fn unfolded(ended: Ended) -> Released {
    assert!(ended.fold.is_none(), "nothing folds yet");
    ended.released
}

fn layers_on_disk(cache: &Cache, requester: u64) -> Vec<String> {
    let at = cache
        .root
        .join(LINES)
        .join(requester.to_string())
        .join(LAYERS);
    let mut names: Vec<String> = fs::read_dir(at)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn manifest_of(cache: &Cache, requester: u64) -> Manifest {
    cache
        .line(&own(requester))
        .unwrap()
        .lock()
        .unwrap()
        .manifest
        .clone()
}

fn stacking(cache: Cache, requester: u64, layers: u64) -> Cache {
    let line = Line::empty(cache.root.join(LINES).join(requester.to_string()));
    let lowers: Vec<PathBuf> = (0..=layers).map(|number| line.layer(number)).collect();
    let run = cache.run_dir(0);
    let options = wrap::overlay_options(&lowers, &run.join(UPPER), &run.join(WORK));
    let limit = Limit {
        bytes: options.len(),
    };
    Cache { limit, ..cache }
}

#[test]
fn a_passed_run_adds_its_upper_as_the_top_layer_and_a_failed_one_adds_nothing() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let first = cache.lease(7, &Caching::Requesters).unwrap();
    assert!(first.overlay.lowers.is_empty());
    put(&first.overlay.upper.join("registry/crate"), "bytes");
    let held = cache.lease(7, &Caching::Requesters).unwrap();
    assert_eq!(
        unfolded(cache.release(first, true).unwrap()),
        Released::Added(0)
    );
    let next = cache.lease(7, &Caching::Requesters).unwrap();
    let layer = root
        .path()
        .join(LINES)
        .join("7")
        .join(LAYERS)
        .join(named(0));
    assert_eq!(next.overlay.lowers, std::slice::from_ref(&layer));
    assert_eq!(
        text(&layer.join("registry/crate")).as_deref(),
        Some("bytes")
    );
    put(&held.overlay.upper.join("broken"), "x");
    let held_run = held.run.clone();
    let failed = unfolded(cache.release(held, false).unwrap());
    assert_eq!(failed, Released::Unadded(Unadded::Failed));
    assert!(!held_run.exists(), "a failed run's upper goes");
    assert_eq!(layers_on_disk(&cache, 7), [named(0)]);
    let ended = cache.release(next, true).unwrap();
    assert_eq!(ended.released, Released::Added(1));
    assert!(ended.fold.is_some(), "a layer on another folds");
    let manifest = manifest_of(&cache, 7);
    let numbers: Vec<u64> = manifest.layers.iter().map(|layer| layer.number).collect();
    assert_eq!(numbers, [0, 1]);
    let on_disk: Manifest = serde_json::from_slice(
        &fs::read(root.path().join(LINES).join("7").join(MANIFEST)).unwrap(),
    )
    .unwrap();
    assert_eq!(on_disk.layers, manifest.layers);
}

#[test]
fn a_layer_on_another_folds_with_it_into_what_the_stack_showed_and_one_added_meanwhile_folds_next()
{
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let first = cache.lease(7, &Caching::Requesters).unwrap();
    let upper = &first.overlay.upper;
    put(&upper.join("f"), "one");
    put(&upper.join("g"), "gone");
    put(&upper.join("d/x"), "x");
    put(&upper.join("c"), "c");
    put(&upper.join("deps/kept"), "kept");
    assert_eq!(
        unfolded(cache.release(first, true).unwrap()),
        Released::Added(0)
    );
    let second = cache.lease(7, &Caching::Requesters).unwrap();
    let upper = &second.overlay.upper;
    put(&upper.join("f"), "two");
    whited_out(&upper.join("g"));
    made_opaque(&upper.join("d"));
    put(&upper.join("d/y"), "y");
    put(&upper.join("deps/new"), "new");
    let ended = cache.release(second, true).unwrap();
    assert_eq!(ended.released, Released::Added(1));
    let fold = ended.fold.expect("a layer on another folds");
    let during = cache.lease(7, &Caching::Requesters).unwrap();
    put(&during.overlay.upper.join("late"), "late");
    let late = cache.release(during, true).unwrap();
    assert_eq!(late.released, Released::Added(3));
    assert!(late.fold.is_none(), "one fold at a time");
    let reader = cache.lease(7, &Caching::Requesters).unwrap();
    let (outcome, next) = fold.run().unwrap();
    assert_eq!(outcome, Folded::Replaced(2));
    let numbers: Vec<u64> = (manifest_of(&cache, 7).layers.iter())
        .map(|layer| layer.number)
        .collect();
    assert_eq!(
        numbers,
        [2, 3],
        "a layer added during the fold stays on top"
    );
    let next = next.expect("a layer added during the fold folds next");
    assert_eq!(
        layers_on_disk(&cache, 7),
        [named(0), named(1), named(2), named(3)],
        "a leased layer stays until its lease ends"
    );
    assert!(cache.release(reader, false).unwrap().fold.is_none());
    assert_eq!(layers_on_disk(&cache, 7), [named(2), named(3)]);
    let (outcome, after_next) = next.run().unwrap();
    assert_eq!(outcome, Folded::Replaced(4));
    assert!(after_next.is_none());
    assert_eq!(layers_on_disk(&cache, 7), [named(4)]);
    let after = cache.lease(7, &Caching::Requesters).unwrap();
    let [folded] = after.overlay.lowers.as_slice() else {
        panic!("one layer after a fold: {:?}", after.overlay.lowers);
    };
    assert_eq!(text(&folded.join("f")).as_deref(), Some("two"));
    assert!(
        !folded.join("g").exists(),
        "a whiteout hides what is under it"
    );
    assert!(
        !folded.join("d/x").exists(),
        "an opaque folder hides the one under it"
    );
    assert_eq!(text(&folded.join("d/y")).as_deref(), Some("y"));
    assert_eq!(text(&folded.join("c")).as_deref(), Some("c"));
    assert_eq!(text(&folded.join("deps/kept")).as_deref(), Some("kept"));
    assert_eq!(text(&folded.join("deps/new")).as_deref(), Some("new"));
    assert_eq!(text(&folded.join("late")).as_deref(), Some("late"));
    assert_eq!(
        cache.release(after, true).unwrap().released,
        Released::Added(5)
    );
}

#[test]
fn a_failed_fold_empties_its_line_so_the_next_passed_run_adds_again() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let first = cache.lease(7, &Caching::Requesters).unwrap();
    put(&first.overlay.upper.join("a"), "a");
    unfolded(cache.release(first, true).unwrap());
    let second = cache.lease(7, &Caching::Requesters).unwrap();
    put(&second.overlay.upper.join("a"), "again");
    let ended = cache.release(second, true).unwrap();
    let fold = ended.fold.expect("a layer on another folds");
    let stale = cache.lease(7, &Caching::Requesters).unwrap();
    removed(&stale.overlay.lowers[0]).unwrap();
    let into = fold.into.clone();
    let (Folded::Failed(_), None) = fold.run().unwrap() else {
        panic!("a fold over a missing layer fails");
    };
    assert!(!into.exists());
    let manifest = manifest_of(&cache, 7);
    assert_eq!(manifest.generation, 1, "a failed fold empties its line");
    assert!(manifest.layers.is_empty());
    let next = cache.lease(7, &Caching::Requesters).unwrap();
    assert!(next.overlay.lowers.is_empty());
    put(&next.overlay.upper.join("b"), "b");
    let added = cache.release(next, true).unwrap().released;
    assert_eq!(added, Released::Added(3));
    let late = cache.release(stale, true).unwrap().released;
    assert_eq!(late, Released::Unadded(Unadded::Reset));
    assert!(matches!(settled(10, 5), Settle::Reset));
    assert!(matches!(settled(5, 5), Settle::Replace));
}

#[test]
fn a_line_that_leaves_too_little_room_folds_first_and_empties_only_when_still_short() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    assert_eq!(unfolded(rewritten(&cache, 1)), Released::Added(0));
    let one = manifest_of(&cache, 7).layers[0].bytes;
    assert!(one > 0);
    let free = one / 2;
    let stale = cache.lease(7, &Caching::Requesters).unwrap();
    let again = cache.lease(7, &Caching::Requesters).unwrap();
    put_bytes(&again.overlay.upper.join("target/a"), 1 << 16, 3);
    let ended = cache.released(again, true, Ok(free)).unwrap();
    let fold = ended.fold.expect("a layer on another folds");
    assert!(matches!(fold.run().unwrap(), (Folded::Replaced(_), None)));
    let manifest = manifest_of(&cache, 7);
    assert_eq!(
        manifest.generation, 0,
        "folded, the line leaves room to run again"
    );
    assert_eq!(manifest.layers.len(), 1);
    let grown = cache.lease(7, &Caching::Requesters).unwrap();
    put_bytes(&grown.overlay.upper.join("target/b"), 1 << 16, 3);
    let ended = cache.released(grown, true, Ok(free)).unwrap();
    let fold = ended.fold.expect("a layer on another folds");
    assert!(
        matches!(fold.run().unwrap(), (Folded::Reset, None)),
        "two different files leave too little room"
    );
    let manifest = manifest_of(&cache, 7);
    assert_eq!(manifest.generation, 1);
    assert!(manifest.layers.is_empty());
    put(&stale.overlay.upper.join("target/c"), "old");
    let released = unfolded(cache.release(stale, true).unwrap());
    assert_eq!(released, Released::Unadded(Unadded::Reset));
    assert!(
        layers_on_disk(&cache, 7).is_empty(),
        "the last lease of a retired layer removes it"
    );
    let fresh = cache.lease(7, &Caching::Requesters).unwrap();
    assert!(fresh.overlay.lowers.is_empty());
}

#[test]
fn a_requester_never_waits_on_another_requesters_line() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let seven = cache.line(&own(7)).unwrap();
    let _held = seven.lock().unwrap();
    let other = cache.lease(8, &Caching::Requesters).unwrap();
    put(&other.overlay.upper.join("target/lib.rlib"), "eight's");
    assert_eq!(
        unfolded(cache.release(other, true).unwrap()),
        Released::Added(0)
    );
}

#[test]
fn a_run_sees_only_its_own_requesters_cache() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let one = cache.lease(7, &Caching::Requesters).unwrap();
    put(&one.overlay.upper.join("target/lib.rlib"), "seven's");
    cache.release(one, true).unwrap();
    let other = cache.lease(8, &Caching::Requesters).unwrap();
    assert!(other.overlay.lowers.is_empty());
    let again = cache.lease(7, &Caching::Requesters).unwrap();
    let built = again.overlay.lowers[0].join("target/lib.rlib");
    assert_eq!(text(&built).as_deref(), Some("seven's"));
}

#[test]
fn opening_keeps_each_lines_manifest_and_its_layers_and_clears_the_rest() {
    let root = tempfile::tempdir().unwrap();
    put(
        &root.path().join("accounts/21/3/target/old"),
        "the merged layout",
    );
    let cache = Cache::open(root.path()).unwrap();
    let run = cache.lease(7, &Caching::Requesters).unwrap();
    put(&run.overlay.upper.join("target/a"), "a");
    cache.release(run, true).unwrap();
    let cut = cache.lease(7, &Caching::Requesters).unwrap();
    drop(cache);
    let line = root.path().join(LINES).join("7");
    put(&line.join(LAYERS).join(named(9)).join("stray"), "x");
    put(&line.join(FOLDING).join(named(5)).join("half"), "x");
    put(&line.join(MANIFEST_WRITING), "{");
    put(
        &root
            .path()
            .join(LINES)
            .join("8")
            .join(LAYERS)
            .join(named(0))
            .join("a"),
        "no manifest",
    );
    put(
        &root.path().join(LINES).join("x").join("a"),
        "not a requester",
    );
    let cache = Cache::open(root.path()).unwrap();
    assert!(!root.path().join("accounts").exists());
    assert!(!cut.run.exists(), "a run cut by a stop is cleared");
    assert_eq!(layers_on_disk(&cache, 7), [named(0)]);
    assert!(!line.join(FOLDING).exists());
    assert!(!line.join(MANIFEST_WRITING).exists());
    assert!(!root.path().join(LINES).join("8").exists());
    assert!(!root.path().join(LINES).join("x").exists());
    let next = cache.lease(7, &Caching::Requesters).unwrap();
    assert_eq!(
        text(&next.overlay.lowers[0].join("target/a")).as_deref(),
        Some("a")
    );
}

#[test]
fn a_layer_counts_each_hard_linked_file_once() {
    let root = tempfile::tempdir().unwrap();
    put(&root.path().join("deps/a"), &"x".repeat(8192));
    fs::hard_link(root.path().join("deps/a"), root.path().join("a")).unwrap();
    let once = fs::metadata(root.path().join("a")).unwrap().blocks() * 512;
    assert_eq!(size(root.path(), &mut BTreeSet::new()).unwrap(), once);
}

#[test]
fn a_layer_overlayfs_left_with_mode_000_is_still_cleared() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    let shut = root
        .path()
        .join(RUNS)
        .join(named(0))
        .join(WORK)
        .join("work");
    fs::create_dir_all(&shut).unwrap();
    fs::create_dir(shut.join("inner")).unwrap();
    fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
    Cache::open(root.path()).unwrap();
    assert!(!root.path().join(RUNS).join(named(0)).exists());
}

#[test]
#[ignore = "mounts overlays through bwrap in a user namespace, which a compute run's sandbox refuses: run it on a host with --ignored"]
fn stacked_layers_mount_through_bwrap_top_first_and_a_fold_reads_the_same() {
    let root = tempfile::tempdir().unwrap();
    let cache = stacking(Cache::open(&root.path().join("cache")).unwrap(), 7, 2);
    let seen_at = root.path().join("seen");
    fs::create_dir(&seen_at).unwrap();
    let shell = |lease: &Lease, script: &str| -> String {
        let mut command = Command::new("bwrap");
        command.args(["--unshare-user", "--dev-bind", "/", "/"]);
        wrap::cached(&mut command, &lease.overlay, &seen_at);
        command.args(["sh", "-c", script, "sh"]).arg(&seen_at);
        let ran = command.output().unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        String::from_utf8(ran.stdout).unwrap()
    };
    let read = r#"cd "$1" && cat f && for p in g d/x d/y r r2/inner c; do if [ -e "$p" ]; then echo "$p here"; else echo "$p gone"; fi; done"#;
    let first = cache.lease(7, &Caching::Requesters).unwrap();
    shell(
        &first,
        r#"cd "$1" && echo one > f && echo gone > g && mkdir d r && echo x > d/x && echo r > r/inner && echo c > c"#,
    );
    assert_eq!(
        cache.release(first, true).unwrap().released,
        Released::Added(0)
    );
    let second = cache.lease(7, &Caching::Requesters).unwrap();
    shell(
        &second,
        r#"cd "$1" && echo two > f && rm g && rm -r d && mkdir d && echo y > d/y && mv r r2"#,
    );
    let ended = cache.release(second, true).unwrap();
    assert_eq!(ended.released, Released::Added(1));
    let top = cache.line(&own(7)).unwrap().lock().unwrap().layer(1);
    let whiteout = fs::symlink_metadata(top.join("g")).unwrap();
    assert_eq!(mark(&top.join("g"), &whiteout), Mark::Whiteout);
    let recreated = fs::symlink_metadata(top.join("d")).unwrap();
    assert_eq!(mark(&top.join("d"), &recreated), Mark::Opaque);
    let shown = "two\ng gone\nd/x gone\nd/y here\nr gone\nr2/inner here\nc here\n";
    let stacked = cache.lease(7, &Caching::Requesters).unwrap();
    assert_eq!(stacked.overlay.lowers.len(), 2);
    assert_eq!(shell(&stacked, read), shown);
    cache.release(stacked, false).unwrap();
    let fold = ended.fold.expect("a layer on another folds");
    let (outcome, next) = fold.run().unwrap();
    assert_eq!(outcome, Folded::Replaced(2));
    assert!(next.is_none());
    let after_fold = cache.lease(7, &Caching::Requesters).unwrap();
    assert_eq!(after_fold.overlay.lowers.len(), 1);
    assert_eq!(shell(&after_fold, read), shown);
}

fn rewritten(cache: &Cache, seed: u64) -> Ended {
    let run = cache.lease(7, &Caching::Requesters).unwrap();
    put_bytes(&run.overlay.upper.join("target/a"), 1 << 16, seed);
    cache.release(run, true).unwrap()
}

#[test]
fn a_line_its_runs_keep_rewriting_stays_one_layer_the_size_of_what_they_left() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    assert_eq!(unfolded(rewritten(&cache, 1)), Released::Added(0));
    let one = manifest_of(&cache, 7).layers[0].bytes;
    for seed in 2..=6 {
        let fold = rewritten(&cache, seed)
            .fold
            .expect("a layer on another folds");
        assert!(matches!(fold.run().unwrap(), (Folded::Replaced(_), None)));
        let layers = manifest_of(&cache, 7).layers;
        assert_eq!(layers.len(), 1, "run {seed}");
        assert_eq!(layers[0].bytes, one, "run {seed}");
        assert_eq!(layers_on_disk(&cache, 7).len(), 1, "run {seed}");
    }
}

#[test]
fn a_line_left_stacked_by_an_earlier_cache_folds_at_its_next_release_whatever_its_run_did() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    rewritten(&cache, 1);
    let never_run = rewritten(&cache, 2).fold.expect("a layer on another folds");
    drop(never_run);
    drop(cache);
    let cache = Cache::open(root.path()).unwrap();
    assert_eq!(manifest_of(&cache, 7).layers.len(), 2);
    let failing = cache.lease(7, &Caching::Requesters).unwrap();
    let fold = (cache.release(failing, false).unwrap().fold).expect("a stacked line folds");
    assert!(matches!(fold.run().unwrap(), (Folded::Replaced(_), None)));
    assert_eq!(layers_on_disk(&cache, 7).len(), 1);
}

#[test]
fn a_line_whose_mount_takes_no_more_layers_adds_nothing_until_its_fold_lands() {
    let root = tempfile::tempdir().unwrap();
    let cache = stacking(Cache::open(root.path()).unwrap(), 7, 2);
    assert_eq!(unfolded(rewritten(&cache, 1)), Released::Added(0));
    let second = cache.lease(7, &Caching::Requesters).unwrap();
    let third = cache.lease(7, &Caching::Requesters).unwrap();
    put(&second.overlay.upper.join("b"), "b");
    let ended = cache.release(second, true).unwrap();
    assert_eq!(ended.released, Released::Added(1));
    let fold = ended.fold.expect("a layer on another folds");
    put(&third.overlay.upper.join("c"), "c");
    let full = cache.release(third, true).unwrap();
    assert_eq!(full.released, Released::Unadded(Unadded::Full));
    let (outcome, next) = fold.run().unwrap();
    assert_eq!(outcome, Folded::Replaced(2));
    assert!(next.is_none());
    let after = cache.lease(7, &Caching::Requesters).unwrap();
    assert_eq!(after.overlay.lowers.len(), 1);
}

#[test]
fn a_lone_layer_that_leaves_too_little_room_empties_its_line_without_a_fold() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let ended = written_with(&cache, "a", 1, 0);
    assert_eq!(ended.released, Released::Added(0));
    assert!(ended.fold.is_none());
    let manifest = manifest_of_line(&cache, &line_of(7, "a"));
    assert_eq!(manifest.generation, 1);
    assert!(manifest.layers.is_empty());
}

fn own(requester: u64) -> LineKey {
    LineKey {
        requester,
        line: None,
    }
}

fn line_of(requester: u64, name: &str) -> LineKey {
    LineKey {
        requester,
        line: Some(name.to_owned()),
    }
}

fn writing(name: &str) -> Caching {
    Caching::Line {
        name: name.to_owned(),
        writes: true,
    }
}

fn manifest_of_line(cache: &Cache, key: &LineKey) -> Manifest {
    cache.line(key).unwrap().lock().unwrap().manifest.clone()
}

#[test]
fn a_named_line_is_apart_from_its_requesters_own_and_a_reader_adds_nothing() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let dev = writing("core refs/heads/dev");
    let written = cache.lease(7, &dev).unwrap();
    put(&written.overlay.upper.join("target/lib.rlib"), "dev's");
    assert_eq!(
        unfolded(cache.release(written, true).unwrap()),
        Released::Added(0)
    );
    let reading = Caching::Line {
        name: "core refs/heads/dev".into(),
        writes: false,
    };
    let read = cache.lease(7, &reading).unwrap();
    let built = read.overlay.lowers[0].join("target/lib.rlib");
    assert_eq!(text(&built).as_deref(), Some("dev's"));
    put(&read.overlay.upper.join("target/lib.rlib"), "a branch's");
    assert_eq!(
        unfolded(cache.release(read, true).unwrap()),
        Released::Unadded(Unadded::Read)
    );
    let own_line = cache.lease(7, &Caching::Requesters).unwrap();
    assert!(own_line.overlay.lowers.is_empty());
    drop(cache);
    let cache = Cache::open(root.path()).unwrap();
    let again = cache.lease(7, &dev).unwrap();
    assert_eq!(again.overlay.lowers.len(), 1);
    let kept = again.overlay.lowers[0].join("target/lib.rlib");
    assert_eq!(text(&kept).as_deref(), Some("dev's"));
}

fn written_into(cache: &Cache, name: &str, seed: u64) -> Ended {
    let run = cache.lease(7, &writing(name)).unwrap();
    put_bytes(&run.overlay.upper.join("target/a"), 1 << 16, seed);
    cache.release(run, true).unwrap()
}

fn written_with(cache: &Cache, name: &str, seed: u64, free: u64) -> Ended {
    let run = cache.lease(7, &writing(name)).unwrap();
    put_bytes(&run.overlay.upper.join("target/a"), 1 << 16, seed);
    cache.released(run, true, Ok(free)).unwrap()
}

fn read_from(cache: &Cache, name: &str) {
    let reading = Caching::Line {
        name: name.to_owned(),
        writes: false,
    };
    let run = cache.lease(7, &reading).unwrap();
    assert_eq!(
        unfolded(cache.release(run, true).unwrap()),
        Released::Unadded(Unadded::Read)
    );
}

fn layers_of(cache: &Cache, name: &str) -> usize {
    manifest_of_line(cache, &line_of(7, name)).layers.len()
}

fn one_layer(cache: &Cache, name: &str) -> u64 {
    manifest_of_line(cache, &line_of(7, name)).layers[0].bytes
}

#[test]
fn short_of_room_to_run_again_the_cache_empties_its_least_recently_leased_lines_first() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    let one = one_layer(&cache, "a");
    assert_eq!(written_with(&cache, "b", 2, one).emptied, 0);
    read_from(&cache, "a");
    let ended = written_with(&cache, "c", 3, one / 2);
    assert_eq!(ended.emptied, 1);
    assert!(
        ended.fold.is_none(),
        "line c leaves room to run again once b is gone"
    );
    assert_eq!(layers_of(&cache, "b"), 0, "b was leased before a was read");
    for name in ["a", "c"] {
        assert_eq!(layers_of(&cache, name), 1, "line {name}");
    }
}

#[test]
fn a_lines_first_run_empties_the_stalest_lines_until_the_most_a_first_run_took_is_free() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    written_into(&cache, "b", 2);
    let one = one_layer(&cache, "a");
    let roomy = cache.leased_with(7, &writing("c"), || Ok(one)).unwrap();
    let kept = (layers_of(&cache, "a"), layers_of(&cache, "b"));
    assert_eq!(kept, (1, 1), "the disk already has the room a run took");
    cache.release(roomy, false).unwrap();
    let short = cache.leased_with(7, &writing("d"), || Ok(one / 2)).unwrap();
    assert_eq!(layers_of(&cache, "a"), 0, "a was leased before b");
    assert_eq!(layers_of(&cache, "b"), 1);
    put_bytes(&short.overlay.upper.join("target/a"), 1 << 16, 4);
    cache.release(short, true).unwrap();
    let again = cache.leased_with(7, &writing("d"), || Ok(0)).unwrap();
    assert_eq!(
        layers_of(&cache, "b"),
        1,
        "a line that has run makes its room when released, not when it starts"
    );
    cache.release(again, false).unwrap();
}

#[test]
fn only_a_run_built_from_empty_sets_the_room_a_first_run_waits_for() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    let one = one_layer(&cache, "a");
    let run = cache.lease(7, &writing("a")).unwrap();
    put_bytes(&run.overlay.upper.join("target/b"), 1 << 10, 2);
    let fold = (cache.release(run, true).unwrap().fold).expect("a layer on another folds");
    assert!(matches!(fold.run().unwrap(), (Folded::Replaced(_), None)));
    let recorded = manifest_of_line(&cache, &line_of(7, "a")).room_a_first_run_took;
    assert_eq!(
        recorded, one,
        "a's second run added less than its first took"
    );
    let first = cache.leased_with(7, &writing("c"), || Ok(one / 2)).unwrap();
    assert_eq!(
        layers_of(&cache, "a"),
        0,
        "c waits for what a's first run took"
    );
    cache.release(first, false).unwrap();
}

#[test]
fn the_lease_order_holds_across_a_reopen() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    written_into(&cache, "b", 2);
    read_from(&cache, "a");
    let one = one_layer(&cache, "a");
    drop(cache);
    let cache = Cache::open(root.path()).unwrap();
    let ended = written_with(&cache, "c", 3, one / 2);
    assert_eq!(ended.emptied, 1);
    assert_eq!(layers_of(&cache, "b"), 0, "b was leased before a was read");
    for name in ["a", "c"] {
        assert_eq!(layers_of(&cache, name), 1, "line {name}");
    }
}

#[test]
fn a_line_a_run_still_holds_never_empties_and_its_run_still_adds() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    let one = one_layer(&cache, "a");
    let long = cache.lease(7, &writing("a")).unwrap();
    written_into(&cache, "b", 2);
    let ended = written_with(&cache, "c", 3, one / 2);
    assert_eq!(ended.emptied, 1);
    assert_eq!(layers_of(&cache, "a"), 1, "a run still holds line a");
    assert_eq!(layers_of(&cache, "b"), 0);
    put_bytes(&long.overlay.upper.join("target/b"), 1 << 16, 4);
    let released = cache.release(long, true).unwrap().released;
    assert_eq!(released, Released::Added(1));
}

#[test]
fn a_line_of_any_name_length_leases_and_opens_again() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let name = format!("{} refs/heads/dev", "r".repeat(300));
    assert!(matches!(
        unfolded(written_into(&cache, &name, 1)),
        Released::Added(0)
    ));
    drop(cache);
    let cache = Cache::open(root.path()).unwrap();
    let again = cache.lease(7, &writing(&name)).unwrap();
    assert_eq!(again.overlay.lowers.len(), 1);
    let other = cache.lease(7, &writing("core refs/heads/dev")).unwrap();
    assert!(other.overlay.lowers.is_empty());
}

#[test]
fn a_cloned_run_needs_to_run_again_only_what_the_disk_lost_while_it_ran() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache {
        stacking: Stacking::Clone,
        ..Cache::open(root.path()).unwrap()
    };
    written_into(&cache, "a", 1);
    let one = one_layer(&cache, "a");
    let mut run = cache.lease(7, &writing("b")).unwrap();
    run.need = Need::FreeSince(Ok(one));
    put_bytes(&run.overlay.upper.join("target/a"), 1 << 16, 2);
    let ended = cache.released(run, true, Ok(one / 2)).unwrap();
    assert_eq!(ended.emptied, 0, "half of what was free is left");
    let mut run = cache.lease(7, &writing("c")).unwrap();
    run.need = Need::FreeSince(Ok(one));
    put_bytes(&run.overlay.upper.join("target/a"), 1 << 16, 3);
    let ended = cache.released(run, true, Ok(one / 4)).unwrap();
    assert_eq!(ended.emptied, 1);
    assert_eq!(layers_of(&cache, "a"), 0, "a was leased before b");
    for name in ["b", "c"] {
        assert_eq!(layers_of(&cache, name), 1, "line {name}");
    }
}

#[test]
fn a_run_that_adds_nothing_empties_nothing_however_little_the_disk_has_free() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    let run = cache.lease(7, &writing("b")).unwrap();
    put_bytes(&run.overlay.upper.join("target/a"), 1 << 16, 2);
    let ended = cache.released(run, false, Ok(0)).unwrap();
    assert_eq!(ended.released, Released::Unadded(Unadded::Failed));
    assert_eq!(ended.emptied, 0);
    assert!(ended.fold.is_none());
    assert_eq!(layers_of(&cache, "a"), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_run_starts_from_a_clone_of_its_lines_layer_and_a_passed_run_replaces_it() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    let first = cache.lease(7, &Caching::Requesters).unwrap();
    assert!(first.overlay.lowers.is_empty());
    put(&first.overlay.upper.join("registry/crate"), "bytes");
    let lent = first.overlay.upper.clone();
    let ended = cache.release(first, true).unwrap();
    assert_eq!(ended.released, Released::Added(0));
    let second = cache.lease(7, &Caching::Requesters).unwrap();
    assert!(second.overlay.lowers.is_empty());
    assert_eq!(second.overlay.upper, lent);
    let crate_at = second.overlay.upper.join("registry/crate");
    assert_eq!(text(&crate_at).as_deref(), Some("bytes"));
    put(&crate_at, "changed");
    put(&second.overlay.upper.join("registry/other"), "more");
    let ended = cache.release(second, true).unwrap();
    assert_eq!(ended.released, Released::Added(1));
    let third = cache.lease(7, &Caching::Requesters).unwrap();
    let upper = &third.overlay.upper;
    assert_eq!(upper, &lent);
    assert_eq!(
        text(&upper.join("registry/crate")).as_deref(),
        Some("changed")
    );
    assert_eq!(text(&upper.join("registry/other")).as_deref(), Some("more"));
    let key = LineKey {
        requester: 7,
        line: None,
    };
    let line = cache.line(&key).unwrap();
    let held = line.lock().unwrap();
    let numbers: Vec<u64> = held
        .manifest
        .layers
        .iter()
        .map(|layer| layer.number)
        .collect();
    assert_eq!(numbers, [1]);
    assert!(!held.layer(0).exists());
}

#[test]
fn a_mac_line_is_lent_at_one_path_to_one_run_at_a_time_and_a_run_beside_it_keeps_nothing() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache {
        stacking: Stacking::Clone,
        ..Cache::open(root.path()).unwrap()
    };
    let first = cache.lease(7, &writing("a")).unwrap();
    let lent = first.overlay.upper.clone();
    put(&lent.join("target/a"), "held");
    let beside = cache.lease(7, &writing("a")).unwrap();
    assert_ne!(beside.overlay.upper, lent);
    assert_eq!(fs::read_dir(&beside.overlay.upper).unwrap().count(), 0);
    put(&beside.overlay.upper.join("target/a"), "beside");
    let ended = cache.release(beside, true).unwrap();
    assert_eq!(ended.released, Released::Unadded(Unadded::Beside));
    assert_eq!(layers_of(&cache, "a"), 0);
    assert_eq!(text(&lent.join("target/a")).as_deref(), Some("held"));
    let ended = cache.release(first, false).unwrap();
    assert_eq!(ended.released, Released::Unadded(Unadded::Failed));
    assert!(!lent.exists());
    let again = cache.lease(7, &writing("a")).unwrap();
    assert_eq!(again.overlay.upper, lent);
    put(&again.overlay.upper.join("target/a"), "passed");
    let ended = cache.release(again, true).unwrap();
    assert_eq!(ended.released, Released::Added(0));
    assert!(!lent.exists());
    assert_eq!(layers_of(&cache, "a"), 1);
}

#[test]
fn a_mac_line_lent_when_its_halo_stopped_is_lent_again_once_the_cache_opens() {
    let root = tempfile::tempdir().unwrap();
    let cloning = |cache: Cache| Cache {
        stacking: Stacking::Clone,
        ..cache
    };
    let cache = cloning(Cache::open(root.path()).unwrap());
    let stopped = cache.lease(7, &writing("a")).unwrap();
    let lent = stopped.overlay.upper.clone();
    put(&lent.join("target/a"), "half");
    drop(stopped);
    drop(cache);
    let cache = cloning(Cache::open(root.path()).unwrap());
    let next = cache.lease(7, &writing("a")).unwrap();
    assert_eq!(next.overlay.upper, lent);
    assert!(text(&lent.join("target/a")).is_none());
}

#[cfg(target_os = "macos")]
#[test]
fn a_mac_run_beside_its_lines_holder_builds_from_nothing_so_it_makes_room_as_a_first_run_does() {
    let root = tempfile::tempdir().unwrap();
    let cache = Cache::open(root.path()).unwrap();
    written_into(&cache, "a", 1);
    written_into(&cache, "b", 2);
    (cache.line(&line_of(7, "b")).unwrap().lock().unwrap())
        .manifest
        .room_a_first_run_took = 1;
    let holder = cache.lease(7, &writing("a")).unwrap();
    assert_eq!(holder.lent, Lent::Line);
    let beside = cache.leased_with(7, &writing("a"), || Ok(0)).unwrap();
    assert_eq!(beside.lent, Lent::Beside);
    assert_eq!(
        layers_of(&cache, "b"),
        0,
        "b emptied for a run from nothing"
    );
    assert_eq!(layers_of(&cache, "a"), 1, "a is held");
    cache.release(beside, false).unwrap();
    cache.release(holder, false).unwrap();
}
