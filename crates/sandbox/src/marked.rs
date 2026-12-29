//! The processes of one confined command, found on macOS from outside it. A process keeps the profile it
//! was started under whatever session or group it moves to, and so does all it starts, so a service no
//! other profile opens names them: macOS says of each process whether its profile opens a service.
use std::ffi::CString;
use std::io;
use std::ptr;

use libc::{c_char, c_int, c_void, pid_t};

unsafe extern "C" {
    fn sandbox_check(pid: pid_t, operation: *const c_char, filter: c_int, ...) -> c_int;
}

const LOOKUP: &std::ffi::CStr = c"mach-lookup";
const GLOBAL_NAME: c_int = 2;
const NO_REPORT: c_int = 0x4000_0000;
/// Processes that begin between the count and the list.
const BEGUN_MEANWHILE: usize = 64;

/// Ends every process under a profile marked so, and those they start meanwhile, until none is left.
pub fn end_marked(mark: &str) -> io::Result<()> {
    let opened = CString::new(mark)?;
    let beside = CString::new(format!("{mark}.no"))?;
    loop {
        let marked: Vec<pid_t> = (running()?.into_iter())
            .filter(|pid| is_marked(*pid, &opened, &beside))
            .collect();
        if marked.is_empty() {
            return Ok(());
        }
        for pid in marked {
            // SAFETY: kill reads its two arguments alone.
            unsafe { libc::kill(pid, libc::SIGKILL) };
        }
    }
}

/// A profile that opens every service opens the one beside the mark too, and is none of these.
fn is_marked(pid: pid_t, opened: &CString, beside: &CString) -> bool {
    // SAFETY: with no operation named, sandbox_check reads its first three arguments alone.
    let confined = unsafe { sandbox_check(pid, ptr::null(), NO_REPORT) } == 1;
    let opens = |service: &CString| {
        // SAFETY: a global name's filter takes one NUL-terminated string, which outlives the call.
        let answer = unsafe {
            sandbox_check(
                pid,
                LOOKUP.as_ptr(),
                GLOBAL_NAME | NO_REPORT,
                service.as_ptr(),
            )
        };
        answer == 0
    };
    confined && opens(opened) && !opens(beside)
}

fn running() -> io::Result<Vec<pid_t>> {
    let listed = |into: *mut c_void, bytes: usize| {
        // SAFETY: proc_listallpids writes at most `bytes` to `into`, and none where that is null.
        let count = unsafe { libc::proc_listallpids(into, bytes as c_int) };
        usize::try_from(count).map_err(|_| io::Error::last_os_error())
    };
    let mut pids: Vec<pid_t> = vec![0; listed(ptr::null_mut(), 0)? + BEGUN_MEANWHILE];
    let bytes = size_of_val(pids.as_slice());
    let count = listed(pids.as_mut_ptr().cast(), bytes)?;
    pids.truncate(count);
    pids.retain(|pid| *pid > 0);
    Ok(pids)
}
