//! Memory for a system call to fill. Where a call writes to a page no thread has touched, Linux maps
//! that page under the one lock over the process's memory, behind every thread that maps or frees
//! some. A page its own thread touches first takes no such lock.

use std::fs::File;
use std::io;
use std::path::Path;

const SMALLEST_PAGE: usize = 4 << 10;

pub fn touched(len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    for within_a_page in bytes.chunks_mut(SMALLEST_PAGE) {
        touch(&mut within_a_page[0]);
    }
    if let Some(last) = bytes.last_mut() {
        touch(last);
    }
    bytes
}

fn touch(byte: &mut u8) {
    // SAFETY: the byte is borrowed for writing; a volatile write is one the compiler never leaves out.
    unsafe { std::ptr::write_volatile(byte, 0) };
}

pub fn read_at(file: &File, len: usize, at: u64) -> io::Result<Vec<u8>> {
    let mut bytes = touched(len);
    fill_at(file, &mut bytes, at)?;
    Ok(bytes)
}

pub fn read_whole(path: &Path) -> io::Result<Vec<u8>> {
    let file = File::open(path)?;
    let len = file.metadata()?.len();
    read_at(&file, len as usize, 0)
}

#[cfg(unix)]
fn fill_at(file: &File, bytes: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, bytes, at)
}

#[cfg(windows)]
fn fill_at(file: &File, mut bytes: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt as _;
    while !bytes.is_empty() {
        let read = file.seek_read(bytes, at)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut std::mem::take(&mut bytes)[read..];
        at += read as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn every_page_of_touched_memory_is_there_before_a_call_fills_it() {
        const LONGER_THAN_ANY_MEMORY_GLIBC_KEEPS: usize = (33 << 20) + 1;
        let bytes = touched(LONGER_THAN_ANY_MEMORY_GLIBC_KEEPS);
        let page = rustix::param::page_size();
        let start = bytes.as_ptr() as usize;
        let first = start / page;
        let last = (start + bytes.len() - 1) / page;
        let mut entries = vec![0u8; (last - first + 1) * size_of::<u64>()];
        let map = File::open("/proc/self/pagemap").unwrap();
        fill_at(&map, &mut entries, (first * size_of::<u64>()) as u64).unwrap();
        let in_memory_or_swapped_out = |entry: &[u8]| {
            let entry = u64::from_ne_bytes(entry.try_into().unwrap());
            entry >> 62 != 0
        };
        let untouched = entries
            .chunks(size_of::<u64>())
            .filter(|entry| !in_memory_or_swapped_out(entry))
            .count();
        assert_eq!(untouched, 0, "of {} pages", last - first + 1);
    }

    #[test]
    fn a_read_answers_the_bytes_it_was_asked_for_or_that_the_file_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file");
        let held: Vec<u8> = (0..3 * SMALLEST_PAGE).map(|n| (n % 251) as u8).collect();
        std::fs::write(&path, &held).unwrap();
        assert_eq!(read_whole(&path).unwrap(), held);
        let file = File::open(&path).unwrap();
        assert_eq!(read_at(&file, held.len(), 0).unwrap(), held);
        assert_eq!(read_at(&file, 5000, 7).unwrap(), held[7..5007]);
        assert_eq!(read_at(&file, 0, 7).unwrap(), Vec::<u8>::new());
        let past = read_at(&file, held.len(), 1).unwrap_err();
        assert_eq!(past.kind(), io::ErrorKind::UnexpectedEof);
    }
}
