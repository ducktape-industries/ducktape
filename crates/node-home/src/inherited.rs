//! The children a program finds as it starts: the one that ran in its process before started them, so nothing else in
//! this one waits for them, and a child nobody waits for stays in the process table after it ends. What reaps them takes
//! the end of any child, so it runs before this program has one of its own.
use std::io;
use std::sync::OnceLock;
use std::thread::JoinHandle;

use rustix::io::{Errno, retry_on_intr};
use rustix::process::{Pid, WaitOptions, getpid, wait, waitpid};

pub(crate) static WHY_UNREAPED: OnceLock<String> = OnceLock::new();

pub(crate) fn reaped_as_they_end() {
    if let Err(error) = the_ended_reaped_and_a_reaper_for_each_other() {
        WHY_UNREAPED.get_or_init(|| error.to_string());
    }
}

fn the_ended_reaped_and_a_reaper_for_each_other() -> io::Result<Vec<JoinHandle<()>>> {
    loop {
        match wait(WaitOptions::NOHANG) {
            Ok(Some(_ended)) => {}
            Ok(None) => break,
            Err(Errno::CHILD) => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        }
    }
    let reaper = |child| {
        std::thread::Builder::new().spawn(move || {
            let _ = retry_on_intr(|| waitpid(Some(child), WaitOptions::empty()));
        })
    };
    children()?.into_iter().map(reaper).collect()
}

#[cfg(target_os = "macos")]
fn children() -> io::Result<Vec<Pid>> {
    use std::ffi::{c_int, c_void};
    let own = getpid().as_raw_nonzero().get();
    let listed = |into: *mut c_void, bytes: usize| {
        // SAFETY: proc_listchildpids writes at most `bytes` to `into`, and none where that is null.
        let count = unsafe { libc::proc_listchildpids(own, into, bytes as c_int) };
        usize::try_from(count).map_err(|_| io::Error::last_os_error())
    };
    let mut pids: Vec<libc::pid_t> = vec![0; listed(std::ptr::null_mut(), 0)?];
    let bytes = size_of_val(pids.as_slice());
    let count = listed(pids.as_mut_ptr().cast(), bytes)?;
    pids.truncate(count);
    Ok(pids.into_iter().filter_map(Pid::from_raw).collect())
}

#[cfg(not(target_os = "macos"))]
fn children() -> io::Result<Vec<Pid>> {
    let own = Some(getpid());
    let processes = std::fs::read_dir("/proc")?.filter_map(|entry| {
        let named = entry.ok()?.file_name();
        Pid::from_raw(named.to_str()?.parse().ok()?)
    });
    Ok(processes.filter(|pid| parent_of(*pid) == own).collect())
}

#[cfg(not(target_os = "macos"))]
fn parent_of(process: Pid) -> Option<Pid> {
    let stat = std::fs::read(format!("/proc/{}/stat", process.as_raw_nonzero())).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    let (_, state_and_parent) = stat.rsplit_once(')')?;
    let parent = state_and_parent.split_whitespace().nth(1)?;
    Pid::from_raw(parent.parse().ok()?)
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    const IN_A_PROCESS_OF_ITS_OWN: &str = "INHERITED_TEST_ALONE";
    const TEST: &str = "inherited::tests::a_child_that_still_runs_is_reaped_as_it_ends";

    #[test]
    fn a_child_that_still_runs_is_reaped_as_it_ends() {
        if std::env::var_os(IN_A_PROCESS_OF_ITS_OWN).is_none() {
            let mut alone = Command::new(std::env::current_exe().unwrap());
            let ran = alone
                .args(["--exact", TEST])
                .env(IN_A_PROCESS_OF_ITS_OWN, "")
                .output();
            let ran = ran.unwrap();
            let said = String::from_utf8_lossy(&ran.stdout);
            assert!(ran.status.success(), "{said}");
            assert!(said.contains("1 passed"), "{said}");
            return;
        }
        let mut reads_until_closed = Command::new("cat");
        let mut child = reads_until_closed.stdin(Stdio::piped()).spawn().unwrap();
        let pid = Pid::from_child(&child);
        assert_eq!(children().unwrap(), [pid]);
        let reapers = the_ended_reaped_and_a_reaper_for_each_other().unwrap();
        assert_eq!(reapers.len(), 1);
        drop(child.stdin.take());
        for reaper in reapers {
            reaper.join().unwrap();
        }
        let unwaited = child.wait().unwrap_err();
        assert_eq!(unwaited.raw_os_error(), Some(Errno::CHILD.raw_os_error()));
    }
}
