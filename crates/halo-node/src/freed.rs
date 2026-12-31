//! What a halo frees goes back to the system. A halo hands its work round hundreds of threads
//! (`placed/aside.rs`), and glibc would keep for them up to eight arenas a core, each with as much
//! freed memory as twice the largest buffer it took back: gigabytes on a large computer.

#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub(crate) fn goes_back() {
    const AN_ARENA_KEEPS: libc::c_int = 128 << 10;
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let arenas = libc::c_int::try_from(cores).unwrap_or(libc::c_int::MAX);
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, arenas);
        libc::mallopt(libc::M_TRIM_THRESHOLD, AN_ARENA_KEEPS);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub(crate) fn goes_back() {}
