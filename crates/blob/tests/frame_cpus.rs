//! Follow one large adoption through encoding, the write of every frame and its durable end.

#![cfg(target_os = "linux")]

use abi::HashKind;
use blob::{Blobs, FRAME_BYTES, FrameStep, SEGMENT_BYTES, frame, id_of, on_frame};
use rustix::thread::{CpuSet, sched_getaffinity};
use std::cell::RefCell;

thread_local! {
    static STEPS: RefCell<Vec<(FrameStep, CpuSet)>> = const { RefCell::new(Vec::new()) };
}

fn here() -> CpuSet {
    sched_getaffinity(None).unwrap()
}

#[test]
fn adoption_computes_off_the_storing_cpus_and_submits_each_write_on_them() {
    let original = here();
    let mut usable = (0..CpuSet::MAX_CPU).filter(|cpu| original.is_set(*cpu));
    let storing = usable.next().unwrap();
    let Some(computing) = usable.next() else {
        return;
    };
    disk::cpus::part(&[storing], &[computing]).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Blobs::open(&dir.path().join("blobs")).unwrap();
    let staged = dir.path().join("staged");
    let framed = frame("part", &vec![3; SEGMENT_BYTES as usize]).unwrap();
    let id = id_of(HashKind::Sha256, &framed).unwrap();
    std::fs::write(&staged, &framed).unwrap();
    on_frame(Some(|at| {
        STEPS.with_borrow_mut(|steps| steps.push((at, here())))
    }));
    disk::cpus::storing(|| store.adopt(&id, &staged)).unwrap();
    on_frame(None);
    assert_eq!(here(), original);
    let mut writes = CpuSet::new();
    writes.set(storing);
    let mut encodes = CpuSet::new();
    encodes.set(computing);
    let mut seen = STEPS.take().into_iter();
    for _ in framed.chunks(FRAME_BYTES as usize) {
        assert_eq!(seen.next(), Some((FrameStep::Encoding, encodes)));
        assert_eq!(seen.next(), Some((FrameStep::Written, writes)));
    }
    assert_eq!(seen.next(), Some((FrameStep::Synced, writes)));
    assert_eq!(seen.next(), None);
    assert_eq!(store.framed(&id).unwrap().unwrap(), framed);
}
