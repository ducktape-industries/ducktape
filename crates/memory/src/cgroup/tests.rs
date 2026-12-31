use super::*;

const GB: u64 = 1 << 30;
const NONE: &str = "max\n";

fn made(cgroup: &Path, limit: &str, all: u64, files: u64) {
    std::fs::create_dir_all(cgroup).unwrap();
    let stat = format!("anon 1\nactive_file {files}\ninactive_file 0\nslab_reclaimable 0\n");
    let files = [
        ("memory.max", limit.to_owned()),
        ("memory.high", NONE.to_owned()),
        ("memory.min", "0\n".to_owned()),
        ("memory.current", format!("{all}\n")),
        ("memory.stat", stat),
    ];
    for (file, text) in files {
        std::fs::write(cgroup.join(file), text).unwrap();
    }
}

fn left(mount: &Path, own: &str) -> Option<u64> {
    UNIFIED.left(mount, Path::new(own)).unwrap()
}

#[test]
fn a_service_has_left_what_its_own_limit_leaves_it_and_the_files_it_read() {
    let mount = tempfile::tempdir().unwrap();
    let service = mount.path().join("system.slice/halo.service");
    let limit = format!("{}\n", 16 * GB);
    made(
        mount.path().join("system.slice").as_path(),
        NONE,
        98 * GB,
        48 * GB,
    );
    made(&service, &limit, 7 * GB, GB);
    let own = "/system.slice/halo.service";
    assert_eq!(left(mount.path(), own), Some(10 * GB));
    std::fs::write(service.join("memory.high"), format!("{}\n", 8 * GB)).unwrap();
    assert_eq!(
        left(mount.path(), own),
        Some(2 * GB),
        "it is held back there"
    );
}

#[test]
fn what_others_below_the_same_limit_hold_is_not_left() {
    let mount = tempfile::tempdir().unwrap();
    let service = mount.path().join("halo.service");
    made(&service, &format!("{}\n", 16 * GB), 12 * GB, 4 * GB);
    made(&service.join("halo"), NONE, 3 * GB, 2 * GB);
    made(
        &service.join("keepers"),
        &format!("{}\n", 9 * GB),
        9 * GB,
        2 * GB,
    );
    let own = "/halo.service/halo";
    assert_eq!(left(mount.path(), own), Some(8 * GB));
    std::fs::write(service.join("halo/memory.min"), NONE).unwrap();
    assert_eq!(
        left(mount.path(), own),
        Some(6 * GB),
        "its files are spared"
    );
    let above = mount.path().join("user.slice/halo.service");
    made(
        above.parent().unwrap(),
        &format!("{}\n", 9 * GB),
        8 * GB,
        GB,
    );
    made(&above, &format!("{}\n", 16 * GB), 2 * GB, 0);
    let own = "/user.slice/halo.service";
    assert_eq!(
        left(mount.path(), own),
        Some(2 * GB),
        "the nearer end counts"
    );
}

#[test]
fn no_limit_leaves_nothing_to_say_and_one_whose_use_is_not_said_is_no_answer() {
    let mount = tempfile::tempdir().unwrap();
    let service = mount.path().join("halo.service");
    assert_eq!(left(mount.path(), "/halo.service"), None);
    made(&service, NONE, 7 * GB, GB);
    assert_eq!(left(mount.path(), "/halo.service"), None);
    std::fs::write(service.join("memory.max"), "5\n").unwrap();
    std::fs::remove_file(service.join("memory.stat")).unwrap();
    let unsaid = UNIFIED.left(mount.path(), Path::new("/halo.service"));
    assert!(unsaid.is_err());
}

#[test]
fn a_tree_for_memory_alone_is_read_by_its_own_names() {
    let mount = tempfile::tempdir().unwrap();
    let files = [
        ("memory.limit_in_bytes", "1000\n"),
        ("memory.usage_in_bytes", "700\n"),
        (
            "memory.stat",
            "active_file 1\ntotal_active_file 100\ntotal_inactive_file 200\n",
        ),
    ];
    for (file, text) in files {
        std::fs::write(mount.path().join(file), text).unwrap();
    }
    let listed = "12:cpu,cpuacct:/a\n5:memory:/docker/77\n1:name=systemd:/b\n0::/c\n";
    let own = OF_MEMORY_ALONE.own(listed).unwrap();
    assert_eq!(own, Path::new("/docker/77"));
    assert_eq!(UNIFIED.own(listed).unwrap(), Path::new("/c"));
    let left = OF_MEMORY_ALONE.left(mount.path(), &own).unwrap();
    assert_eq!(
        left,
        Some(600),
        "a container sees its own cgroup as the mount"
    );
    assert_eq!(OF_MEMORY_ALONE.own("0::/c\n"), None);
}
