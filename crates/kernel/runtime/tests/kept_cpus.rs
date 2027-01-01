//! Map a kept module from a thread that stores blocks: its bytes are hashed off the storing CPUs.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use fixture_wasm::PROBE;
use runtime::{Limits, Runtime, Side};
use rustix::fs::{CWD, FileType, Mode, mknodat};
use rustix::thread::{CpuSet, gettid, sched_getaffinity};

fn image_under(root: &Path) -> PathBuf {
    let engine = fs::read_dir(root).unwrap().next().unwrap().unwrap().path();
    fs::read_dir(engine)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let name = path.file_name().unwrap().to_str().unwrap();
            !name.ends_with(".sum") && !name.ends_with(".rewritten")
        })
        .unwrap()
}

#[test]
fn a_kept_module_is_hashed_off_the_storing_cpus() {
    let original = sched_getaffinity(None).unwrap();
    let mut usable = (0..CpuSet::MAX_CPU).filter(|cpu| original.is_set(*cpu));
    let storing = usable.next().unwrap();
    let Some(computing) = usable.next() else {
        return;
    };
    disk::cpus::part(&[storing], &[computing]).unwrap();
    let runtime = Runtime::new(Limits::default());
    let root = tempfile::tempdir().unwrap();
    runtime
        .load_kept(PROBE, Side::Chain, root.path(), "probe")
        .unwrap();
    // A pipe where the image lay holds the load inside the read for as long as this test writes it.
    let image = image_under(root.path());
    fs::remove_file(&image).unwrap();
    let mode = Mode::RUSR | Mode::WUSR;
    mknodat(CWD, image.as_path(), FileType::Fifo, mode, 0).unwrap();
    let (tell, told) = mpsc::channel();
    let (hashing, after) = std::thread::scope(|scope| {
        let loading = scope.spawn(|| {
            disk::cpus::storing(|| {
                tell.send(gettid()).unwrap();
                let loaded = runtime.kept(Side::Chain, root.path(), "probe");
                assert!(loaded.is_none(), "an empty pipe is not the image");
                sched_getaffinity(None).unwrap()
            })
        });
        let thread = told.recv().unwrap();
        // Opening a pipe to write returns once its reader has it open.
        let pipe = fs::OpenOptions::new().write(true).open(&image).unwrap();
        let hashing = sched_getaffinity(Some(thread)).unwrap();
        drop(pipe);
        (hashing, loading.join().unwrap())
    });
    let only = |cpu| {
        let mut set = CpuSet::new();
        set.set(cpu);
        set
    };
    assert_eq!(hashing, only(computing));
    assert_eq!(after, only(storing));
}
