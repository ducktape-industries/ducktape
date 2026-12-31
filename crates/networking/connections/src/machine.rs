//! What this computer has left for connections, as it says itself.

use memory::Memory;

/// What nobody on this computer uses yet; nothing where the computer does not say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Left {
    pub bytes: Option<u64>,
    /// How many more files this process may open.
    pub files: Option<u64>,
}

pub(crate) fn measuring() -> impl FnMut() -> Left + Send + 'static {
    let mut memory = Memory::default();
    move || Left {
        bytes: memory.left(),
        files: files(),
    }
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
