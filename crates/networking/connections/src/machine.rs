//! What this computer has left for connections, as it says itself.

use sysinfo::{MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// What nobody on this computer uses yet; nothing where the computer does not say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Left {
    pub bytes: Option<u64>,
    /// How many more files this process may open.
    pub files: Option<u64>,
}

pub(crate) fn measuring() -> impl FnMut() -> Left + Send + 'static {
    let mut system = System::new();
    let this = sysinfo::get_current_pid().ok();
    move || Left {
        bytes: bytes(&mut system, this),
        files: files(),
    }
}

fn bytes(system: &mut System, this: Option<Pid>) -> Option<u64> {
    system.refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram());
    let whole = system.total_memory();
    let computer = (whole > 0).then(|| whole.saturating_sub(system.used_memory()));
    let given = this.and_then(|this| given(system, this));
    [computer, given].into_iter().flatten().min()
}

/// What is left of the memory whoever started this process gives it.
fn given(system: &mut System, this: Pid) -> Option<u64> {
    let read = ProcessRefreshKind::nothing().with_memory();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[this]), false, read);
    let process = system.process(this)?;
    let limits = process.cgroup_limits()?;
    Some(limits.total_memory.saturating_sub(process.memory()))
}

/// A process that has no file left to list its files with has none left.
#[cfg(unix)]
fn files() -> Option<u64> {
    use rustix::io::Errno;
    let most = rustix::process::getrlimit(rustix::process::Resource::Nofile).current?;
    match open_files() {
        Ok(open) => Some(most.saturating_sub(open)),
        Err(error) => match Errno::from_io_error(&error) {
            Some(Errno::MFILE | Errno::NFILE) => Some(0),
            Some(_) | None => None,
        },
    }
}

/// Linux says how many are open as the size of their directory; where it is older, or no Linux, they are
/// listed.
#[cfg(unix)]
fn open_files() -> std::io::Result<u64> {
    const OPEN: &str = "/dev/fd";
    let said = std::fs::metadata(OPEN)?.len();
    let told = cfg!(target_os = "linux") && said > 0;
    match told {
        true => Ok(said),
        false => Ok(std::fs::read_dir(OPEN)?.count() as u64),
    }
}

#[cfg(not(unix))]
fn files() -> Option<u64> {
    None
}
