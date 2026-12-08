//! Why target-used stopped short of what it was asked.
use std::io;
use std::path::{Path, PathBuf};

pub type Result<T> = std::result::Result<T, Error>;

/// Why target-used stopped.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The command line names no cargo call.
    #[error("usage: target-used cargo <args> | target-used sweep")]
    Usage,
    /// A variable the toolchain's env sets is missing.
    #[error("{0} is not set, as the toolchain's env sets it")]
    Unset(&'static str),
    /// The call names a message format, which target-used sets itself.
    #[error("the call names a --message-format, and target-used sets cargo's own")]
    MessageFormatNamed,
    /// No call of this run kept what it used, so a sweep would empty the target dir.
    #[error("no `target-used cargo` call kept what it used in {}", .0.display())]
    NothingKept(PathBuf),
    /// A path could not be read, written, run or removed.
    #[error("{}", .path.display())]
    At {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// A kept line does not read as one of cargo's messages.
    #[error("{} holds a line that is no cargo message", .path.display())]
    Unread {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

pub fn at(path: &Path) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::At {
        path: path.to_path_buf(),
        source,
    }
}
