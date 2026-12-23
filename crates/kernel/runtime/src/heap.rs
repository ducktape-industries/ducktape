//! The bytes a process may hold: an allocator that counts what it hands out once a bound is set,
//! and ends the process at the first allocation past it. Counted here because no two systems
//! bound a process's memory alike, and every node must end the same compile.
use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicI64, Ordering};

const UNBOUND: i64 = i64::MAX;

static MOST: AtomicI64 = AtomicI64::new(UNBOUND);
static HELD: AtomicI64 = AtomicI64::new(0);

/// How a process ends that needed more than its bound.
pub const PAST: i32 = 3;

/// The allocator a binary that prepares codes installs over the one it would run on.
pub struct Heap<A>(pub A);

/// Bounds what this process may allocate from now on; what it held before is not counted.
pub fn bound(bytes: u64) {
    MOST.store(
        i64::try_from(bytes).unwrap_or(UNBOUND - 1),
        Ordering::Relaxed,
    );
}

fn takes(bytes: usize) {
    let most = MOST.load(Ordering::Relaxed);
    if most == UNBOUND {
        return;
    }
    let bytes = bytes as i64;
    let held = HELD.fetch_add(bytes, Ordering::Relaxed) + bytes;
    if held > most {
        MOST.store(UNBOUND, Ordering::Relaxed);
        std::process::exit(PAST);
    }
}

fn gives(bytes: usize) {
    if MOST.load(Ordering::Relaxed) != UNBOUND {
        HELD.fetch_sub(bytes as i64, Ordering::Relaxed);
    }
}

unsafe impl<A: GlobalAlloc> GlobalAlloc for Heap<A> {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        takes(layout.size());
        unsafe { self.0.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        takes(layout.size());
        unsafe { self.0.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        gives(layout.size());
        unsafe { self.0.dealloc(block, layout) }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        takes(size);
        gives(layout.size());
        unsafe { self.0.realloc(block, layout, size) }
    }
}
